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

//! A block's flush stores every node its tip reaches, also a subtree the tip reaches only
//! through a `ChildRef` (a key, no `Sp`), when an older stored copy of that subtree is half
//! swept.
//!
//! Shape of the real case: tx1 gives a contract the state X -> C, tx2 of the same block replaces
//! it, so X sits in the `RcMap::rc_0` of the block's tip behind a `ChildRef`. If an older stored
//! X -> C is half swept (C deleted, X still stored and `Read` in the read cache), storage-core
//! does not recreate X, so C is written only while the intermediate state holding it is alive.
//! The block's intermediates are therefore held through the first flush, like the tip.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::{
	Storable,
	arena::{ArenaHash, ArenaKey, Sp},
	db::{ParityDb, paritydb::OwnedDb},
	delta_tracking::ChildRef,
	storable::Loader,
	storage::default_storage,
};
use midnight_node_ledger::{
	ephemeral::{retain_intermediate, retain_tip},
	gc,
	host_api::ledger_10::ledger_10_bridge as host,
	tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStatesExt, LedgerStorageExt};
use sp_state_machine::BasicExternalities;
use std::{
	io::{Error, Read, Write},
	time::Duration,
};

/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;
type Hash = ArenaHash<storage_sha2::Sha256>;
type Key = ArenaKey<storage_sha2::Sha256>;

/// A node large enough not to be inlined into its parent's key.
#[derive(Clone)]
struct Node {
	salt: u64,
	kids: Vec<Sp<Node, Db>>,
}

impl Storable<Db> for Node {
	fn children(&self) -> Vec<Key> {
		self.kids.iter().map(|k| k.as_child()).collect()
	}
	fn to_binary_repr<W: Write>(&self, w: &mut W) -> Result<(), Error> {
		w.write_all(&self.salt.to_le_bytes())?;
		w.write_all(&[self.kids.len() as u8])?;
		w.write_all(&[0x5a; 1024])
	}
	fn from_binary_repr<R: Read>(
		r: &mut R,
		child_nodes: &mut impl Iterator<Item = Key>,
		loader: &impl Loader<Db>,
	) -> Result<Self, Error> {
		let mut salt = [0u8; 8];
		r.read_exact(&mut salt)?;
		let mut n = [0u8; 1];
		r.read_exact(&mut n)?;
		r.read_exact(&mut [0u8; 1024])?;
		let kids = (0..n[0]).map(|_| loader.get_next(child_nodes)).collect::<Result<_, _>>()?;
		loader.do_check(Node { salt: u64::from_le_bytes(salt), kids })
	}
}

/// Stand-in for the block's tip: it reaches X only through a `ChildRef`, as a `ChargedState`'s
/// `RcMap::rc_0` does.
#[derive(Clone)]
struct Tip {
	salt: u64,
	rc_0: Sp<ChildRef<Db>, Db>,
}

impl Storable<Db> for Tip {
	fn children(&self) -> Vec<Key> {
		vec![self.rc_0.as_child()]
	}
	fn to_binary_repr<W: Write>(&self, w: &mut W) -> Result<(), Error> {
		w.write_all(&self.salt.to_le_bytes())?;
		w.write_all(&[0xa5; 1024])
	}
	fn from_binary_repr<R: Read>(
		r: &mut R,
		child_nodes: &mut impl Iterator<Item = Key>,
		loader: &impl Loader<Db>,
	) -> Result<Self, Error> {
		let mut salt = [0u8; 8];
		r.read_exact(&mut salt)?;
		r.read_exact(&mut [0u8; 1024])?;
		let rc_0 = loader.get_next(child_nodes)?;
		loader.do_check(Tip { salt: u64::from_le_bytes(salt), rc_0 })
	}
}

fn flush() {
	midnight_node_ledger::latest::storage::flush_default_storage_for_test();
}

fn present(h: &Hash) -> bool {
	default_storage::<Db>().with_backend(|b| b.get(h).is_some())
}

#[test]
fn a_child_ref_only_subtree_of_a_half_swept_copy_is_stored_whole() {
	let dir = tempfile::tempdir().expect("tempdir");
	midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);
	let arena = default_storage::<Db>().arena.clone();

	// C early in the sweep's hash order, X late in it.
	let c_salt = (0..10_000u64)
		.find(|s| arena.alloc(Node { salt: *s, kids: vec![] }).hash().0[0] < 0x10)
		.expect("child salt");
	let x_salt = (1_000_000..1_010_000u64)
		.find(|s| {
			let child = arena.alloc(Node { salt: c_salt, kids: vec![] });
			arena.alloc(Node { salt: *s, kids: vec![child] }).hash().0[0] > 0xf0
		})
		.expect("parent salt");

	// An old block stored X -> C under a root of its own.
	let (c, x) = {
		let child = arena.alloc(Node { salt: c_salt, kids: vec![] });
		let mut old = arena.alloc(Node { salt: x_salt, kids: vec![child] });
		old.persist();
		let hashes = (old.kids[0].hash(), old.hash());
		flush();
		hashes
	};
	assert!(present(&c) && present(&x));

	// Unrooted filler so one sweep cycle takes many slices; release the old root and sweep
	// until C is gone while X is still stored (and in the read cache).
	let filler: Vec<Hash> = (0..20_000u64)
		.map(|s| {
			let mut sp = arena.alloc(Node { salt: 0xf000_0000 + s, kids: vec![] });
			sp.persist();
			sp.hash()
		})
		.collect();
	flush();
	default_storage::<Db>().with_backend(|b| {
		filler.iter().for_each(|h| b.unpersist(h));
		b.unpersist(&x);
	});
	flush();
	let mut budget = Duration::from_micros(50);
	for slice in 0.. {
		if !present(&c) {
			break;
		}
		assert!(slice < 100_000, "the sweep never reached the child");
		flush();
		let culled = gc::try_collect_garbage::<Db>(budget).0;
		if culled.unwrap_or(0) == 0 && slice % 50 == 49 {
			budget *= 2;
		}
	}
	assert!(present(&x), "setup: the sweep must not have reached X yet");

	// Block 1, as `on_finalize` runs it: tx1 produces X -> C (an intermediate state), tx2
	// replaces it, so the tip reaches X only through a `ChildRef`; then the post-block update
	// retains the tip and `flush_storage` writes the block.
	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	ext.register_extension(LedgerStatesExt::default());
	ext.insert(system_number_key(), 1u32.to_le_bytes().to_vec());
	ext.execute_with(|| {
		sp_externalities::with_externalities(|e| {
			let child = arena.alloc(Node { salt: c_salt, kids: vec![] });
			let intermediate = arena.alloc(Node { salt: x_salt, kids: vec![child] });
			assert_eq!((intermediate.kids[0].hash(), intermediate.hash()), (c.clone(), x.clone()));
			let rc_0 = arena.alloc(ChildRef::<Db>::new(intermediate.as_child()));
			retain_intermediate(e, b"tx1", intermediate).expect("held");
			let tip = arena.alloc(Tip { salt: 7, rc_0 });
			retain_tip(e, b"tip", tip);
		})
		.expect("externalities")
	});
	ext.execute_with(host::flush_storage);

	assert!(present(&x), "the tip's ChildRef target is stored");
	assert!(present(&c), "the subtree under it is stored whole");
	assert!(arena.children(&c).is_ok(), "a later read of the subtree finds it");
}
