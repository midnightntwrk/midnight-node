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

//! Ledger 8: the end-of-block flush leaves the write cache empty and no raw root on disk when the
//! block's tip holds a contract state over the inline limit (see `write_cache_after_flush`, the
//! ledger 10 twin); so does the on-chain migration of that tip to ledger 9.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::{
	arena::Sp,
	db::{ParityDb, paritydb::OwnedDb},
	storage::{Array, HashMap, default_storage},
};
use midnight_node_ledger::{
	ephemeral::retain_tip, gc, host_api::ledger_8::ledger_8_bridge as host,
	tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStatesExt, LedgerStorageExt};
use onchain_state_ledger_8::state::{ContractState, StateValue};
use sp_state_machine::BasicExternalities;
use std::time::Duration;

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

#[test]
fn flush_storage_leaves_no_staged_change_and_no_raw_root() {
	let dir = tempfile::tempdir().expect("tempdir");
	midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);

	let mut tip_key = Vec::new();
	for (number, seed) in [(1u32, 0x11u8), (2, 0x22)] {
		let mut ext = BasicExternalities::default();
		ext.register_extension(LedgerOnchainExt::default());
		ext.register_extension(LedgerStatesExt::default());
		ext.insert(system_number_key(), number.to_le_bytes().to_vec());

		// A post-block state holding one contract, retained as `post_block_update` retains it.
		let mut state = mn_ledger_8::structure::LedgerState::<Db>::new("undeployed");
		let address =
			coin_structure::contract::ContractAddress(base_crypto::hash::HashOutput([seed; 32]));
		let contract = ContractState::new(contract_state(seed), HashMap::new(), Default::default());
		state.contract = state.contract.insert(address, contract);
		let tip = default_storage::<Db>()
			.arena
			.alloc(midnight_node_ledger::ledger_8::api::ledger::Ledger::new(state));
		tip_key.clear();
		midnight_serialize::tagged_serialize(&tip.as_typed_key(), &mut tip_key).unwrap();
		ext.execute_with(|| {
			sp_externalities::with_externalities(|e| retain_tip(e, b"unused on-chain", tip))
				.expect("externalities")
		});
		ext.execute_with(host::flush_storage);

		let dirty = default_storage::<Db>().with_backend(|b| b.get_write_cache_len());
		assert_eq!(dirty, 0, "block {number}: the write cache is empty after flush_storage");
		assert!(
			gc::try_collect_garbage::<Db>(Duration::ZERO).0.is_some(),
			"block {number}: the sweep runs after flush_storage"
		);
		assert_eq!(gc::scan::<Db>().0.untagged, 0, "block {number}: no raw root is left on disk");
	}

	// Block 3 migrates block 2's tip on-chain; the migration flushes on its own.
	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	ext.register_extension(LedgerStatesExt::default());
	ext.insert(system_number_key(), 2u32.to_le_bytes().to_vec());
	ext.execute_with(|| {
		midnight_node_ledger::host_api::ledger_9::ledger_9_bridge::migrate_state_v8_to_v9(&tip_key)
			.expect("migration")
	});
	let dirty = default_storage::<Db>().with_backend(|b| b.get_write_cache_len());
	assert_eq!(dirty, 0, "the write cache is empty after the on-chain migration");
	assert_eq!(gc::scan::<Db>().0.untagged, 0, "no raw root is left on disk after the migration");
}
