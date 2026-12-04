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

//! Which ledger states node-side reads accept (`gc::state_retained`): the state of block `n`
//! while the wrapper tagged `n` around it has a durable root count, or while the state itself is
//! a raw root, as a state an earlier node persisted untagged on a storage format 1 database is.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::{
	arena::{ArenaHash, ArenaKey},
	db::{ParityDb, paritydb::OwnedDb},
	storage::{default_storage, try_get_default_storage},
};
use midnight_node_ledger::{
	ephemeral::EphemeralDb,
	gc,
	host_api::ledger_10::ledger_10_bridge as host,
	ledger_10::BlockContext,
	tagged_root::{system_number_key, wrapper_hash},
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStorageExt};
use sp_state_machine::BasicExternalities;

/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;
type Bridge = midnight_node_ledger::ledger_10::Bridge<mn_ledger_10::structure::Signature, Db>;

fn flush() {
	midnight_node_ledger::latest::storage::flush_default_storage_for_test();
}

fn state_key(key: &[u8]) -> ArenaKey<storage_sha2::Sha256> {
	Bridge::state_arena_key(key).expect("a ledger-9 StateKey")
}

fn readable(key: &[u8], number: u32) -> bool {
	let available = midnight_node_ledger::ledger_state_available(key, number);
	assert_eq!(
		available,
		midnight_node_ledger::ledger_stats(key, number).is_ok(),
		"ledger_state_available and ledger_stats agree"
	);
	available
}

/// The scanned wrappers tagged `number`, as `(wrapper, count)`.
fn wrappers(number: u32) -> Vec<(ArenaHash<storage_sha2::Sha256>, u32)> {
	gc::scan::<Db>()
		.0
		.wrappers
		.into_iter()
		.filter(|w| w.block == number)
		.map(|w| (w.wrapper, w.count))
		.collect()
}

fn release(number: u32) {
	let targets = wrappers(number);
	assert_eq!(gc::release_to_zero::<Db>(&targets).0, targets.len());
}

#[test]
fn reads_follow_the_durable_root_counts() {
	let dir = tempfile::tempdir().expect("tempdir");
	let k0 = midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);

	// Genesis: tag 0. Computing a wrapper key stages and allocates nothing in the shared arena.
	let shared = || {
		let storage = default_storage::<Db>();
		let staged = storage.with_backend(|b| (b.get_write_cache_len(), b.get_roots().len()));
		(staged, storage.arena.size())
	};
	let before = shared();
	let computed = wrapper_hash(0, state_key(&k0));
	assert_eq!(shared(), before, "the shared arena is untouched");
	assert_eq!(wrappers(0), vec![(computed, 1)]);
	// Node reads go through the ephemeral storage, created on the first one.
	assert!(try_get_default_storage::<EphemeralDb<Db>>().is_none());
	assert!(readable(&k0, 0), "genesis");
	assert!(try_get_default_storage::<EphemeralDb<Db>>().is_some());
	assert!(!readable(&k0, 1), "genesis is not retained as block 1's state");

	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	let mut block = |parent: &[u8], number: u32, salt: u8| -> Vec<u8> {
		ext.insert(system_number_key(), number.to_le_bytes().to_vec());
		// Fork siblings differ in their timestamp.
		let t = 1_000_000 + 6 * u64::from(number) + u64::from(salt);
		let ctx = BlockContext {
			tblock: t,
			tblock_err: 30,
			parent_block_hash: vec![number as u8; 32],
			last_block_time: t - 6,
		};
		let parent = parent.to_vec();
		let key = ext.execute_with(|| host::apply_post_block_update(&parent, ctx).unwrap());
		ext.execute_with(host::flush_storage);
		key
	};

	// Fork siblings at height 1: the same state twice (one wrapper, count 2) and another state.
	let k1 = block(&k0, 1, 0);
	assert_eq!(block(&k0, 1, 0), k1, "the same block yields the same state");
	let k1b = block(&k0, 1, 1);
	assert_ne!(k1, k1b);
	let mut at_1 = wrappers(1);
	at_1.sort_by_key(|(_, count)| *count);
	assert_eq!(
		at_1,
		vec![(wrapper_hash(1, state_key(&k1b)), 1), (wrapper_hash(1, state_key(&k1)), 2)]
	);
	assert!(readable(&k1, 1) && readable(&k1b, 1));
	assert!(!readable(&k1, 2), "a state is read as the state of its own block only");

	// Released: readable until the release is flushed (the sweep cannot run before), then
	// refused.
	release(1);
	assert!(readable(&k1, 1) && readable(&k1b, 1), "a staged release still counts");
	flush();
	assert!(!readable(&k1, 1) && !readable(&k1b, 1), "released siblings");
	assert!(midnight_node_ledger::has_ledger_state(&k1), "refused before it is swept");
	let err = midnight_node_ledger::ledger_stats(&k1, 1).unwrap_err();
	assert!(err.contains("released by --ledger-state-pruning"), "{err}");

	// A warp import is retained under the target block's number.
	let k2 = block(&k0, 2, 0);
	let blob = midnight_node_ledger::serialize_ledger_snapshot(&k2, 2).expect("serialize");
	midnight_node_ledger::import_verified_ledger_snapshot(&blob, &k2, 9).expect("import");
	assert_eq!(wrappers(9), vec![(wrapper_hash(9, state_key(&k2)), 1)]);
	assert!(readable(&k2, 9));

	// A legacy tip: the state itself is a raw root. Readable as any block's state, also once its
	// wrappers are released.
	let ArenaKey::Ref(raw) = state_key(&k2) else { panic!("a ledger state is not inlined") };
	default_storage::<Db>().with_backend(|b| b.persist(&raw));
	release(2);
	release(9);
	flush();
	assert!(wrappers(2).is_empty() && wrappers(9).is_empty());
	assert!(readable(&k2, 2) && readable(&k2, 9) && readable(&k2, 7));
	default_storage::<Db>().with_backend(|b| b.unpersist(&raw));
	flush();
	assert!(!readable(&k2, 2));
}
