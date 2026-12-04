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

//! A snapshot imported into a fresh database (warp ledger-sync recovery) is stored whole: after a
//! restart the node serves the same snapshot back.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::{
	db::{ParityDb, paritydb::OwnedDb},
	storage::default_storage,
};
use ledger_storage_ledger_10::{
	arena::Sp,
	storage::{Array, HashMap},
};
use midnight_node_ledger::{
	ephemeral::retain_tip, host_api::ledger_10::ledger_10_bridge as host,
	tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStatesExt, LedgerStorageExt};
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
		100_000,
	);
}

#[test]
fn imported_snapshot_is_stored_whole() {
	// Source node: block 1's tip holds a contract.
	let source = tempfile::tempdir().expect("tempdir");
	open(source.path());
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
	ext.execute_with(|| {
		sp_externalities::with_externalities(|e| retain_tip(e, b"unused on-chain", tip))
			.expect("externalities")
	});
	ext.execute_with(host::flush_storage);
	drop(ext);
	let blob = midnight_node_ledger::serialize_ledger_snapshot(&tip_key, 1).expect("serialize");
	midnight_node_ledger::drop_all_default_storage();

	// Recovering node: a fresh database imports the snapshot as block 9's state.
	let target = tempfile::tempdir().expect("tempdir");
	open(target.path());
	midnight_node_ledger::import_verified_ledger_snapshot(&blob, &tip_key, 9).expect("import");

	// Restart: only what is on disk is left.
	midnight_node_ledger::drop_all_default_storage();
	open(target.path());
	let served = midnight_node_ledger::serialize_ledger_snapshot(&tip_key, 9)
		.expect("the imported state is readable after a restart");
	assert!(served == blob, "the imported state is stored whole");
}
