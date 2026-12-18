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

//! Per-wallet state caching with deduplicated ledger snapshots.
//!
//! Ledger snapshots are stored once per block height, while individual
//! wallet state is cached per seed. Ledger snapshots unused by any wallets are eventually gced.

use midnight_ledger_unsafe_helpers::{
	BlockContext, DefaultDB, DustFrontierRaw, DustLocalState, HashOutput, LedgerContext,
	LedgerState, Sp, Timestamp, UnshieldedSignatureScheme, UnshieldedUtxoRaw, Wallet, WalletSeed,
	WalletState, deserialize_untagged, fork::fork_aware_context::watch_only_ecdsa_wallet_8,
	ledger_8, ledger_9, serialize_untagged,
};
use midnight_node_ledger_helpers::fork::raw_block_data::LedgerVersion;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subxt::utils::H256;

/// On-disk format version for a [`CachedWalletState`] value. Bump when the header/value layout
/// changes so older entries are detected as a miss and evicted rather than silently misread.
///
/// v1 (pre-ECDSA): 8-byte LE `block_height` header, no version byte, seed-only cache key.
/// v2: 1-byte version prefix + 8-byte LE `block_height`, and the cache key folds in the
///     unshielded signature scheme (see [`wallet_cache_key`]).
/// v3: paired with version-tagged ledger snapshots (see [`SNAPSHOT_FORMAT_VERSION`]); bumped so
///     wallet entries written against untagged (implicitly ledger-9) snapshots miss cleanly.
/// v4: carries the indexer path's stream cursors (see [`indexer_wallet_cache_key`]), which changes
///     the postcard body layout. Costs existing replay caches one re-replay.
/// v5: reserved for the indexer UTXOs' `registeredForDustGeneration` flag.
/// v6: adds the indexer path's DUST fast-sync frontier ([`CachedWalletState::dust_frontier`]).
/// v7: each indexer-path unshielded UTXO also carries its `registeredForDustGeneration` flag.
pub const WALLET_CACHE_FORMAT_VERSION: u8 = 7;

/// On-disk format version for a [`LedgerSnapshot`] value, prefixed before the
/// zstd-compressed postcard body.
///
/// v2 (first versioned format): 1-byte prefix + `ledger_version` field. Untagged v1 values
/// (raw zstd, implicitly ledger 9) start with the zstd magic byte and are detected as a miss.
pub const SNAPSHOT_FORMAT_VERSION: u8 = 2;

/// Byte identifying the unshielded signature scheme in the cache key, so the same seed maps to
/// distinct entries for Schnorr vs ECDSA (they resolve to different NIGHT — and therefore
/// different dust — identities).
fn scheme_discriminant(scheme: UnshieldedSignatureScheme) -> u8 {
	match scheme {
		UnshieldedSignatureScheme::Schnorr => 0,
		UnshieldedSignatureScheme::Ecdsa => 1,
	}
}

/// Serializable representation of BlockContext.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SerializableBlockContext {
	pub tblock_secs: u64,
	pub tblock_err: u32,
	#[serde(with = "serde_bytes")]
	pub parent_block_hash: [u8; 32],
	pub last_block_time: u64,
}

impl From<&BlockContext> for SerializableBlockContext {
	fn from(ctx: &BlockContext) -> Self {
		Self {
			tblock_secs: ctx.tblock.to_secs(),
			tblock_err: ctx.tblock_err,
			parent_block_hash: ctx.parent_block_hash.0,
			last_block_time: ctx.last_block_time.to_secs(),
		}
	}
}

/// Stored once per (chain_id, block_height) pair, referenced by multiple
/// `CachedWalletState` entries.
///
/// `block_height` is the storage key and is skipped during serialization;
/// it must be supplied to `from_value_bytes` to reconstruct the struct.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LedgerSnapshot {
	#[serde(skip)]
	pub block_height: u64,
	/// Which ledger generation serialized `ledger_state_bytes`.
	pub ledger_version: LedgerVersion,
	#[serde(with = "serde_bytes")]
	pub ledger_state_bytes: Vec<u8>,
	pub latest_block_context: SerializableBlockContext,
	#[serde(with = "serde_bytes")]
	pub state_root: [u8; 32],
}

/// Per-wallet cached state, keyed by (chain_id, seed_hash).
///
/// Each entry references a ledger snapshot at `block_height`. Stale wallets
/// (cached at a lower height than the current tip) are caught up by loading
/// their ledger snapshot and replaying blocks from there.
///
/// `seed_hash` is the storage key and is skipped during serialization;
/// it must be supplied to `from_value_bytes` to reconstruct the struct.
///
/// The trailing fields are written only by the indexer path, which resumes three independent
/// stream cursors instead of replaying blocks, and are zero/empty on replay entries. The two kinds
/// live in disjoint key namespaces (see [`indexer_wallet_cache_key`]) — which is what makes it
/// safe that `dust_local_state_bytes` means *post*-TTL on a replay entry and *pre*-TTL on an
/// indexer one.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CachedWalletState {
	#[serde(skip)]
	pub seed_hash: H256,
	pub block_height: u64,
	/// Indexer path: also the shielded resume cursor, via its `WalletState::first_free`. Empty
	/// when a drain ended merkle-misaligned and the shielded half was therefore not cached.
	#[serde(with = "serde_bytes")]
	pub shielded_state_bytes: Vec<u8>,
	#[serde(with = "serde_opt_bytes")]
	pub dust_local_state_bytes: Option<Vec<u8>>,
	/// Indexer path only: reconciled UTXO set.
	pub unshielded_utxos: Vec<UnshieldedUtxoRaw>,
	/// Indexer path only: highest applied `transactionId` / dust ledger-event `id`.
	pub unshielded_tx_id: u64,
	pub dust_event_id: u64,
	/// Indexer path only: where the last DUST fast sync left each spend chain.
	pub dust_frontier: Option<DustFrontierRaw>,
}

// =============================================================================
// Cache helper functions
// =============================================================================

/// Error type for cache serialization/deserialization.
#[derive(Debug, thiserror::Error)]
pub enum CacheError {
	#[error("Failed to serialize ledger state: {0}")]
	SerializeLedgerState(String),
	#[error("Failed to deserialize ledger state: {0}")]
	DeserializeLedgerState(String),
	#[error("Failed to serialize wallet state: {0}")]
	SerializeWalletState(String),
	#[error("Failed to deserialize wallet state: {0}")]
	DeserializeWalletState(String),
	#[error("State root mismatch: cached data may be corrupted")]
	StateRootMismatch,
	#[error("Compression error: {0}")]
	Compression(String),
	#[error("Failed to acquire lock: {0}")]
	LockPoisoned(String),
}

/// Serialize a LedgerState to bytes using mn_ledger_serialize.
fn serialize_ledger_state(state: &LedgerState<DefaultDB>) -> Result<Vec<u8>, CacheError> {
	serialize_ledger_state_fast(state).map_err(|e| CacheError::SerializeLedgerState(e.to_string()))
}

/// Single-pass tagged serialization of `LedgerState`.
///
/// The default `Serializable` impl (generated by the `Storable` derive macro) calls
/// `serialize_to_node_list()` twice: once for `serialized_size` and once for `serialize`.
/// Each call performs a full topological sort of the storage DAG (millions of nodes on a real
/// chain), making it very slow (~20s on ~2.6M nodes).
///
/// This function calls `serialize_to_node_list()` once and writes the result directly,
/// producing byte-identical output.
pub fn serialize_ledger_state_fast(
	state: &LedgerState<DefaultDB>,
) -> Result<Vec<u8>, std::io::Error> {
	use midnight_ledger_unsafe_helpers::mn_ledger_serialize::{GLOBAL_TAG, Serializable, Tagged};

	let sp = Sp::new(state.clone());
	let nodes = sp.serialize_to_node_list();

	let tag_prefix = format!("{}{}:", GLOBAL_TAG, LedgerState::<DefaultDB>::tag());
	let size = tag_prefix.len() + nodes.serialized_size();
	let mut bytes = Vec::with_capacity(size);
	bytes.extend_from_slice(tag_prefix.as_bytes());
	nodes.serialize(&mut bytes)?;
	Ok(bytes)
}

/// Ledger-8 twin of [`serialize_ledger_state_fast`] (`Sp`/node-list machinery
/// is the shared `midnight-storage-core`).
pub fn serialize_ledger_state_fast_8(
	state: &ledger_8::LedgerState<ledger_8::DefaultDB>,
) -> Result<Vec<u8>, std::io::Error> {
	use midnight_ledger_unsafe_helpers::mn_ledger_serialize::{GLOBAL_TAG, Serializable, Tagged};

	let sp = ledger_8::Sp::new(state.clone());
	let nodes = sp.serialize_to_node_list();

	let tag_prefix =
		format!("{}{}:", GLOBAL_TAG, ledger_8::LedgerState::<ledger_8::DefaultDB>::tag());
	let size = tag_prefix.len() + nodes.serialized_size();
	let mut bytes = Vec::with_capacity(size);
	bytes.extend_from_slice(tag_prefix.as_bytes());
	nodes.serialize(&mut bytes)?;
	Ok(bytes)
}

/// Cache key for a wallet, folding in both the format version and the unshielded signature
/// scheme. Schnorr and ECDSA identities for one seed occupy distinct entries, and because the
/// scheme byte is always mixed in, every pre-ECDSA (scheme-less) entry hashes differently and is
/// therefore unreachable — old caches are transparently invalidated.
pub fn wallet_cache_key(seed: &WalletSeed, scheme: UnshieldedSignatureScheme) -> H256 {
	let mut hasher = Sha256::new();
	hasher.update([WALLET_CACHE_FORMAT_VERSION, scheme_discriminant(scheme)]);
	hasher.update(seed.as_bytes());
	H256::from_slice(&hasher.finalize())
}

/// Cache key for an indexer-path wallet entry.
///
/// The `indexer` domain tag keeps these disjoint from [`wallet_cache_key`]: their `block_height`
/// and cursor semantics are incompatible, and the indexer path writes no [`LedgerSnapshot`]. That
/// missing snapshot is also why the ledger generation is folded in here: the replay path gets its
/// generation check from `restore_context_from_ledger_snapshot`, and the v8→v9 hardfork rewrites
/// state, so a pre-fork cursor is meaningless afterwards. The scheme is folded in because each
/// identity has its own unshielded address.
///
/// The chain itself is the existing `chain_id` directory namespace (block 1's hash).
pub fn indexer_wallet_cache_key(
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	ledger_version: LedgerVersion,
) -> H256 {
	let mut hasher = Sha256::new();
	hasher.update(b"indexer");
	hasher.update([WALLET_CACHE_FORMAT_VERSION, scheme_discriminant(scheme), ledger_version as u8]);
	hasher.update(seed.as_bytes());
	H256::from_slice(&hasher.finalize())
}

/// Compute a state root hash from serialized ledger state bytes.
///
/// This provides integrity verification for cached state without depending
/// on ledger internals.
fn compute_state_root(ledger_state_bytes: &[u8]) -> [u8; 32] {
	let mut hasher = Sha256::new();
	hasher.update(ledger_state_bytes);
	hasher.finalize().into()
}

const ZSTD_COMPRESSION_LEVEL: i32 = 3;

impl LedgerSnapshot {
	pub fn to_value_bytes(&self) -> Result<Vec<u8>, CacheError> {
		let encoded = postcard::to_allocvec(self)
			.map_err(|e| CacheError::SerializeLedgerState(e.to_string()))?;
		let compressed = zstd::encode_all(encoded.as_slice(), ZSTD_COMPRESSION_LEVEL)
			.map_err(|e| CacheError::Compression(format!("compress: {e}")))?;
		let mut out = Vec::with_capacity(1 + compressed.len());
		out.push(SNAPSHOT_FORMAT_VERSION);
		out.extend_from_slice(&compressed);
		Ok(out)
	}

	pub fn from_value_bytes(bytes: &[u8], block_height: u64) -> Result<Self, CacheError> {
		// A missing/mismatched version byte means the value predates this format (or is
		// a future one): report it as an error so the backend treats it as a miss.
		match bytes.first() {
			Some(&SNAPSHOT_FORMAT_VERSION) => {},
			other => {
				return Err(CacheError::DeserializeLedgerState(format!(
					"unsupported ledger snapshot format version {other:?} (expected {SNAPSHOT_FORMAT_VERSION})"
				)));
			},
		}
		let decompressed = zstd::decode_all(&bytes[1..])
			.map_err(|e| CacheError::Compression(format!("decompress: {e}")))?;
		let mut snapshot: Self = postcard::from_bytes(&decompressed)
			.map_err(|e| CacheError::DeserializeLedgerState(e.to_string()))?;
		snapshot.block_height = block_height;
		Ok(snapshot)
	}
}

impl CachedWalletState {
	/// Value header: `[version: u8][block_height: u64 LE]`, followed by the postcard body.
	/// `block_height` lives after the version byte so the height helpers below read from offset 1.
	const HEADER_LEN: usize = 1 + 8;

	pub fn to_value_bytes(&self) -> Result<Vec<u8>, CacheError> {
		let postcard_bytes = postcard::to_allocvec(self)
			.map_err(|e| CacheError::SerializeWalletState(e.to_string()))?;
		let mut out = Vec::with_capacity(Self::HEADER_LEN + postcard_bytes.len());
		out.push(WALLET_CACHE_FORMAT_VERSION);
		out.extend_from_slice(&self.block_height.to_le_bytes());
		out.extend_from_slice(&postcard_bytes);
		Ok(out)
	}

	pub fn from_value_bytes(bytes: &[u8], seed_hash: H256) -> Result<Self, CacheError> {
		if bytes.len() < Self::HEADER_LEN {
			return Err(CacheError::DeserializeWalletState("data too short".into()));
		}
		// A missing/mismatched version byte means the entry predates this format (or a future
		// one): report it as an error so the backend treats it as a miss and evicts the file.
		if bytes[0] != WALLET_CACHE_FORMAT_VERSION {
			return Err(CacheError::DeserializeWalletState(format!(
				"unsupported wallet cache format version {} (expected {WALLET_CACHE_FORMAT_VERSION})",
				bytes[0]
			)));
		}
		let mut state: Self = postcard::from_bytes(&bytes[Self::HEADER_LEN..])
			.map_err(|e| CacheError::DeserializeWalletState(e.to_string()))?;
		state.seed_hash = seed_hash;
		Ok(state)
	}

	/// Build an indexer-path entry from a sync run's resume point.
	///
	/// `block_height` is the indexer tip the run synced against. It is not a resume cursor here —
	/// the three stream cursors are — but it keeps `write_wallet_if_newer`'s monotonic guard
	/// meaningful, so a slow run cannot clobber a fresher entry.
	pub fn from_sync_state(
		seed_hash: H256,
		block_height: u64,
		sync: midnight_ledger_unsafe_helpers::WalletSyncState,
	) -> Self {
		Self {
			seed_hash,
			block_height,
			shielded_state_bytes: sync.shielded_state.map(|s| s.0).unwrap_or_default(),
			dust_local_state_bytes: sync.dust_state.map(|s| s.0),
			unshielded_utxos: sync.unshielded_utxos,
			unshielded_tx_id: sync.unshielded_tx_id,
			dust_event_id: sync.dust_event_id,
			dust_frontier: sync.dust_frontier,
		}
	}

	/// Read an indexer-path entry back as a resume point. Only meaningful for an entry fetched
	/// under [`indexer_wallet_cache_key`].
	pub fn to_sync_state(&self) -> midnight_ledger_unsafe_helpers::WalletSyncState {
		midnight_ledger_unsafe_helpers::WalletSyncState {
			shielded_state: (!self.shielded_state_bytes.is_empty()).then(|| {
				midnight_ledger_unsafe_helpers::ZswapWalletStateRaw(
					self.shielded_state_bytes.clone(),
				)
			}),
			unshielded_utxos: self.unshielded_utxos.clone(),
			unshielded_tx_id: self.unshielded_tx_id,
			dust_state: self
				.dust_local_state_bytes
				.clone()
				.map(midnight_ledger_unsafe_helpers::DustLocalStateRaw),
			dust_event_id: self.dust_event_id,
			dust_frontier: self.dust_frontier.clone(),
		}
	}

	/// Extract block_height from the value header. Returns `None` if the header is too short or
	/// carries an unrecognized format version.
	pub fn block_height_from_header(data: &[u8]) -> Option<u64> {
		if *data.first()? != WALLET_CACHE_FORMAT_VERSION {
			return None;
		}
		data.get(1..Self::HEADER_LEN)?.try_into().ok().map(u64::from_le_bytes)
	}
}

pub fn create_ledger_snapshot(
	context: &LedgerContext<DefaultDB>,
	block_height: u64,
) -> Result<LedgerSnapshot, CacheError> {
	let ledger_state = context
		.ledger_state
		.lock()
		.map_err(|_| CacheError::LockPoisoned("ledger_state".to_string()))?;
	let ledger_state_bytes = serialize_ledger_state(&ledger_state)?;
	drop(ledger_state);

	let state_root = compute_state_root(&ledger_state_bytes);
	let latest_block_context = context.latest_block_context();
	let serializable_context = SerializableBlockContext::from(&latest_block_context);

	Ok(LedgerSnapshot {
		block_height,
		ledger_version: LedgerVersion::Ledger10,
		ledger_state_bytes,
		latest_block_context: serializable_context,
		state_root,
	})
}

/// Ledger-8 variant of [`create_ledger_snapshot`].
pub fn create_ledger_snapshot_8(
	context: &ledger_8::context::LedgerContext<ledger_8::DefaultDB>,
	block_height: u64,
) -> Result<LedgerSnapshot, CacheError> {
	let ledger_state = context
		.ledger_state
		.lock()
		.map_err(|_| CacheError::LockPoisoned("ledger_state".to_string()))?;
	let ledger_state_bytes = serialize_ledger_state_fast_8(&ledger_state)
		.map_err(|e| CacheError::SerializeLedgerState(e.to_string()))?;
	drop(ledger_state);

	let state_root = compute_state_root(&ledger_state_bytes);
	let ctx8 = context.latest_block_context();
	let serializable_context = SerializableBlockContext {
		tblock_secs: ctx8.tblock.to_secs(),
		tblock_err: ctx8.tblock_err,
		parent_block_hash: ctx8.parent_block_hash.0,
		last_block_time: ctx8.last_block_time.to_secs(),
	};

	Ok(LedgerSnapshot {
		block_height,
		ledger_version: LedgerVersion::Ledger8,
		ledger_state_bytes,
		latest_block_context: serializable_context,
		state_root,
	})
}

/// Ledger-8 variant of [`create_wallet_snapshot`].
pub fn create_wallet_snapshot_8(
	context: &ledger_8::context::LedgerContext<ledger_8::DefaultDB>,
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	block_height: u64,
) -> Result<CachedWalletState, CacheError> {
	let seed_8 = ledger_8::WalletSeed::try_from(seed.as_bytes())
		.map_err(|_| CacheError::SerializeWalletState("seed conversion to ledger 8".into()))?;
	let wallets = context
		.wallets
		.lock()
		.map_err(|_| CacheError::LockPoisoned("wallets".to_string()))?;
	let wallet = wallets
		.get(&seed_8)
		.ok_or_else(|| CacheError::SerializeWalletState("wallet not found in context".into()))?;

	let shielded_state_bytes = ledger_8::serialize_untagged(&wallet.shielded.state)
		.map_err(|e| CacheError::SerializeWalletState(format!("shielded state: {}", e)))?;

	let dust_local_state_bytes = wallet
		.dust
		.dust_local_state
		.as_ref()
		.map(|state| ledger_8::serialize_untagged(&**state))
		.transpose()
		.map_err(|e| CacheError::SerializeWalletState(format!("dust state: {}", e)))?;

	Ok(CachedWalletState {
		seed_hash: wallet_cache_key(seed, scheme),
		block_height,
		shielded_state_bytes,
		dust_local_state_bytes,
		..Default::default()
	})
}

/// Ledger-8 variant of [`restore_context_from_ledger_snapshot`].
pub fn restore_context_from_ledger_snapshot_8(
	snapshot: &LedgerSnapshot,
) -> Result<
	(
		ledger_8::context::LedgerContext<ledger_8::DefaultDB>,
		ledger_8::LedgerState<ledger_8::DefaultDB>,
		u64,
	),
	CacheError,
> {
	if snapshot.ledger_version != LedgerVersion::Ledger8 {
		return Err(CacheError::DeserializeLedgerState(format!(
			"snapshot is {:?}, expected Ledger8",
			snapshot.ledger_version
		)));
	}
	let computed_root = compute_state_root(&snapshot.ledger_state_bytes);
	if snapshot.state_root != computed_root {
		log::error!(
			"State root mismatch: ledger snapshot may be corrupted (height {})",
			snapshot.block_height
		);
		return Err(CacheError::StateRootMismatch);
	}

	// Both ledger generations share one `midnight-storage-core`, so the trusted
	// deserializer works for ledger-8 state too.
	let ledger_state: ledger_8::LedgerState<ledger_8::DefaultDB> =
		super::trusted_deserialize::trusted_deserialize_tagged::<
			ledger_8::LedgerState<ledger_8::DefaultDB>,
		>(&snapshot.ledger_state_bytes)
		.map_err(|e| CacheError::DeserializeLedgerState(e.to_string()))?;

	let context = ledger_8::context::LedgerContext::new("restored");
	{
		let mut state = context
			.ledger_state
			.lock()
			.map_err(|_| CacheError::LockPoisoned("ledger_state".to_string()))?;
		*state = ledger_8::Sp::new(ledger_state.clone());
	}

	let block_context = ledger_8::BlockContext {
		tblock: Timestamp::from_secs(snapshot.latest_block_context.tblock_secs),
		tblock_err: snapshot.latest_block_context.tblock_err,
		parent_block_hash: HashOutput(snapshot.latest_block_context.parent_block_hash),
		last_block_time: Timestamp::from_secs(snapshot.latest_block_context.last_block_time),
	};
	{
		let mut block_ctx = context
			.latest_block_context
			.lock()
			.map_err(|_| CacheError::LockPoisoned("latest_block_context".to_string()))?;
		*block_ctx = Some(block_context);
	}

	Ok((context, ledger_state, snapshot.block_height))
}

/// Ledger-8 variant of [`inject_wallet_from_cache`]. An `ecdsa:` seed gets a watch-only wallet
/// (see [`watch_only_ecdsa_wallet_8`]); the cached state itself does not depend on the scheme.
pub fn inject_wallet_from_cache_8(
	context: &ledger_8::context::LedgerContext<ledger_8::DefaultDB>,
	cached: &CachedWalletState,
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	ledger_state: &ledger_8::LedgerState<ledger_8::DefaultDB>,
) -> Result<(), CacheError> {
	let seed_8 = ledger_8::WalletSeed::try_from(seed.as_bytes())
		.map_err(|_| CacheError::DeserializeWalletState("seed conversion to ledger 8".into()))?;
	let mut wallet = match scheme {
		UnshieldedSignatureScheme::Schnorr => {
			ledger_8::Wallet::default(seed_8.clone(), ledger_state)
		},
		UnshieldedSignatureScheme::Ecdsa => {
			watch_only_ecdsa_wallet_8(seed, seed_8.clone(), ledger_state)
		},
	};

	if !cached.shielded_state_bytes.is_empty() {
		let shielded_state = ledger_8::deserialize_untagged::<
			ledger_8::WalletState<ledger_8::DefaultDB>,
		>(cached.shielded_state_bytes.as_slice())
		.map_err(|e| CacheError::DeserializeWalletState(format!("shielded state: {}", e)))?;
		wallet.shielded.state = shielded_state;
	}

	if let Some(ref dust_bytes) = cached.dust_local_state_bytes {
		let dust_state = ledger_8::deserialize_untagged::<
			ledger_8::DustLocalState<ledger_8::DefaultDB>,
		>(dust_bytes.as_slice())
		.map_err(|e| CacheError::DeserializeWalletState(format!("dust state: {}", e)))?;
		wallet.dust.dust_local_state = Some(ledger_8::Sp::new(dust_state));
	}

	let mut wallets = context
		.wallets
		.lock()
		.map_err(|_| CacheError::LockPoisoned("wallets".to_string()))?;
	wallets.insert(seed_8, wallet);

	Ok(())
}

pub fn create_wallet_snapshot(
	context: &LedgerContext<DefaultDB>,
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	block_height: u64,
) -> Result<CachedWalletState, CacheError> {
	let wallets = context
		.wallets
		.lock()
		.map_err(|_| CacheError::LockPoisoned("wallets".to_string()))?;
	let wallet = wallets
		.get(seed)
		.ok_or_else(|| CacheError::SerializeWalletState("wallet not found in context".into()))?;

	let shielded_state_bytes = serialize_untagged(&wallet.shielded.state)
		.map_err(|e| CacheError::SerializeWalletState(format!("shielded state: {}", e)))?;

	let dust_local_state_bytes = wallet
		.dust
		.dust_local_state
		.as_ref()
		.map(|state| serialize_untagged(&**state))
		.transpose()
		.map_err(|e| CacheError::SerializeWalletState(format!("dust state: {}", e)))?;

	Ok(CachedWalletState {
		seed_hash: wallet_cache_key(seed, scheme),
		block_height,
		shielded_state_bytes,
		dust_local_state_bytes,
		..Default::default()
	})
}

/// Restore a [`LedgerContext`] from a [`LedgerSnapshot`], with no wallets.
///
/// The caller should inject wallets via [`inject_wallet_from_cache`] after this.
/// The storage key guarantees the snapshot belongs to the correct chain.
pub fn restore_context_from_ledger_snapshot(
	snapshot: &LedgerSnapshot,
) -> Result<(LedgerContext<DefaultDB>, LedgerState<DefaultDB>, u64), CacheError> {
	if snapshot.ledger_version != LedgerVersion::Ledger10 {
		return Err(CacheError::DeserializeLedgerState(format!(
			"snapshot is {:?}, expected Ledger10",
			snapshot.ledger_version
		)));
	}
	let computed_root = compute_state_root(&snapshot.ledger_state_bytes);
	if snapshot.state_root != computed_root {
		log::error!(
			"State root mismatch: ledger snapshot may be corrupted (height {})",
			snapshot.block_height
		);
		return Err(CacheError::StateRootMismatch);
	}

	let ledger_state = super::trusted_deserialize::trusted_deserialize_tagged::<
		LedgerState<DefaultDB>,
	>(&snapshot.ledger_state_bytes)
	.map_err(|e| CacheError::DeserializeLedgerState(e.to_string()))?;

	let context = LedgerContext::new("restored");
	{
		let mut state = context
			.ledger_state
			.lock()
			.map_err(|_| CacheError::LockPoisoned("ledger_state".to_string()))?;
		*state = Sp::new(ledger_state.clone());
	}

	let block_context = BlockContext {
		tblock: Timestamp::from_secs(snapshot.latest_block_context.tblock_secs),
		tblock_err: snapshot.latest_block_context.tblock_err,
		parent_block_hash: HashOutput(snapshot.latest_block_context.parent_block_hash),
		last_block_time: Timestamp::from_secs(snapshot.latest_block_context.last_block_time),
	};
	{
		let mut block_ctx = context
			.latest_block_context
			.lock()
			.map_err(|_| CacheError::LockPoisoned("latest_block_context".to_string()))?;
		*block_ctx = Some(block_context);
	}

	Ok((context, ledger_state, snapshot.block_height))
}

/// Inject a single wallet into a [`LedgerContext`] from cached state.
///
/// Creates a default wallet from the seed + current ledger state, then
/// overwrites shielded and dust state from the cache.
/// Caller needs to make sure that the wallet block height matches the context
pub fn inject_wallet_from_cache(
	context: &LedgerContext<DefaultDB>,
	cached: &CachedWalletState,
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	ledger_state: &LedgerState<DefaultDB>,
) -> Result<(), CacheError> {
	// Rebuild with the cached scheme so the restored unshielded/dust identity matches the seed's
	// NIGHT key for that scheme (dust derives from the NIGHT identity).
	let mut wallet = Wallet::new(seed.clone(), ledger_state, scheme);

	if !cached.shielded_state_bytes.is_empty() {
		let shielded_state =
			deserialize_untagged::<WalletState<DefaultDB>>(cached.shielded_state_bytes.as_slice())
				.map_err(|e| {
					CacheError::DeserializeWalletState(format!("shielded state: {}", e))
				})?;
		wallet.shielded.state = shielded_state;
	}

	if let Some(ref dust_bytes) = cached.dust_local_state_bytes {
		let dust_state =
			deserialize_untagged::<DustLocalState<DefaultDB>>(dust_bytes.as_slice())
				.map_err(|e| CacheError::DeserializeWalletState(format!("dust state: {}", e)))?;
		wallet.dust.dust_local_state = Some(Sp::new(dust_state));
	}

	let mut wallets = context
		.wallets
		.lock()
		.map_err(|_| CacheError::LockPoisoned("wallets".to_string()))?;
	wallets.insert(seed.clone(), wallet);

	Ok(())
}

/// The same seed, as ledger 9's `WalletSeed`.
pub(crate) fn seed_9(seed: &WalletSeed) -> ledger_9::WalletSeed {
	ledger_9::WalletSeed::try_from(seed.as_bytes())
		.expect("ledger seed format should be backwards compatible")
}

pub(crate) fn scheme_9(scheme: UnshieldedSignatureScheme) -> ledger_9::UnshieldedSignatureScheme {
	match scheme {
		UnshieldedSignatureScheme::Schnorr => ledger_9::UnshieldedSignatureScheme::Schnorr,
		UnshieldedSignatureScheme::Ecdsa => ledger_9::UnshieldedSignatureScheme::Ecdsa,
	}
}

/// Ledger-9 twin of [`serialize_ledger_state_fast`].
pub fn serialize_ledger_state_fast_9(
	state: &ledger_9::LedgerState<ledger_9::DefaultDB>,
) -> Result<Vec<u8>, std::io::Error> {
	use midnight_ledger_unsafe_helpers::mn_ledger_serialize::{GLOBAL_TAG, Serializable, Tagged};

	let sp = ledger_9::Sp::new(state.clone());
	let nodes = sp.serialize_to_node_list();

	let tag_prefix =
		format!("{}{}:", GLOBAL_TAG, ledger_9::LedgerState::<ledger_9::DefaultDB>::tag());
	let size = tag_prefix.len() + nodes.serialized_size();
	let mut bytes = Vec::with_capacity(size);
	bytes.extend_from_slice(tag_prefix.as_bytes());
	nodes.serialize(&mut bytes)?;
	Ok(bytes)
}

/// Ledger-9 variant of [`create_ledger_snapshot`].
pub fn create_ledger_snapshot_9(
	context: &ledger_9::LedgerContext<ledger_9::DefaultDB>,
	block_height: u64,
) -> Result<LedgerSnapshot, CacheError> {
	let ledger_state = context
		.ledger_state
		.lock()
		.map_err(|_| CacheError::LockPoisoned("ledger_state".to_string()))?;
	let ledger_state_bytes = serialize_ledger_state_fast_9(&ledger_state)
		.map_err(|e| CacheError::SerializeLedgerState(e.to_string()))?;
	drop(ledger_state);

	let state_root = compute_state_root(&ledger_state_bytes);
	let latest_block_context = context.latest_block_context();
	let serializable_context = SerializableBlockContext {
		tblock_secs: latest_block_context.tblock.to_secs(),
		tblock_err: latest_block_context.tblock_err,
		parent_block_hash: latest_block_context.parent_block_hash.0,
		last_block_time: latest_block_context.last_block_time.to_secs(),
	};

	Ok(LedgerSnapshot {
		block_height,
		ledger_version: LedgerVersion::Ledger9,
		ledger_state_bytes,
		latest_block_context: serializable_context,
		state_root,
	})
}

/// Ledger-9 variant of [`create_wallet_snapshot`].
pub fn create_wallet_snapshot_9(
	context: &ledger_9::LedgerContext<ledger_9::DefaultDB>,
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	block_height: u64,
) -> Result<CachedWalletState, CacheError> {
	let wallets = context
		.wallets
		.lock()
		.map_err(|_| CacheError::LockPoisoned("wallets".to_string()))?;
	let wallet = wallets
		.get(&seed_9(seed))
		.ok_or_else(|| CacheError::SerializeWalletState("wallet not found in context".into()))?;

	let shielded_state_bytes = ledger_9::serialize_untagged(&wallet.shielded.state)
		.map_err(|e| CacheError::SerializeWalletState(format!("shielded state: {}", e)))?;

	let dust_local_state_bytes = wallet
		.dust
		.dust_local_state
		.as_ref()
		.map(|state| ledger_9::serialize_untagged(&**state))
		.transpose()
		.map_err(|e| CacheError::SerializeWalletState(format!("dust state: {}", e)))?;

	Ok(CachedWalletState {
		seed_hash: wallet_cache_key(seed, scheme),
		block_height,
		shielded_state_bytes,
		dust_local_state_bytes,
		..Default::default()
	})
}

/// Ledger-9 variant of [`restore_context_from_ledger_snapshot`].
pub fn restore_context_from_ledger_snapshot_9(
	snapshot: &LedgerSnapshot,
) -> Result<
	(ledger_9::LedgerContext<ledger_9::DefaultDB>, ledger_9::LedgerState<ledger_9::DefaultDB>, u64),
	CacheError,
> {
	if snapshot.ledger_version != LedgerVersion::Ledger9 {
		return Err(CacheError::DeserializeLedgerState(format!(
			"snapshot is {:?}, expected Ledger9",
			snapshot.ledger_version
		)));
	}
	let computed_root = compute_state_root(&snapshot.ledger_state_bytes);
	if snapshot.state_root != computed_root {
		log::error!(
			"State root mismatch: ledger snapshot may be corrupted (height {})",
			snapshot.block_height
		);
		return Err(CacheError::StateRootMismatch);
	}

	let ledger_state = super::trusted_deserialize::trusted_deserialize_tagged::<
		ledger_9::LedgerState<ledger_9::DefaultDB>,
	>(&snapshot.ledger_state_bytes)
	.map_err(|e| CacheError::DeserializeLedgerState(e.to_string()))?;

	let context = ledger_9::LedgerContext::new("restored");
	{
		let mut state = context
			.ledger_state
			.lock()
			.map_err(|_| CacheError::LockPoisoned("ledger_state".to_string()))?;
		*state = ledger_9::Sp::new(ledger_state.clone());
	}

	let block_context = ledger_9::BlockContext {
		tblock: ledger_9::Timestamp::from_secs(snapshot.latest_block_context.tblock_secs),
		tblock_err: snapshot.latest_block_context.tblock_err,
		parent_block_hash: ledger_9::HashOutput(snapshot.latest_block_context.parent_block_hash),
		last_block_time: ledger_9::Timestamp::from_secs(
			snapshot.latest_block_context.last_block_time,
		),
	};
	{
		let mut block_ctx = context
			.latest_block_context
			.lock()
			.map_err(|_| CacheError::LockPoisoned("latest_block_context".to_string()))?;
		*block_ctx = Some(block_context);
	}

	Ok((context, ledger_state, snapshot.block_height))
}

/// Ledger-9 variant of [`inject_wallet_from_cache`].
pub fn inject_wallet_from_cache_9(
	context: &ledger_9::LedgerContext<ledger_9::DefaultDB>,
	cached: &CachedWalletState,
	seed: &WalletSeed,
	scheme: UnshieldedSignatureScheme,
	ledger_state: &ledger_9::LedgerState<ledger_9::DefaultDB>,
) -> Result<(), CacheError> {
	// Rebuild with the cached scheme so the restored unshielded/dust identity matches the seed's
	// NIGHT key for that scheme (dust derives from the NIGHT identity).
	let mut wallet = ledger_9::Wallet::new(seed_9(seed), ledger_state, scheme_9(scheme));

	if !cached.shielded_state_bytes.is_empty() {
		let shielded_state = ledger_9::deserialize_untagged::<
			ledger_9::WalletState<ledger_9::DefaultDB>,
		>(cached.shielded_state_bytes.as_slice())
		.map_err(|e| CacheError::DeserializeWalletState(format!("shielded state: {}", e)))?;
		wallet.shielded.state = shielded_state;
	}

	if let Some(ref dust_bytes) = cached.dust_local_state_bytes {
		let dust_state = ledger_9::deserialize_untagged::<
			ledger_9::DustLocalState<ledger_9::DefaultDB>,
		>(dust_bytes.as_slice())
		.map_err(|e| CacheError::DeserializeWalletState(format!("dust state: {}", e)))?;
		wallet.dust.dust_local_state = Some(ledger_9::Sp::new(dust_state));
	}

	let mut wallets = context
		.wallets
		.lock()
		.map_err(|_| CacheError::LockPoisoned("wallets".to_string()))?;
	wallets.insert(seed_9(seed), wallet);

	Ok(())
}

mod serde_opt_bytes {
	use serde::{Deserialize, Deserializer, Serializer};

	pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
		match v {
			Some(bytes) => s.serialize_some(&serde_bytes::Bytes::new(bytes)),
			None => s.serialize_none(),
		}
	}

	pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
		Option::<serde_bytes::ByteBuf>::deserialize(d).map(|opt| opt.map(|bb| bb.into_vec()))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn snapshot_rejects_unversioned_value_bytes() {
		// v1 values were raw zstd with no version prefix; they must read as a miss.
		let legacy = zstd::encode_all(&b"legacy snapshot"[..], ZSTD_COMPRESSION_LEVEL).unwrap();
		assert!(LedgerSnapshot::from_value_bytes(&legacy, 1).is_err());
		assert!(LedgerSnapshot::from_value_bytes(&[], 1).is_err());
	}

	/// An empty state agrees with any serializer, so populate it.
	fn populated_ledger8_context() -> (
		midnight_ledger_unsafe_helpers::ledger_8::context::LedgerContext<
			midnight_ledger_unsafe_helpers::ledger_8::DefaultDB,
		>,
		WalletSeed,
	) {
		use midnight_ledger_unsafe_helpers::ledger_8 as l8;

		let seed = WalletSeed::try_from_hex_str(
			"0000000000000000000000000000000000000000000000000000000000000001",
		)
		.unwrap();
		let seed_8 = l8::WalletSeed::try_from(seed.as_bytes()).unwrap();
		let ctx = l8::context::LedgerContext::new_from_wallet_seeds("test", &[seed_8]);
		{
			let mut state = ctx.ledger_state.lock().unwrap();
			let mut populated: l8::LedgerState<l8::DefaultDB> = (**state).clone();
			populated.block_reward_pool = 1_000_000;
			populated.locked_pool = 250;
			populated.reserve_pool = 42;
			populated.treasury = populated.treasury.insert(l8::TokenType::Unshielded(l8::NIGHT), 7);
			*state = l8::Sp::new(populated);
		}
		(ctx, seed)
	}

	#[test]
	fn fast_serialize_matches_default_8() {
		let (ctx, _) = populated_ledger8_context();
		let state = ctx.ledger_state.lock().unwrap();

		let default_bytes = midnight_ledger_unsafe_helpers::ledger_8::serialize(&**state)
			.expect("serialize failed");
		let fast_bytes = serialize_ledger_state_fast_8(&state).expect("fast serialize failed");
		assert_eq!(default_bytes, fast_bytes, "ledger-8 fast serializer diverged from default");
	}

	#[test]
	fn ledger8_snapshot_roundtrip_and_version_dispatch() {
		use midnight_ledger_unsafe_helpers::ledger_8 as l8;

		let (ctx, seed) = populated_ledger8_context();
		let snapshot = create_ledger_snapshot_8(&ctx, 7).expect("snapshot failed");
		assert_eq!(snapshot.ledger_version, LedgerVersion::Ledger8);
		let wallet_snapshot =
			create_wallet_snapshot_8(&ctx, &seed, UnshieldedSignatureScheme::Schnorr, 7)
				.expect("wallet snapshot failed");

		let bytes = snapshot.to_value_bytes().expect("serialize failed");
		let decoded = LedgerSnapshot::from_value_bytes(&bytes, 7).expect("decode failed");
		assert_eq!(decoded, snapshot);

		let (restored, ledger_state, height) =
			restore_context_from_ledger_snapshot_8(&decoded).expect("restore failed");
		assert_eq!(height, 7);
		let original =
			l8::serialize(&**ctx.ledger_state.lock().unwrap()).expect("serialize failed");
		let roundtrip =
			l8::serialize(&**restored.ledger_state.lock().unwrap()).expect("serialize failed");
		assert_eq!(original, roundtrip, "ledger-8 state diverged across snapshot roundtrip");

		inject_wallet_from_cache_8(
			&restored,
			&wallet_snapshot,
			&seed,
			UnshieldedSignatureScheme::Schnorr,
			&ledger_state,
		)
		.expect("inject failed");
		let seed_8 = l8::WalletSeed::try_from(seed.as_bytes()).unwrap();
		let original_wallets = ctx.wallets.lock().unwrap();
		let restored_wallets = restored.wallets.lock().unwrap();
		let original_shielded =
			l8::serialize_untagged(&original_wallets[&seed_8].shielded.state).unwrap();
		let restored_shielded =
			l8::serialize_untagged(&restored_wallets[&seed_8].shielded.state).unwrap();
		assert_eq!(original_shielded, restored_shielded, "ledger-8 wallet state diverged");

		assert!(restore_context_from_ledger_snapshot(&decoded).is_err());
	}

	#[test]
	fn relaxed_replay_with_state_roots_matches_strict_replay() {
		use midnight_ledger_unsafe_helpers::fork::fork_aware_context::apply_block_10;

		let (source, _) = load_genesis_context(&[]);
		assert!(source.blocks.iter().all(|b| b.state_root.is_none()));
		assert!(source.blocks.iter().any(|b| !b.transactions.is_empty()));

		let strict = LedgerContext::<DefaultDB>::new(&source.network_id);
		let mut roots = Vec::new();
		for block in &source.blocks {
			apply_block_10(&strict, block);
			roots.push(strict.state_root().unwrap().expect("local root"));
		}

		let relaxed = LedgerContext::<DefaultDB>::new(&source.network_id);
		for (block, root) in source.blocks.iter().zip(&roots) {
			let mut block = block.clone();
			block.state_root = Some(root.clone());
			apply_block_10(&relaxed, &block);
		}

		let strict_bytes =
			midnight_ledger_unsafe_helpers::serialize(&**strict.ledger_state.lock().unwrap())
				.unwrap();
		let relaxed_bytes =
			midnight_ledger_unsafe_helpers::serialize(&**relaxed.ledger_state.lock().unwrap())
				.unwrap();
		assert_eq!(strict_bytes, relaxed_bytes, "relaxed replay diverged from strict replay");
	}

	#[test]
	#[should_panic(expected = "StateRootMismatch")]
	fn relaxed_replay_aborts_on_state_root_mismatch() {
		use midnight_ledger_unsafe_helpers::fork::fork_aware_context::apply_block_10;

		let (source, _) = load_genesis_context(&[]);
		let ctx = LedgerContext::<DefaultDB>::new(&source.network_id);
		let mut block = source.blocks[0].clone();
		block.state_root = Some(vec![0xAB; 32]);
		apply_block_10(&ctx, &block);
	}

	/// Correct expected keys, but one block's transactions are dropped from the local replay.
	#[test]
	#[should_panic(expected = "StateRootMismatch")]
	fn relaxed_replay_aborts_when_local_state_diverges() {
		use midnight_ledger_unsafe_helpers::fork::fork_aware_context::apply_block_10;

		let (source, _) = load_genesis_context(&[]);
		let strict = LedgerContext::<DefaultDB>::new(&source.network_id);
		let mut blocks = Vec::new();
		for block in &source.blocks {
			apply_block_10(&strict, block);
			let mut block = block.clone();
			block.state_root = Some(strict.state_root().unwrap().expect("local root"));
			blocks.push(block);
		}

		let diverging = blocks
			.iter()
			.position(|b| !b.transactions.is_empty() && b.state.is_none())
			.expect("a block with transactions and no genesis state override");
		blocks[diverging].transactions.clear();

		let ctx = LedgerContext::<DefaultDB>::new(&source.network_id);
		for block in &blocks {
			apply_block_10(&ctx, block);
		}
	}

	#[test]
	fn ledger_snapshot_byte_encoding_roundtrip() {
		let snapshot = LedgerSnapshot {
			block_height: 42,
			ledger_version: LedgerVersion::Ledger10,
			ledger_state_bytes: vec![0xAA; 1024],
			latest_block_context: SerializableBlockContext {
				tblock_secs: 1234567890,
				tblock_err: 7,
				parent_block_hash: [0xBB; 32],
				last_block_time: 9876543210,
			},
			state_root: [0xCC; 32],
		};

		let bytes = snapshot.to_value_bytes().expect("serialize failed");
		let restored = LedgerSnapshot::from_value_bytes(&bytes, 42).expect("decode failed");

		assert_eq!(restored, snapshot);
	}

	#[test]
	fn cached_wallet_byte_encoding_roundtrip() {
		let seed_hash = H256::from([2u8; 32]);

		let wallet = CachedWalletState {
			seed_hash,
			block_height: 99,
			shielded_state_bytes: vec![0xDD; 500],
			dust_local_state_bytes: Some(vec![0xEE; 200]),
			..Default::default()
		};

		let bytes = wallet.to_value_bytes().expect("serialize failed");
		let restored =
			CachedWalletState::from_value_bytes(&bytes, seed_hash).expect("decode failed");

		assert_eq!(restored, wallet);
	}

	#[test]
	fn cached_wallet_byte_encoding_no_dust() {
		let seed_hash = H256::from([2u8; 32]);

		let wallet = CachedWalletState {
			seed_hash,
			block_height: 50,
			shielded_state_bytes: vec![0xFF; 100],
			dust_local_state_bytes: None,
			..Default::default()
		};

		let bytes = wallet.to_value_bytes().expect("serialize failed");
		let restored =
			CachedWalletState::from_value_bytes(&bytes, seed_hash).expect("decode failed");

		assert_eq!(restored, wallet);
	}

	#[test]
	fn block_height_from_header_matches_full_deser() {
		for height in [0u64, 1, 42, 12345, u32::MAX as u64, u64::MAX] {
			let wallet = CachedWalletState {
				seed_hash: H256::from([0xAB; 32]),
				block_height: height,
				shielded_state_bytes: vec![0xDD; 500],
				dust_local_state_bytes: Some(vec![0xEE; 200]),
				..Default::default()
			};

			let bytes = wallet.to_value_bytes().expect("serialize failed");
			let from_full = CachedWalletState::from_value_bytes(&bytes, H256::zero())
				.ok()
				.map(|w| w.block_height);
			let from_header = CachedWalletState::block_height_from_header(&bytes);
			assert_eq!(from_header, from_full, "header extraction mismatch at height {height}");
		}

		assert_eq!(CachedWalletState::block_height_from_header(&[]), None);
		assert_eq!(CachedWalletState::block_height_from_header(&[0; 7]), None);
	}

	#[test]
	fn wallet_cache_key_distinguishes_scheme() {
		let seed = WalletSeed::try_from_hex_str(
			"0000000000000000000000000000000000000000000000000000000000000001",
		)
		.unwrap();
		let schnorr = wallet_cache_key(&seed, UnshieldedSignatureScheme::Schnorr);
		let ecdsa = wallet_cache_key(&seed, UnshieldedSignatureScheme::Ecdsa);
		assert_ne!(schnorr, ecdsa, "Schnorr and ECDSA must not share a cache key for one seed");
	}

	/// The indexer path's entries carry stream cursors and no ledger snapshot, so serving one
	/// against the replay path (or across the v8→v9 hardfork) would resume from meaningless state.
	#[test]
	fn indexer_cache_key_is_disjoint_from_replay_and_per_generation() {
		let seed = WalletSeed::try_from_hex_str(
			"0000000000000000000000000000000000000000000000000000000000000001",
		)
		.unwrap();

		let key = |scheme, version| indexer_wallet_cache_key(&seed, scheme, version);
		let v9 = key(UnshieldedSignatureScheme::Schnorr, LedgerVersion::Ledger10);
		let v8 = key(UnshieldedSignatureScheme::Schnorr, LedgerVersion::Ledger8);
		assert_ne!(v8, v9, "a v8 cursor must not be served to a v9 sync");
		assert_ne!(
			v9,
			key(UnshieldedSignatureScheme::Ecdsa, LedgerVersion::Ledger10),
			"each identity has its own unshielded address"
		);

		for scheme in [UnshieldedSignatureScheme::Schnorr, UnshieldedSignatureScheme::Ecdsa] {
			let replay = wallet_cache_key(&seed, scheme);
			assert_ne!(replay, key(scheme, LedgerVersion::Ledger8));
			assert_ne!(replay, key(scheme, LedgerVersion::Ledger10));
		}
	}

	#[test]
	fn sync_state_roundtrips_through_a_cache_entry() {
		use midnight_ledger_unsafe_helpers::{
			DustLocalStateRaw, WalletSyncState, ZswapWalletStateRaw,
		};

		let sync = WalletSyncState {
			shielded_state: Some(ZswapWalletStateRaw(vec![0x11; 64])),
			unshielded_utxos: vec![
				UnshieldedUtxoRaw {
					utxo: vec![0x22; 48],
					ctime_secs: 1_700_000_000,
					backs_dust_generation: true,
				},
				UnshieldedUtxoRaw {
					utxo: vec![0x33; 48],
					ctime_secs: 0,
					backs_dust_generation: false,
				},
			],
			unshielded_tx_id: 4321,
			dust_state: Some(DustLocalStateRaw(vec![0x44; 32])),
			dust_event_id: 9876,
			dust_frontier: Some(DustFrontierRaw {
				height: 55,
				block_hash: [0x66; 32],
				heads: vec![vec![0x77; 90], vec![0x88; 90]],
				event_cursor: Some(1234),
			}),
		};

		let entry = CachedWalletState::from_sync_state(H256::from([5u8; 32]), 77, sync.clone());
		let bytes = entry.to_value_bytes().expect("serialize");
		let decoded =
			CachedWalletState::from_value_bytes(&bytes, H256::from([5u8; 32])).expect("decode");
		assert_eq!(decoded, entry);

		let back = decoded.to_sync_state();
		assert_eq!(back.shielded_state, sync.shielded_state);
		assert_eq!(back.unshielded_utxos, sync.unshielded_utxos);
		assert_eq!(back.unshielded_tx_id, sync.unshielded_tx_id);
		assert_eq!(back.dust_state, sync.dust_state);
		assert_eq!(back.dust_event_id, sync.dust_event_id);
		assert_eq!(back.dust_frontier, sync.dust_frontier);
	}

	/// A drain that ended merkle-misaligned persists no shielded state; the next run must read that
	/// back as "no shielded resume point" rather than as an empty `WalletState` blob.
	#[test]
	fn absent_shielded_state_roundtrips_as_none() {
		use midnight_ledger_unsafe_helpers::WalletSyncState;

		let sync = WalletSyncState { dust_event_id: 3, ..Default::default() };
		let entry = CachedWalletState::from_sync_state(H256::zero(), 1, sync);
		assert!(entry.shielded_state_bytes.is_empty());
		assert!(entry.to_sync_state().shielded_state.is_none());
	}

	/// A v4 indexer entry's UTXOs lack the dust-generation flag; postcard could misread them.
	#[test]
	fn v4_wallet_value_is_a_miss() {
		let seed_hash = H256::from([8u8; 32]);
		let mut bytes = CachedWalletState { block_height: 5, ..Default::default() }
			.to_value_bytes()
			.expect("serialize");
		bytes[0] = 4;
		assert!(CachedWalletState::from_value_bytes(&bytes, seed_hash).is_err());
		assert_eq!(CachedWalletState::block_height_from_header(&bytes), None);
	}

	#[test]
	fn old_format_wallet_value_is_a_miss() {
		let seed_hash = H256::from([7u8; 32]);
		// A v1 (pre-ECDSA) value had no version byte: it began with the 8-byte LE height.
		// Simulate one whose first byte differs from the current format version.
		let mut legacy = 0u64.to_le_bytes().to_vec();
		legacy.extend_from_slice(&[0u8; 16]); // some postcard-ish trailing bytes
		assert_ne!(legacy[0], WALLET_CACHE_FORMAT_VERSION);
		assert!(
			CachedWalletState::from_value_bytes(&legacy, seed_hash).is_err(),
			"an old-format value must be reported as an error (treated as a miss)"
		);
		assert_eq!(
			CachedWalletState::block_height_from_header(&legacy),
			None,
			"the height helper must reject an unrecognized format version"
		);
	}

	#[test]
	fn current_format_wallet_value_roundtrips_and_reports_version() {
		let seed_hash = H256::from([9u8; 32]);
		let wallet = CachedWalletState {
			seed_hash,
			block_height: 123,
			shielded_state_bytes: vec![0x11; 8],
			dust_local_state_bytes: None,
			..Default::default()
		};
		let bytes = wallet.to_value_bytes().expect("serialize");
		assert_eq!(bytes[0], WALLET_CACHE_FORMAT_VERSION, "value must carry the version prefix");
		assert_eq!(CachedWalletState::block_height_from_header(&bytes), Some(123));
		assert_eq!(
			CachedWalletState::from_value_bytes(&bytes, seed_hash).unwrap().block_height,
			123
		);
	}

	fn load_genesis_context(
		wallet_seeds: &[WalletSeed],
	) -> (crate::serde_def::SourceTransactions, LedgerContext<DefaultDB>) {
		use crate::tx_generator::builder::build_fork_aware_context;

		let genesis_path =
			format!("{}/test-data/genesis/genesis_block_undeployed.mn", env!("CARGO_MANIFEST_DIR"));
		let batches =
			crate::tx_generator::source::GetTxsFromFile::load_single_or_multiple(&genesis_path)
				.expect("failed to load genesis file");
		let source =
			crate::serde_def::SourceTransactions::from_batches(batches.batches, true, None);
		let context =
			build_fork_aware_context(&source, wallet_seeds).expect("failed to build context");
		(source, context)
	}

	#[test]
	fn ledger_snapshot_roundtrip() {
		let wallet_seed = WalletSeed::try_from_hex_str(
			"0000000000000000000000000000000000000000000000000000000000000001",
		)
		.unwrap();
		let wallet_seeds = vec![wallet_seed];

		let (source, context) = load_genesis_context(&wallet_seeds);
		let total_blocks = source.blocks.len() as u64;

		let snapshot = create_ledger_snapshot(&context, total_blocks).expect("snapshot failed");
		assert_eq!(snapshot.block_height, total_blocks);

		// Restore from snapshot (no wallets)
		let (restored, _ledger_state, height) =
			restore_context_from_ledger_snapshot(&snapshot).expect("restore failed");
		assert_eq!(height, total_blocks);

		// Verify ledger state matches
		let original_bytes = {
			let state = context.ledger_state.lock().unwrap();
			midnight_ledger_unsafe_helpers::serialize(&*state).expect("serialize failed")
		};
		let restored_bytes = {
			let state = restored.ledger_state.lock().unwrap();
			midnight_ledger_unsafe_helpers::serialize(&*state).expect("serialize failed")
		};
		assert_eq!(original_bytes, restored_bytes, "ledger state bytes differ");

		// Verify no wallets in restored context
		let restored_wallets = restored.wallets.lock().unwrap();
		assert_eq!(restored_wallets.len(), 0, "restored context should have no wallets");
	}

	#[test]
	fn wallet_snapshot_roundtrip() {
		let wallet_seed = WalletSeed::try_from_hex_str(
			"0000000000000000000000000000000000000000000000000000000000000001",
		)
		.unwrap();
		let wallet_seeds = vec![wallet_seed.clone()];

		let (source, context) = load_genesis_context(&wallet_seeds);
		let total_blocks = source.blocks.len() as u64;

		// Create snapshots
		let ledger_snap = create_ledger_snapshot(&context, total_blocks).expect("snapshot failed");
		let wallet_snap = create_wallet_snapshot(
			&context,
			&wallet_seed,
			UnshieldedSignatureScheme::Schnorr,
			total_blocks,
		)
		.expect("wallet snapshot failed");

		assert_eq!(
			wallet_snap.seed_hash,
			wallet_cache_key(&wallet_seed, UnshieldedSignatureScheme::Schnorr)
		);
		assert_eq!(wallet_snap.block_height, total_blocks);

		// Restore context from ledger snapshot
		let (restored, ledger_state, _) =
			restore_context_from_ledger_snapshot(&ledger_snap).expect("restore failed");

		// Inject wallet
		inject_wallet_from_cache(
			&restored,
			&wallet_snap,
			&wallet_seed,
			UnshieldedSignatureScheme::Schnorr,
			&ledger_state,
		)
		.expect("inject failed");

		// Verify wallet state matches
		let original_wallets = context.wallets.lock().unwrap();
		let restored_wallets = restored.wallets.lock().unwrap();
		assert_eq!(original_wallets.len(), restored_wallets.len(), "wallet count mismatch");

		let orig_wallet = original_wallets.get(&wallet_seed).expect("original wallet missing");
		let rest_wallet = restored_wallets.get(&wallet_seed).expect("restored wallet missing");

		let orig_shielded =
			serialize_untagged(&orig_wallet.shielded.state).expect("serialize failed");
		let rest_shielded =
			serialize_untagged(&rest_wallet.shielded.state).expect("serialize failed");
		assert_eq!(orig_shielded, rest_shielded, "shielded state bytes differ");

		let orig_dust = orig_wallet
			.dust
			.dust_local_state
			.as_ref()
			.map(|s| serialize_untagged(&**s).expect("serialize failed"));
		let rest_dust = rest_wallet
			.dust
			.dust_local_state
			.as_ref()
			.map(|s| serialize_untagged(&**s).expect("serialize failed"));
		assert_eq!(orig_dust, rest_dust, "dust local state bytes differ");
	}

	/// Verifies ledger snapshot + wallet injection + incremental replay matches full replay.
	#[test]
	fn cache_restore_then_incremental_replay() {
		use crate::tx_generator::builder::build_fork_aware_context;
		use midnight_ledger_unsafe_helpers::fork::fork_aware_context::ForkAwareLedgerContext;

		let wallet_seed = WalletSeed::try_from_hex_str(
			"0000000000000000000000000000000000000000000000000000000000000001",
		)
		.unwrap();
		let wallet_seeds = vec![wallet_seed.clone()];

		let (source, _) = load_genesis_context(&wallet_seeds);

		let split_at = source.blocks.len() / 2;
		let first_half = &source.blocks[..split_at];
		let second_half = &source.blocks[split_at..];

		assert!(first_half.len() > 0, "no blocks in first half");
		assert!(second_half.len() > 0, "no blocks in first half");

		let full_context =
			build_fork_aware_context(&source, &wallet_seeds).expect("full context build failed");

		// Partial replay → cache → restore → replay remainder
		let partial_source =
			crate::serde_def::SourceTransactions::new(first_half.to_vec(), &source.network_id);
		let partial_context = build_fork_aware_context(&partial_source, &wallet_seeds)
			.expect("partial context build failed");

		let cache_height = (split_at as u64).saturating_sub(1);
		let ledger_snap =
			create_ledger_snapshot(&partial_context, cache_height).expect("snapshot failed");
		let wallet_snap = create_wallet_snapshot(
			&partial_context,
			&wallet_seed,
			UnshieldedSignatureScheme::Schnorr,
			cache_height,
		)
		.expect("wallet snapshot failed");

		// Restore
		let (restored, ledger_state, height) =
			restore_context_from_ledger_snapshot(&ledger_snap).expect("restore failed");
		assert_eq!(height, cache_height);

		inject_wallet_from_cache(
			&restored,
			&wallet_snap,
			&wallet_seed,
			UnshieldedSignatureScheme::Schnorr,
			&ledger_state,
		)
		.expect("inject failed");

		// Replay remaining blocks
		use crate::tx_generator::builder::{WalletSchemes, replay_blocks};
		let fork_ctx = ForkAwareLedgerContext::Ledger10(restored);
		let fork_ctx = replay_blocks(fork_ctx, &second_half, &[], &WalletSchemes::new(), &[]);
		let incremental_context = fork_ctx.into_ledger10().expect("expected ledger 9 after replay");

		// Compare ledger state
		let full_bytes = {
			let state = full_context.ledger_state.lock().unwrap();
			midnight_ledger_unsafe_helpers::serialize(&**state).expect("serialize failed")
		};
		let incremental_bytes = {
			let state = incremental_context.ledger_state.lock().unwrap();
			midnight_ledger_unsafe_helpers::serialize(&**state).expect("serialize failed")
		};
		assert_eq!(full_bytes, incremental_bytes, "ledger state diverged");

		// Compare wallet state
		let full_wallets = full_context.wallets.lock().unwrap();
		let incr_wallets = incremental_context.wallets.lock().unwrap();

		let full_wallet = full_wallets.get(&wallet_seed).expect("full wallet missing");
		let incr_wallet = incr_wallets.get(&wallet_seed).expect("incremental wallet missing");

		let full_shielded =
			serialize_untagged(&full_wallet.shielded.state).expect("serialize failed");
		let incr_shielded =
			serialize_untagged(&incr_wallet.shielded.state).expect("serialize failed");
		assert_eq!(full_shielded, incr_shielded, "shielded state diverged");

		let full_dust = full_wallet
			.dust
			.dust_local_state
			.as_ref()
			.map(|s| serialize_untagged(&**s).expect("serialize failed"));
		let incr_dust = incr_wallet
			.dust
			.dust_local_state
			.as_ref()
			.map(|s| serialize_untagged(&**s).expect("serialize failed"));
		assert_eq!(full_dust, incr_dust, "dust local state diverged");
	}

	#[test]
	fn ledger_snapshot_state_root_mismatch_detected() {
		let ledger_state_bytes = vec![1u8, 2, 3, 4, 5];
		let valid_root = compute_state_root(&ledger_state_bytes);

		let mut snapshot = LedgerSnapshot {
			block_height: 100,
			ledger_version: LedgerVersion::Ledger10,
			ledger_state_bytes,
			latest_block_context: SerializableBlockContext {
				tblock_secs: 1234567890,
				tblock_err: 0,
				parent_block_hash: [0u8; 32],
				last_block_time: 1234567890,
			},
			state_root: valid_root,
		};

		// Corrupt ledger data
		snapshot.ledger_state_bytes = vec![9u8, 9, 9, 9, 5];

		let result = restore_context_from_ledger_snapshot(&snapshot);
		assert!(matches!(result, Err(CacheError::StateRootMismatch)));
	}

	#[test]
	fn fast_serialize_matches_default() {
		let (_source, context) = load_genesis_context(&[]);
		let state = context.ledger_state.lock().unwrap();

		let default_bytes =
			midnight_ledger_unsafe_helpers::serialize(&*state).expect("default serialize failed");
		let fast_bytes = serialize_ledger_state_fast(&state).expect("fast serialize failed");

		assert_eq!(
			default_bytes.len(),
			fast_bytes.len(),
			"length mismatch: default {} vs fast {}",
			default_bytes.len(),
			fast_bytes.len()
		);
		assert_eq!(default_bytes, fast_bytes, "serialized bytes differ");
	}
}
