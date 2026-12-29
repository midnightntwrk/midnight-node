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

//! # NIGHT staking primitives
//!
//! Types shared by the node and the runtime for observing delegation locks: UTXOs at
//! midnight-reserve-contracts' `night_staking` script whose datum stakes cNIGHT behind a
//! Cardano stake pool, or, holding no cNIGHT, names where an ADA delegator's reward is paid.
//!
//! Implemented against the NIGHT Staking on Cardano MIP at
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/774a0503298c2c89be1a1accdf061f50d090abe7/mips/mip-xxxx-night-staking-on-cardano.md>.
//! Rule numbers refer to that revision.
//!
//! The node reads the script's transactions since a stored cursor (rule 12, Transaction
//! filter: one lock event per transaction) and hands a bounded batch to
//! `pallet-night-staking` as an inherent. Each event names the lock it spends and the
//! lock it creates, so the runtime never needs to know a transaction's other outputs.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};
use sp_api::decl_runtime_apis;

pub use midnight_primitives_candidate_registrations::{
	CARDANO_BECH32_ADDRESS_MAX_LENGTH, CardanoTxPosition, RewardAddressBytes, SNAPSHOT_EPOCH_OFFSET,
};

/// How many lock events one block may carry.
///
/// Rule 27, Bounded units, asks that reading keep up with the highest rate at which
/// Cardano can include lock transactions. One event is one Cardano transaction; a
/// Cardano block holds a few hundred at most and comes every 20 s on average, against a
/// Midnight block every 6 s, so this leaves room to catch up. Revisit with Leios.
pub const MAX_LOCK_EVENTS_PER_BLOCK: u32 = 256;

/// Inherent carrying one block's worth of observed lock events.
pub const INHERENT_IDENTIFIER: sp_inherents::InherentIdentifier = *b"mnnstlck";

/// A lock's `owner`: the key or script that authorizes every change to it (MIP rule 5).
///
/// Encodes as the snapshot record's `(u8, [u8; 28])`: 0 for a key, 1 for a script.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	PartialOrd,
	Ord,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum LockOwner {
	/// A verification key, by its blake2b-224 hash.
	Key([u8; 28]),
	/// A script, by its hash.
	Script([u8; 28]),
}

/// What a snapshot reads of a lock. The datum's `return_address` and `attributes` are not
/// carried: Midnight defines no attribute (rule 13) and never returns cNIGHT itself.
#[derive(
	Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct LockTerms {
	/// Who controls the lock.
	pub owner: LockOwner,
	/// cNIGHT in the lock, in STAR. 0 for a lock that only names a reward address.
	pub cnight: u128,
	/// The Midnight address that claims the lock's rewards.
	pub reward_address: RewardAddressBytes,
}

/// A lock by its identity. A lock is its UTXO: one owner may hold several locks naming
/// the same pool (rule 14), so `(owner, pool_id)` does not identify one. `pool_id`
/// leads so that a pool's locks are one storage prefix.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub struct LockRef {
	/// The pool the lock's datum names.
	pub pool_id: MainchainKeyHash,
	/// The lock's UTXO.
	pub utxo: UtxoId,
}

/// The redeemer of the transaction's withdrawal from `Script(night_staking)` (rule 7).
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum StakingAction {
	/// Creates a lock, spending none.
	Lock,
	/// Spends a lock and creates its replacement.
	Update,
	/// Spends a lock; its output is unbonding and counts for no snapshot (rule 14), so
	/// it is not created here.
	Unbond,
	/// Spends a lock and returns its cNIGHT. The lock spent is usually an unbonding
	/// one, which Midnight never stored; a lock with no cNIGHT is unlocked directly.
	Unlock,
}

/// One lock transaction, as the node hands it to the runtime.
#[derive(
	Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct ObservedLockEvent {
	/// Where the transaction sits on Cardano.
	pub position: CardanoTxPosition,
	/// The Cardano epoch of its block.
	pub mc_epoch: McEpochNumber,
	/// What the transaction did.
	pub action: StakingAction,
	/// The lock it spent, with the `pool_id` of that lock's datum.
	pub spent: Option<LockRef>,
	/// The lock it created. `None` for a `Lock` or an `Update` whose datum Midnight
	/// rejects (rule 13, Datum validation): the lock then never counts.
	pub created: Option<(LockRef, LockTerms)>,
}

impl ObservedLockEvent {
	/// Whether the event has the shape its action allows: what it spends and creates.
	///
	/// `spent` and `created` are `None` for a lock that never counted, whose datum Midnight
	/// does not take, so an Update, an Unbond or an Unlock may spend nothing the runtime
	/// knows, and a Lock or an Update may create nothing.
	pub fn is_well_formed(&self) -> bool {
		match self.action {
			StakingAction::Lock => self.spent.is_none(),
			StakingAction::Update => true,
			StakingAction::Unbond | StakingAction::Unlock => self.created.is_none(),
		}
	}
}

/// A stored lock: its terms and the Cardano epochs it lived in.
#[derive(
	Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct LockEntry {
	/// What the lock's datum says.
	pub terms: LockTerms,
	/// The Cardano epoch of the block that created it.
	pub created_in: McEpochNumber,
	/// The Cardano epoch of the block that spent it, once spent.
	pub spent_in: Option<McEpochNumber>,
}

impl LockEntry {
	/// Whether the lock was unspent at the snapshot point of snapshot `snapshot`: the
	/// state after the last block of Cardano epoch `snapshot - 4`, the start of
	/// `snapshot - SNAPSHOT_EPOCH_OFFSET` (MIP rule 16, Snapshot points). Whether its pool
	/// held an active registration there too (rule 14) is not this entry's to say.
	pub fn unspent_at_snapshot_point(&self, snapshot: McEpochNumber) -> bool {
		let point = snapshot.0.saturating_sub(SNAPSHOT_EPOCH_OFFSET);
		self.created_in.0 < point && self.spent_in.is_none_or(|spent| spent.0 >= point)
	}

	/// Whether no snapshot can count the lock: it was spent in the epoch it was created
	/// in, so no snapshot point falls between the two.
	pub fn never_counted(&self) -> bool {
		self.spent_in == Some(self.created_in)
	}
}

/// Everything one block's observation hands to the runtime.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct LockObservation {
	/// Events since the stored cursor, in Cardano order. Bounded by the per-block limit
	/// the runtime publishes.
	pub events: Vec<ObservedLockEvent>,
	/// Where the cursor moves once these have been applied.
	pub next_position: CardanoTxPosition,
	/// The Cardano epoch of the last block read in full: the block before
	/// `next_position`'s. `None` when no block has been read in full yet.
	pub read_through_epoch: Option<McEpochNumber>,
}

/// Whether every lock event up to the snapshot point of snapshot `snapshot` has been
/// read, given the epoch of the last Cardano block read in full (MIP rule 27).
pub fn snapshot_point_read(
	snapshot: McEpochNumber,
	read_through_epoch: Option<McEpochNumber>,
) -> bool {
	read_through_epoch
		.is_some_and(|read| read.0 >= snapshot.0.saturating_sub(SNAPSHOT_EPOCH_OFFSET))
}

/// One page of a pool's locks.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct LocksPage {
	/// The locks of the page that count for the snapshot.
	pub locks: Vec<(UtxoId, LockTerms)>,
	/// Where the next page starts, `None` after the pool's last lock.
	pub next: Option<UtxoId>,
}

/// What can go wrong between the node's observation and the runtime's view of it.
#[derive(Encode, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "std", derive(Decode, DecodeWithMemTracking, thiserror::Error))]
pub enum InherentError {
	/// The block carries no lock inherent although the observation produced one.
	#[cfg_attr(feature = "std", error("NIGHT staking inherent data is missing"))]
	Missing,
	/// The inherent data could not be decoded.
	#[cfg_attr(feature = "std", error("NIGHT staking inherent data failed to decode"))]
	DecodeFailed,
	/// The proposer's inherent does not match what this node observed.
	#[cfg_attr(
		feature = "std",
		error("NIGHT staking inherent does not match the local observation")
	)]
	Mismatch,
	/// The block carries a lock inherent although the observation produced none.
	#[cfg_attr(feature = "std", error("Unexpected NIGHT staking inherent"))]
	Unexpected,
}

impl sp_inherents::IsFatalError for InherentError {
	fn is_fatal_error(&self) -> bool {
		true
	}
}

decl_runtime_apis! {
	/// What the node needs from the runtime to observe locks, and what a snapshot
	/// builder reads back.
	pub trait NightStakingApi {
		/// Bech32 address of the `night_staking` script on Cardano, or empty while
		/// unconfigured. The script is also the lock token's policy and the stake
		/// credential whose withdrawal marks a lock transaction (rules 6, 7 and 12),
		/// so its hash is this address's payment credential.
		fn validator_address() -> Vec<u8>;

		/// Cursor: the first Cardano transaction not yet applied.
		fn next_cardano_position() -> CardanoTxPosition;

		/// How many lock events the runtime will accept in one block.
		fn max_lock_events_per_block() -> u32;

		/// The locks naming `pool_id` that were unspent at the snapshot point of
		/// `snapshot`, in UTXO order, starting after `after`. Visits at most
		/// `max_visited` entries, counting or not, so a pool flooded with spent locks
		/// cannot make a page unbounded.
		///
		/// `None` while lock events have not been read through that snapshot point.
		fn locks_of_pool(
			snapshot: McEpochNumber,
			pool_id: MainchainKeyHash,
			after: Option<UtxoId>,
			max_visited: u32,
		) -> Option<LocksPage>;
	}
}
