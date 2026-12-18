// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use async_trait::async_trait;
use ledger_helpers_local::{
	BuildInput, BuildIntent, BuildOutput, BuildUtxoOutput, BuildUtxoSpend, BuilderContext,
	CoinSelectionStrategy, DefaultDB, FromContext, InputInfo, IntentInfo, OfferInfo, OutputInfo,
	ProofProvider, Segment, SerdeTransaction, ShieldedCoinSelectionError, ShieldedTokenType,
	StandardTransactionInfo, TransactionWithContext, UnshieldedOfferInfo, UnshieldedTokenType,
	UtxoOutputInfo, UtxoSpendInfo, Wallet, WalletSeed,
};
use midnight_ledger_unsafe_helpers::ledger_10 as ledger_helpers_local;
use std::{collections::HashMap, sync::Arc};
use tokio::{sync::Semaphore, task::JoinError};

use crate::{Progress, Spin, serde_def::SourceTransactions, tx_generator::builder::BatchesArgs};
use midnight_node_ledger_helpers::fork::raw_block_data::SerializedTxBatches;

use crate::tx_generator::builder::BuildTxs;

/// Compute wallet seeds for a batches configuration without constructing a full builder.
pub fn compute_batches_seeds(
	funding_seed: &WalletSeed,
	num_txs_per_batch: usize,
	num_batches: usize,
) -> Result<Vec<WalletSeed>, &'static str> {
	let inputs_wallet_seeds = vec![funding_seed.clone()];

	let mut wallet_seed_str =
		String::from("0000000000000000000000000000000000000000000000000000000000000010");
	let mut init_output_wallet_seeds = Vec::new();
	for _ in 0..=num_batches {
		for _ in 0..num_txs_per_batch {
			init_output_wallet_seeds
				.push(Wallet::<DefaultDB>::wallet_seed_decode(&wallet_seed_str));
			wallet_seed_str = Wallet::<DefaultDB>::increment_seed(&wallet_seed_str)?;
		}
	}

	Ok([&inputs_wallet_seeds[..], &init_output_wallet_seeds[..]].concat())
}

/// The higher the number of transactions per batch, the longer it will take to generate the
/// initial transaction. This is because the time it takes to prove a transaction increases
/// with the number of outputs in the transaction.
pub struct BatchesBuilder<C: BuilderContext<DefaultDB>> {
	context: Arc<C>,
	prover: Arc<dyn ProofProvider<DefaultDB>>,
	funding_seed: WalletSeed,
	num_txs_per_batch: usize,
	num_batches: usize,
	concurrency: Option<usize>,
	rng_seed: Option<[u8; 32]>,
	coin_amount: u128,
	shielded_token_type: ShieldedTokenType,
	initial_unshielded_intent_value: u128,
	unshielded_token_type: UnshieldedTokenType,
	enable_shielded: bool,
	coin_selection: CoinSelectionStrategy,
}

impl<C: BuilderContext<DefaultDB>> BatchesBuilder<C> {
	pub fn new(
		args: BatchesArgs,
		context: Arc<C>,
		prover: Arc<dyn ProofProvider<DefaultDB>>,
	) -> Self {
		use super::type_convert::{
			convert_shielded_token_type, convert_unshielded_token_type, convert_wallet_seed,
		};
		// Only the seed value is stored; its scheme is applied at context build time (see
		// `Builder::relevant_wallet_schemes`).
		let (funding_seed, _) = args.funding_seed.resolve();
		Self {
			context,
			prover,
			funding_seed: convert_wallet_seed(funding_seed),
			num_txs_per_batch: args.num_txs_per_batch,
			num_batches: args.num_batches,
			concurrency: args.concurrency,
			rng_seed: args.rng_seed,
			coin_amount: args.coin_amount,
			shielded_token_type: convert_shielded_token_type(args.shielded_token_type),
			initial_unshielded_intent_value: args.initial_unshielded_intent_value,
			unshielded_token_type: convert_unshielded_token_type(args.unshielded_token_type),
			enable_shielded: args.enable_shielded,
			coin_selection: args.coin_selection,
		}
	}

	fn initial_shielded_offer(
		&self,
		context: Arc<C>,
		funding_seed: WalletSeed,
		output_wallets: Vec<WalletSeed>,
	) -> Result<OfferInfo<DefaultDB, C>, ShieldedCoinSelectionError> {
		let total_coins_required = self
			.coin_amount
			.checked_mul(self.num_txs_per_batch as u128)
			.ok_or(ShieldedCoinSelectionError::ArithmeticOverflow)?;

		let (input_infos, change) = InputInfo::coins_to_cover_value(
			context,
			funding_seed.clone(),
			total_coins_required,
			self.shielded_token_type,
			self.coin_selection,
		)?;

		let inputs_info: Vec<Box<dyn BuildInput<DefaultDB, C>>> = input_infos
			.into_iter()
			.map(|input| {
				let input: Box<dyn BuildInput<DefaultDB, C>> = Box::new(input);
				input
			})
			.collect();

		let mut outputs_info: Vec<Box<dyn BuildOutput<DefaultDB, C>>> = output_wallets
			.iter()
			.map(|wallet_seed| {
				let output: Box<dyn BuildOutput<DefaultDB, C>> = Box::new(OutputInfo {
					destination: wallet_seed.clone(),
					token_type: self.shielded_token_type,
					value: self.coin_amount,
				});
				output
			})
			.collect();

		if change > 0 {
			let output_info_refund: Box<dyn BuildOutput<DefaultDB, C>> = Box::new(OutputInfo {
				destination: funding_seed,
				token_type: self.shielded_token_type,
				value: change,
			});
			outputs_info.push(output_info_refund);
		}

		Ok(OfferInfo { inputs: inputs_info, outputs: outputs_info, transients: vec![] })
	}

	async fn initial_unshielded_intents(
		&self,
		context: Arc<C>,
		funding_seed: WalletSeed,
		output_wallets: Vec<WalletSeed>,
		amount_to_send_per_output: u128,
	) -> HashMap<u16, Box<dyn BuildIntent<DefaultDB, C>>> {
		let (inputs, remaining_nights) = UtxoSpendInfo::utxos_to_cover_value(
			context,
			funding_seed.clone(),
			self.initial_unshielded_intent_value,
			self.unshielded_token_type,
			self.coin_selection,
		)
		.await
		.expect("insufficient UTXOs for transfer");

		let inputs: Vec<Box<dyn BuildUtxoSpend<DefaultDB, C>>> = inputs
			.into_iter()
			.map(|input| {
				let input: Box<dyn BuildUtxoSpend<DefaultDB, C>> = Box::new(input);
				input
			})
			.collect();

		// Outputs info
		let mut outputs_info: Vec<Box<dyn BuildUtxoOutput<DefaultDB, C>>> = output_wallets
			.iter()
			.map(|wallet_seed| {
				let output: Box<dyn BuildUtxoOutput<DefaultDB, C>> = Box::new(UtxoOutputInfo {
					value: amount_to_send_per_output,
					owner: wallet_seed.clone(),
					token_type: self.unshielded_token_type,
				});
				output
			})
			.collect();

		// Create an `UtxoOutput` to its self with the remaining nights to avoid spending the whole `UtxoSpend`
		let output_info_refund = Box::new(UtxoOutputInfo {
			value: remaining_nights,
			owner: funding_seed,
			token_type: self.unshielded_token_type,
		});

		if remaining_nights > 0 {
			outputs_info.push(output_info_refund);
		}

		let guaranteed_unshielded_offer_info =
			UnshieldedOfferInfo { inputs, outputs: outputs_info };

		let intent_info = IntentInfo {
			guaranteed_unshielded_offer: Some(guaranteed_unshielded_offer_info),
			fallible_unshielded_offer: None,
			actions: vec![],
		};
		let boxed_intent: Box<dyn BuildIntent<DefaultDB, C>> = Box::new(intent_info);

		let mut intents = HashMap::new();
		intents.insert(Segment::Fallible.into(), boxed_intent);

		intents
	}
}

/// Generates `num_txs_per_batch * num_batches` txs. The txs are chained `Offer`s with 1 input and 1 output.
/// where an initital set of `num_txs_per_batch` Wallets, send funds to its +1 derivated version
/// as many times as `num_batches`.
///
/// Steps to generate txs:
/// 1. An `intitial_tx` is created to fund the set of initial Wallets.
///     - As many Wallets as `num_txs_per_batch` are created with `derivation = 0`.
///     - The Wallets are funded accounting for an initial amount to transfer `COIN_AMOUNT`
/// 2. Iterate over `num_batches` (number of chained txs between derivated Wallets):
///     - Each Wallet sends its total funds to its next +1 derivation version
///     - After each batch, the newly derived wallets will need to be updated with `all_transactions`
///       which has been updated with the previous batch txs.
#[async_trait]
impl<C: BuilderContext<DefaultDB>> BuildTxs for BatchesBuilder<C> {
	type Error = JoinError;

	async fn build_txs_from(
		&self,
		_received_tx: SourceTransactions,
	) -> Result<SerializedTxBatches, Self::Error> {
		let context_arc = self.context.clone();
		let prover_arc = self.prover.clone();

		// --------------------------------------------------------------
		// Simulates what in the future will be the output of the YAML file based on `num_batches`
		// and `num_txs_per_batch` when https://shielded.atlassian.net/browse/PM-10459 is implemented
		// --------------------------------------------------------------
		let spin = Spin::new("generating initial tx...");
		// - Calculate the funding `WalletSeed` (can be more than one)
		let funding_seed = self.funding_seed.clone();
		let inputs_wallet_seeds = vec![funding_seed.clone()];

		// - Calculate `WalletSeed` to be funded
		// set the initial `wallet_seed`
		let mut wallet_seed_str =
			String::from("0000000000000000000000000000000000000000000000000000000000000010");
		let mut init_output_wallet_seeds = Vec::new();

		// Create outputs `wallet_seed` from the initial one (increments of 1)
		for _ in 0..=self.num_batches {
			for _ in 0..self.num_txs_per_batch {
				init_output_wallet_seeds
					.push(Wallet::<DefaultDB>::wallet_seed_decode(&wallet_seed_str));
				wallet_seed_str = Wallet::<DefaultDB>::increment_seed(&wallet_seed_str)
					.expect("wallet seed overflow: batch seed exhaustion is physically impossible");
			}
		}

		// --------------------------------------------------------------
		// Build the Transaction
		// --------------------------------------------------------------
		let block_context = context_arc.latest_block_context().await;

		// - Transaction info
		let mut tx_info = StandardTransactionInfo::new_from_context(
			context_arc.clone(),
			prover_arc.clone(),
			self.rng_seed,
		);

		// - Initial Tx to fund the first `num_txs_per_batch` wallets of the first batch
		let first_batch_output_wallets =
			init_output_wallet_seeds[0..self.num_txs_per_batch].to_vec();

		if self.enable_shielded {
			let initial_shielded_offer_info = self
				.initial_shielded_offer(
					context_arc.clone(),
					funding_seed.clone(),
					first_batch_output_wallets.clone(),
				)
				.expect("insufficient shielded coins for initial batch");

			tx_info.set_guaranteed_offer(initial_shielded_offer_info);
		}

		// ---------------- UNSHIELDED ------------------------
		let amount_to_send_per_output =
			self.initial_unshielded_intent_value / first_batch_output_wallets.len() as u128;

		let initial_unshielded_offer_intents = self
			.initial_unshielded_intents(
				context_arc.clone(),
				funding_seed.clone(),
				first_batch_output_wallets,
				amount_to_send_per_output,
			)
			.await;

		tx_info.set_intents(initial_unshielded_offer_intents);

		tx_info.set_funding_seeds(inputs_wallet_seeds.clone());
		tx_info.use_mock_proofs_for_fees(true);

		let initial_tx = tx_info.prove().await.expect("Balancing TX failed");

		let initial_tx_with_context = TransactionWithContext {
			tx: SerdeTransaction::Midnight(initial_tx),
			block_context: block_context.clone(),
		};

		context_arc
			.apply_pending_tx(&initial_tx_with_context.tx, &block_context)
			.await
			.expect("failed to update context from initial tx");

		spin.finish("generated initial tx.");

		// --------------------------------------------------------------
		// Setup to parallelize transactions building per batch
		// --------------------------------------------------------------
		// Progress bar setup
		let (tx_chan, rx_chan) = std::sync::mpsc::channel();

		let num_batches = self.num_batches;
		let num_txs_per_batch = self.num_txs_per_batch;

		std::thread::spawn(move || {
			let total = num_batches * num_txs_per_batch;
			let bar = Progress::new(total, "generating transactions");
			for _i in 0..total {
				let _ = rx_chan.recv().unwrap();
				bar.inc(1);
			}
			bar.finish("generated transactions");
		});

		let concurrency =
			self.concurrency.unwrap_or(std::thread::available_parallelism().unwrap().into());
		let sema = Arc::new(Semaphore::new(concurrency));

		// --------------------------------------------------------------
		// Create Transactions for each batch
		// --------------------------------------------------------------
		// The `output_wallet_seeds` vector should contain `num_txs_per_batch * num_batches` elements.
		// The first slice of size `num_txs_per_batch` from `output_wallet_seeds` will send
		// funds to the next slice, which in turn sends funds to the next, and so on.
		let mut batches: Vec<Vec<TransactionWithContext<_, _, _>>> =
			Vec::with_capacity(self.num_batches + 1);

		batches.push(vec![initial_tx_with_context]);

		for batch_num in 0..self.num_batches {
			// Indexes of the `WalletSeed` to fund the txs (inputs)
			let start_input_index = batch_num * self.num_txs_per_batch;
			let end_input_index = start_input_index + self.num_txs_per_batch;

			// Indexes of the `WalletSeed` to be funded (outputs)
			let start_output_index = end_input_index;
			let end_output_index = end_input_index + self.num_txs_per_batch;

			let input_wallet_seeds =
				init_output_wallet_seeds[start_input_index..end_input_index].to_vec();
			let output_wallet_seeds =
				init_output_wallet_seeds[start_output_index..end_output_index].to_vec();

			let tx_tasks: Vec<_> = input_wallet_seeds
				.into_iter()
				.enumerate()
				.map(|(index, seed)| {
					let sema = sema.clone();
					let tx_chan = tx_chan.clone();

					// - Transaction info
					let mut tx_info = StandardTransactionInfo::new_from_context(
						context_arc.clone(),
						prover_arc.clone(),
						None,
					);

					let input_seed = seed;
					let output_seed = output_wallet_seeds[index].clone();

					if self.enable_shielded {
						// ---------------- SHIELDED ------------------------
						// Input info
						let input_info = InputInfo {
							origin: input_seed.clone(),
							token_type: self.shielded_token_type,
							// All funds that where intially received
							value: self.coin_amount,
							nullifier: None,
						};
						let inputs_info: Vec<Box<dyn BuildInput<DefaultDB, C>>> =
							vec![Box::new(input_info)];

						// Output info
						let output_info = OutputInfo {
							destination: output_seed.clone(),
							token_type: self.shielded_token_type,
							value: self.coin_amount,
						};
						let outputs_info: Vec<Box<dyn BuildOutput<DefaultDB, C>>> =
							vec![Box::new(output_info)];

						// Offer info
						let offer_info = OfferInfo {
							inputs: inputs_info,
							outputs: outputs_info,
							transients: vec![],
						};

						tx_info.set_guaranteed_offer(offer_info);
					}

					// ---------------- UNSHIELDED ------------------------
					// We pass the whole amount `amount_to_send_per_output` from the wallet of a batch to the next one

					// Utxo Input info
					let input_info = Box::new(UtxoSpendInfo {
						value: amount_to_send_per_output,
						owner: input_seed,
						token_type: self.unshielded_token_type,
						intent_hash: None,
						output_number: None,
					});

					// Utxo Output info
					let output_info = Box::new(UtxoOutputInfo {
						value: amount_to_send_per_output,
						owner: output_seed,
						token_type: self.unshielded_token_type,
					});

					let guaranteed_unshielded_offer_info = UnshieldedOfferInfo {
						inputs: vec![input_info],
						outputs: vec![output_info],
					};

					let intent_info: IntentInfo<DefaultDB, C> = IntentInfo {
						guaranteed_unshielded_offer: Some(guaranteed_unshielded_offer_info),
						fallible_unshielded_offer: None,
						actions: vec![],
					};

					tx_info.add_intent(Segment::Fallible.into(), Box::new(intent_info));

					// TODO: should the senders pay for this?
					tx_info.set_funding_seeds(inputs_wallet_seeds.clone());
					tx_info.use_mock_proofs_for_fees(true);

					tokio::task::spawn(async move {
						let _permit = sema.acquire().await.unwrap();

						let tx = tx_info.prove().await;

						tx_chan.send(1).unwrap();

						tx
					})
				})
				.collect();

			let mut txs = Vec::with_capacity(tx_tasks.len());

			for task in tx_tasks {
				let tx = task.await?.expect("Balancing TX failed");
				let tx_with_context = TransactionWithContext {
					tx: SerdeTransaction::Midnight(tx),
					block_context: block_context.clone(),
				};
				context_arc
					.apply_pending_tx(&tx_with_context.tx, &block_context)
					.await
					.expect("failed to update context from tx");
				txs.push(tx_with_context);
			}

			batches.push(txs);
		}

		Ok(super::tx_serialization::build_batched(batches))
	}
}
