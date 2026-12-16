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

use crate::{
	serde_def::SourceTransactions,
	tx_generator::{
		TxGenerator, TxGeneratorError, builder::Builder, destination::Destination, source::Source,
	},
};
use clap::Args;
use midnight_node_ledger_helpers::fork::raw_block_data::SerializedTxBatches;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GenerateTxsError {
	#[error("failed to construct TxGenerator: {0}")]
	Generator(#[from] TxGeneratorError),
	#[error("failed to get transactions: {0}")]
	GetTransactions(Box<dyn std::error::Error + Send + Sync>),
	#[error("failed to build transactions: {0}")]
	BuildTransactions(Box<dyn std::error::Error + Send + Sync>),
	#[error("failed to build transactions: {0}")]
	SendTransactions(Box<dyn std::error::Error + Send + Sync>),
}

#[derive(Args)]
pub struct GenerateTxsArgs {
	#[clap(subcommand)]
	pub builder: Builder,
	#[command(flatten)]
	pub source: Source,
	#[command(flatten)]
	pub destination: Destination,
	// Proof Server Host
	#[arg(long, short, global = true)]
	pub proof_server: Option<String>,
	/// Dry-run - don't generate any txs, just print out the settings
	#[arg(long, global = true)]
	pub dry_run: bool,
}

pub async fn execute(args: GenerateTxsArgs) -> Result<(), GenerateTxsError> {
	let generator = TxGenerator::new(
		args.source,
		args.destination,
		args.builder,
		args.proof_server,
		args.dry_run,
	)
	.await?;

	if args.dry_run {
		return Ok(());
	}

	let received_txs =
		generator.get_txs().await.map_err(|e| GenerateTxsError::GetTransactions(e))?;

	send_txs(&generator, generate_txs(&generator, received_txs).await?).await
}

async fn generate_txs(
	generator: &TxGenerator,
	received_txs: SourceTransactions,
) -> Result<SerializedTxBatches, GenerateTxsError> {
	generator
		.build_txs(&received_txs)
		.await
		.map_err(|e| GenerateTxsError::BuildTransactions(e.error))
}

async fn send_txs(
	generator: &TxGenerator,
	generated_txs: SerializedTxBatches,
) -> Result<(), GenerateTxsError> {
	generator
		.send_txs(&generated_txs)
		.await
		.map_err(|e| GenerateTxsError::SendTransactions(e))
}

#[cfg(test)]
mod tests {
	use std::{path::Path, str::FromStr};

	use super::*;
	use crate::{
		cli_parsers::{SchemeSeed, contract_address_decode},
		t_token,
		tx_generator::{
			builder::{
				BatchSingleTxArgs, ClaimKindArg, ClaimRewardsArgs, CoinSelectionStrategy,
				ContractCall, ContractCallArgs, ContractDeployArgs, SingleTxArgs, TransferArgs,
			},
			source::FetchCacheConfig,
		},
	};
	use midnight_ledger_unsafe_helpers::UnshieldedSignatureScheme;
	use midnight_ledger_unsafe_helpers::{NIGHT, WalletAddress};
	use test_case::test_case;

	fn resource_file(path: &str) -> String {
		format!("../../res/{path}")
	}

	// TODO: we need to consider using `proptest` here.
	// That would allow us to more robustly test random transactions within our valid bounds

	// TODO: write a better macro for this
	macro_rules! test_fixture {
		($builder:expr, $src_files:expr) => {
			GenerateTxsArgs {
				builder: $builder,
				source: Source {
					src_url: None,
					fetch_concurrency: 20,
					fetch_compute_concurrency: None,
					src_files: Some($src_files.map(resource_file).to_vec()),
					dust_warp: true,
					ignore_block_context: false,
					fetch_only_cached: false,
					fetch_cache: FetchCacheConfig::InMemory,
					ledger_state_db: String::new(),
					replay_checkpoint_interval: 0,
					indexer_url: None,
					network: "undeployed".to_string(),
					indexer_concurrency: midnight_ledger_unsafe_helpers::indexer_client::DEFAULT_WALLET_SYNC_CONCURRENCY,
					no_fast_sync: false,
					blockfrost_project_id: None,
				},
				destination: Destination {
					dest_urls: vec![],
					rate: 1.0,
					dest_file: Some("out.tx".to_string()),
					no_watch_progress: false,
				},
				proof_server: None,
				dry_run: false,
			}
		};
	}

	// TODO: There should be expected transactions here, not just an OK state.
	// We also need to define reaonsable errors
	#[test_case(test_fixture!(Builder::SingleTx(SingleTxArgs {
		outputs: vec![],
		shielded_amount: vec![0],
		shielded_token_type: vec![t_token()],
		unshielded_amount: vec![100],
		unshielded_token_type: vec![NIGHT],
		source_seed: SchemeSeed {
			seed: "0000000000000000000000000000000000000000000000000000000000000001"
				.parse().unwrap(),
			scheme: UnshieldedSignatureScheme::Schnorr,
		},
		funding_seed: None,
		destination_address: vec![
			WalletAddress::from_str(
				"mn_addr_undeployed13h0e3c2m7rcfem6wvjljnyjmxy5rkg9kkwcldzt73ya5pv7c4p8skzgqwj",
			)
			.unwrap(),
		],
		input_utxos: vec![],
		rng_seed: None,
		coin_selection: CoinSelectionStrategy::LargestFirst,
	}), ["genesis/genesis_block_undeployed.mn"]) =>
	   matches Ok(..);
		"single-tx"
	)]
	#[test_case(test_fixture!(Builder::Send, ["genesis/genesis_block_undeployed.mn"]) =>
	   matches Ok(..);
		"send-tx"
	)]
	#[test_case(test_fixture!(Builder::ClaimRewards(ClaimRewardsArgs {
		funding_seed: SchemeSeed {
			seed: "0000000000000000000000000000000000000000000000000000000000000001".parse().unwrap(),
			scheme: UnshieldedSignatureScheme::Schnorr,
		},
		rng_seed:None,
		amount: 500_000,
		claim_kind: ClaimKindArg::Reward
	}), ["genesis/genesis_block_undeployed.mn"]) =>
	   matches Ok(..);
		"claim-rewards-tx"
	)]
	#[test_case(test_fixture!(Builder::ContractSimple(
	    ContractCall::Deploy(ContractDeployArgs {
					funding_seed: "0000000000000000000000000000000000000000000000000000000000000001".to_string(),
                    authority_seeds: vec![],
                    authority_threshold: None,
					rng_seed: None,
					})
	), ["genesis/genesis_block_undeployed.mn"]) =>
	   matches Ok(..);
		"contract-call-deploy-tx"
	)]
	#[test_case(test_fixture!(Builder::ContractSimple(
	    ContractCall::Call(ContractCallArgs {
					funding_seed:"0000000000000000000000000000000000000000000000000000000000000001".to_string(),
					call_key:"store".to_string(),
					contract_address: contract_address_decode(include_str!("../../../../res/test-contract/contract_address_undeployed.mn")).unwrap(),
					rng_seed: None,
					fee: 1_300_000,
					})
	), ["genesis/genesis_block_undeployed.mn", "test-contract/contract_tx_1_deploy_undeployed.mn"]) =>
	   matches Ok(..);
		"contract-call-call-tx"
	)]
	#[tokio::test]
	async fn test_generation(
		args: GenerateTxsArgs,
	) -> Result<SerializedTxBatches, GenerateTxsError> {
		let is_contract_builder = matches!(args.builder, Builder::ContractSimple(_));
		if is_contract_builder {
			let Ok(path) = std::env::var("MIDNIGHT_LEDGER_TEST_STATIC_DIR") else {
				eprintln!(
					"Skipping contract tx generation tests: MIDNIGHT_LEDGER_TEST_STATIC_DIR is not set"
				);
				return Ok(SerializedTxBatches { batches: vec![] });
			};
			if !Path::new(&path).exists() {
				eprintln!(
					"Skipping contract tx generation tests: MIDNIGHT_LEDGER_TEST_STATIC_DIR does not exist: {}",
					path
				);
				return Ok(SerializedTxBatches { batches: vec![] });
			}
		}

		let generator = TxGenerator::new(
			args.source,
			args.destination,
			args.builder,
			args.proof_server,
			args.dry_run,
		)
		.await?;
		let received_txs =
			generator.get_txs().await.map_err(|e| GenerateTxsError::GetTransactions(e))?;

		super::generate_txs(&generator, received_txs).await
	}

	#[tokio::test]
	async fn single_tx_pays_fees_from_separate_intent() {
		use midnight_ledger_unsafe_helpers::ledger_10::{
			DefaultDB, FinalizedTransaction, Transaction, mn_ledger_serialize::tagged_deserialize,
		};
		use midnight_node_ledger_helpers::fork::raw_block_data::RawTransaction;

		let args = test_fixture!(
			Builder::SingleTx(SingleTxArgs {
				outputs: vec![],
				shielded_amount: vec![],
				shielded_token_type: vec![],
				unshielded_amount: vec![100],
				unshielded_token_type: vec![NIGHT],
				source_seed: SchemeSeed {
					seed: "0000000000000000000000000000000000000000000000000000000000000001"
						.parse()
						.unwrap(),
					scheme: UnshieldedSignatureScheme::Schnorr,
				},
				funding_seed: None,
				destination_address: vec![
					WalletAddress::from_str(
						"mn_addr_undeployed13h0e3c2m7rcfem6wvjljnyjmxy5rkg9kkwcldzt73ya5pv7c4p8skzgqwj",
					)
					.unwrap(),
				],
				input_utxos: vec![],
				rng_seed: None,
				coin_selection: CoinSelectionStrategy::LargestFirst,
			}),
			["genesis/genesis_block_undeployed.mn"]
		);
		let generator = TxGenerator::new(
			args.source,
			args.destination,
			args.builder,
			args.proof_server,
			args.dry_run,
		)
		.await
		.unwrap();
		let received_txs = generator.get_txs().await.unwrap();
		let batches = super::generate_txs(&generator, received_txs).await.unwrap();

		let [batch] = &batches.batches[..] else { panic!("expected one batch") };
		let [serialized] = &batch[..] else { panic!("expected one tx") };
		let RawTransaction::Midnight(bytes) = &serialized.tx else { panic!("not a Midnight tx") };
		let tx: FinalizedTransaction<DefaultDB> = tagged_deserialize(&bytes[..]).unwrap();
		let Transaction::Standard(stx) = tx else { panic!("not a standard tx") };

		let main = stx.intents.get(&1).expect("transfer intent at segment 1");
		assert!(main.dust_actions.is_none(), "transfer intent must not carry the fee spends");
		let fees = stx.intents.get(&2).expect("fee intent at the first free segment");
		let fee_actions = fees.dust_actions.as_ref().expect("fee intent carries DustActions");
		assert!(!fee_actions.spends.is_empty(), "fee intent must spend DUST");
		assert_eq!(stx.intents.iter().count(), 2);
	}

	#[tokio::test]
	async fn test_batch_single_tx() {
		let dir = tempfile::tempdir().unwrap();
		let transfers_file = dir.path().join("transfers.json");

		let transfers_json = serde_json::json!([{
			"source_seed": "0000000000000000000000000000000000000000000000000000000000000001",
			"destination_address": "mn_addr_undeployed13h0e3c2m7rcfem6wvjljnyjmxy5rkg9kkwcldzt73ya5pv7c4p8skzgqwj",
			"unshielded_amount": 100,
		}]);
		std::fs::write(&transfers_file, serde_json::to_string(&transfers_json).unwrap()).unwrap();

		let args = test_fixture!(
			Builder::BatchSingleTx(BatchSingleTxArgs {
				transfers: TransferArgs {
					transfers_file: Some(transfers_file.to_str().unwrap().to_string()),
					transfers: None,
				},
				concurrency: Some(1),
				coin_selection: CoinSelectionStrategy::LargestFirst,
			}),
			["genesis/genesis_block_undeployed.mn"]
		);

		let generator = TxGenerator::new(
			args.source,
			args.destination,
			args.builder,
			args.proof_server,
			args.dry_run,
		)
		.await
		.unwrap();

		let received_txs = generator.get_txs().await.unwrap();
		let serialized_tx_batches = super::generate_txs(&generator, received_txs).await.unwrap();

		assert!(
			!serialized_tx_batches.batches.is_empty(),
			"batch-single-tx should generate one batch"
		);
	}
}
