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

//! Ledger storage for runtime calls that are neither block authoring nor block import.
//!
//! Ledger state is persisted into the process-wide `default_storage::<D>()` only during block
//! authoring and import. Other runtime calls run all their ledger work, reads included, against
//! `Storage<EphemeralDb<D>>`, which reads through the shared storage and keeps its own writes in
//! memory. The states they produce are held in [`LedgerEphemeralExt`] for the rest of the
//! execution and released with it. Reads go there too because they allocate, and a flush of the
//! shared storage would write those allocations to disk.
//!
//! A call counts as block execution when [`LedgerOnchainExt`] is registered, which the node's
//! executor does for `CallContext::Onchain` only. During block execution only the post-block
//! tip is persisted, under a tagged root; intra-block states are held in [`LedgerStatesExt`]
//! until the post-block update releases them.

use ledger_storage_ledger_8::{
	Storage,
	arena::{ArenaHash, Sp},
	backend::OnDiskObject,
	db::{DB, DummyArbitrary, Update},
	storage::{DEFAULT_CACHE_SIZE, default_storage, set_default_storage, try_get_default_storage},
};
use midnight_primitives_ledger::{
	LedgerEphemeralExt, LedgerOnchainExt, LedgerStatesExt, LedgerStorageExt,
};
use sp_externalities::{Externalities, ExternalitiesExt};
use std::{collections::HashMap, marker::PhantomData, sync::Arc};

const LOG_TARGET: &str = "midnight::ledger::ephemeral";

/// A [`DB`] that serves reads from the shared storage for `D` (its caches, then its database)
/// and discards every write.
#[derive(Debug, Default)]
pub struct EphemeralDb<D>(PhantomData<D>);

impl<D: DB> DummyArbitrary for EphemeralDb<D> {}

impl<D: DB> DB for EphemeralDb<D> {
	type Hasher = D::Hasher;
	type ScanResumeHandle = ();

	fn get_node(&self, key: &ArenaHash<Self::Hasher>) -> Option<OnDiskObject<Self::Hasher>> {
		default_storage::<D>().with_backend(|backend| backend.get(key).cloned())
	}

	fn insert_node(&mut self, _key: ArenaHash<Self::Hasher>, _object: OnDiskObject<Self::Hasher>) {}

	fn delete_node(&mut self, _key: &ArenaHash<Self::Hasher>) {}

	fn batch_update<I>(&mut self, _iter: I)
	where
		I: Iterator<Item = (ArenaHash<Self::Hasher>, Update<Self::Hasher>)>,
	{
	}

	fn batch_get_nodes<I>(
		&self,
		keys: I,
	) -> Vec<(ArenaHash<Self::Hasher>, Option<OnDiskObject<Self::Hasher>>)>
	where
		I: Iterator<Item = ArenaHash<Self::Hasher>>,
	{
		default_storage::<D>().with_backend(|backend| {
			keys.map(|key| {
				let node = backend.get(&key).cloned();
				(key, node)
			})
			.collect()
		})
	}

	fn get_root_count(&self, _key: &ArenaHash<Self::Hasher>) -> u32 {
		0
	}

	fn set_root_count(&mut self, _key: ArenaHash<Self::Hasher>, _count: u32) {}

	fn get_roots(&self) -> HashMap<ArenaHash<Self::Hasher>, u32> {
		HashMap::new()
	}

	fn size(&self) -> usize {
		0
	}

	fn scan(
		&self,
		_resume_from: Option<Self::ScanResumeHandle>,
		_batch_size: usize,
	) -> (Vec<(ArenaHash<Self::Hasher>, OnDiskObject<Self::Hasher>)>, Option<Self::ScanResumeHandle>)
	{
		(Vec::new(), None)
	}
}

/// Whether this call is block authoring or block import.
pub fn is_onchain(mut ext: &mut dyn Externalities) -> bool {
	ext.extension::<LedgerOnchainExt>().is_some()
}

/// Writes everything staged in the shared storage to disk. A failed flush ends the process.
///
/// storage-core empties the write cache and caches the flushed nodes as stored before it
/// commits, so after a panic in the flush (a database error, a root count driven below zero)
/// the arena takes for stored what never reached the disk. The executor unwinds panics from
/// host functions, and a block retried against that arena would root a state with missing
/// nodes. Like a database error in Substrate's own client database, this one ends the node.
pub fn flush_all<D: DB>() {
	let _abort = sp_panic_handler::AbortGuard::force_abort();
	default_storage::<D>().with_backend(|backend| backend.flush_all_changes_to_db());
}

/// Flushes the shared storage while `state` is alive, then drops it and flushes again if that
/// left anything staged.
///
/// storage-core gives no reference to the children of a node it already has in memory, so a
/// child allocated under such a node is written only while an `Sp` reaching it is alive: a
/// durable state must outlive the flush that writes it. Its drop then stages the unpersists of
/// the contract states it holds through `midnight-storage`'s `ChildRef`, and the sweep refuses
/// to run while the write cache is dirty, so the second flush writes those too.
pub fn flush_holding<D: DB, S>(state: S) {
	flush_all::<D>();
	drop(state);
	flush_if_dirty::<D>();
}

/// The second half of [`flush_holding`], for a state held elsewhere (the block's tip, in
/// [`LedgerStatesExt`]) and released by the caller after the first flush. Ends the process if
/// the flush fails, as [`flush_all`] does.
pub fn flush_if_dirty<D: DB>() {
	let _abort = sp_panic_handler::AbortGuard::force_abort();
	default_storage::<D>().with_backend(|backend| {
		if backend.get_write_cache_len() > 0 {
			backend.flush_all_changes_to_db();
		}
	});
}

/// The off-chain runtime call whose bridge call is running on this thread.
struct OffchainRead {
	/// The block the call runs at ([`LedgerEphemeralExt::at_block`]).
	at: u32,
	/// The roots of the states the call produced and holds.
	held: Vec<Vec<u8>>,
}

std::thread_local! {
	static OFFCHAIN_READ: std::cell::RefCell<Option<OffchainRead>> =
		const { std::cell::RefCell::new(None) };
}

/// Clears the off-chain read context when the bridge call ends, unwinding included.
pub struct OffchainReadScope(());

impl Drop for OffchainReadScope {
	fn drop(&mut self) {
		OFFCHAIN_READ.with(|read| *read.borrow_mut() = None);
	}
}

/// Record, for the off-chain bridge call about to run on this thread, the block it runs at and
/// the states it holds, for [`offchain_read_allowed`]. Nothing is recorded when the node did not
/// register the block (tests, node-side reads).
pub fn offchain_read_scope(mut ext: &mut dyn Externalities) -> OffchainReadScope {
	let read = ext.extension::<LedgerEphemeralExt>().and_then(|held| {
		held.at_block()
			.map(|at| OffchainRead { at, held: held.held_roots().map(<[u8]>::to_vec).collect() })
	});
	OFFCHAIN_READ.with(|current| *current.borrow_mut() = read);
	OffchainReadScope(())
}

/// Whether the running off-chain bridge call may read the ledger state at `state_key`: one it
/// produced and holds, or one retained on disk as the state of the block it runs at
/// ([`crate::gc::state_retained`]). Always `true` outside an off-chain bridge call, without a
/// registered block or without a database.
///
/// Without this check a read of a released state would depend on the shared caches: whole
/// while they still hold it, a host panic once it is swept from both.
pub fn offchain_read_allowed(state_key: &[u8]) -> bool {
	OFFCHAIN_READ.with(|read| {
		let read = read.borrow();
		let Some(read) = read.as_ref() else { return true };
		if read.held.iter().any(|root| root == state_key) || !crate::gc::has_ledger_db() {
			return true;
		}
		// An undecodable key is rejected by the read itself.
		crate::state_arena_key(state_key)
			.map_or(true, |key| crate::gc::state_retained(&key, read.at))
	})
}

std::thread_local! {
	static ONCHAIN_CALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the bridge call about to run on this thread as block execution until dropped.
pub struct OnchainCallScope(bool);

impl Drop for OnchainCallScope {
	fn drop(&mut self) {
		ONCHAIN_CALL.with(|onchain| onchain.set(self.0));
	}
}

/// Mark the on-chain bridge call about to run on this thread, for [`in_onchain_call`].
pub fn onchain_call_scope() -> OnchainCallScope {
	OnchainCallScope(ONCHAIN_CALL.with(|onchain| onchain.replace(true)))
}

/// Whether an on-chain bridge call (block authoring or import) is running on this thread.
///
/// A ledger state missing there must panic, never become an error the runtime acts on: the
/// runtime would record the error in the block (a failed transaction, an abandoned migration),
/// and a node that lost a state would author or expect a different block than its peers.
pub fn in_onchain_call() -> bool {
	ONCHAIN_CALL.with(|onchain| onchain.get())
}

/// Make sure `Storage<EphemeralDb<D>>` exists before a bridge instantiated over it runs.
pub fn ensure_storage<D: DB>(mut ext: &mut dyn Externalities) -> Arc<Storage<EphemeralDb<D>>> {
	if let Some(storage) = try_get_default_storage::<EphemeralDb<D>>() {
		return storage;
	}
	let cache_size = ext
		.extension::<LedgerStorageExt>()
		.map_or(DEFAULT_CACHE_SIZE, |storage| storage.cache_size);
	set_default_storage(|| Storage::new(cache_size, EphemeralDb::<D>::default()))
		.unwrap_or_else(|storage| storage)
}

/// Make sure `Storage<EphemeralDb<D>>` exists for a read by node code, outside any runtime
/// call. Node-side reads go through it so their `Sp`s are tracked in its arena, never in the
/// shared one: a lazy `Sp` on a node the sweep deleted would make the shared arena skip a
/// later write of that node.
pub fn ensure_storage_for_node_read<D: DB>() {
	if try_get_default_storage::<EphemeralDb<D>>().is_none() {
		let _ =
			set_default_storage(|| Storage::new(DEFAULT_CACHE_SIZE, EphemeralDb::<D>::default()));
	}
}

/// Keep a newly produced post-block ledger state (the block's tip).
///
/// During block execution the tip is persisted under a wrapper tagged with the block's number
/// (`System::Number`) and held in [`LedgerStatesExt`] beside the block's intermediates; otherwise
/// it is held like every off-chain state. `state_root` must be the tip's own serialized key (the
/// `StateKey`, not the wrapper's), taken before this call.
///
/// The intermediates stay held through the block's first flush (`flush_storage` releases them
/// with the tip). A tip can reach a subtree only through a `ChildRef` (a key, no `Sp`), built by
/// an intermediate; if an older stored copy of its root is still in the read cache while the
/// sweep has deleted part of it, storage-core does not recreate that root, and the subtree's new
/// nodes are written only while the intermediate holding them is alive. Writing intermediates
/// costs a little garbage per block, which the sweep reclaims.
pub fn retain_tip<T, D>(ext: &mut dyn Externalities, state_root: &[u8], state: Sp<T, D>)
where
	T: ledger_storage_ledger_8::Storable<D>,
	D: DB,
	Sp<T, D>: Send,
{
	if is_onchain(ext) {
		let block = crate::tagged_root::overlay_block_number(&mut *ext);
		// Held until `flush_storage` has written it (see `flush_holding`). Held before it is
		// persisted: a tip that cannot be held would be dropped before the flush and its wrapper
		// written without it, so the block fails instead.
		if let Err(e) = LedgerStatesExt::hold(ext, Box::new(state.clone())) {
			panic!("cannot hold the ledger tip until the flush: {e:?}");
		}
		crate::tagged_root::persist_tagged(&default_storage::<D>().arena, block, &state);
		return;
	}
	hold_offchain(ext, state_root, state);
}

/// Keep a newly produced intra-block ledger state. `state_root` must be its serialized key, taken
/// before this call.
///
/// During block execution it is *not* persisted: [`LedgerStatesExt`] keeps it addressable until
/// the end-of-block `flush_storage` has written it and releases it. The apply's input state stays
/// held too, so a FRAME storage rollback after the apply can still resolve the `StateKey` it
/// reverts to. Off-chain it is held for the rest of the execution, like every off-chain state.
pub fn retain_intermediate<T, D>(
	ext: &mut dyn Externalities,
	state_root: &[u8],
	state: Sp<T, D>,
) -> Result<(), sp_externalities::Error>
where
	T: ledger_storage_ledger_8::Storable<D>,
	D: DB,
	Sp<T, D>: Send,
{
	if is_onchain(ext) {
		return LedgerStatesExt::hold(ext, Box::new(state)).inspect_err(|e| {
			log::error!(target: LOG_TARGET, "Failed to hold intermediate ledger state: {e:?}");
		});
	}
	hold_offchain(ext, state_root, state);
	Ok(())
}

/// Hold an off-chain ledger state for the rest of the execution in [`LedgerEphemeralExt`].
/// Nothing is written to the shared storage. `state_root` must be its serialized key.
pub fn hold_offchain<T, D>(mut ext: &mut dyn Externalities, state_root: &[u8], state: Sp<T, D>)
where
	T: ledger_storage_ledger_8::Storable<D>,
	D: DB,
	Sp<T, D>: Send,
{
	if ext.extension::<LedgerEphemeralExt>().is_none()
		&& ext.register_extension(LedgerEphemeralExt::default()).is_err()
	{
		log::warn!(target: LOG_TARGET, "No extension support; ledger state dropped after this call");
		return;
	}
	if let Some(held) = ext.extension::<LedgerEphemeralExt>() {
		held.hold(state_root.to_vec(), Box::new(state));
	}
}
