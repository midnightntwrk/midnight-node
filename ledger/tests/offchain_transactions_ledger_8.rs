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

//! Ledger-8 host calls that take a transaction, off-chain and in block execution.
//!
//! A separate binary because `set_default_storage` is process-global and set-once.

use ledger_storage_ledger_8::{
	Storage,
	db::ParityDb,
	storage::{default_storage, set_default_storage},
};
use midnight_node_ledger::{
	host_api::{
		ledger_8::{apply_transaction_v1, ledger_8_bridge as host},
		ledger_9::ledger_9_bridge as host_9,
	},
	ledger_8::{BlockContext, api::ledger::Ledger, types::LedgerApiError},
	ledger_9::types as v9,
};
use midnight_primitives_ledger::LedgerOnchainExt;
use mn_ledger_8::structure::{LedgerState, SystemTransaction};
use parity_scale_codec::Encode;
use sp_state_machine::BasicExternalities;

const RUNTIME_VERSION: u32 = 1;
const MAX_WEIGHT: u64 = u64::MAX;
/// Not a transaction: a call that reaches the ledger fails to deserialize it.
const TX: &[u8] = b"not a transaction";
/// Raw 32 bytes, as a contract address and as a nonce.
const BYTES_32: [u8; 32] = [7; 32];

/// What the host calls answered.
struct Answers {
	/// The error of each call that takes caller-supplied transaction bytes.
	transactions: Vec<(&'static str, Option<LedgerApiError>)>,
	/// `is_governance_allowed_system_tx` for a transaction governance may submit.
	governance_allowed: bool,
	/// The encoded answer of each read of ledger state.
	reads: Vec<(&'static str, Vec<u8>)>,
}

fn call_all(genesis: &[u8], governance_tx: &[u8]) -> Answers {
	let ctx = BlockContext::default;
	let transactions = vec![
		(
			"validate_transaction",
			host::validate_transaction(genesis, TX, ctx(), RUNTIME_VERSION, MAX_WEIGHT).err(),
		),
		(
			"validate_guaranteed_execution",
			host::validate_guaranteed_execution(genesis, TX, ctx(), RUNTIME_VERSION).err(),
		),
		("get_decoded_transaction", host::get_decoded_transaction(TX).err()),
		("get_transaction_cost", host::get_transaction_cost(genesis, TX, ctx(), MAX_WEIGHT).err()),
		// The bare call is the latest version; runtimes from before it bind version 1.
		("apply_transaction", host::apply_transaction(genesis, TX, ctx(), RUNTIME_VERSION).err()),
		(
			"apply_transaction (version 1)",
			sp_externalities::with_externalities(|ext| {
				apply_transaction_v1(ext, genesis, TX, ctx(), RUNTIME_VERSION).err()
			})
			.unwrap(),
		),
		(
			"apply_system_transaction",
			host::apply_system_transaction(genesis, TX, ctx(), RUNTIME_VERSION).err(),
		),
		(
			"apply_governance_system_transaction",
			host::apply_governance_system_transaction(genesis, TX, ctx(), RUNTIME_VERSION).err(),
		),
		(
			"apply_cnight_system_transaction",
			host::apply_cnight_system_transaction(genesis, TX, ctx(), RUNTIME_VERSION).err(),
		),
		(
			"apply_bridge_system_transaction",
			host::apply_bridge_system_transaction(genesis, TX, ctx(), RUNTIME_VERSION).err(),
		),
		(
			"construct_cnight_generates_dust_event",
			// Any bytes make a key, so the invalid action is what fails when this runs.
			host::construct_cnight_generates_dust_event(1, TX, 0, u8::MAX, BYTES_32).err(),
		),
		(
			"construct_cnight_generates_dust_system_tx",
			host::construct_cnight_generates_dust_system_tx(vec![TX.to_vec()]).err(),
		),
		(
			"construct_distribute_night_cardano_bridge_system_tx",
			host::construct_distribute_night_cardano_bridge_system_tx(1, TX, BYTES_32).err(),
		),
	];
	let reads = vec![
		("get_ledger_state_root", host::get_ledger_state_root(genesis).encode()),
		("get_zswap_state_root", host::get_zswap_state_root(genesis).encode()),
		("get_ledger_parameters", host::get_ledger_parameters(genesis).encode()),
		("get_contract_state", host::get_contract_state(genesis, &BYTES_32).encode()),
		("dust_generation_values", host::dust_generation_values(genesis, vec![BYTES_32]).encode()),
	];
	Answers {
		transactions,
		governance_allowed: host::is_governance_allowed_system_tx(governance_tx),
		reads,
	}
}

fn externalities(onchain: bool) -> BasicExternalities {
	let mut ext = BasicExternalities::default();
	if onchain {
		ext.register_extension(LedgerOnchainExt::default());
	}
	ext
}

fn run(onchain: bool, genesis: &[u8], governance_tx: &[u8]) -> Answers {
	let mut ext = externalities(onchain);
	sp_externalities::set_and_run_with_externalities(&mut ext, || call_all(genesis, governance_tx))
}

#[test]
fn ledger_8_takes_transactions_in_block_execution_only_and_reads_stay_open() {
	let dir = tempfile::tempdir().unwrap();
	let _ = set_default_storage(|| {
		Storage::new(1024, ParityDb::<storage_sha2::Sha256>::open(dir.path()))
	});
	let state = LedgerState::new("undeployed");
	let governance_tx = {
		let mut bytes = Vec::new();
		let tx = SystemTransaction::OverwriteParameters((*state.parameters).clone());
		midnight_serialize::tagged_serialize(&tx, &mut bytes).unwrap();
		bytes
	};
	let genesis = {
		let mut sp = default_storage::<ParityDb>().arena.alloc(Ledger::<ParityDb>::new(state));
		let mut bytes = Vec::new();
		midnight_serialize::tagged_serialize(&sp.as_typed_key(), &mut bytes).unwrap();
		sp.persist();
		default_storage::<ParityDb>().with_backend(|backend| backend.flush_all_changes_to_db());
		bytes
	};

	// Block execution, which is how a sync replays ledger-8 blocks, reaches the ledger.
	let block = run(true, &genesis, &governance_tx);
	for (call, error) in &block.transactions {
		assert!(error.is_some(), "`{call}` accepted bytes that are not a transaction");
		assert_ne!(*error, Some(LedgerApiError::HostApiError), "`{call}` refused a block");
	}
	assert!(block.governance_allowed);
	for (read, answer) in &block.reads {
		// There is no contract at that address, which is the ledger's own answer.
		let absent = LedgerApiError::ContractNotPresent;
		let expected_error = *read == "get_contract_state";
		assert_eq!(answer[0] == 1, expected_error, "`{read}` answered {answer:?}");
		assert!(!expected_error || *answer == Err::<Vec<u8>, _>(absent).encode());
	}

	// Off-chain, a caller's transaction never reaches it; reads of its state do.
	let offchain = run(false, &genesis, &governance_tx);
	for (call, error) in &offchain.transactions {
		assert_eq!(*error, Some(LedgerApiError::HostApiError), "`{call}` ran off-chain");
	}
	assert!(!offchain.governance_allowed);
	assert_eq!(offchain.reads, block.reads, "historical state reads must stay open");

	// At the upgrade block the new runtime runs over state the old ledger wrote. It reads
	// that state through the old ledger, but a caller-supplied transaction never goes there.
	let decoded =
		sp_externalities::set_and_run_with_externalities(&mut externalities(false), || {
			host_9::get_decoded_transaction(&genesis, TX, 16)
		});
	assert!(host_9_reads_ledger_8_state(&genesis));
	assert_ne!(
		decoded.err(),
		Some(v9::LedgerApiError::Deserialization(v9::DeserializationError::Transaction)),
		"the ledger-9 decode handed the bytes to ledger 8",
	);
}

fn host_9_reads_ledger_8_state(genesis: &[u8]) -> bool {
	sp_externalities::set_and_run_with_externalities(&mut externalities(false), || {
		host_9::get_ledger_state_root(genesis).is_ok()
	})
}
