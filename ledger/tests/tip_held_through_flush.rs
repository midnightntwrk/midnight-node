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

//! Why a block's ledger tip must stay alive until the storage flush (`ephemeral::retain_tip`,
//! `flush_storage`).
//!
//! storage-core 1.2.3 gives no reference to the children of a node it already has in memory
//! (read cache included). A child allocated under such a node is then written by a flush only
//! while an `Sp` reaching it is alive; dropped before the flush, it is discarded. If the stored
//! copy of that child was deleted meanwhile while its parent survived (an incremental sweep
//! deletes in hash order), the new tip is stored without it.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::{
	DefaultDB, Storable,
	arena::{ArenaHash, ArenaKey, Sp},
	db::DB,
	storable::Loader,
	storage::default_storage,
};
use std::{
	io::{Error, Read, Write},
	time::Duration,
};

type Db = DefaultDB;
type Hash = ArenaHash<<Db as DB>::Hasher>;
type Key = ArenaKey<<Db as DB>::Hasher>;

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

fn flush() {
	default_storage::<Db>().with_backend(|b| b.flush_all_changes_to_db());
}

fn present(h: &Hash) -> bool {
	default_storage::<Db>().with_backend(|b| b.get(h).is_some())
}

#[test]
fn a_tip_dropped_before_the_flush_loses_a_child_whose_parent_is_still_cached() {
	let arena = default_storage::<Db>().arena.clone();
	// A child early in the sweep's hash order, a parent late in it.
	let c_salt = (0..10_000u64)
		.find(|s| arena.alloc(Node { salt: *s, kids: vec![] }).hash().0[0] < 0x10)
		.expect("child salt");
	let p_salt = (1_000_000..1_010_000u64)
		.find(|s| {
			let child = arena.alloc(Node { salt: c_salt, kids: vec![] });
			arena.alloc(Node { salt: *s, kids: vec![child] }).hash().0[0] > 0xf0
		})
		.expect("parent salt");
	// One block: build parent -> child, persist the parent as the tip, flush.
	let block = |hold_through_flush: bool| -> (Hash, Hash) {
		let child = arena.alloc(Node { salt: c_salt, kids: vec![] });
		let mut tip = arena.alloc(Node { salt: p_salt, kids: vec![child] });
		tip.persist();
		let hashes = (tip.kids[0].hash(), tip.hash());
		if hold_through_flush {
			flush();
			drop(tip);
		} else {
			drop(tip);
			flush();
		}
		hashes
	};

	let (c, p) = block(true);
	assert!(present(&c) && present(&p));

	// Unrooted filler so one sweep cycle takes many slices, then release the tip and sweep
	// until the child is gone while the parent is still stored.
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
		b.unpersist(&p);
	});
	flush();
	let mut budget = Duration::from_micros(50);
	for slice in 0.. {
		if !present(&c) {
			break;
		}
		assert!(slice < 100_000, "the sweep never reached the child");
		flush();
		if default_storage::<Db>().with_backend(|b| b.gc(budget)) == 0 && slice % 50 == 49 {
			budget *= 2;
		}
	}
	assert!(present(&p), "setup: the sweep must not have reached the parent yet");

	// The same parent -> child again. Dropped before the flush, the child is lost.
	assert_eq!(block(false), (c.clone(), p.clone()));
	assert!(
		!present(&c),
		"storage-core now writes the children of a cached node: the hold in \
		 `ephemeral::retain_tip` may no longer be needed"
	);

	// Held through the flush, as `retain_tip` and `flush_storage` do, the child is written.
	assert_eq!(block(true), (c.clone(), p.clone()));
	assert!(present(&c) && present(&p), "a tip held through the flush is stored whole");
}

mod real_host_path {
	//! The same hazard through the node's host functions, with real ledger states: a block's
	//! tip is released as the GC worker releases it (its tagged-root wrapper unpersisted) and
	//! partly swept (a node of its own gone, the tip's root node still stored), then the same
	//! block is executed again. Its freshly flushed tip must be whole.

	use ledger_storage_ledger_8::{
		arena::ArenaHash,
		db::{ParityDb, paritydb::OwnedDb},
		storage::default_storage,
	};
	use midnight_node_ledger::{
		host_api::ledger_10::ledger_10_bridge as host, ledger_10::BlockContext,
		tagged_root::system_number_key,
	};
	use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
	use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStorageExt};
	use sp_state_machine::BasicExternalities;
	use std::{
		collections::{HashMap, HashSet},
		time::Duration,
	};

	/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
	type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;
	type Hash = ArenaHash<<Db as ledger_storage_ledger_8::db::DB>::Hasher>;

	fn flush() {
		default_storage::<Db>().with_backend(|b| b.flush_all_changes_to_db());
	}

	fn present(h: &Hash) -> bool {
		default_storage::<Db>().with_backend(|b| b.get(h).is_some())
	}

	fn roots() -> HashMap<Hash, u32> {
		default_storage::<Db>().with_backend(|b| b.get_roots())
	}

	/// Stored nodes reachable from `root`, and the reachable hashes that are not stored.
	fn subtree(root: &Hash) -> (HashMap<Hash, Vec<Hash>>, Vec<Hash>) {
		default_storage::<Db>().with_backend(|b| {
			let mut seen: HashMap<Hash, Vec<Hash>> = HashMap::new();
			let mut missing = Vec::new();
			let mut stack = vec![root.clone()];
			while let Some(h) = stack.pop() {
				if seen.contains_key(&h) || missing.contains(&h) {
					continue;
				}
				match b.get(&h) {
					Some(obj) => {
						let kids: Vec<Hash> = obj
							.children
							.iter()
							.flat_map(|c| c.refs().into_iter().cloned())
							.collect();
						stack.extend(kids.iter().cloned());
						seen.insert(h, kids);
					},
					None => missing.push(h),
				}
			}
			(seen, missing)
		})
	}

	#[test]
	fn a_reexecuted_block_over_a_half_swept_copy_of_its_tip_is_stored_whole() {
		let dir = tempfile::tempdir().expect("tempdir");
		// `res/cfg/default.toml`: storage_cache_size = 100000.
		let k0 = midnight_node_ledger::init_ledger_storage_standalone(
			dir.path(),
			UndeployedNetwork.genesis_state(),
			100_000,
		);
		let genesis: HashSet<Hash> = roots().into_keys().collect();
		let mut live: HashSet<Hash> = HashSet::new();
		for r in &genesis {
			live.extend(subtree(r).0.into_keys());
		}

		// Unrooted filler so one sweep cycle takes many slices.
		let arena = default_storage::<Db>().arena.clone();
		let filler: Vec<Hash> = (0..30_000u32)
			.map(|i| {
				let mut bytes = [0u8; 1024];
				bytes[..4].copy_from_slice(&i.to_le_bytes());
				let mut sp = arena.alloc(bytes);
				sp.persist();
				sp.hash()
			})
			.collect();
		flush();
		default_storage::<Db>().with_backend(|b| filler.iter().for_each(|h| b.unpersist(h)));
		flush();

		let mut ext = BasicExternalities::default();
		ext.register_extension(LedgerOnchainExt::default());
		// One block on genesis, exactly as `on_finalize` runs it: post-block update, then flush.
		// Block `i` has number `i + 1`, the tag of its tip's wrapper.
		let mut block = |i: u64| -> Vec<u8> {
			ext.insert(system_number_key(), (i as u32 + 1).to_le_bytes().to_vec());
			let t = 1_000_000 + 6 * i;
			let ctx = BlockContext {
				tblock: t,
				tblock_err: 30,
				parent_block_hash: vec![0x40 + i as u8; 32],
				last_block_time: t - 6,
			};
			let k0 = k0.clone();
			let key = ext.execute_with(|| host::apply_post_block_update(&k0, ctx).unwrap());
			ext.execute_with(host::flush_storage);
			key
		};

		// Find a block whose tip `p` has a node `c` of its own that the sweep deletes well
		// before `p` (the sweep runs in hash order). Tips that do not qualify stay as ballast.
		let mut victim = None;
		for i in 0..40u64 {
			let before: HashSet<Hash> = roots().into_keys().collect();
			let key = block(i);
			let new: Vec<Hash> = roots().into_keys().filter(|h| !before.contains(h)).collect();
			assert_eq!(new.len(), 1, "one new root (the tip's wrapper) per block");
			let w = new[0].clone();
			let (wrapper, missing) = subtree(&w);
			assert!(missing.is_empty());
			let p = wrapper[&w].first().cloned().expect("the wrapper's child is the tip");
			let (nodes, missing) = subtree(&p);
			assert!(missing.is_empty());
			let c = nodes
				.keys()
				.filter(|h| **h != p && !live.contains(*h))
				.min_by_key(|h| h.0.to_vec())
				.cloned();
			if let Some(c) = c
				&& p.0[0] >= c.0[0].saturating_add(96)
			{
				victim = Some((i, key, w, p, c));
				break;
			}
			live.extend(nodes.into_keys());
		}
		let (i, key, w, p, c) = victim.expect("no block tip with a usable node of its own");

		// Release the tip as the GC worker does (its wrapper, with the root count) and sweep
		// until `c` is gone while `p` is stored.
		let count = roots()[&w];
		default_storage::<Db>().with_backend(|b| (0..count).for_each(|_| b.unpersist(&w)));
		flush();
		let mut budget = Duration::from_micros(50);
		for slice in 0.. {
			if !present(&c) {
				break;
			}
			assert!(slice < 100_000, "the sweep never reached the node");
			flush();
			if default_storage::<Db>().with_backend(|b| b.gc(budget)) == 0 && slice % 50 == 49 {
				budget *= 2;
			}
		}
		assert!(present(&p), "setup: the sweep must not have reached the tip root yet");

		// The same block again (a re-import, or a state returning to an earlier value).
		assert_eq!(block(i), key, "the re-executed block yields the same state key");
		let (nodes, missing) = subtree(&p);
		eprintln!(
			"re-executed block {i}: tip has {} stored node(s), {} missing",
			nodes.len(),
			missing.len()
		);
		assert!(missing.is_empty(), "the freshly flushed tip misses {} node(s)", missing.len());
	}
}
