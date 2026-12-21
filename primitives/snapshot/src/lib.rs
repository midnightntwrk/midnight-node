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

//! # NIGHT stake snapshot primitives
//!
//! Types shared by the node and the runtime for building the stake snapshot of a Cardano
//! epoch, as the NIGHT Staking on Cardano MIP specifies it:
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/774a0503298c2c89be1a1accdf061f50d090abe7/mips/mip-xxxx-night-staking-on-cardano.md>.
//! Rule numbers refer to that revision.
//!
//! Snapshot `S` enters the runtime in phases, carried by one inherent per block that
//! every node checks against its own db-sync ([`SnapshotObservation`]):
//!
//! - Phase 1 carries one [`PoolStakeHeader`] per registered candidate of the snapshot:
//!   the pool's ADA stake and delegator count in the stake distribution Ariadne reads for
//!   `S`, and the pool's Cardano certificate at the snapshot point. It is sent once the
//!   registration point is final, which decides the candidates.
//! - Phase 2 carries that distribution's rows for those pools, one [`StakeRow`] per
//!   delegating stake credential, in pages that follow a cursor the runtime keeps. Each
//!   pool's rows must add up to its header. A row says whether its credential is an owner
//!   of the pool's certificate, and each owner the distribution does not delegate to the
//!   pool gets a row of 0 lovelace, so the rows name every owner and no bound on owners is
//!   needed.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};
use sp_api::decl_runtime_apis;

/// Inherent carrying one block's snapshot observation: Phase 1 headers, Phase 2 rows, or
/// both.
pub const INHERENT_IDENTIFIER: sp_inherents::InherentIdentifier = *b"mnsnapsh";

/// How many Cardano epochs before snapshot `S` lies the epoch whose stake distribution
/// Ariadne reads for it: the `epoch_stake` of `S - 2` (`DATA_MC_EPOCH_OFFSET`, MIP rule 16).
pub const STAKE_EPOCH_OFFSET: u32 = 2;

/// How many Cardano epochs before snapshot `S` lies the epoch whose end is its snapshot point:
/// the state after the last block of `S - 4` (MIP rule 16). Locks, certificates and the reward
/// terms are read there, and `cnight_weight` is taken when Cardano has been read through it
/// (rule 25). The registrations and NIGHT staking pallets name the same point as the start of
/// `S - 3`.
pub const SNAPSHOT_POINT_EPOCH_OFFSET: u32 = 4;

/// Default bound on the candidates of one snapshot: above Cardano's pool count, so it
/// never binds in practice. Phase 1 carries them all in one inherent.
pub const DEFAULT_MAX_POOLS_PER_SNAPSHOT: u32 = 4_000;

/// Default bound on the stake rows one block carries. A row is 65 bytes encoded, so a full
/// page is about 130 kB; a Cardano epoch has tens of thousands of Midnight blocks, far more
/// than the hundreds of thousands of rows a snapshot of mainnet's candidates needs.
pub const DEFAULT_MAX_STAKE_ROWS_PER_BLOCK: u32 = 2_000;

/// Default bound on the lock entries the lock pass visits per block, counting or not.
pub const DEFAULT_MAX_LOCKS_VISITED_PER_BLOCK: u32 = 1_000;

/// Default bound on the storage entries pruning removes per block.
pub const DEFAULT_MAX_PRUNED_PER_BLOCK: u32 = 2_000;

/// The stake and reward weights a snapshot takes (MIP rule 25), each as (numerator,
/// denominator) with the denominator above 0.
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
pub struct StakeWeights {
	/// `ada_weight`: the virtual stake of one lovelace of ADA stake.
	pub ada: (u64, u64),
	/// `cnight_weight`: the virtual stake of one STAR of staked cNIGHT.
	pub cnight: (u64, u64),
	/// `ada_reward_weight`: the weight of one lovelace of ADA stake in the reward split.
	pub ada_reward: (u64, u64),
	/// `cnight_reward_weight`: the weight of one STAR of staked cNIGHT in the reward split.
	pub cnight_reward: (u64, u64),
}

impl StakeWeights {
	/// The weights as a snapshot fixes them: a reward weight is 0 where its asset's stake
	/// weight is 0, so no stake is paid that adds nothing to selection (MIP rule 25).
	pub fn for_snapshot(self) -> Self {
		let zero_unless = |stake: (u64, u64), reward: (u64, u64)| {
			if stake.0 == 0 { (0, 1) } else { reward }
		};
		Self {
			ada_reward: zero_unless(self.ada, self.ada_reward),
			cnight_reward: zero_unless(self.cnight, self.cnight_reward),
			..self
		}
	}

	/// `floor(lovelace × ada_weight)`: one delegator's term of virtual stake (MIP rule 19).
	pub fn ada_term(&self, lovelace: u64) -> u128 {
		weighed(u128::from(lovelace), self.ada)
	}

	/// `floor(cNIGHT × cnight_weight)`: one lock's term of virtual stake (MIP rule 19).
	pub fn cnight_term(&self, cnight: u128) -> u128 {
		weighed(cnight, self.cnight)
	}

	/// `floor(lovelace × ada_reward_weight)`: one delegator's term of stake in the reward
	/// split.
	pub fn ada_reward_term(&self, lovelace: u64) -> u128 {
		weighed(u128::from(lovelace), self.ada_reward)
	}

	/// `floor(cNIGHT × cnight_reward_weight)`: one lock's term of stake in the reward split.
	pub fn cnight_reward_term(&self, cnight: u128) -> u128 {
		weighed(cnight, self.cnight_reward)
	}
}

/// `floor(amount × numerator / denominator)`, saturating; 0 for a denominator of 0.
fn weighed(amount: u128, (numerator, denominator): (u64, u64)) -> u128 {
	if denominator == 0 {
		return 0;
	}
	sp_runtime::helpers_128bit::multiply_by_rational_with_rounding(
		amount,
		u128::from(numerator),
		u128::from(denominator),
		sp_runtime::Rounding::Down,
	)
	.unwrap_or(u128::MAX)
}

/// A registered candidate of a snapshot, as Cardano states it (MIP rules 18, 19 and 23).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct PoolStakeHeader {
	/// The pool's id: blake2b-224 of its cold key.
	pub pool_id: MainchainKeyHash,
	/// `ada(O)`: the pool's stake in lovelace in the stake distribution Ariadne reads for
	/// the snapshot, 0 when it has no entry there.
	pub ada: u64,
	/// How many rows Phase 2 carries for the pool: the stake credentials that distribution
	/// delegates to it, plus the owners of its certificate that are not among them.
	pub delegator_count: u32,
	/// Whether Cardano held the pool as registered at the snapshot point (MIP rule 18).
	pub status: PoolStatus,
	/// The margin of the pool's certificate at the snapshot point, as a reduced fraction,
	/// numerator then denominator.
	pub margin: (u64, u64),
}

/// Whether Cardano held a registered candidate as a registered pool at the snapshot point.
///
/// A pool Cardano did not hold keeps its header, which consensus checked, but is not a
/// registered candidate of the snapshot (MIP rule 18): it gets no stake rows, no locks and
/// no seat. Its NIGHT registration is untouched; Cardano may hold the pool again later.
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
pub enum PoolStatus {
	/// Cardano held the pool as registered.
	Registered,
	/// Cardano did not: a retirement announced by the snapshot point took effect by the
	/// start of `S - 3`, or no certificate registered the pool by then.
	PoolRetiredOnCardano,
}

impl PoolStatus {
	/// Whether the pool is a registered candidate of the snapshot.
	pub fn is_registered(self) -> bool {
		self == Self::Registered
	}
}

/// A candidate's reward terms in a snapshot: those its registration held at the snapshot
/// point, or its node's `Create`'s (MIP rule 18).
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
pub struct CandidateTerms {
	/// The Midnight address that claims the pool's rewards.
	pub reward_address: [u8; 32],
	/// STAR per Cardano epoch the pool takes before its margin.
	pub fixed_cost: u128,
}

/// What the runtime holds of a candidate of a snapshot when its headers arrive.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct SnapshotCandidate {
	/// The pool.
	pub pool_id: MainchainKeyHash,
	/// Its reward terms.
	pub terms: CandidateTerms,
	/// Whether the NIGHT registration set held an active node for the pool at the
	/// snapshot point. Only then do locks naming it count (MIP rule 14).
	pub active_at_snapshot_point: bool,
}

/// A lock that counts for a snapshot (MIP rules 14 and 23, `locks`).
#[derive(
	Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct SnapshotLock {
	/// The lock's UTXO.
	pub utxo: UtxoId,
	/// The lock's owner, a key or a script, encoded as a stake credential is.
	pub owner: StakeCredential,
	/// Its cNIGHT, in STAR.
	pub cnight: u128,
	/// The Midnight address its datum names.
	pub reward_address: [u8; 32],
}

impl SnapshotLock {
	/// Whether this is an address lock: one without cNIGHT, whose address is where its
	/// owner's share as an ADA delegator of the pool goes. A lock with cNIGHT is a staking
	/// lock, a payee of its own.
	pub fn is_address_lock(&self) -> bool {
		self.cnight == 0
	}
}

/// A candidate of a snapshot as the runtime holds it: Phase 1's header, the reward terms,
/// and the cNIGHT the lock pass found.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct SnapshotPool {
	/// Phase 1's header.
	pub header: PoolStakeHeader,
	/// The pool's reward terms.
	pub terms: CandidateTerms,
	/// The sum of the cNIGHT of the locks that count and name the pool, once the lock pass
	/// has walked it; 0 for a pool not registered on Cardano or without an active node at
	/// the snapshot point.
	pub cnight: Option<u128>,
	/// The pool's virtual stake (MIP rule 19), with the snapshot's weights: for each stake
	/// credential delegated to the pool, `floor(lovelace(D) × ada_weight)`, plus, for each lock
	/// that counts and names the pool, `floor(cNIGHT(L) × cnight_weight)`.
	/// Once the snapshot is ready, its rows and lock pass in; 0 for a pool Cardano did not hold
	/// as registered, which is not a candidate of the snapshot.
	pub virtual_stake: Option<u128>,
}

/// Which reward address a stake credential's locks in a snapshot name: one, or several that
/// disagree.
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
pub enum LockAddresses {
	/// Every such lock names this address.
	Single([u8; 32]),
	/// They name different addresses, and no rule picks one.
	Conflict,
}

/// Where an ADA delegator's share of a pool's reward goes (NIGHT block rewards MIP, Epoch
/// reward split).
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
pub enum DelegatorPayout {
	/// The address that every counting address lock owned by the delegator's stake credential
	/// and naming the pool names.
	Address([u8; 32]),
	/// Escrow under the stake credential: it owns no such address lock, or its address locks
	/// name different addresses. Its staking locks do not count.
	Escrow,
}

/// An ADA delegator of a pool in a snapshot and where its share goes.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct DelegatorPayee {
	/// The delegating stake credential.
	pub credential: StakeCredential,
	/// Its stake, `s_i`, in lovelace.
	pub lovelace: u64,
	/// Where its share goes.
	pub payout: DelegatorPayout,
}

/// The ADA side of a pool's payees in a snapshot. The owner rows are not delegators: their
/// lovelace is the pool's pledge, the operator's own stake.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct PoolPayees {
	/// `s_operator`: the lovelace of the pool's owner rows.
	pub pledge: u64,
	/// Every other row, ascending by credential.
	pub delegators: Vec<DelegatorPayee>,
}

/// A registered candidate as committee selection takes it (MIP rule 24).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct SelectionCandidate {
	/// The pool.
	pub pool_id: MainchainKeyHash,
	/// Its virtual stake, saturated to `u64`, the stake type selection weighs by.
	pub virtual_stake: u64,
	/// Its cross-chain key at the snapshot's registration point.
	pub cross_chain_pub_key: Vec<u8>,
	/// Its session keys at the snapshot's registration point, raw, by key type id.
	pub keys: Vec<([u8; 4], Vec<u8>)>,
}

/// The registered candidates committee selection takes for a Cardano epoch.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct SelectionCandidates {
	/// The snapshot they come from: the epoch's own.
	pub snapshot: McEpochNumber,
	/// The candidates with a virtual stake above 0, ascending by pool.
	pub candidates: Vec<SelectionCandidate>,
}

/// Everything Phase 1 hands to the runtime for one snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct PoolStakeHeaders {
	/// The snapshot: the Cardano epoch whose committees and rewards it serves.
	pub snapshot: McEpochNumber,
	/// One header per registered candidate, ascending by `pool_id`.
	pub pools: Vec<PoolStakeHeader>,
}

/// A stake credential, as Cardano's stake distribution keys it. Encodes as the snapshot
/// record's `(u8, [u8; 28])`, 0 for a key and 1 for a script, and orders the same way.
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
pub enum StakeCredential {
	/// A stake key, by its hash.
	Key([u8; 28]),
	/// A stake script, by its hash.
	Script([u8; 28]),
}

/// One row of a pool in a snapshot (MIP rule 23, `delegators`): a credential the stake
/// distribution Ariadne reads delegates to the pool, or an owner of the pool's certificate at
/// the snapshot point that the distribution does not, with 0 lovelace.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct StakeRow {
	/// The pool.
	pub pool_id: MainchainKeyHash,
	/// The credential.
	pub credential: StakeCredential,
	/// Its stake delegated to the pool, in lovelace.
	pub lovelace: u64,
	/// Whether the credential is an owner of the pool's certificate: its lovelace is pledge.
	pub is_owner: bool,
}

/// A [`StakeRow`] as the runtime stores it under its pool.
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
pub struct PoolRow {
	/// The credential.
	pub credential: StakeCredential,
	/// Its stake delegated to the pool, in lovelace.
	pub lovelace: u64,
	/// Whether the credential is an owner of the pool's certificate.
	pub is_owner: bool,
}

impl From<&StakeRow> for PoolRow {
	fn from(row: &StakeRow) -> Self {
		Self { credential: row.credential, lovelace: row.lovelace, is_owner: row.is_owner }
	}
}

/// One block's Phase 2 rows.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct StakeRowsPage {
	/// The snapshot the rows belong to.
	pub snapshot: McEpochNumber,
	/// The next rows after the runtime's cursor, ascending by pool, then credential.
	pub rows: Vec<StakeRow>,
}

/// Where Phase 2 stands: what the node reads next.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct StakeRowsRequest {
	/// The snapshot whose rows are due.
	pub snapshot: McEpochNumber,
	/// The pools whose rows are still due, ascending; the first is the one in progress.
	/// Pools with no rows are left out.
	pub pools: Vec<MainchainKeyHash>,
	/// The last credential of the first pool already taken, if any.
	pub after: Option<StakeCredential>,
	/// How many rows one block may carry.
	pub max_rows: u32,
}

/// Everything one block's snapshot inherent carries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct SnapshotObservation {
	/// Phase 1 of the snapshot due next, when one is due.
	pub pool_stake: Option<PoolStakeHeaders>,
	/// The next Phase 2 page, when rows are due.
	pub stake_rows: Option<StakeRowsPage>,
}

/// What can go wrong between the node's observation and the runtime's view of it.
#[derive(Encode, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "std", derive(Decode, DecodeWithMemTracking, thiserror::Error))]
pub enum InherentError {
	/// The block carries no snapshot inherent although the observation produced one.
	#[cfg_attr(feature = "std", error("Snapshot inherent data is missing"))]
	Missing,
	/// The inherent data could not be decoded.
	#[cfg_attr(feature = "std", error("Snapshot inherent data failed to decode"))]
	DecodeFailed,
	/// The proposer's inherent does not match what this node observed.
	#[cfg_attr(feature = "std", error("Snapshot inherent does not match the local observation"))]
	Mismatch,
	/// The block carries a snapshot inherent although the observation produced none.
	#[cfg_attr(feature = "std", error("Unexpected snapshot inherent"))]
	Unexpected,
}

impl sp_inherents::IsFatalError for InherentError {
	fn is_fatal_error(&self) -> bool {
		true
	}
}

decl_runtime_apis! {
	/// What the node needs from the runtime to build a snapshot's inherents, and what
	/// committee selection and rewards read back.
	pub trait SnapshotApi {
		/// The snapshot whose pool stake headers the runtime takes next, with its
		/// registered candidates ascending, or `None` while there is none to take: the
		/// next snapshot's registration point is not final yet.
		fn next_pool_stake() -> Option<(McEpochNumber, Vec<MainchainKeyHash>)>;

		/// How many pools Phase 1 may carry.
		fn pool_stake_bound() -> u32;

		/// The candidates of `snapshot`, ascending by pool, or `None` while the runtime
		/// does not have their headers.
		fn pool_stake(snapshot: McEpochNumber) -> Option<Vec<SnapshotPool>>;

		/// The locks that count for `pool_id` in `snapshot`, ascending by UTXO, or `None`
		/// until the lock pass has walked all of that snapshot's pools.
		fn snapshot_locks(
			snapshot: McEpochNumber,
			pool_id: MainchainKeyHash,
		) -> Option<Vec<SnapshotLock>>;

		/// The registered candidates committee selection takes for Cardano epoch
		/// `for_mc_epoch` (MIP rule 24): those of its snapshot, `None` while that is not ready.
		fn selection_candidates(for_mc_epoch: McEpochNumber) -> Option<SelectionCandidates>;

		/// The ADA delegators of `pool_id` in `snapshot` and where each one's share goes, and
		/// the pool's pledge, or `None` until the snapshot's rows and lock pass are both in.
		fn pool_payees(snapshot: McEpochNumber, pool_id: MainchainKeyHash) -> Option<PoolPayees>;

		/// The address the escrow of `credential` is released to with `snapshot`: the one
		/// that all of the credential's counting address locks in the snapshot name, whatever
		/// their pool. `None` when it owns none there, or they disagree, or the lock pass of the
		/// snapshot is not done.
		fn escrow_release_address(
			snapshot: McEpochNumber,
			credential: StakeCredential,
		) -> Option<[u8; 32]>;

		/// The STAR held in escrow under `credential`.
		fn escrow_balance(credential: StakeCredential) -> u128;

		/// The `cnight_weight` of `snapshot` as (numerator, denominator), or `None` while
		/// its headers are not in.
		fn cnight_weight(snapshot: McEpochNumber) -> Option<(u64, u64)>;

		/// The `ada_weight` of `snapshot` as (numerator, denominator), or `None` while its
		/// headers are not in.
		fn ada_weight(snapshot: McEpochNumber) -> Option<(u64, u64)>;

		/// The `ada_reward_weight` of `snapshot` as (numerator, denominator), 0 when its
		/// `ada_weight` is 0, or `None` while its headers are not in.
		fn ada_reward_weight(snapshot: McEpochNumber) -> Option<(u64, u64)>;

		/// The `cnight_reward_weight` of `snapshot` as (numerator, denominator), 0 when its
		/// `cnight_weight` is 0, or `None` while its headers are not in.
		fn cnight_reward_weight(snapshot: McEpochNumber) -> Option<(u64, u64)>;

		/// Where Phase 2 stands, or `None` while no snapshot's rows are due.
		fn next_stake_rows() -> Option<StakeRowsRequest>;

		/// The rows of `pool_id` in `snapshot`, ascending by credential, or `None` until
		/// all of that snapshot's rows are in.
		fn stake_rows(snapshot: McEpochNumber, pool_id: MainchainKeyHash) -> Option<Vec<PoolRow>>;
	}
}
