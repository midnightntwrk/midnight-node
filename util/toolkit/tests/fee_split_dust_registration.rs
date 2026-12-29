// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Offline tests for fee balancing of contract-call transactions that also carry dust
//! registrations. No toolkit command builds that combination, so the transactions are
//! assembled directly on `StandardTransactionInfo`.

use midnight_ledger_unsafe_helpers::{
	BuildContractAction, BuildInput, BuildIntent, BuildOutput, BuildUtxoOutput, BuildUtxoSpend,
	BuilderContext, CallInfo, ContractAddress, CostModel, DefaultDB, DustRegistrationBuilder,
	FinalizedTransaction, FromContext, HashOutput, IntentHash, IntentInfo, LedgerContext,
	LocalProofServer, MerkleTreeContract, NIGHT, OfferInfo, PedersenRandomness, ProofMarker,
	ProofPreimageMarker, ProofProvider, Resolver, SeedableRng, Signature, Sp,
	StandardTransactionInfo, StdRng, Timestamp, Transaction, UnshieldedOfferInfo, Utxo,
	UtxoOutputInfo, UtxoSpendInfo, WalletSeed, mn_ledger::structure::UtxoMeta,
};
use midnight_node_toolkit::{
	cli_parsers::contract_address_decode,
	tx_generator::{
		TxGenerator,
		builder::{WalletSchemes, build_fork_aware_context_cached_with_schemes},
		source::{FetchCacheConfig, Source},
	},
};
use std::{
	marker::PhantomData,
	sync::{Arc, Mutex},
};

type Ctx = LedgerContext<DefaultDB>;
type BuildResult = Result<FinalizedTransaction<DefaultDB>, String>;

const FUNDING_SEED_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000001";
const REGISTERING_SEED_HEX: &str =
	"0000000000000000000000000000000000000000000000000000000000000042";
const RNG_SEED: [u8; 32] = [7u8; 32];
const CONTRACT_INPUT: u32 = 12;
const NIGHT_VALUE: u128 = 2_000_000_000_000;
const NIGHT_AGE_SECS: u64 = 3600;

fn seed(hex: &str) -> WalletSeed {
	WalletSeed::try_from_hex_str(hex).unwrap()
}

fn static_dir_available() -> bool {
	match std::env::var("MIDNIGHT_LEDGER_TEST_STATIC_DIR") {
		Ok(path) if std::path::Path::new(&path).exists() => true,
		_ => {
			eprintln!("Skipping: MIDNIGHT_LEDGER_TEST_STATIC_DIR is not set or does not exist");
			false
		},
	}
}

/// A ledger-10 context replayed from the undeployed genesis plus the test contract deploy.
async fn context() -> Arc<Ctx> {
	let source = Source {
		src_url: None,
		fetch_concurrency: 20,
		fetch_compute_concurrency: None,
		src_files: Some(
			[
				"genesis/genesis_block_undeployed.mn",
				"test-contract/contract_tx_1_deploy_undeployed.mn",
			]
			.map(|path| format!("../../res/{path}"))
			.to_vec(),
		),
		dust_warp: true,
		ignore_block_context: false,
		fetch_only_cached: false,
		fetch_cache: FetchCacheConfig::InMemory,
		ledger_state_db: String::new(),
		replay_checkpoint_interval: 0,
		indexer_url: None,
		network: "undeployed".to_string(),
		indexer_concurrency:
			midnight_ledger_unsafe_helpers::indexer_client::DEFAULT_WALLET_SYNC_CONCURRENCY,
		no_fast_sync: false,
		blockfrost_project_id: None,
	};
	let received = TxGenerator::source(source, false)
		.await
		.expect("source must load")
		.get_txs()
		.await
		.expect("source transactions must load");
	let fork_ctx = build_fork_aware_context_cached_with_schemes(
		&[seed(FUNDING_SEED_HEX), seed(REGISTERING_SEED_HEX)],
		&received,
		None,
		&WalletSchemes::new(),
		0,
	)
	.await;
	Arc::new(fork_ctx.dispatch(
		|_| panic!("expected a ledger-10 context, got ledger 8"),
		|_| panic!("expected a ledger-10 context, got ledger 9"),
		|ctx| ctx,
	))
}

fn contract_address() -> ContractAddress {
	contract_address_decode(include_str!(
		"../../../res/test-contract/contract_address_undeployed.mn"
	))
	.unwrap()
}

fn store_call() -> Box<dyn BuildContractAction<DefaultDB, Ctx>> {
	Box::new(CallInfo {
		type_: MerkleTreeContract::new(),
		address: contract_address(),
		key: "store",
		input: Box::new(CONTRACT_INPUT),
		_marker: PhantomData,
	})
}

fn tx_info(
	ctx: &Arc<Ctx>,
	prover: Arc<dyn ProofProvider<DefaultDB>>,
) -> StandardTransactionInfo<DefaultDB, Ctx> {
	let mut tx_info =
		StandardTransactionInfo::new_from_context(ctx.clone(), prover, Some(RNG_SEED));
	let inputs: Vec<Box<dyn BuildInput<DefaultDB, Ctx>>> = vec![];
	let outputs: Vec<Box<dyn BuildOutput<DefaultDB, Ctx>>> = vec![];
	tx_info.set_guaranteed_offer(OfferInfo { inputs, outputs, transients: vec![] });
	tx_info
}

fn add_registration(
	ctx: &Arc<Ctx>,
	tx_info: &mut StandardTransactionInfo<DefaultDB, Ctx>,
	allow_fee_payment: u128,
) {
	ctx.with_wallet_from_seed(seed(REGISTERING_SEED_HEX), |wallet| {
		tx_info.add_dust_registration(DustRegistrationBuilder {
			wallet: wallet.unshielded.clone(),
			dust_address: Some(wallet.dust.public_key),
			allow_fee_payment,
		});
	});
}

/// A contract call at `call_segment`, with fees paid by the genesis-funded wallet and an
/// optional fee-less dust registration of a second wallet.
async fn build_funded_call(call_segment: u16, with_registration: bool) -> BuildResult {
	let ctx = context().await;
	let mut tx_info = tx_info(&ctx, Arc::new(LocalProofServer::new()));
	let intent: Box<dyn BuildIntent<DefaultDB, Ctx>> = Box::new(IntentInfo {
		guaranteed_unshielded_offer: None,
		fallible_unshielded_offer: None,
		actions: vec![store_call()],
	});
	tx_info.add_intent(call_segment, intent);
	if with_registration {
		add_registration(&ctx, &mut tx_info, 0);
	}
	tx_info.set_funding_seeds(vec![seed(FUNDING_SEED_HEX)]);
	tx_info.prove().await.map_err(|e| e.to_string())
}

/// Give the registering wallet one NIGHT UTXO that does not back DUST generation yet, so
/// spending it in a guaranteed offer makes retroactive DUST available for the fee.
async fn inject_generationless_night(ctx: &Arc<Ctx>) -> Utxo {
	let now = BuilderContext::latest_block_context(ctx.as_ref()).await.tblock;
	let ctime = Timestamp::from_secs(now.to_secs() - NIGHT_AGE_SECS);
	let owner = ctx
		.with_wallet_from_seed(seed(REGISTERING_SEED_HEX), |wallet| wallet.unshielded.user_address);
	let utxo = Utxo {
		value: NIGHT_VALUE,
		owner,
		type_: NIGHT,
		intent_hash: IntentHash(HashOutput([1u8; 32])),
		output_no: 0,
	};
	ctx.with_ledger_state(|state| {
		let mut new_state = (**state).clone();
		let mut utxo_state = (*new_state.utxo).clone();
		utxo_state.utxos = utxo_state.utxos.insert(utxo.clone(), UtxoMeta { ctime });
		new_state.utxo = Sp::new(utxo_state);
		new_state.reserve_pool -= NIGHT_VALUE;
		*state = Sp::new(new_state);
	});
	utxo
}

/// A contract call whose only fee source is the registration's `allow_fee_payment`: the
/// call's intent also spends the generationless NIGHT in its guaranteed offer.
async fn build_self_funded_call(
	ctx: &Arc<Ctx>,
	utxo: &Utxo,
	prover: Arc<dyn ProofProvider<DefaultDB>>,
	allowance: u128,
) -> BuildResult {
	let mut tx_info = tx_info(ctx, prover);

	let inputs: Vec<Box<dyn BuildUtxoSpend<DefaultDB, Ctx>>> = vec![Box::new(UtxoSpendInfo {
		value: utxo.value,
		owner: seed(REGISTERING_SEED_HEX),
		token_type: NIGHT,
		intent_hash: Some(utxo.intent_hash),
		output_number: Some(utxo.output_no),
	})];
	let outputs: Vec<Box<dyn BuildUtxoOutput<DefaultDB, Ctx>>> = vec![Box::new(UtxoOutputInfo {
		value: utxo.value,
		owner: seed(REGISTERING_SEED_HEX),
		token_type: NIGHT,
	})];
	let intent: Box<dyn BuildIntent<DefaultDB, Ctx>> = Box::new(IntentInfo {
		guaranteed_unshielded_offer: Some(UnshieldedOfferInfo { inputs, outputs }),
		fallible_unshielded_offer: None,
		actions: vec![store_call()],
	});
	tx_info.add_intent(1, intent);
	add_registration(ctx, &mut tx_info, allowance);

	tx_info.prove().await.map_err(|e| e.to_string())
}

/// The fee intent must not land on the segment `apply_dust` uses for the registrations.
#[tokio::test]
async fn call_outside_segment_1_with_registration_builds() {
	if !static_dir_available() {
		return;
	}
	build_funded_call(2, false)
		.await
		.expect("control: call at segment 2, no registration");
	build_funded_call(1, true)
		.await
		.expect("control: call at segment 1, with registration");

	build_funded_call(2, true)
		.await
		.expect("call at segment 2 with a registration must build");
}

type ProvenTransaction = Transaction<Signature, ProofMarker, PedersenRandomness, DefaultDB>;

/// Proves locally and keeps the last proven transaction, which `pay_fees` drops on failure.
#[derive(Default)]
struct RecordingProver(Mutex<Option<ProvenTransaction>>);

#[async_trait::async_trait]
impl ProofProvider<DefaultDB> for RecordingProver {
	async fn prove(
		&self,
		tx: Transaction<Signature, ProofPreimageMarker, PedersenRandomness, DefaultDB>,
		rng: StdRng,
		resolver: &'static Resolver,
		cost_model: CostModel,
	) -> ProvenTransaction {
		let proven = LocalProofServer::new().prove(tx, rng, resolver, cost_model).await;
		*self.0.lock().unwrap() = Some(proven.clone());
		proven
	}
}

/// A registration allowance that covers the shipped transaction's own fee must balance, with
/// nothing charged for a fee intent the transaction doesn't carry.
#[tokio::test]
async fn call_funded_by_registration_allowance_is_not_overcharged() {
	if !static_dir_available() {
		return;
	}
	let ctx = context().await;
	let utxo = inject_generationless_night(&ctx).await;
	let prover = Arc::new(RecordingProver::default());

	let unfunded = build_self_funded_call(&ctx, &utxo, prover.clone(), 0).await;
	let error = unfunded.expect_err("control: a zero allowance can't pay the fee");
	assert!(error.contains("Insufficient DUST"), "unexpected error: {error}");

	let main_tx = prover.0.lock().unwrap().take().expect("the main transaction is proven");
	let fee = main_tx
		.seal(StdRng::from_seed(RNG_SEED))
		.fees_with_margin(&ctx.ledger_parameters().await, 3)
		.unwrap();

	// 1% covers the larger encoding of a non-zero allowance; a fee intent costs about 5%.
	let result = build_self_funded_call(&ctx, &utxo, prover, fee + fee / 100).await;
	// The ledger's time-to-dismiss limit rejects this transaction after `pay_fees` accepts it,
	// so only a balancing failure counts.
	if let Err(error) = result {
		assert!(error.contains("time to dismiss"), "allowance above fee {fee} rejected: {error}");
	}
}
