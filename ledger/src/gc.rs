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

//! Ledger storage GC primitives for the node's GC worker, generic over the default storage's
//! `DB` ([`Db`] in the node); scan, release and sweep return how long they held the arena mutex.
//!
//! Over-release is fatal: `unpersist` is a blind decrement checked at the next flush. Only this
//! module unpersists a wrapper, and only with the counts of the same slice's [`scan`], never
//! retried.
//!
//! Node-side reads accept a state only while it is retained on disk ([`state_retained`]) and
//! read it through the ephemeral storage.

use crate::tagged_root::{parse_wrapper, wrapper_hash};
use ledger_storage_ledger_8::{
	arena::{ArenaHash, ArenaKey},
	db::{DB, ParityDb, paritydb::OwnedDb},
	storage::default_storage,
};
use midnight_primitives_ledger::LedgerStorageExt;
use std::{
	sync::{Arc, RwLock},
	time::{Duration, Instant},
};
use storage_sha2::Sha256;

/// Roots read per arena hold by [`scan`].
const SCAN_BATCH: usize = 1000;

/// The node's default ledger storage `DB`.
pub type Db = ParityDb<Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;

/// A second handle on the database of the default storage `Db`, for [`state_retained`]:
/// storage-core keeps the storage's own handle private. Set when that storage is created,
/// cleared when it is dropped.
static LEDGER_DB: RwLock<Option<Db>> = RwLock::new(None);

/// Register the database a new default storage `Db` was created on.
pub(crate) fn set_ledger_db(db: Arc<parity_db::Db>) {
	*LEDGER_DB.write().unwrap_or_else(|e| e.into_inner()) = Some(Db::from_existing_db(OwnedDb(db)));
}

/// Whether [`state_retained`] has a database to read.
pub(crate) fn has_ledger_db() -> bool {
	LEDGER_DB.read().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Drop the handle, so the database closes with the default storage.
pub(crate) fn clear_ledger_db() {
	*LEDGER_DB.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// A tagged-root wrapper found by [`scan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaggedRootInfo {
	/// The wrapper's arena hash.
	pub wrapper: ArenaHash<Sha256>,
	/// The number of the block whose state it retains.
	pub block: u32,
	/// How many times the wrapper is currently persisted.
	pub count: u32,
}

/// The result of one [`scan`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootScan {
	pub wrappers: Vec<TaggedRootInfo>,
	/// Roots that are not wrappers: the contract state nodes a live `ChargedState`
	/// references through `midnight-storage`'s `ChildRef`, durable if a flush happens
	/// while the block holds them. Never released.
	pub untagged: usize,
}

/// Every GC root, split into wrappers (with block and count) and the rest. One
/// `get_roots` hold, then one hold per [`SCAN_BATCH`] point reads.
pub fn scan<D: DB<Hasher = Sha256>>() -> (RootScan, Duration) {
	let storage = default_storage::<D>();
	let start = Instant::now();
	let roots: Vec<_> = storage.with_backend(|b| b.get_roots()).into_iter().collect();
	let mut hold = start.elapsed();
	let mut out = RootScan::default();
	for batch in roots.chunks(SCAN_BATCH) {
		let start = Instant::now();
		storage.with_backend(|b| {
			for (hash, count) in batch {
				match b.get(hash).and_then(parse_wrapper) {
					Some((block, _)) => out.wrappers.push(TaggedRootInfo {
						wrapper: hash.clone(),
						block,
						count: *count,
					}),
					None => out.untagged += 1,
				}
			}
		});
		hold += start.elapsed();
	}
	(out, hold)
}

/// Unpersist each target wrapper exactly `count` times, the count of the same slice's
/// [`scan`] (it can only have grown since). One hold, staged until the next flush.
/// Returns `(wrappers released, hold)`.
pub fn release_to_zero<D: DB<Hasher = Sha256>>(
	targets: &[(ArenaHash<Sha256>, u32)],
) -> (usize, Duration) {
	let storage = default_storage::<D>();
	let start = Instant::now();
	storage.with_backend(|backend| {
		for (hash, count) in targets {
			for _ in 0..*count {
				backend.unpersist(hash);
			}
		}
	});
	(targets.len(), start.elapsed())
}

/// Run one incremental arena gc slice of roughly `budget`, unless the write cache is
/// dirty: the sweep reads roots from the DB only, so a staged root would be invisible to
/// it. `(None, hold)` = refused.
pub fn try_collect_garbage<D: DB<Hasher = Sha256>>(budget: Duration) -> (Option<usize>, Duration) {
	let storage = default_storage::<D>();
	let start = Instant::now();
	let culled = storage.with_backend(|backend| {
		if backend.get_write_cache_len() > 0 { None } else { Some(backend.gc(budget)) }
	});
	(culled, start.elapsed())
}

/// Whether the ledger state at arena key `state` is retained on disk as the state of block
/// `number`: the wrapper tagged with `number` around it has a root count, or the state itself
/// does (a raw root, as a state an earlier node persisted untagged on a storage format 1
/// database is). `false` without a database.
///
/// Reads durable root counts from the database: a release staged by [`release_to_zero`] still
/// counts until the next flush, and the sweep runs only on a flushed write cache, so a state
/// accepted here is deleted only after a later flush. A read racing that deletion hits a
/// missing node (`read_guard`).
pub fn state_retained(state: &ArenaKey<Sha256>, number: u32) -> bool {
	let wrapper = wrapper_hash(number, state.clone());
	let guard = LEDGER_DB.read().unwrap_or_else(|e| e.into_inner());
	let Some(db) = guard.as_ref() else { return false };
	db.get_root_count(&wrapper) > 0
		|| matches!(state, ArenaKey::Ref(hash) if db.get_root_count(hash) > 0)
}

/// Whether every node `key` points to is in the storage: point reads, no `Sp`, so nothing
/// is tracked in the shared arena.
#[cfg(any(test, feature = "test-utils"))]
pub fn root_in_storage<D: DB<Hasher = Sha256>>(key: &ArenaKey<Sha256>) -> bool {
	default_storage::<D>()
		.with_backend(|backend| key.refs().iter().all(|h| backend.get(h).is_some()))
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;
	use crate::{
		ledger_10::api::Ledger,
		tagged_root::{persist_tagged, tagged_pin_count},
	};
	use ledger_storage_ledger_8::{DefaultDB, Storable, arena::Arena, storable::Loader};
	use mn_ledger_10::structure::LedgerState;
	use std::{
		io::{Error, Read, Write},
		sync::{Mutex, MutexGuard},
	};

	/// A leaf large enough to be a real (non-inlined) node, unlike a small ledger state.
	#[derive(Clone)]
	pub(crate) struct FatLeaf(pub(crate) u64);

	impl<D: DB> Storable<D> for FatLeaf {
		fn children(&self) -> Vec<ArenaKey<D::Hasher>> {
			Vec::new()
		}

		fn to_binary_repr<W: Write>(&self, writer: &mut W) -> Result<(), Error> {
			writer.write_all(&[0u8; 1024])?;
			writer.write_all(&self.0.to_le_bytes())
		}

		fn from_binary_repr<R: Read>(
			reader: &mut R,
			_child_nodes: &mut impl Iterator<Item = ArenaKey<D::Hasher>>,
			loader: &impl Loader<D>,
		) -> Result<Self, Error> {
			let mut pad = [0u8; 1024];
			reader.read_exact(&mut pad)?;
			let mut value = [0u8; 8];
			reader.read_exact(&mut value)?;
			loader.do_check(FatLeaf(u64::from_le_bytes(value)))
		}
	}

	/// The default arena is process-global and gc reads the whole root set, so
	/// serialize these tests. Also taken by tests that assert a state is gone from the
	/// arena once dropped: a flush here would write their held states to the DB.
	static SERIAL: Mutex<()> = Mutex::new(());

	pub(crate) fn serial() -> MutexGuard<'static, ()> {
		SERIAL.lock().unwrap_or_else(|e| e.into_inner())
	}

	fn arena() -> Arena<DefaultDB> {
		default_storage::<DefaultDB>().arena.clone()
	}

	fn flush() {
		default_storage::<DefaultDB>().with_backend(|b| b.flush_all_changes_to_db());
	}

	fn collect_garbage(budget: Duration) -> usize {
		try_collect_garbage::<DefaultDB>(budget).0.unwrap_or(0)
	}

	fn write_cache_len() -> usize {
		default_storage::<DefaultDB>().with_backend(|b| b.get_write_cache_len())
	}

	fn inner(network_id: &str) -> ledger_storage_ledger_8::arena::Sp<Ledger<DefaultDB>, DefaultDB> {
		arena().alloc(Ledger::new(LedgerState::new(network_id)))
	}

	type Hash = ArenaHash<Sha256>;

	fn info(wrapper: &Hash) -> Option<TaggedRootInfo> {
		scan::<DefaultDB>().0.wrappers.into_iter().find(|r| &r.wrapper == wrapper)
	}

	fn wrapper_is_root(wrapper: &Hash) -> bool {
		default_storage::<DefaultDB>().with_backend(|b| b.get_roots().contains_key(wrapper))
	}

	fn release_to_zero(targets: &[(Hash, u32)]) -> (usize, Duration) {
		super::release_to_zero::<DefaultDB>(targets)
	}

	#[test]
	fn release_to_zero_releases_the_full_count() {
		let _g = serial();
		let inner = inner("gc-full-count");
		let mut wrapper = None;
		for _ in 0..3 {
			wrapper = Some(persist_tagged(&arena(), 1001, &inner));
		}
		let w = wrapper.unwrap().hash();
		flush();

		let found = info(&w).expect("wrapper listed");
		assert_eq!(found.count, 3);
		assert_eq!(found.block, 1001);
		assert_eq!(tagged_pin_count(&arena(), &inner.hash()), Some(3));

		let (n, _) = release_to_zero(&[(w.clone(), found.count)]);
		assert_eq!(n, 1);
		flush();
		assert_eq!(tagged_pin_count(&arena(), &inner.hash()), None);
		assert!(!wrapper_is_root(&w));
		// A replay has nothing to do: a released wrapper is not listed.
		assert!(info(&w).is_none());
	}

	#[test]
	fn release_is_staged_until_flush() {
		let _g = serial();
		let inner = inner("gc-staged");
		let w = persist_tagged(&arena(), 1002, &inner).hash();
		flush();

		let (n, _) = release_to_zero(&[(w.clone(), 1)]);
		assert_eq!(n, 1);
		// (Not asserting an exact length: other tests share the DefaultDB write cache.)
		assert!(write_cache_len() > 0, "release must be staged, not written");
		flush();
		assert!(!wrapper_is_root(&w));
	}

	/// storage-core forces a root rescan on every flush that changes a root count,
	/// and `gc()` marks every unmarked root before it resumes sweeping. So a wrapper
	/// persisted and flushed in the middle of a multi-slice sweep survives that
	/// sweep with no `Sp` (pin or held intermediate) holding it. The worker relies on
	/// this: if this test fails after a storage-core bump, wrappers persisted during a
	/// sweep need pinning.
	#[test]
	fn wrapper_flushed_mid_sweep_survives_without_pins() {
		let _g = serial();
		let present = |h: &ArenaHash<<DefaultDB as DB>::Hasher>| {
			default_storage::<DefaultDB>().with_backend(|b| b.get(h).is_some())
		};
		// Enough on-disk garbage that one call cannot sweep it all (the scan batch
		// is capped at 4096 nodes per budget check).
		let garbage: Vec<_> = (0..20_000u64)
			.map(|i| {
				let mut leaf = arena().alloc(FatLeaf(0x6000_0000 + i));
				leaf.persist();
				leaf.hash()
			})
			.collect();
		flush();
		default_storage::<DefaultDB>().with_backend(|b| {
			for h in &garbage {
				b.unpersist(h);
			}
		});
		flush();
		let remaining = || garbage.iter().filter(|h| present(h)).count();
		assert_eq!(remaining(), garbage.len());

		// Drive the sweep until it has started culling but is not finished. The
		// mark phase needs enough budget to get through the roots other tests left
		// in the shared arena, so the budget grows until a call culls something.
		let mut budget = Duration::from_micros(200);
		let mut started = false;
		'outer: for _ in 0..12 {
			for _ in 0..200 {
				flush();
				let culled = collect_garbage(budget);
				if culled > 0 {
					started = true;
					break 'outer;
				}
			}
			budget *= 2;
		}
		assert!(started, "the sweep never culled anything");
		let left = remaining();
		assert!(left > 0 && left < garbage.len(), "sweep must be mid-cycle, {left} left");

		// Mid-sweep: persist a new wrapper, flush it, and hold nothing.
		let inner_hash;
		let w;
		{
			let inner = arena().alloc(FatLeaf(0x61));
			inner_hash = inner.hash();
			w = persist_tagged(&arena(), 1010, &inner).hash();
		}
		flush();

		for _ in 0..2_000 {
			flush();
			collect_garbage(budget);
			if remaining() == 0 {
				break;
			}
		}
		assert_eq!(remaining(), 0, "the garbage must be fully swept");
		for _ in 0..3 {
			flush();
			collect_garbage(Duration::from_secs(1));
		}
		assert!(present(&w), "wrapper flushed mid-sweep must not be culled");
		assert!(present(&inner_hash), "its inner state must not be culled");
		assert!(wrapper_is_root(&w));

		// Tidy up: release it so later tests see a smaller root set.
		assert_eq!(release_to_zero(&[(w, 1)]).0, 1);
		flush();
	}

	#[test]
	fn root_in_storage_needs_every_referenced_node() {
		let _g = serial();
		let mut leaf = arena().alloc(FatLeaf(0x95));
		leaf.persist();
		flush();
		assert!(root_in_storage::<DefaultDB>(&leaf.as_typed_key().key));
		let mut absent = Hash::default();
		absent.0.copy_from_slice(&[0x5a; 32]);
		assert!(!root_in_storage::<DefaultDB>(&ArenaKey::Ref(absent)));
		leaf.unpersist();
		flush();
	}

	#[test]
	fn collect_garbage_skips_dirty_cache() {
		let _g = serial();
		let inner = inner("gc-dirty");
		let _w = persist_tagged(&arena(), 1004, &inner);
		assert!(write_cache_len() > 0);
		assert_eq!(try_collect_garbage::<DefaultDB>(Duration::from_millis(50)).0, None);
		flush();
	}

	#[test]
	fn scan_lists_wrappers_across_batches() {
		let _g = serial();
		// 1500 wrappers: two batches.
		let wrappers: Vec<_> = (0..1500u32)
			.map(|i| {
				let leaf = arena().alloc(FatLeaf(0x7000_0000 + u64::from(i)));
				(persist_tagged(&arena(), 2000 + i, &leaf).hash(), 2000 + i)
			})
			.collect();
		flush();
		let (scan, _hold) = scan::<DefaultDB>();
		for (w, block) in &wrappers {
			assert!(
				scan.wrappers
					.iter()
					.any(|r| &r.wrapper == w && r.block == *block && r.count == 1)
			);
		}
	}
}
