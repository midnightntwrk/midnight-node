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

//! The node's database and blocks for the ledger GC worker's integration tests.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use midnight_node::{
	backend::{custom_parity_db, open_paritydb},
	service::StorageInit,
};
use midnight_node_ledger::{
	drop_all_default_storage, ephemeral::EphemeralDb, gc::Db,
	host_api::ledger_10::ledger_10_bridge as host, ledger_10::BlockContext,
	tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, NUM_COLUMNS_POLKADOT};
use midnight_storage_core::{
	db::paritydb::OwnedDb,
	storage::{try_get_default_storage, unsafe_drop_default_storage},
};
use sp_state_machine::BasicExternalities;
use std::path::Path;

pub const REFUSED: &str = "released by --ledger-state-pruning";
pub const CACHE_SIZE: usize = 100_000;

/// The node's database, opened as the node opens it.
pub struct Node {
	/// Keeps the shared parity-db open as long as the node is.
	_db: OwnedDb,
	pub genesis: Vec<u8>,
	pub storage_format_current: bool,
}

pub fn open(base: &Path) -> Node {
	let init = StorageInit {
		legacy_ledger_db_path: base.join("ledger_storage"),
		genesis_state: UndeployedNetwork.genesis_state().to_vec(),
		cache_size: CACHE_SIZE,
	};
	let (db, _ledger, _require_create) =
		open_paritydb(&base.join("paritydb"), &init).expect("open the node database");
	let storage_format_current =
		custom_parity_db::storage_format(&db.0).expect("storage format").is_current();
	// `open_paritydb` seeds the arena from genesis but does not return its key; seeding it
	// again returns the key (and persists genesis once more under tag 0, which is never
	// released).
	let genesis = midnight_node_ledger::init_ledger_storage::<NUM_COLUMNS_POLKADOT>(
		OwnedDb(db.0.clone()),
		&init.genesis_state,
		CACHE_SIZE,
	);
	Node { _db: db, genesis, storage_format_current }
}

pub fn close(node: Node) {
	drop(node);
	drop_all_default_storage();
	// Node reads go through the ephemeral storage, which would serve them from memory.
	assert!(try_get_default_storage::<EphemeralDb<Db>>().is_some());
	unsafe_drop_default_storage::<EphemeralDb<Db>>();
}

/// The block-boundary flush (`flush_storage` only flushes during block execution).
pub fn flush() {
	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	ext.execute_with(host::flush_storage);
}

/// Execute blocks `1..=n` on genesis, each as `on_finalize` runs it, and return their tips.
pub fn blocks(genesis: &[u8], n: u32) -> Vec<Vec<u8>> {
	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	let mut key = genesis.to_vec();
	let mut tips = Vec::new();
	for number in 1..=n {
		let t = 1_000_000 + 6 * u64::from(number);
		let ctx = BlockContext {
			tblock: t,
			tblock_err: 30,
			parent_block_hash: vec![number as u8; 32],
			last_block_time: t - 6,
		};
		ext.insert(system_number_key(), number.to_le_bytes().to_vec());
		let parent = key.clone();
		key = ext.execute_with(|| host::apply_post_block_update(&parent, ctx).unwrap());
		ext.execute_with(host::flush_storage);
		tips.push(key.clone());
	}
	tips
}

pub fn readable(key: &[u8], number: u32) -> bool {
	midnight_node_ledger::ledger_stats(key, number).is_ok()
		&& midnight_node_ledger::ledger_state_available(key, number)
}

pub fn refused(key: &[u8], number: u32) -> bool {
	midnight_node_ledger::ledger_stats(key, number).is_err_and(|e| e.contains(REFUSED))
		&& !midnight_node_ledger::ledger_state_available(key, number)
}
