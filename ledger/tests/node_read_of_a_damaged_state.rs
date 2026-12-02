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

//! A node-side read of a retained ledger state that hits a missing node returns an error instead
//! of a panic: the read guard (`read_guard::guard_arena_read`) is what stands between such a read
//! and the node's panic hook. A node can go missing under a read when the GC releases and sweeps
//! its state while the read runs; here it is deleted from the database directly, so the read
//! hits it deterministically.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::{
	db::{ParityDb, paritydb::OwnedDb},
	storage::{default_storage, unsafe_drop_default_storage},
};
use ledger_storage_ledger_10::{
	arena::Sp,
	storage::{Array, HashMap},
};
use midnight_node_ledger::{
	ephemeral::{EphemeralDb, retain_tip},
	host_api::ledger_10::ledger_10_bridge as host,
	tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStatesExt, LedgerStorageExt};
use midnight_storage_core::db::paritydb::{NODE_COLUMN, NUM_COLUMNS, set_init_options};
use onchain_state_ledger_10::state::{ContractState, StateValue};
use sp_state_machine::BasicExternalities;

/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;

/// A 16 x 16 x 16 array of distinct cells: far over the inline limit.
fn contract_state(seed: u8) -> StateValue<Db> {
	let cell = |i: u8, j: u8, k: u8| {
		let mut bytes = [seed; 32];
		bytes[..3].copy_from_slice(&[i, j, k]);
		let v: base_crypto::fab::AlignedValue = bytes.into();
		StateValue::Cell(Sp::new(v))
	};
	let array = |values: Vec<StateValue<Db>>| StateValue::Array(Array::from(values));
	array(
		(0..16u8)
			.map(|k| {
				array(
					(0..16u8).map(|j| array((0..16u8).map(|i| cell(i, j, k)).collect())).collect(),
				)
			})
			.collect(),
	)
}

fn open(dir: &std::path::Path) {
	midnight_node_ledger::init_ledger_storage_standalone(
		dir,
		UndeployedNetwork.genesis_state(),
		64,
	);
}

fn close() {
	midnight_node_ledger::drop_all_default_storage();
	unsafe_drop_default_storage::<EphemeralDb<Db>>();
}

#[test]
fn a_read_that_hits_a_missing_node_is_an_error() {
	let dir = tempfile::tempdir().expect("tempdir");
	open(dir.path());

	// Block 1's tip holds a contract with stored nodes several levels deep.
	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	ext.register_extension(LedgerStatesExt::default());
	ext.insert(system_number_key(), 1u32.to_le_bytes().to_vec());
	let mut state = mn_ledger_10::structure::LedgerState::<Db>::new("undeployed");
	let address =
		coin_structure_ledger_10::contract::ContractAddress(base_crypto::hash::HashOutput([7; 32]));
	let contract = ContractState::new(contract_state(7), HashMap::new(), Default::default());
	state.contract = state.contract.insert(address, contract);
	let tip = default_storage::<Db>()
		.arena
		.alloc(midnight_node_ledger::ledger_10::api::ledger::Ledger::new(state));
	let mut tip_key = Vec::new();
	midnight_serialize::tagged_serialize(&tip.as_typed_key(), &mut tip_key).unwrap();
	// The tip's own node may be inlined into its key; start from the stored nodes it refers to.
	let top: Vec<_> = tip.as_child().refs().into_iter().cloned().collect();
	// A stored node two levels below the state's top stored nodes.
	let children = |key: &ledger_storage_ledger_10::arena::ArenaHash<storage_sha2::Sha256>| {
		default_storage::<Db>()
			.with_backend(|b| b.get(key).expect("stored").children.clone())
			.into_iter()
			.flat_map(|c| c.refs().into_iter().cloned().collect::<Vec<_>>())
			.collect::<Vec<_>>()
	};
	ext.execute_with(|| {
		sp_externalities::with_externalities(|e| retain_tip(e, b"unused on-chain", tip))
			.expect("externalities")
	});
	ext.execute_with(host::flush_storage);
	drop(ext);
	let victim = top
		.iter()
		.flat_map(children)
		.flat_map(|k| children(&k))
		.next()
		.expect("a node two levels below the root");
	assert!(
		midnight_node_ledger::serialize_ledger_snapshot(&tip_key, 1).is_ok(),
		"setup: the state reads whole"
	);
	close();

	// Delete that node from the database, behind the storage's back.
	let mut options =
		parity_db::Options::with_columns(dir.path(), LedgerStorageExt::COLUMN_OFFSET + NUM_COLUMNS);
	set_init_options(&mut options, LedgerStorageExt::COLUMN_OFFSET, true);
	let db = parity_db::Db::open(&options).expect("open the database");
	db.commit(vec![(LedgerStorageExt::COLUMN_OFFSET + NODE_COLUMN, victim.0.to_vec(), None)])
		.expect("delete the node");
	drop(db);

	open(dir.path());
	let read = midnight_node_ledger::serialize_ledger_snapshot(&tip_key, 1);
	let err = read.expect_err("a state with a missing node cannot be served");
	assert!(err.starts_with("ledger arena read panicked"), "the guard caught the panic: {err}");
}
