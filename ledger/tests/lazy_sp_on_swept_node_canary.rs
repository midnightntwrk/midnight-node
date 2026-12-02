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

//! Canary for the storage-core behaviour that node-side ledger reads go through the ephemeral
//! storage for (`ephemeral::ensure_storage_for_node_read`): a lazy `Sp` on a node the sweep
//! deleted makes the arena treat a later `alloc` of the same node as already tracked, so it is
//! never written and its root dangles.
//!
//! A separate binary: the default storages are process-global.

use ledger_storage_ledger_8::{
	arena::{ArenaHash, ArenaKey, TypedArenaKey},
	db::{ParityDb, paritydb::OwnedDb},
	storage::default_storage,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::LedgerStorageExt;
use std::time::Duration;

type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;
type Hash = ArenaHash<storage_sha2::Sha256>;

fn flush() {
	midnight_node_ledger::latest::storage::flush_default_storage_for_test();
}

fn leaf(i: u32) -> [u8; 1024] {
	let mut bytes = [0u8; 1024];
	bytes[..4].copy_from_slice(&i.to_le_bytes());
	bytes
}

fn present(h: &Hash) -> bool {
	default_storage::<Db>().with_backend(|b| b.get(h).is_some())
}

/// Write `leaf(i)` to disk, unroot it and sweep it away. Returns its hash.
fn swept_leaf(i: u32) -> Hash {
	let arena = default_storage::<Db>().arena.clone();
	let h = {
		let mut sp = arena.alloc(leaf(i));
		sp.persist();
		sp.hash()
	};
	flush();
	assert!(present(&h));
	default_storage::<Db>().with_backend(|b| b.unpersist(&h));
	flush();
	for _ in 0..500 {
		flush();
		midnight_node_ledger::gc::try_collect_garbage::<Db>(Duration::from_secs(1));
		if !present(&h) {
			break;
		}
	}
	assert!(!present(&h), "leaf {i} must be swept");
	h
}

/// Allocate `leaf(i)` again on the shared arena, root it, flush, drop the handle.
fn realloc_and_flush(i: u32) {
	let arena = default_storage::<Db>().arena.clone();
	let mut sp = arena.alloc(leaf(i));
	sp.persist();
	flush();
}

#[test]
fn a_lazy_sp_on_a_swept_node_hides_a_later_write() {
	let dir = tempfile::tempdir().expect("tempdir");
	midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);

	// The reader's lazy `Sp` lives in the shared arena.
	let ha = swept_leaf(1);
	let key_a: TypedArenaKey<[u8; 1024], _> = TypedArenaKey::from(ArenaKey::Ref(ha.clone()));
	let lazy_a = default_storage::<Db>().arena.get_lazy(&key_a).expect("lazy sp");
	realloc_and_flush(1);
	let a_written = present(&ha);
	let a_root = default_storage::<Db>().with_backend(|b| b.get_roots().contains_key(&ha));
	drop(lazy_a);

	assert!(
		!a_written,
		"storage-core now writes the node: reads may no longer need the ephemeral storage"
	);
	assert!(a_root, "the hidden node is nevertheless a root: a dangling root");
}
