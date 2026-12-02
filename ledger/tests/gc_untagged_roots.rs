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

//! `gc::scan` on a tagged database that also holds raw roots.
//!
//! `midnight-storage`'s `ChildRef` persists the nodes a live contract `ChargedState`
//! references, so a contract state over the inline size limit is a raw (untagged) GC root
//! while it is held, and durable once a flush happens in between. The scan must list the
//! wrappers, count the raw roots and leave them alone, and the sweep must keep everything
//! they reach.
//!
//! A separate binary because `set_default_storage` is process-global and set-once, and the
//! counts below are exact: no other test may add roots to this arena.

use ledger_storage_ledger_8::{
	arena::ArenaHash,
	db::{DB, ParityDb, paritydb::OwnedDb},
	storage::default_storage,
};
use ledger_storage_ledger_10::{arena::Sp, storage::Array};
use midnight_node_ledger::{gc, tagged_root::persist_tagged};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::LedgerStorageExt;
use onchain_state_ledger_10::state::{ChargedState, StateValue};
use std::{collections::HashSet, time::Duration};

/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;
type Hash = ArenaHash<<Db as DB>::Hasher>;

fn flush() {
	midnight_node_ledger::latest::storage::flush_default_storage_for_test();
}

fn present(hash: &Hash) -> bool {
	default_storage::<Db>().with_backend(|b| b.get(hash).is_some())
}

/// Shapes of [`value`].
#[derive(Clone, Copy)]
enum Shape {
	/// A single 32-byte cell: inlined, references no stored node.
	Small,
	/// 16x16 cells: over the ~1 KiB inline limit at the top only.
	Flat,
	/// 16x16x16 cells: a 16-cell row stays under the inline limit, the levels above it do
	/// not, so the tree has stored descendants below its root.
	Deep,
}

/// A contract-like state value of the given shape.
fn value(seed: u8, shape: Shape) -> StateValue<Db> {
	let cell = |i: u8| -> StateValue<Db> {
		let v: base_crypto::fab::AlignedValue = [seed ^ i; 32].into();
		StateValue::Cell(Sp::new(v))
	};
	let row = |j: u8| {
		StateValue::Array(Array::from(
			(0..16u8).map(|i| cell(i.wrapping_mul(j.wrapping_add(1)))).collect::<Vec<_>>(),
		))
	};
	let plane = |k: u8| {
		StateValue::Array(Array::from(
			(0..16u8).map(|j| row(j.wrapping_add(k.wrapping_mul(16)))).collect::<Vec<_>>(),
		))
	};
	match shape {
		Shape::Small => cell(0),
		Shape::Flat => plane(0),
		Shape::Deep => StateValue::Array(Array::from((0..16u8).map(plane).collect::<Vec<_>>())),
	}
}

/// Every stored node reachable from `root` (inclusive), read from the backend.
fn subtree(root: &Hash) -> HashSet<Hash> {
	let mut seen = HashSet::new();
	let mut frontier = vec![root.clone()];
	while let Some(hash) = frontier.pop() {
		if !seen.insert(hash.clone()) {
			continue;
		}
		let children = default_storage::<Db>().with_backend(|b| {
			b.get(&hash)
				.map(|obj| {
					obj.children.iter().flat_map(|c| c.refs().into_iter().cloned()).collect()
				})
				.unwrap_or_else(Vec::new)
		});
		frontier.extend(children);
	}
	seen
}

/// Every GC root with its persist count.
fn all_roots() -> std::collections::HashMap<Vec<u8>, u32> {
	default_storage::<Db>()
		.with_backend(|b| b.get_roots())
		.into_iter()
		.map(|(h, c)| (h.0.to_vec(), c))
		.collect()
}

fn collect_garbage(budget: Duration) {
	gc::try_collect_garbage::<Db>(budget);
}

/// Raw roots: every GC root that the scan did not list as a wrapper, with its count.
fn raw_roots() -> Vec<(Vec<u8>, u32)> {
	let wrappers: HashSet<Vec<u8>> =
		gc::scan::<Db>().0.wrappers.into_iter().map(|w| w.wrapper.0.to_vec()).collect();
	all_roots().into_iter().filter(|(h, _)| !wrappers.contains(h)).collect()
}

#[test]
fn scan_skips_child_ref_raw_roots_and_the_sweep_keeps_them() {
	let dir = tempfile::tempdir().expect("tempdir");
	midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);
	flush();
	let (genesis, _) = gc::scan::<Db>();
	assert_eq!(genesis.untagged, 0, "a fresh tagged database has no raw root");
	let genesis_wrappers = genesis.wrappers.len();
	assert_eq!(genesis_wrappers, 1, "only the genesis wrapper");

	// A small contract state is inlined: it references no stored node, so no raw root.
	{
		let small = ChargedState::<Db>::new(value(1, Shape::Small));
		flush();
		let (scan, _) = gc::scan::<Db>();
		assert_eq!(scan.untagged, 0, "a small state is not a raw root");
		assert_eq!(scan.wrappers.len(), genesis_wrappers);
		drop(small);
	}

	// A 16x16 state: exactly one raw root while held, none once dropped.
	{
		let flat = ChargedState::<Db>::new(value(3, Shape::Flat));
		flush();
		let (scan, _) = gc::scan::<Db>();
		assert_eq!(scan.untagged, 1, "the held 16x16 state is exactly one raw root");
		assert_eq!(scan.wrappers.len(), genesis_wrappers);
		drop(flat);
		flush();
		assert_eq!(gc::scan::<Db>().0.untagged, 0);
	}

	// A tagged wrapper of our own, next to a big contract state held as a `ChildRef`, with
	// a flush in between (another block's boundary) so the raw root is durable.
	let arena = default_storage::<Db>().arena.clone();
	let tagged_inner = arena.alloc(value(7, Shape::Deep));
	let tagged_inner_hash = tagged_inner.hash();
	let wrapper = persist_tagged(&arena, 0xabab_abab, &tagged_inner).hash();
	drop(tagged_inner);
	let big = ChargedState::<Db>::new(value(2, Shape::Deep));
	flush();

	let (scan, _) = gc::scan::<Db>();
	let raw = raw_roots();
	// Measured: the deep state's charged keys persist two stored nodes. Pinned so a change in
	// `ChargedState`'s key set shows up here.
	assert_eq!(raw.len(), 2, "the held deep state is two raw roots: {raw:?}");
	assert_eq!(scan.untagged, raw.len(), "every raw root is counted as skipped");
	assert_eq!(scan.wrappers.len(), genesis_wrappers + 1);
	let ours = scan
		.wrappers
		.iter()
		.find(|w| w.wrapper == wrapper)
		.expect("the scan lists our wrapper");
	assert_eq!((ours.block, ours.count), (0xabab_abab, 1));

	let raw_hashes: Vec<Hash> = raw
		.iter()
		.map(|(bytes, _)| {
			let mut hash = Hash::default();
			hash.0.copy_from_slice(bytes);
			hash
		})
		.collect();
	let raw_tree: HashSet<Hash> = raw_hashes.iter().flat_map(subtree).collect();
	assert!(raw_tree.len() > raw.len(), "the raw roots reach stored descendants");
	let released_tree: HashSet<Hash> =
		subtree(&tagged_inner_hash).difference(&raw_tree).cloned().collect();
	assert!(!released_tree.is_empty());

	// Release only what the scan listed as wrappers we own; the raw root is never touched.
	assert_eq!(gc::release_to_zero::<Db>(&[(ours.wrapper.clone(), ours.count)]).0, 1);
	flush();
	let after = all_roots();
	for (bytes, count) in &raw {
		assert_eq!(after.get(bytes), Some(count), "a raw root keeps its persist count");
	}
	assert!(!all_roots().contains_key(&ours.wrapper.0.to_vec()), "our wrapper is released");

	// A raw root is only removed by its holder's `ChildRef::drop`. A process that stops
	// between that flush and the drop leaves it on disk with nobody to unpersist it.
	// Simulate that: take one more raw persist of each and drop the held state, so the root
	// counts are the only thing that keeps the tree (no `Sp` holds it any more).
	default_storage::<Db>().with_backend(|b| raw_hashes.iter().for_each(|h| b.persist(h)));
	drop(big);
	flush();
	let (scan, _) = gc::scan::<Db>();
	assert_eq!(scan.untagged, raw.len(), "leftover raw roots are still skipped, not an error");
	let mut left: Vec<Vec<u8>> = raw_roots().into_iter().map(|(h, _)| h).collect();
	let mut expected: Vec<Vec<u8>> = raw.iter().map(|(h, _)| h.clone()).collect();
	left.sort();
	expected.sort();
	assert_eq!(left, expected);

	// Unrooted garbage, so a completed sweep is observable.
	let garbage: Vec<Hash> = (0..2_000u32)
		.map(|i| {
			let mut bytes = [0u8; 1024];
			bytes[..4].copy_from_slice(&i.to_le_bytes());
			let mut sp = arena.alloc(bytes);
			sp.persist();
			sp.hash()
		})
		.collect();
	flush();
	default_storage::<Db>().with_backend(|b| garbage.iter().for_each(|h| b.unpersist(h)));
	flush();
	assert!(garbage.iter().all(present));

	let mut swept = false;
	for _ in 0..500 {
		flush();
		collect_garbage(Duration::from_secs(1));
		if !garbage.iter().any(present) && !present(&wrapper) {
			swept = true;
			break;
		}
	}
	assert!(swept, "the sweep culls the unrooted garbage and the released wrapper");
	// A few more full slices past the completed cycle.
	for _ in 0..3 {
		flush();
		collect_garbage(Duration::from_secs(1));
	}
	assert!(
		released_tree.iter().all(|h| !present(h)),
		"the released wrapper's own subtree is culled"
	);
	assert!(raw_tree.iter().all(present), "every node the raw roots reach survives the sweep");

	// Unpersisting the leftovers removes the last raw roots.
	default_storage::<Db>().with_backend(|b| raw_hashes.iter().for_each(|h| b.unpersist(h)));
	flush();
	let (scan, _) = gc::scan::<Db>();
	assert_eq!(scan.untagged, 0, "no raw root left");
	assert_eq!(scan.wrappers.len(), genesis_wrappers);
}
