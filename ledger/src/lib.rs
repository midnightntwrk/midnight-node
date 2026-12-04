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

//! The Ledger crate provides host functions for the Node runtime.
//!
//! One module per ledger generation ([`ledger_8`], [`ledger_9`], [`ledger_10`]), each a
//! self-contained copy bound to its own ledger crates. The directories
//! deliberately duplicate each other: `diff -r src/ledger_9 src/ledger_10` shows
//! exactly where the generations diverge, and an edit to one cannot leak into
//! the other. Genuinely version-independent code lives in [`boundary`] (the
//! SCALE types crossing the runtime/client interface) and is compiled once.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "std")]
pub mod json;

#[cfg(feature = "std")]
mod utils;

#[cfg(feature = "std")]
pub mod ephemeral;

#[cfg(all(feature = "std", feature = "suite-storage"))]
pub mod suite_storage;

pub mod host_api;

#[cfg(feature = "std")]
pub mod gc;

#[cfg(feature = "std")]
pub mod tagged_root;

#[cfg(feature = "std")]
pub mod read_guard;

pub mod ledger_10;
pub mod ledger_8;
pub mod ledger_9;

pub use ledger_10 as latest;

#[cfg(feature = "std")]
/// Drops all versioned default ledger storages.
///
/// Intended to be called from the embedding application shutdown path (for
/// example after Tokio/node shutdown completes) to ensure DB-backed storage is
/// released deterministically.
pub fn drop_all_default_storage() {
	ledger_8::storage::drop_default_storage_if_exists();
	ledger_9::storage::drop_default_storage_if_exists();
	ledger_10::storage::drop_default_storage_if_exists();
	gc::clear_ledger_db();
}

/// Parse the `vNN` from a `ledger-state[vNN]` tag embedded in a tagged blob (a `StateKey` or a
/// genesis_state). Used to dispatch warp serialize/import (and genesis-init) to the ledger module
/// whose `LedgerState` serialization matches: **v13 → `ledger_8`, v16/v17/v18 → `ledger_9`, v19 → `ledger_10`**.
/// A warp-syncing node can target a chain governed by an *older* ledger version than this build's
/// latest (e.g. a real devnet whose arena is still v13), so the version is read from the data, not
/// assumed to be the tip's.
#[cfg(feature = "std")]
pub fn ledger_state_tag_version(tagged: &[u8]) -> Option<u32> {
	const NEEDLE: &[u8] = b"ledger-state[v";
	let start = tagged.windows(NEEDLE.len()).position(|w| w == NEEDLE)? + NEEDLE.len();
	let rest = &tagged[start..];
	let end = rest.iter().position(|&b| b == b']')?;
	core::str::from_utf8(&rest[..end]).ok()?.parse().ok()
}

/// Expand to the call of a `Bridge` arena method on the given ledger version module
/// (`ledger_8`/`ledger_9`/`ledger_10`) against the node's ParityDb instantiation: the ledger columns appended
/// after Substrate's in the shared parity-db instance.
#[cfg(feature = "std")]
macro_rules! bridge_arena_call {
	($ver:ident, $method:ident ( $($arg:expr),* )) => {{
		type Db = $ver::ledger_storage_local::db::ParityDb<
			storage_sha2::Sha256,
			$ver::ledger_storage_local::db::paritydb::OwnedDb,
			{ midnight_primitives_ledger::LedgerStorageExt::COLUMN_OFFSET },
		>;
		$ver::Bridge::<$ver::TransactionSignature, Db>::$method( $($arg),* )
	}};
}

/// As [`bridge_arena_call!`], but through the ephemeral storage: it reads the shared storage
/// and keeps its `Sp`s in its own arena (see [`ephemeral::ensure_storage_for_node_read`]).
#[cfg(feature = "std")]
macro_rules! bridge_read_call {
	($ver:ident, $method:ident ( $($arg:expr),* )) => {{
		type Db = $ver::ledger_storage_local::db::ParityDb<
			storage_sha2::Sha256,
			$ver::ledger_storage_local::db::paritydb::OwnedDb,
			{ midnight_primitives_ledger::LedgerStorageExt::COLUMN_OFFSET },
		>;
		crate::ephemeral::ensure_storage_for_node_read::<Db>();
		$ver::Bridge::<$ver::TransactionSignature, crate::ephemeral::EphemeralDb<Db>>::$method(
			$($arg),*
		)
	}};
}

/// The arena key `state_key` points to, dispatched on its `ledger-state[vNN]` tag.
#[cfg(feature = "std")]
pub(crate) fn state_arena_key(
	state_key: &[u8],
) -> Result<ledger_storage_ledger_8::arena::ArenaKey<storage_sha2::Sha256>, String> {
	match ledger_state_tag_version(state_key) {
		Some(19) => {
			bridge_arena_call!(ledger_10, state_arena_key(state_key)).map_err(|e| format!("{e:?}"))
		},
		Some(16..=18) => {
			bridge_arena_call!(ledger_9, state_arena_key(state_key)).map_err(|e| format!("{e:?}"))
		},
		Some(13) => {
			bridge_arena_call!(ledger_8, state_arena_key(state_key)).map_err(|e| format!("{e:?}"))
		},
		other => Err(format!("unsupported ledger-state version {other:?} in StateKey")),
	}
}

/// Check that node code may read the ledger state at `state_key` as the state of the block at
/// `height`: it is retained on disk as that block's state ([`gc::state_retained`]). Run inside
/// [`read_guard::guard_arena_read`]: a database error panics.
#[cfg(feature = "std")]
fn check_readable(state_key: &[u8], height: u32) -> Result<(), String> {
	let key = state_arena_key(state_key)?;
	if gc::state_retained(&key, height) {
		Ok(())
	} else {
		Err(format!(
			"the ledger state of block #{height} is not retained (released by \
			 --ledger-state-pruning, or not that block's state)"
		))
	}
}

/// Whether node code may read the ledger state at `state_key` of the block at `height` (warp
/// ledger-sync's recovery monitor). Root-count reads only.
#[cfg(feature = "std")]
pub fn ledger_state_available(state_key: &[u8], height: u32) -> bool {
	read_guard::guard_arena_read("ledger_state_available", state_key, || {
		check_readable(state_key, height)
	})
	.is_ok_and(|checked| checked.is_ok())
}

/// Serialize the ledger arena snapshot at `state_key`, the state of the block at `height`, into
/// the canonical, `Ledger`-rooted warp transfer blob (trustless warp ledger-sync, server side).
///
/// Dispatches to the ledger module matching the `StateKey`'s `ledger-state[vNN]` tag (see
/// [`ledger_state_tag_version`]), so a warp node can serve an arena governed by an older ledger
/// version. Refused unless the state is retained as that block's ([`check_readable`]); read
/// through the ephemeral storage, and a read that still hits a missing node (its block released
/// while it ran) is returned as an error ([`read_guard`]).
#[cfg(feature = "std")]
pub fn serialize_ledger_snapshot(state_key: &[u8], height: u32) -> Result<Vec<u8>, String> {
	read_guard::guard_arena_read("serialize_ledger_snapshot", state_key, || {
		check_readable(state_key, height)?;
		match ledger_state_tag_version(state_key) {
			Some(19) => bridge_read_call!(ledger_10, serialize_ledger_snapshot(state_key))
				.map_err(|e| format!("{e:?}")),
			Some(16..=18) => bridge_read_call!(ledger_9, serialize_ledger_snapshot(state_key))
				.map_err(|e| format!("{e:?}")),
			Some(13) => bridge_read_call!(ledger_8, serialize_ledger_snapshot(state_key))
				.map_err(|e| format!("{e:?}")),
			other => Err(format!("unsupported ledger-state version {other:?} in StateKey")),
		}
	})
	.unwrap_or_else(Err)
}

/// O(1) collection sizes held at the `LedgerState` root (`midnight_ledgerStats`) of the block at
/// `height`, read off trie-root annotations. Checked and read as in
/// [`serialize_ledger_snapshot`].
#[cfg(feature = "std")]
pub fn ledger_stats(state_key: &[u8], height: u32) -> Result<types::LedgerStats, String> {
	read_guard::guard_arena_read("ledger_stats", state_key, || {
		check_readable(state_key, height)?;
		match ledger_state_tag_version(state_key) {
			Some(19) => {
				bridge_read_call!(ledger_10, ledger_stats(state_key)).map_err(|e| format!("{e:?}"))
			},
			Some(16..=18) => {
				bridge_read_call!(ledger_9, ledger_stats(state_key)).map_err(|e| format!("{e:?}"))
			},
			Some(13) => {
				bridge_read_call!(ledger_8, ledger_stats(state_key)).map_err(|e| format!("{e:?}"))
			},
			other => Err(format!("unsupported ledger-state version {other:?} in StateKey")),
		}
	})
	.unwrap_or_else(Err)
}

/// Whether every node `state_key` points to is stored, retained or not (node code uses
/// [`ledger_state_available`]). `false` for an undecodable key.
#[cfg(all(feature = "std", feature = "test-utils"))]
pub fn has_ledger_state(state_key: &[u8]) -> bool {
	state_arena_key(state_key).is_ok_and(|key| gc::root_in_storage::<gc::Db>(&key))
}

/// Whether the `Ledger` at `state_key` has zero `block_fullness`. The version dispatch works
/// as in [`ledger_stats`].
#[cfg(all(feature = "std", feature = "test-utils"))]
pub fn is_block_start(state_key: &[u8]) -> Result<bool, String> {
	match ledger_state_tag_version(state_key) {
		Some(19) => {
			bridge_arena_call!(ledger_10, is_block_start(state_key)).map_err(|e| format!("{e:?}"))
		},
		Some(16..=18) => {
			bridge_arena_call!(ledger_9, is_block_start(state_key)).map_err(|e| format!("{e:?}"))
		},
		Some(13) => {
			bridge_arena_call!(ledger_8, is_block_start(state_key)).map_err(|e| format!("{e:?}"))
		},
		other => Err(format!("unsupported ledger-state version {other:?} in StateKey")),
	}
}

/// The `StateKey` an external consumer derives for the ledger state at `state_key`: the tagged
/// arena key of `Ledger { state, block_fullness: 0 }`. Dispatches as in [`ledger_stats`].
#[cfg(all(feature = "std", feature = "test-utils"))]
pub fn block_start_state_key(state_key: &[u8]) -> Result<Vec<u8>, String> {
	match ledger_state_tag_version(state_key) {
		Some(19) => bridge_arena_call!(ledger_10, block_start_state_key(state_key))
			.map_err(|e| format!("{e:?}")),
		Some(16..=18) => bridge_arena_call!(ledger_9, block_start_state_key(state_key))
			.map_err(|e| format!("{e:?}")),
		Some(13) => bridge_arena_call!(ledger_8, block_start_state_key(state_key))
			.map_err(|e| format!("{e:?}")),
		other => Err(format!("unsupported ledger-state version {other:?} in StateKey")),
	}
}

/// Failure modes of [`import_verified_ledger_snapshot`]. All are non-fatal to the chain: the caller
/// discards the data, reports the peer, and retries from another.
#[cfg(feature = "std")]
#[derive(Debug)]
pub enum SnapshotImportError {
	/// The on-chain `StateKey` bytes failed to decode to a `TypedArenaKey<Ledger>` (the inner
	/// `LedgerApiError` is version-specific, so it is rendered to a string here).
	StateKeyDecode(String),
	/// The transferred blob failed the arena's native (multi-pass, untrusted-safe) deserialization
	/// — malformed, truncated, or internally inconsistent node graph.
	Deserialize(std::io::Error),
	/// The blob deserialized cleanly but its recomputed root key does **not** equal the on-chain
	/// `StateKey`: the peer served a different (or tampered) ledger. **Never persisted.**
	RootMismatch,
	/// The import panicked inside the storage crates (see [`read_guard`]). Everything up to the
	/// root check only allocates, so a panic there leaves no part of the snapshot rooted.
	Panicked(String),
}

#[cfg(feature = "std")]
impl core::fmt::Display for SnapshotImportError {
	fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
		match self {
			SnapshotImportError::StateKeyDecode(e) => {
				write!(f, "failed to decode on-chain StateKey: {e}")
			},
			SnapshotImportError::Deserialize(e) => {
				write!(f, "failed to deserialize ledger snapshot: {e}")
			},
			SnapshotImportError::RootMismatch => {
				write!(f, "ledger snapshot root key does not match on-chain StateKey")
			},
			SnapshotImportError::Panicked(e) => write!(f, "ledger snapshot import: {e}"),
		}
	}
}

#[cfg(feature = "std")]
impl std::error::Error for SnapshotImportError {}

#[cfg(feature = "std")]
/// Verify a `Ledger`-rooted warp snapshot `blob` against the on-chain `expected_state_key` and, on
/// success, persist it into the already-open arena backend so `get_lazy(StateKey)` resolves (warp
/// ledger-sync verification + import). Dispatch on the `StateKey`'s `ledger-state[vNN]` tag picks
/// the ledger module, as in [`serialize_ledger_snapshot`].
///
/// `block_number` is the number of the snapshot's block; it tags the tagged-root wrapper the
/// imported state is persisted under.
///
/// The caller must hold the authoring/import gate (the arena is single-writer).
pub fn import_verified_ledger_snapshot(
	blob: &[u8],
	expected_state_key: &[u8],
	block_number: u32,
) -> Result<(), SnapshotImportError> {
	// Dispatch on the `StateKey`'s ledger-state version (the underlying method returns the shared
	// `SnapshotImportError` for every version). The blob comes from a peer: a panic in the
	// storage crates is an import error, not a process exit.
	read_guard::guard_arena_read("import_verified_ledger_snapshot", expected_state_key, || {
		match ledger_state_tag_version(expected_state_key) {
			Some(19) => bridge_arena_call!(
				ledger_10,
				import_verified_ledger_snapshot(blob, expected_state_key, block_number)
			),
			Some(16..=18) => bridge_arena_call!(
				ledger_9,
				import_verified_ledger_snapshot(blob, expected_state_key, block_number)
			),
			Some(13) => bridge_arena_call!(
				ledger_8,
				import_verified_ledger_snapshot(blob, expected_state_key, block_number)
			),
			other => Err(SnapshotImportError::StateKeyDecode(format!(
				"unsupported ledger-state version {other:?} in StateKey"
			))),
		}
	})
	.unwrap_or_else(|panic| Err(SnapshotImportError::Panicked(panic)))
}

/// Register the ledger arena on the ledger columns of `db_instance` (starting at `COLUMN_OFFSET`)
/// and seed it from a genesis `LedgerState` blob, using the deserializer that matches the blob's
/// `ledger-state[vN]` header tag.
///
/// A node may boot on a chain-spec produced by an older runtime — a ledger-8
/// (`ledger-state[v13]`) or ledger-9 (`ledger-state[v18]`) genesis that only reaches the
/// latest format later, via the runtime migrations. Seeding must therefore match the
/// genesis version (the genesis block runs under the old WASM and expects the old-format
/// arena root), not the latest. Every generation shares one `storage-core` arena, so an
/// arena seeded by an older one is exactly what the post-migration runtime reads.
/// Unrecognized tags fall back to the latest version (`ledger_10`).
#[cfg(feature = "std")]
pub fn init_ledger_storage<const COLUMN_OFFSET: u8>(
	db_instance: midnight_storage_core::db::paritydb::OwnedDb,
	genesis_state: &[u8],
	cache_size: usize,
) -> alloc::vec::Vec<u8> {
	use midnight_storage_core::db::paritydb::OwnedDb;
	type Db<const C: u8> = ledger_storage_ledger_8::db::ParityDb<storage_sha2::Sha256, OwnedDb, C>;

	let created =
		ledger_storage_ledger_8::storage::try_get_default_storage::<Db<COLUMN_OFFSET>>().is_none();
	if created && COLUMN_OFFSET == midnight_primitives_ledger::LedgerStorageExt::COLUMN_OFFSET {
		gc::set_ledger_db(db_instance.0.clone());
	}
	if ledger_8::storage::genesis_matches_this_version(genesis_state) {
		ledger_8::storage::init_storage_paritydb::<OwnedDb, COLUMN_OFFSET>(
			db_instance,
			genesis_state,
			cache_size,
		)
	} else if ledger_9::storage::genesis_matches_this_version(genesis_state) {
		ledger_9::storage::init_storage_paritydb::<OwnedDb, COLUMN_OFFSET>(
			db_instance,
			genesis_state,
			cache_size,
		)
	} else {
		ledger_10::storage::init_storage_paritydb::<OwnedDb, COLUMN_OFFSET>(
			db_instance,
			genesis_state,
			cache_size,
		)
	}
}

/// Open a throwaway parity-db at `dir` with the node's column layout (Substrate's columns followed
/// by the ledger's) and seed the arena from `genesis_state` as [`init_ledger_storage`] does.
///
/// For tests and benchmarks that need an arena without a node: the ledger columns get the same
/// storage-core options the node gives a new database, so the registered storage is the exact
/// instantiation the host functions dispatch to.
#[cfg(feature = "std")]
pub fn init_ledger_storage_standalone<P: AsRef<std::path::Path>>(
	dir: P,
	genesis_state: &[u8],
	cache_size: usize,
) -> alloc::vec::Vec<u8> {
	use midnight_primitives_ledger::LedgerStorageExt;
	use midnight_storage_core::db::paritydb::{
		NUM_COLUMNS as NUM_COLUMNS_LEDGER, OwnedDb, set_init_options,
	};

	let dir = dir.as_ref();
	std::fs::create_dir_all(dir)
		.unwrap_or_else(|e| panic!("failed to create dir {}: {e}", dir.display()));
	let mut options =
		parity_db::Options::with_columns(dir, LedgerStorageExt::COLUMN_OFFSET + NUM_COLUMNS_LEDGER);
	set_init_options(&mut options, LedgerStorageExt::COLUMN_OFFSET, true);
	let db = parity_db::Db::open_or_create(&options)
		.unwrap_or_else(|e| panic!("failed to open parity-db at {}: {e}", dir.display()));
	init_ledger_storage::<{ LedgerStorageExt::COLUMN_OFFSET }>(
		OwnedDb(std::sync::Arc::new(db)),
		genesis_state,
		cache_size,
	)
}

/// Returns true if `state_key` is a ledger-8 arena root, i.e. a tagged-serialized
/// `TypedArenaKey<ledger_8::api::Ledger<_>, _>`.
#[cfg(feature = "std")]
pub(crate) fn is_ledger_8_state_key(state_key: &[u8]) -> bool {
	use ledger_storage_ledger_8::{DefaultDB, arena::TypedArenaKey, db::DB};
	use midnight_serialize::Tagged;

	type Ledger8Root = TypedArenaKey<ledger_8::api::Ledger<DefaultDB>, <DefaultDB as DB>::Hasher>;

	let expected = <Ledger8Root as Tagged>::tag();
	match midnight_serialize::peek_tag(&mut std::io::Cursor::new(state_key)) {
		Ok(tag) => tag.as_str() == expected.as_ref(),
		Err(_) => false,
	}
}

mod boundary;

pub mod types {
	pub use super::boundary::types::*;

	pub use super::host_api::ledger_10::ledger_10_bridge as active_ledger_bridge;
	pub use super::latest::types as active_version;
}

#[cfg(test)]
mod tests {
	use frame_support::assert_ok;
	use ledger_storage_ledger_8::{
		Storage,
		db::ParityDb,
		storage::{set_default_storage, try_get_default_storage, unsafe_drop_default_storage},
	};
	use std::path::PathBuf;

	#[test]
	fn set_and_drop_default_storage() {
		let mut db_path: PathBuf = std::env::temp_dir();
		db_path.push("node/chain");

		{
			// Set default storage
			let res = set_default_storage(|| {
				std::fs::create_dir_all(&db_path).unwrap_or_else(|err| {
					panic!("Failed to create dir {}, err {}", db_path.display(), err)
				});

				let db = ParityDb::<storage_sha2::Sha256>::open(&db_path);

				Storage::new(0, db)
			});

			assert_ok!(res);
		}

		// Drop default storage
		unsafe_drop_default_storage::<ParityDb>();
		assert!(try_get_default_storage::<ParityDb>().is_none());
	}

	/// Ledger-state versions whose `StateKey` contract is pinned by tests: zero end-of-block
	/// `block_fullness` and a golden block-0 `StateKey` shared with midnight-indexer.
	const STATE_KEY_CONTRACT_VERSIONS: &[u32] = &[13, 18, 19];

	/// midnight-indexer validates every block by recomputing `StateKey`, so a new ledger-state
	/// version must not become `latest` without that contract pinned for it.
	#[test]
	fn latest_ledger_state_version_has_its_state_key_contract_pinned() {
		use crate::latest::{
			ledger_storage_local::DefaultDB, mn_ledger_local::structure::LedgerState,
		};
		use midnight_serialize::Tagged;

		let tag = <LedgerState<DefaultDB> as Tagged>::tag();
		let version = super::ledger_state_tag_version(tag.as_bytes())
			.expect("ledger-state tag carries a version");
		assert!(
			STATE_KEY_CONTRACT_VERSIONS.contains(&version),
			"ledger-state[v{version}] has no pinned StateKey contract: add a golden block-0 StateKey \
			 test (like `ledger_10::storage::tests`), the end-of-block fullness tests and the \
			 `is_block_start`/`block_start_state_key` dispatch arms, add the same vector to \
			 midnight-indexer's `node_state_key_matches_node_at_genesis`, then list v{version} here"
		);
	}

	/// `is_ledger_8_state_key` is what the ledger-9 host API dispatches on to read the
	/// `set_code` block of the 8->9 hardfork, whose `StateKey` is one version behind
	/// its `:code` (GH #1959). It has to tell a ledger-8 arena root from a ledger-9
	/// one from the header tag alone.
	#[test]
	fn ledger_8_state_key_tag_is_recognised() {
		use ledger_storage_ledger_8::DefaultDB;
		use midnight_serialize::{GLOBAL_TAG, Tagged};

		// A `StateKey` is `tagged_serialize(&Sp<Ledger<D>, D>::as_typed_key())`, and
		// `TypedArenaKey`'s tag wraps its referent's — which for `Ledger` is just
		// `LedgerState`'s. Only the header matters here; `peek_tag` never reads the body.
		fn header<T: Tagged>() -> Vec<u8> {
			format!("{GLOBAL_TAG}storage-key({}):", T::tag()).into_bytes()
		}
		let v8 = header::<mn_ledger_8::structure::LedgerState<DefaultDB>>();
		let v9 = header::<mn_ledger_9::structure::LedgerState<DefaultDB>>();
		assert_ne!(v8, v9, "v8 and v9 ledger states must not share a tag");

		assert!(super::is_ledger_8_state_key(&v8));
		assert!(!super::is_ledger_8_state_key(&v9));

		// An unset `StateKey`, or anything else untagged, is not a ledger-8 root: the
		// host API must take its ordinary ledger-9 path rather than guess.
		assert!(!super::is_ledger_8_state_key(&[]));
		assert!(!super::is_ledger_8_state_key(b"not-tagged-at-all"));
	}
}
