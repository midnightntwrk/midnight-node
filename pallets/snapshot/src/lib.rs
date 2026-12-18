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

//! # Snapshot Pallet
//!
//! Builds the NIGHT stake snapshot of each Cardano epoch: what committee selection and the
//! rewards of that epoch read (NIGHT Staking on Cardano MIP, rules 16 to 23, at
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/774a0503298c2c89be1a1accdf061f50d090abe7/mips/mip-xxxx-night-staking-on-cardano.md>).
//!
//! Snapshot `S` is filled in phases by one inherent per block, which every node checks
//! against its own db-sync, as registrations and locks are:
//!
//! - **Phase 1**: one [`PoolStakeHeader`] per registered candidate of `S`, sent once `S`'s
//!   registration point is final, since that decides the candidates.
//! - **Phase 2**: the delegators' rows of those candidates, in pages that follow a cursor
//!   (pool, then credential). Each pool's rows must number its header's delegator count
//!   and add up to its ADA stake.
//! - **Lock pass**: no inherent. Once a snapshot's headers are in, each block walks a
//!   bounded number of the locks the NIGHT staking pallet holds, as of the snapshot point,
//!   and fixes each candidate's counting locks and cNIGHT into the snapshot.
//!
//! A block may carry both: Phase 1 of a newer snapshot while the rows of an older one are
//! still coming in.
//!
//! A candidate Cardano did not hold as a registered pool at the snapshot point
//! ([`PoolStatus::PoolRetiredOnCardano`]) keeps its checked header but is not a candidate
//! of the snapshot: it gets no rows and no locks. Locks count only for a candidate the
//! NIGHT registration set held an active node for at the snapshot point (MIP rule 14).
//!
//! Each candidate's reward address and fixed cost are copied from the registrations pallet
//! when its headers arrive, since that pallet keeps only a few epochs of history.
//!
//! ## `ada_weight` and `cnight_weight`
//!
//! Snapshot `S` takes the stake weights that were in storage at the start of the first block
//! whose Cardano reference had reached the end of epoch `S - 4` (MIP rule 25), so a change
//! counts from the next snapshot. Each block notes the weights at its start; when a block finds
//! Cardano read through a newer epoch, the weights noted at the start of the block that got
//! there are recorded under that epoch. Snapshot `S` takes the first record at or after epoch
//! `S - 4`. A record serves the epochs a catch-up skipped, and a snapshot older than every
//! record takes the oldest. The weights are fixed into the snapshot with its headers.
//!
//! The lock pass weighs each lock with `cnight_weight` into the pool's virtual stake, and
//! Phase 2 each delegator's row with `ada_weight` ([`PoolAdaStake`]), each term rounded down
//! on its own before they are summed (rule 19). Committee selection reads those sums.
//!
//! The snapshot takes `ada_reward_weight` and `cnight_reward_weight` at the same block, 0 for
//! an asset whose stake weight is 0 (rule 25). The lock pass and Phase 2 sum each term under
//! them too ([`PoolLockRewardStake`], [`PoolAdaRewardStake`]): the reward split's `s`, which
//! is not the pool's virtual stake ([`Pallet::reward_stake`]).
//!
//! ## Where ADA delegators' shares go
//!
//! An ADA delegation names no address, so a delegator's share of its pool's reward goes to the
//! address its stake credential's address locks name: the counting locks without cNIGHT it owns
//! that name the pool. A staking lock, one with cNIGHT, is a payee of its own and names no address
//! for its owner's ADA share. With no address lock, or address locks naming different addresses,
//! the share goes to escrow under the credential (NIGHT block rewards MIP, Epoch reward split).
//! The lock pass records, per snapshot, the address each owner's address locks name per pool
//! ([`DelegatorAddresses`]) and across all pools ([`OwnerAddresses`]); the latter decides where
//! a credential's escrow is released to. The rows of a pool's certificate owners are its
//! pledge, not delegators.
//!
//! [`Escrow`] holds the balances. The rewards pallet credits them through
//! [`Pallet::credit_escrow`] and releases them through [`Pallet::release_escrow`] as it settles
//! an epoch.
//!
//! ## Ready for selection
//!
//! A snapshot is ready for committee selection once its headers, its rows and its lock pass
//! are all in: the rows carry the ADA terms of virtual stake, and MIP rule 17 adopts the whole
//! record before selection. Rows and lock passes each go in snapshot order, so snapshots become
//! ready in order and the ready ones are a contiguous range. Selection for Cardano epoch `E`
//! takes snapshot `E`, and no registered candidates while it is not ready
//! ([`Pallet::selection_stake`]): a committee is selected in a block of `E`, by when `E`'s
//! read points are long final, so that only happens before the first snapshot or when
//! Cardano observation stalls.
//!
//! ## Pruning
//!
//! Once the rewards of Cardano epoch `E` are settled, [`Pallet::prune_through`] makes every
//! snapshot up to `E` unavailable to selection and removes them, oldest first, a bounded number
//! of storage entries per block. A snapshot is removed only once its rows and lock pass are
//! complete, so one still being built is never touched. Escrow balances stay: they belong to
//! their credentials, not to a snapshot.
//!
//! Once a snapshot is removed, the NIGHT staking pallet's spent locks that no later snapshot
//! reads are removed too, a bounded number per block ([`SnapshotLocksSource::prune_spent`]).
//!
//! ## Order
//!
//! Snapshots are taken in order, none skipped, starting from the latest one whose
//! registrations are complete when the chain first has any; their rows follow in the same
//! order. A node that lags takes what it missed one block at a time.
//!
//! ## What the runtime checks
//!
//! The candidates are the runtime's own: headers are accepted only if they name every
//! registered candidate of the snapshot and nothing else, in ascending order. Rows are
//! accepted only in cursor order and only while they fit their pool's header. The stake
//! and the certificates are Cardano's, which only db-sync can state, so for those the
//! block's author and every verifier compare their own reading. A part the runtime refuses
//! is left out of the block, so a disagreement stalls the snapshot, loudly, and nothing
//! else.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use frame_support::{
	dispatch::{Pays, PostDispatchInfo},
	pallet_prelude::*,
};
use frame_system::pallet_prelude::*;
use midnight_primitives_snapshot::{INHERENT_IDENTIFIER, InherentError, SnapshotObservation};
pub use pallet::*;
use sidechain_domain::{MainchainKeyHash, McEpochNumber};

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;

pub mod weights;

/// The registered candidates of each snapshot, as the registrations pallet holds them.
pub trait SnapshotCandidates {
	/// The pools active and valid at `snapshot`'s registration point (MIP rule 18), with
	/// their terms and whether they had an active node at the snapshot point, or `None`
	/// while its registrations are not complete.
	fn candidates(
		snapshot: McEpochNumber,
	) -> Option<alloc::vec::Vec<midnight_primitives_snapshot::SnapshotCandidate>>;

	/// The latest snapshot whose registrations are complete, if any.
	fn latest_complete() -> Option<McEpochNumber>;

	/// The Cardano epoch of the last block whose registrations have all been read: how far
	/// the chain's Cardano reference has got.
	fn read_through() -> Option<McEpochNumber>;

	/// Removes at most `max` inactive registrations no snapshot after `settled` reads any
	/// more, and returns how many. Resumes where the last call stopped; fewer than `max`
	/// means nothing is left.
	fn prune_inactive(settled: McEpochNumber, max: u32) -> u32;
}

/// The locks of each pool as they stood at a snapshot's snapshot point, as the NIGHT
/// staking pallet holds them.
pub trait SnapshotLocksSource {
	/// The locks naming `pool_id` unspent at `snapshot`'s snapshot point, in UTXO order
	/// after `after`, visiting at most `max_visited` entries, with where the next page
	/// starts; `None` while lock events have not been read through that point.
	#[allow(clippy::type_complexity)]
	fn locks(
		snapshot: McEpochNumber,
		pool_id: MainchainKeyHash,
		after: Option<sidechain_domain::UtxoId>,
		max_visited: u32,
	) -> Option<(
		alloc::vec::Vec<midnight_primitives_snapshot::SnapshotLock>,
		Option<sidechain_domain::UtxoId>,
	)>;

	/// Removes at most `max` locks no snapshot after `settled` reads any more, those spent
	/// by the snapshot point of `settled + 1`, and returns how many. Resumes where the last
	/// call stopped; fewer than `max` means nothing is left.
	fn prune_spent(settled: McEpochNumber, max: u32) -> u32;

	/// Stores `locks` as locks naming `pool_id`, counted by `snapshot` or, if not `counted`,
	/// visited but not counted by it, with lock events read through its snapshot point.
	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_locks(
		snapshot: McEpochNumber,
		pool_id: MainchainKeyHash,
		locks: alloc::vec::Vec<midnight_primitives_snapshot::SnapshotLock>,
		counted: bool,
	);
}

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use super::*;
	use crate::weights::WeightInfo;
	use alloc::vec::Vec;
	use midnight_primitives_snapshot::{
		CandidateTerms, DelegatorPayee, DelegatorPayout, LockAddresses, PoolPayees,
		PoolStakeHeader, PoolStakeHeaders, PoolStatus, SNAPSHOT_POINT_EPOCH_OFFSET, SnapshotLock,
		SnapshotPool, StakeCredential, StakeRow, StakeRowsPage, StakeRowsRequest, StakeWeights,
	};
	use sidechain_domain::UtxoId;

	/// One block's Phase 1 batch: every candidate of one snapshot.
	pub type PoolStakeBatch<T> = BoundedVec<PoolStakeHeader, <T as Config>::MaxPoolsPerSnapshot>;

	/// One block's Phase 2 page.
	pub type StakeRowsBatch<T> = BoundedVec<StakeRow, <T as Config>::MaxStakeRowsPerBlock>;

	/// The rows of one pool that one page carried.
	pub type StakeRowsChunk<T> =
		BoundedVec<(StakeCredential, u64), <T as Config>::MaxStakeRowsPerBlock>;

	const STORAGE_VERSION: StorageVersion = StorageVersion::new(0);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// Who the registered candidates of a snapshot are.
		type Candidates: SnapshotCandidates;

		/// The locks of each pool as of a snapshot point.
		type Locks: SnapshotLocksSource;

		/// How many lock entries the lock pass visits per block, counting or not.
		#[pallet::constant]
		type MaxLocksVisitedPerBlock: Get<u32>;

		/// How many storage entries pruning removes per block.
		#[pallet::constant]
		type MaxPrunedPerBlock: Get<u32>;

		/// The current `ada_weight`, `cnight_weight`, `ada_reward_weight` and
		/// `cnight_reward_weight` (MIP rule 25).
		type StakeWeights: Get<StakeWeights>;

		/// How many candidates one snapshot may hold: Phase 1 carries them all in one
		/// inherent.
		#[pallet::constant]
		type MaxPoolsPerSnapshot: Get<u32>;

		/// How many owners a pool's certificate may name.
		#[pallet::constant]
		type MaxOwnersPerPool: Get<u32>;

		/// How many stake rows one block may carry.
		#[pallet::constant]
		type MaxStakeRowsPerBlock: Get<u32>;

		/// Weight information for this pallet's extrinsics.
		type WeightInfo: WeightInfo;
	}

	/// A candidate's stake and certificate in one snapshot, as Phase 1 stored them.
	#[derive(
		Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
	)]
	#[scale_info(skip_type_params(MaxOwners))]
	pub struct PoolStake<MaxOwners: Get<u32>> {
		/// `ada(O)` in lovelace.
		pub ada: u64,
		/// How many stake credentials delegate to the pool.
		pub delegator_count: u32,
		/// Whether Cardano held the pool as registered at the snapshot point.
		pub status: PoolStatus,
		/// The certificate's margin, numerator then denominator.
		pub margin: (u64, u64),
		/// The certificate's owners, ascending.
		pub owners: BoundedVec<[u8; 28], MaxOwners>,
		/// The pool's reward address and fixed cost in the snapshot.
		pub terms: CandidateTerms,
	}

	/// Where the lock pass of one snapshot stands.
	#[derive(
		Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
	)]
	pub struct LockCursor {
		/// The snapshot.
		pub snapshot: McEpochNumber,
		/// The index, in [`LockPools`], of the pool whose locks come next.
		pub pool_index: u32,
		/// The UTXO the next page of that pool starts after.
		pub after: Option<UtxoId>,
	}

	/// Where Phase 2 of one snapshot stands.
	#[derive(
		Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
	)]
	pub struct RowsCursor {
		/// The snapshot.
		pub snapshot: McEpochNumber,
		/// The index, in [`RowsPools`], of the pool whose rows come next.
		pub pool_index: u32,
		/// The last credential of that pool already taken.
		pub after: Option<StakeCredential>,
		/// How many of that pool's rows are in.
		pub rows: u32,
		/// Their lovelace.
		pub lovelace: u64,
		/// How many chunks of that pool are stored.
		pub chunks: u32,
	}

	/// The stake of each candidate of each snapshot.
	#[pallet::storage]
	pub type PoolStakes<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		PoolStake<T::MaxOwnersPerPool>,
		OptionQuery,
	>;

	/// How many candidates each snapshot holds, set once its Phase 1 is applied.
	#[pallet::storage]
	pub type PoolStakeCount<T: Config> =
		StorageMap<_, Twox64Concat, McEpochNumber, u32, OptionQuery>;

	/// The snapshot whose Phase 1 comes next. `None` until the first one is applied.
	#[pallet::storage]
	pub type NextSnapshot<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// Each snapshot's registered candidates that have delegators, ascending: the pools
	/// Phase 2 walks.
	#[pallet::storage]
	pub type RowsPools<T: Config> = StorageMap<
		_,
		Twox64Concat,
		McEpochNumber,
		BoundedVec<MainchainKeyHash, T::MaxPoolsPerSnapshot>,
		OptionQuery,
	>;

	/// The rows of each candidate of each snapshot, in the chunks the pages carried them in.
	#[pallet::storage]
	pub type StakeRows<T: Config> = StorageNMap<
		_,
		(
			NMapKey<Twox64Concat, McEpochNumber>,
			NMapKey<Blake2_128Concat, MainchainKeyHash>,
			NMapKey<Twox64Concat, u32>,
		),
		StakeRowsChunk<T>,
		OptionQuery,
	>;

	/// How many chunks each candidate of each snapshot has, set once the pool's rows are in.
	#[pallet::storage]
	pub type StakeRowsChunks<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		u32,
		OptionQuery,
	>;

	/// Each snapshot's candidates whose locks count, ascending: registered on Cardano and
	/// with an active NIGHT registration node at the snapshot point.
	#[pallet::storage]
	pub type LockPools<T: Config> = StorageMap<
		_,
		Twox64Concat,
		McEpochNumber,
		BoundedVec<MainchainKeyHash, T::MaxPoolsPerSnapshot>,
		OptionQuery,
	>;

	/// The locks that count for each candidate of each snapshot.
	#[pallet::storage]
	pub type SnapshotLocks<T: Config> = StorageNMap<
		_,
		(
			NMapKey<Twox64Concat, McEpochNumber>,
			NMapKey<Blake2_128Concat, MainchainKeyHash>,
			NMapKey<Identity, UtxoId>,
		),
		SnapshotLock,
		OptionQuery,
	>;

	/// The sum of the cNIGHT of those locks, per candidate the lock pass has walked.
	#[pallet::storage]
	pub type PoolCnight<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		u128,
		ValueQuery,
	>;

	/// Whether the lock pass has walked all of each snapshot's candidates.
	#[pallet::storage]
	pub type LocksComplete<T: Config> =
		StorageMap<_, Twox64Concat, McEpochNumber, bool, ValueQuery>;

	/// The lock pass's position, while some snapshot's locks are due.
	#[pallet::storage]
	pub type CurrentLocks<T: Config> = StorageValue<_, LockCursor, OptionQuery>;

	/// The snapshot whose lock pass comes next once its headers are in, while none is due.
	#[pallet::storage]
	pub type NextLocksSnapshot<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// Each pool's lock terms of virtual stake in each snapshot: the sum of
	/// `floor(cNIGHT(L) × cnight_weight)` over its counting locks.
	#[pallet::storage]
	pub type PoolLockStake<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		u128,
		ValueQuery,
	>;

	/// Each pool's ADA terms of virtual stake in each snapshot: the sum of
	/// `floor(lovelace(D) × ada_weight)` over its rows, complete once Phase 2 is.
	#[pallet::storage]
	pub type PoolAdaStake<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		u128,
		ValueQuery,
	>;

	/// Each pool's lock terms of stake in the reward split in each snapshot: the sum of
	/// `floor(cNIGHT(L) × cnight_reward_weight)` over its counting locks.
	#[pallet::storage]
	pub type PoolLockRewardStake<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		u128,
		ValueQuery,
	>;

	/// Each pool's ADA terms of stake in the reward split in each snapshot: the sum of
	/// `floor(lovelace(D) × ada_reward_weight)` over its rows, its owners' included, complete
	/// once Phase 2 is.
	#[pallet::storage]
	pub type PoolAdaRewardStake<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		u128,
		ValueQuery,
	>;

	/// The address the counting address locks of each owner name per pool, in each snapshot:
	/// where an ADA delegator's share goes when its stake credential is that owner. Staking
	/// locks are left out.
	#[pallet::storage]
	pub type DelegatorAddresses<T: Config> = StorageNMap<
		_,
		(
			NMapKey<Twox64Concat, McEpochNumber>,
			NMapKey<Blake2_128Concat, MainchainKeyHash>,
			NMapKey<Blake2_128Concat, StakeCredential>,
		),
		LockAddresses,
		OptionQuery,
	>;

	/// The address the counting address locks of each owner name across all pools, in each
	/// snapshot: where the owner's escrow is released to. Staking locks are left out.
	#[pallet::storage]
	pub type OwnerAddresses<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		StakeCredential,
		LockAddresses,
		OptionQuery,
	>;

	/// The STAR held for each stake credential whose share had no address to go to. Keyed by
	/// the credential as is, whose hash is already uniform, so the map iterates ascending by
	/// credential, the order escrow is released in.
	#[pallet::storage]
	pub type Escrow<T: Config> = StorageMap<_, Identity, StakeCredential, u128, ValueQuery>;

	/// The stake and reward weights each snapshot took, fixed with its headers, each reward
	/// weight 0 where its asset's stake weight is 0 ([`StakeWeights::for_snapshot`]).
	#[pallet::storage]
	pub type SnapshotStakeWeights<T: Config> =
		StorageMap<_, Twox64Concat, McEpochNumber, StakeWeights, OptionQuery>;

	/// The stake weights as they were at the start of the first block that found Cardano read
	/// through each epoch. Epochs a catch-up skipped have no record of their own.
	#[pallet::storage]
	pub type StakeWeightsHistory<T: Config> =
		StorageMap<_, Twox64Concat, McEpochNumber, StakeWeights, OptionQuery>;

	/// The oldest and the newest epoch of [`StakeWeightsHistory`].
	#[pallet::storage]
	pub type StakeWeightsRecorded<T: Config> =
		StorageValue<_, (McEpochNumber, McEpochNumber), OptionQuery>;

	/// Every snapshot up to this one is to be removed: their rewards are settled.
	#[pallet::storage]
	pub type PruneThrough<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// The oldest snapshot not removed yet; `None` until the first one is ready.
	#[pallet::storage]
	pub type PruneNext<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// The newest snapshot removed, while the NIGHT staking pallet still holds spent locks
	/// that only it, or older ones, read.
	#[pallet::storage]
	pub type LockPruneTarget<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// The newest snapshot removed, while the registrations pallet still holds inactive
	/// registrations that only it, or older ones, read.
	#[pallet::storage]
	pub type RegistrationPruneTarget<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// How far pruning of [`PruneNext`] has got: the index of the next storage item to clear.
	#[pallet::storage]
	pub type PruneStep<T: Config> = StorageValue<_, u8, ValueQuery>;

	/// The oldest and the newest snapshot ready for committee selection: every snapshot
	/// between them is ready too.
	#[pallet::storage]
	pub type ReadySnapshots<T: Config> =
		StorageValue<_, (McEpochNumber, McEpochNumber), OptionQuery>;

	/// The stake weights at the start of the current block, for the next block to record.
	#[pallet::storage]
	pub type StakeWeightsAtBlockStart<T: Config> = StorageValue<_, StakeWeights, OptionQuery>;

	/// Whether all of each snapshot's rows are in.
	#[pallet::storage]
	pub type StakeRowsComplete<T: Config> =
		StorageMap<_, Twox64Concat, McEpochNumber, bool, ValueQuery>;

	/// Phase 2's position, while some snapshot's rows are due.
	#[pallet::storage]
	pub type CurrentRows<T: Config> = StorageValue<_, RowsCursor, OptionQuery>;

	/// The snapshot whose rows come next once its headers are in, while none are due.
	#[pallet::storage]
	pub type NextRowsSnapshot<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	#[pallet::storage]
	pub type InherentExecutedThisBlock<T: Config> = StorageValue<_, bool, ValueQuery>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// A snapshot's pool stake headers were stored.
		PoolStakeStored {
			/// The snapshot.
			snapshot: McEpochNumber,
			/// How many candidates it holds.
			pools: u32,
		},
		/// All of a snapshot's stake rows are in.
		StakeRowsCompleted {
			/// The snapshot.
			snapshot: McEpochNumber,
		},
		/// The lock pass has walked all of a snapshot's candidates.
		LocksCompleted {
			/// The snapshot.
			snapshot: McEpochNumber,
		},
		/// A snapshot is ready for committee selection: its headers, its rows and its lock pass
		/// are in.
		SnapshotReady {
			/// The snapshot.
			snapshot: McEpochNumber,
		},
		/// A snapshot has been removed from storage.
		SnapshotPruned {
			/// The snapshot.
			snapshot: McEpochNumber,
		},
	}

	#[pallet::error]
	pub enum Error<T> {
		/// Only one snapshot inherent is allowed per block.
		InherentAlreadyExecuted,
		/// The headers are not the next snapshot's, or do not name exactly its candidates.
		UnexpectedPoolStake,
		/// The rows do not continue Phase 2 from its cursor, or do not fit their headers.
		UnexpectedStakeRows,
	}

	#[pallet::inherent]
	impl<T: Config> ProvideInherent for Pallet<T> {
		type Call = Call<T>;
		type Error = InherentError;
		const INHERENT_IDENTIFIER: InherentIdentifier = INHERENT_IDENTIFIER;

		fn create_inherent(data: &InherentData) -> Option<Self::Call> {
			let observation = match Self::observation_from_inherent_data(data) {
				Ok(Some(observation)) => observation,
				Ok(None) => return None,
				Err(e) => {
					log::error!(target: "snapshot", "Failed to decode inherent data: {e:?}");
					return None;
				},
			};
			Self::proposable(observation)
		}

		fn check_inherent(call: &Self::Call, data: &InherentData) -> Result<(), Self::Error> {
			if !Self::is_inherent(call) {
				return Ok(());
			}
			let observation =
				Self::observation_from_inherent_data(data)?.ok_or(InherentError::Unexpected)?;
			// Compared against what this node would itself propose: an observation it
			// would not propose is one it does not accept either.
			let expected = Self::proposable(observation).ok_or(InherentError::Unexpected)?;
			if expected != *call {
				return Err(InherentError::Mismatch);
			}
			Ok(())
		}

		fn is_inherent(call: &Self::Call) -> bool {
			matches!(call, Call::apply_snapshot { .. })
		}

		fn is_inherent_required(data: &InherentData) -> Result<Option<Self::Error>, Self::Error> {
			let Some(observation) = Self::observation_from_inherent_data(data)? else {
				return Ok(None);
			};
			// Required exactly when proposable, or a node that drops the inherent
			// rejects its own block.
			Ok(Self::proposable(observation).map(|_| InherentError::Missing))
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
			// Pre-account for the on_finalize write that clears the flag.
			T::DbWeight::get()
				.writes(1)
				.saturating_add(Self::record_stake_weights())
				.saturating_add(Self::lock_pass_step())
				.saturating_add(Self::prune_step())
				.saturating_add(Self::prune_locks_step())
				.saturating_add(Self::prune_registrations_step())
		}

		fn on_finalize(_n: BlockNumberFor<T>) {
			InherentExecutedThisBlock::<T>::kill();
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Stores one block's snapshot observation: the pool stake headers of the
		/// snapshot due next (Phase 1), the next page of the rows due (Phase 2), or both.
		#[pallet::call_index(0)]
		#[pallet::weight((
			T::WeightInfo::set_pool_stake(pool_stake.as_ref().map_or(0, |(_, p)| p.len() as u32))
				.saturating_add(stake_rows.as_ref().map_or(Weight::zero(), |(_, r)| {
					T::WeightInfo::set_stake_rows(r.len() as u32, pools_on_page(r))
				})),
			DispatchClass::Mandatory
		))]
		pub fn apply_snapshot(
			origin: OriginFor<T>,
			pool_stake: Option<(McEpochNumber, PoolStakeBatch<T>)>,
			stake_rows: Option<(McEpochNumber, StakeRowsBatch<T>)>,
		) -> DispatchResultWithPostInfo {
			ensure_none(origin)?;
			ensure!(!InherentExecutedThisBlock::<T>::get(), Error::<T>::InherentAlreadyExecuted);
			// Both parts are checked against the state before either is applied, as the
			// inherent checks them. Unreachable through the inherent.
			if let Some((snapshot, pools)) = &pool_stake {
				ensure!(
					Self::checked_pool_stake(*snapshot, pools.to_vec()).is_some(),
					Error::<T>::UnexpectedPoolStake
				);
			}
			if let Some((snapshot, rows)) = &stake_rows {
				ensure!(
					Self::checked_stake_rows(*snapshot, rows).is_some(),
					Error::<T>::UnexpectedStakeRows
				);
			}
			InherentExecutedThisBlock::<T>::put(true);

			// Rows first: they belong to an older snapshot, or to none whose headers this
			// block stores.
			let rows_weight = stake_rows.as_ref().map_or(Weight::zero(), |(_, r)| {
				T::WeightInfo::set_stake_rows(r.len() as u32, pools_on_page(r))
			});
			if let Some((snapshot, rows)) = stake_rows {
				Self::store_stake_rows(snapshot, rows);
			}
			let pools = pool_stake.as_ref().map_or(0, |(_, p)| p.len() as u32);
			if let Some((snapshot, pools)) = pool_stake {
				Self::store_pool_stake(snapshot, pools);
			}

			Ok(PostDispatchInfo {
				actual_weight: Some(
					T::WeightInfo::set_pool_stake(pools).saturating_add(rows_weight),
				),
				pays_fee: Pays::No,
			})
		}
	}

	impl<T: Config> Pallet<T> {
		fn observation_from_inherent_data(
			data: &InherentData,
		) -> Result<Option<SnapshotObservation>, InherentError> {
			data.get_data::<SnapshotObservation>(&INHERENT_IDENTIFIER)
				.map_err(|_| InherentError::DecodeFailed)
		}

		/// The call this observation should become, if any: each part the runtime would
		/// accept, and none it would not. The single condition behind `create_inherent`,
		/// `check_inherent` and `is_inherent_required`.
		fn proposable(observation: SnapshotObservation) -> Option<Call<T>> {
			let pool_stake =
				observation.pool_stake.and_then(|PoolStakeHeaders { snapshot, pools }| {
					Self::checked_pool_stake(snapshot, pools).map(|pools| (snapshot, pools))
				});
			let stake_rows = observation.stake_rows.and_then(|StakeRowsPage { snapshot, rows }| {
				let rows = StakeRowsBatch::<T>::try_from(rows).ok().or_else(|| {
					log::error!(
						target: "snapshot",
						"Refusing the stake rows of snapshot {}: more than MaxStakeRowsPerBlock.",
						snapshot.0,
					);
					None
				})?;
				Self::checked_stake_rows(snapshot, &rows).map(|()| (snapshot, rows))
			});
			(pool_stake.is_some() || stake_rows.is_some())
				.then_some(Call::apply_snapshot { pool_stake, stake_rows })
		}

		/// The snapshot whose Phase 1 the runtime takes next, with its candidates
		/// ascending, or `None` while there is none to take.
		pub fn next_pool_stake() -> Option<(McEpochNumber, Vec<MainchainKeyHash>)> {
			let snapshot = match NextSnapshot::<T>::get() {
				Some(next) => next,
				None => T::Candidates::latest_complete()?,
			};
			let mut candidates: Vec<MainchainKeyHash> =
				T::Candidates::candidates(snapshot)?.into_iter().map(|c| c.pool_id).collect();
			candidates.sort();
			Some((snapshot, candidates))
		}

		/// `pools` as the batch to store for `snapshot`, if the runtime takes them.
		fn checked_pool_stake(
			snapshot: McEpochNumber,
			pools: Vec<PoolStakeHeader>,
		) -> Option<PoolStakeBatch<T>> {
			let refuse = |why: &str| {
				log::error!(
					target: "snapshot",
					"Refusing the pool stake headers of snapshot {}: {why}.",
					snapshot.0,
				);
				None
			};

			// The first snapshot is whichever complete one the node saw first; after that
			// they come in order.
			match NextSnapshot::<T>::get() {
				Some(next) if next != snapshot => return refuse("not the next snapshot"),
				_ => {},
			}
			let Some(candidates) = T::Candidates::candidates(snapshot) else {
				return refuse("its registrations are not complete");
			};
			let mut candidates: Vec<MainchainKeyHash> =
				candidates.into_iter().map(|c| c.pool_id).collect();
			candidates.sort();
			if !pools.iter().map(|p| p.pool_id).eq(candidates.iter().copied()) {
				return refuse("they do not name exactly its candidates, ascending");
			}
			for header in &pools {
				let (numerator, denominator) = header.margin;
				if denominator == 0 || numerator > denominator {
					return refuse("a margin is not a fraction of 0 to 1");
				}
				if header.owners.len() > T::MaxOwnersPerPool::get() as usize
					|| !header.owners.windows(2).all(|w| w[0] < w[1])
				{
					return refuse("a pool's owners exceed the bound or are not ascending");
				}
			}
			let Ok(pools) = PoolStakeBatch::<T>::try_from(pools) else {
				return refuse("more candidates than MaxPoolsPerSnapshot");
			};
			Some(pools)
		}

		fn store_pool_stake(snapshot: McEpochNumber, pools: PoolStakeBatch<T>) {
			let count = pools.len() as u32;
			SnapshotStakeWeights::<T>::insert(
				snapshot,
				Self::stake_weights_of(snapshot).for_snapshot(),
			);
			// The same candidates `checked_pool_stake` matched the headers against.
			let candidates: alloc::collections::BTreeMap<_, _> =
				T::Candidates::candidates(snapshot)
					.unwrap_or_default()
					.into_iter()
					.map(|c| (c.pool_id, c))
					.collect();
			let mut with_rows = Vec::new();
			let mut with_locks = Vec::new();
			for header in pools {
				let Some(candidate) = candidates.get(&header.pool_id) else { continue };
				if header.status.is_registered() && candidate.active_at_snapshot_point {
					with_locks.push(header.pool_id);
				}
				// A pool Cardano did not hold is not a candidate: its rows are not read.
				if header.delegator_count > 0 && header.status.is_registered() {
					with_rows.push(header.pool_id);
				}
				PoolStakes::<T>::insert(
					snapshot,
					header.pool_id,
					PoolStake {
						ada: header.ada,
						delegator_count: header.delegator_count,
						status: header.status,
						margin: header.margin,
						// Bounded by `checked_pool_stake`.
						owners: BoundedVec::truncate_from(header.owners),
						terms: candidate.terms,
					},
				);
			}
			LockPools::<T>::insert(snapshot, BoundedVec::truncate_from(with_locks));
			// Ascending, as `checked_pool_stake` requires of the headers.
			RowsPools::<T>::insert(snapshot, BoundedVec::truncate_from(with_rows));
			PoolStakeCount::<T>::insert(snapshot, count);
			NextSnapshot::<T>::put(McEpochNumber(snapshot.0.saturating_add(1)));
			Self::deposit_event(Event::<T>::PoolStakeStored { snapshot, pools: count });

			// Rows and locks start with the first snapshot that has headers, then follow in
			// order.
			if CurrentRows::<T>::get().is_none()
				&& NextRowsSnapshot::<T>::get().is_none_or(|next| next == snapshot)
			{
				Self::start_rows(snapshot);
			}
			if CurrentLocks::<T>::get().is_none()
				&& NextLocksSnapshot::<T>::get().is_none_or(|next| next == snapshot)
			{
				Self::start_locks(snapshot);
			}
		}

		/// Marks `snapshot` ready once both its rows and its lock pass are complete. Each goes
		/// in snapshot order, so every snapshot before it is complete too. A snapshot whose
		/// epoch is already settled stays out of selection.
		fn ready_if_complete(snapshot: McEpochNumber) {
			if !LocksComplete::<T>::get(snapshot) || !StakeRowsComplete::<T>::get(snapshot) {
				return;
			}
			if PruneThrough::<T>::get().is_some_and(|settled| snapshot <= settled) {
				return;
			}
			ReadySnapshots::<T>::mutate(|ready| {
				*ready = Some(match *ready {
					Some((oldest, _)) => (oldest, snapshot),
					None => (snapshot, snapshot),
				})
			});
			Self::deposit_event(Event::<T>::SnapshotReady { snapshot });
		}

		fn start_locks(snapshot: McEpochNumber) {
			NextLocksSnapshot::<T>::kill();
			CurrentLocks::<T>::put(LockCursor { snapshot, pool_index: 0, after: None });
		}

		fn complete_locks(snapshot: McEpochNumber) {
			CurrentLocks::<T>::kill();
			LocksComplete::<T>::insert(snapshot, true);
			Self::deposit_event(Event::<T>::LocksCompleted { snapshot });
			Self::ready_if_complete(snapshot);
			if !PruneNext::<T>::exists() {
				PruneNext::<T>::put(snapshot);
			}
			let next = McEpochNumber(snapshot.0.saturating_add(1));
			if PoolStakeCount::<T>::contains_key(next) {
				Self::start_locks(next);
			} else {
				NextLocksSnapshot::<T>::put(next);
			}
		}

		/// One block's share of the lock pass: one page of one pool's locks, at most
		/// `MaxLocksVisitedPerBlock` entries visited. Waits while lock events have not been
		/// read through the snapshot point.
		pub(crate) fn lock_pass_step() -> Weight {
			let db = T::DbWeight::get();
			let Some(mut cursor) = CurrentLocks::<T>::get() else {
				return db.reads(1);
			};
			let pools = LockPools::<T>::get(cursor.snapshot).unwrap_or_default();
			let Some(pool) = pools.get(cursor.pool_index as usize).copied() else {
				Self::complete_locks(cursor.snapshot);
				return db.reads_writes(3, 4);
			};
			let max_visited = T::MaxLocksVisitedPerBlock::get();
			let visited = db.reads(u64::from(max_visited).saturating_add(3));
			let Some((locks, next)) =
				T::Locks::locks(cursor.snapshot, pool, cursor.after, max_visited)
			else {
				return visited;
			};
			let staking = locks.iter().filter(|l| !l.is_address_lock()).count() as u32;
			let address = locks.len() as u32 - staking;
			// The source reports only the locks it counted; the rest of the page it visited
			// is charged as skipped.
			let skipped = max_visited.saturating_sub(staking + address);
			let cnight: u128 = locks.iter().map(|l| l.cnight).fold(0, u128::saturating_add);
			// Fixed with the headers, which start the pass.
			if let Some(weights) = SnapshotStakeWeights::<T>::get(cursor.snapshot) {
				let (lock_stake, reward_stake) =
					locks.iter().fold((0u128, 0u128), |(stake, reward), l| {
						(
							stake.saturating_add(weights.cnight_term(l.cnight)),
							reward.saturating_add(weights.cnight_reward_term(l.cnight)),
						)
					});
				PoolLockStake::<T>::mutate(cursor.snapshot, pool, |sum| {
					*sum = sum.saturating_add(lock_stake)
				});
				PoolLockRewardStake::<T>::mutate(cursor.snapshot, pool, |sum| {
					*sum = sum.saturating_add(reward_stake)
				});
			}
			for lock in locks {
				// Only an address lock, one without cNIGHT, names where its owner's ADA share
				// goes; a staking lock's address receives that lock's own share.
				if lock.is_address_lock() {
					let address = lock.reward_address;
					DelegatorAddresses::<T>::mutate((cursor.snapshot, pool, lock.owner), |seen| {
						*seen = Some(merge_address(*seen, address))
					});
					OwnerAddresses::<T>::mutate(cursor.snapshot, lock.owner, |seen| {
						*seen = Some(merge_address(*seen, address))
					});
				}
				SnapshotLocks::<T>::insert((cursor.snapshot, pool, lock.utxo), lock);
			}
			PoolCnight::<T>::mutate(cursor.snapshot, pool, |sum| *sum = sum.saturating_add(cnight));
			match next {
				Some(after) => cursor.after = Some(after),
				None => {
					cursor.pool_index += 1;
					cursor.after = None;
				},
			}
			if cursor.pool_index as usize >= pools.len() {
				Self::complete_locks(cursor.snapshot);
			} else {
				CurrentLocks::<T>::put(cursor);
			}
			T::WeightInfo::lock_pass_page(staking, address, skipped)
		}

		/// Records the weights noted at the start of the previous block under every epoch that
		/// block's Cardano reading reached for the first time, then notes this block's. Runs
		/// before the block's inherents, so a change made in a block counts only from the
		/// next one.
		fn record_stake_weights() -> Weight {
			let db = T::DbWeight::get();
			if let (Some(read), Some(weights)) =
				(T::Candidates::read_through(), StakeWeightsAtBlockStart::<T>::get())
			{
				match StakeWeightsRecorded::<T>::get() {
					None => {
						StakeWeightsHistory::<T>::insert(read, weights);
						StakeWeightsRecorded::<T>::put((read, read));
					},
					Some((oldest, newest)) if read > newest => {
						StakeWeightsHistory::<T>::insert(read, weights);
						StakeWeightsRecorded::<T>::put((oldest, read));
					},
					Some(_) => {},
				}
			}
			StakeWeightsAtBlockStart::<T>::put(T::StakeWeights::get());
			db.reads_writes(4, 3)
		}

		/// The stake weights snapshot `snapshot` takes: the first record at or after the
		/// epoch whose end is its snapshot point, `snapshot - SNAPSHOT_POINT_EPOCH_OFFSET`; the
		/// oldest when every record is newer; the current values when none is old enough yet,
		/// which a snapshot whose registration point is final never meets.
		pub(crate) fn stake_weights_of(snapshot: McEpochNumber) -> StakeWeights {
			let Some((oldest, newest)) = StakeWeightsRecorded::<T>::get() else {
				return T::StakeWeights::get();
			};
			let target = snapshot.0.saturating_sub(SNAPSHOT_POINT_EPOCH_OFFSET).max(oldest.0);
			(target..=newest.0)
				.find_map(|epoch| StakeWeightsHistory::<T>::get(McEpochNumber(epoch)))
				.unwrap_or_else(T::StakeWeights::get)
		}

		/// The pool's virtual stake (MIP rule 19): its delegators' terms plus its locks' terms,
		/// each term floored before the sum. Complete once the snapshot is ready.
		fn virtual_stake(snapshot: McEpochNumber, pool_id: MainchainKeyHash) -> u128 {
			PoolAdaStake::<T>::get(snapshot, pool_id)
				.saturating_add(PoolLockStake::<T>::get(snapshot, pool_id))
		}

		/// Whether `snapshot` is ready for committee selection.
		pub fn is_ready(snapshot: McEpochNumber) -> bool {
			ReadySnapshots::<T>::get()
				.is_some_and(|(oldest, newest)| oldest <= snapshot && snapshot <= newest)
		}

		/// The snapshot committee selection takes for Cardano epoch `for_mc_epoch`: its own,
		/// `None` while that is not ready (MIP rule 24).
		pub fn selection_snapshot(for_mc_epoch: McEpochNumber) -> Option<McEpochNumber> {
			Self::is_ready(for_mc_epoch).then_some(for_mc_epoch)
		}

		/// The registered candidates committee selection weighs for Cardano epoch
		/// `for_mc_epoch`, from [`Self::selection_snapshot`], with that snapshot: each with
		/// its virtual stake, saturated to `u64`, ascending by pool. Pools Cardano did not
		/// hold as registered and pools whose virtual stake is 0 are left out (MIP rule 24).
		pub fn selection_stake(
			for_mc_epoch: McEpochNumber,
		) -> Option<(McEpochNumber, Vec<(MainchainKeyHash, u64)>)> {
			let snapshot = Self::selection_snapshot(for_mc_epoch)?;
			let mut stakes: Vec<(MainchainKeyHash, u64)> = PoolStakes::<T>::iter_prefix(snapshot)
				.filter(|(_, stake)| stake.status.is_registered())
				.map(|(pool_id, _)| {
					let virtual_stake = Self::virtual_stake(snapshot, pool_id);
					(pool_id, u64::try_from(virtual_stake).unwrap_or(u64::MAX))
				})
				.filter(|(_, virtual_stake)| *virtual_stake > 0)
				.collect();
			stakes.sort_by_key(|(pool_id, _)| *pool_id);
			Some((snapshot, stakes))
		}

		/// The ADA delegators of `pool_id` in `snapshot`, each with where its share goes, and
		/// the pool's pledge: the rows of its certificate owners, who are not paid as
		/// delegators. `None` until the snapshot's rows and lock pass are both in.
		pub fn pool_payees(
			snapshot: McEpochNumber,
			pool_id: MainchainKeyHash,
		) -> Option<PoolPayees> {
			if !LocksComplete::<T>::get(snapshot) {
				return None;
			}
			let stake = PoolStakes::<T>::get(snapshot, pool_id)?;
			let mut pledge: u64 = 0;
			let mut delegators = Vec::new();
			for (credential, lovelace) in Self::stake_rows(snapshot, pool_id)? {
				if matches!(credential, StakeCredential::Key(hash) if stake.owners.contains(&hash))
				{
					pledge = pledge.saturating_add(lovelace);
					continue;
				}
				let payout = match DelegatorAddresses::<T>::get((snapshot, pool_id, credential)) {
					Some(LockAddresses::Single(address)) => DelegatorPayout::Address(address),
					Some(LockAddresses::Conflict) | None => DelegatorPayout::Escrow,
				};
				delegators.push(DelegatorPayee { credential, lovelace, payout });
			}
			Some(PoolPayees { pledge, delegators })
		}

		/// The address the escrow of `credential` is released to with `snapshot`: the one all
		/// of its counting address locks there name, whatever their pool.
		pub fn escrow_release_address(
			snapshot: McEpochNumber,
			credential: StakeCredential,
		) -> Option<[u8; 32]> {
			if !LocksComplete::<T>::get(snapshot) {
				return None;
			}
			match OwnerAddresses::<T>::get(snapshot, credential)? {
				LockAddresses::Single(address) => Some(address),
				LockAddresses::Conflict => None,
			}
		}

		/// Holds `amount` STAR in escrow under `credential`, for settlement to call when a
		/// delegator's share has no address.
		pub fn credit_escrow(credential: StakeCredential, amount: u128) {
			Escrow::<T>::mutate(credential, |balance| *balance = balance.saturating_add(amount));
		}

		/// Takes the whole escrow of `credential`, with the address `snapshot` releases it to,
		/// for settlement to pay; leaves it untouched when there is no address or nothing held.
		pub fn release_escrow(
			snapshot: McEpochNumber,
			credential: StakeCredential,
		) -> Option<([u8; 32], u128)> {
			let address = Self::escrow_release_address(snapshot, credential)?;
			let amount = Escrow::<T>::take(credential);
			if amount == 0 {
				return None;
			}
			Some((address, amount))
		}

		/// The stake weights `snapshot` took, once its headers are in.
		pub fn stake_weights(snapshot: McEpochNumber) -> Option<StakeWeights> {
			SnapshotStakeWeights::<T>::get(snapshot)
		}

		/// The `cnight_weight` `snapshot` took, once its headers are in.
		pub fn cnight_weight(snapshot: McEpochNumber) -> Option<(u64, u64)> {
			Self::stake_weights(snapshot).map(|weights| weights.cnight)
		}

		/// The `ada_weight` `snapshot` took, once its headers are in.
		pub fn ada_weight(snapshot: McEpochNumber) -> Option<(u64, u64)> {
			Self::stake_weights(snapshot).map(|weights| weights.ada)
		}

		/// The `ada_reward_weight` `snapshot` took, once its headers are in.
		pub fn ada_reward_weight(snapshot: McEpochNumber) -> Option<(u64, u64)> {
			Self::stake_weights(snapshot).map(|weights| weights.ada_reward)
		}

		/// The `cnight_reward_weight` `snapshot` took, once its headers are in.
		pub fn cnight_reward_weight(snapshot: McEpochNumber) -> Option<(u64, u64)> {
			Self::stake_weights(snapshot).map(|weights| weights.cnight_reward)
		}

		/// `s` of the reward split (NIGHT block rewards MIP, Epoch reward split): the pool's
		/// rows, its owners' included, and its counting locks, each weighed with the
		/// snapshot's reward weights and floored before the sum. Complete once the snapshot's
		/// rows and lock pass are in.
		pub fn reward_stake(snapshot: McEpochNumber, pool_id: MainchainKeyHash) -> u128 {
			PoolAdaRewardStake::<T>::get(snapshot, pool_id)
				.saturating_add(PoolLockRewardStake::<T>::get(snapshot, pool_id))
		}

		/// The rewards of every Cardano epoch up to `settled` are settled: selection stops taking
		/// their snapshots, and they are removed, oldest first, once complete.
		pub fn prune_through(settled: McEpochNumber) {
			ReadySnapshots::<T>::mutate(|ready| {
				if let Some((oldest, newest)) = *ready {
					let oldest = oldest.max(McEpochNumber(settled.0.saturating_add(1)));
					*ready = (oldest <= newest).then_some((oldest, newest));
				}
			});
			PruneThrough::<T>::mutate(|through| {
				*through = Some(through.map_or(settled, |t| t.max(settled)))
			});
		}

		/// One block's share of pruning the NIGHT staking pallet's spent locks that no remaining
		/// snapshot reads, up to `MaxPrunedPerBlock` of them.
		fn prune_locks_step() -> Weight {
			let db = T::DbWeight::get();
			let Some(target) = LockPruneTarget::<T>::get() else {
				return db.reads(1);
			};
			let max = T::MaxPrunedPerBlock::get();
			let removed = T::Locks::prune_spent(target, max);
			if removed < max {
				LockPruneTarget::<T>::kill();
			}
			// Each removed lock: its index entry and the lock.
			db.reads_writes(
				u64::from(removed).saturating_add(3),
				u64::from(removed).saturating_mul(2).saturating_add(2),
			)
		}

		/// One block's share of pruning the registrations pallet's inactive registrations that
		/// no remaining snapshot reads, up to `MaxPrunedPerBlock` of them.
		fn prune_registrations_step() -> Weight {
			let db = T::DbWeight::get();
			let Some(target) = RegistrationPruneTarget::<T>::get() else {
				return db.reads(1);
			};
			let max = T::MaxPrunedPerBlock::get();
			let removed = T::Candidates::prune_inactive(target, max);
			if removed < max {
				RegistrationPruneTarget::<T>::kill();
			}
			// Each removed registration: its index entry, the record, its crch entry and the
			// count.
			db.reads_writes(
				u64::from(removed).saturating_mul(3).saturating_add(3),
				u64::from(removed).saturating_mul(4).saturating_add(2),
			)
		}

		/// One block's share of pruning: up to `MaxPrunedPerBlock` entries of the snapshot at
		/// the head of the queue, one storage item at a time.
		fn prune_step() -> Weight {
			let db = T::DbWeight::get();
			let (Some(snapshot), Some(through)) = (PruneNext::<T>::get(), PruneThrough::<T>::get())
			else {
				return db.reads(2);
			};
			// A snapshot is removed whole once it is complete; one still being built waits.
			if snapshot > through
				|| !LocksComplete::<T>::get(snapshot)
				|| !StakeRowsComplete::<T>::get(snapshot)
			{
				return db.reads(4);
			}
			let limit = T::MaxPrunedPerBlock::get();
			let step = PruneStep::<T>::get();
			// How many entries a `clear_prefix` call removed, and whether it removed the last.
			macro_rules! cleared {
				($result:expr) => {{
					let result = $result;
					(result.unique, result.maybe_cursor.is_none())
				}};
			}
			// Each call clears at most `limit` entries; the item is done once nothing is left.
			let (removed, done) = match step {
				0 => cleared!(PoolStakes::<T>::clear_prefix(snapshot, limit, None)),
				1 => cleared!(StakeRows::<T>::clear_prefix((snapshot,), limit, None)),
				2 => cleared!(StakeRowsChunks::<T>::clear_prefix(snapshot, limit, None)),
				3 => cleared!(SnapshotLocks::<T>::clear_prefix((snapshot,), limit, None)),
				4 => cleared!(PoolCnight::<T>::clear_prefix(snapshot, limit, None)),
				5 => cleared!(PoolLockStake::<T>::clear_prefix(snapshot, limit, None)),
				6 => cleared!(DelegatorAddresses::<T>::clear_prefix((snapshot,), limit, None)),
				7 => cleared!(OwnerAddresses::<T>::clear_prefix(snapshot, limit, None)),
				8 => cleared!(PoolAdaStake::<T>::clear_prefix(snapshot, limit, None)),
				9 => cleared!(PoolLockRewardStake::<T>::clear_prefix(snapshot, limit, None)),
				10 => cleared!(PoolAdaRewardStake::<T>::clear_prefix(snapshot, limit, None)),
				_ => {
					PoolStakeCount::<T>::remove(snapshot);
					RowsPools::<T>::remove(snapshot);
					StakeRowsComplete::<T>::remove(snapshot);
					LockPools::<T>::remove(snapshot);
					LocksComplete::<T>::remove(snapshot);
					SnapshotStakeWeights::<T>::remove(snapshot);
					// TODO: prune `StakeWeightsHistory` records no remaining snapshot reads: one
					// small entry per Cardano epoch.
					PruneNext::<T>::put(McEpochNumber(snapshot.0.saturating_add(1)));
					PruneStep::<T>::kill();
					let newest = |target: &mut Option<McEpochNumber>| {
						*target = Some(target.map_or(snapshot, |t| t.max(snapshot)))
					};
					LockPruneTarget::<T>::mutate(newest);
					RegistrationPruneTarget::<T>::mutate(newest);
					Self::deposit_event(Event::<T>::SnapshotPruned { snapshot });
					return db.reads_writes(3, 10);
				},
			};
			if done {
				PruneStep::<T>::put(step.saturating_add(1));
			}
			db.reads_writes(2, u64::from(removed).saturating_add(1))
		}

		/// Starts Phase 2 of `snapshot`, or completes it at once when no candidate has
		/// delegators.
		fn start_rows(snapshot: McEpochNumber) {
			if RowsPools::<T>::get(snapshot).is_some_and(|pools| !pools.is_empty()) {
				CurrentRows::<T>::put(RowsCursor {
					snapshot,
					pool_index: 0,
					after: None,
					rows: 0,
					lovelace: 0,
					chunks: 0,
				});
			} else {
				Self::complete_rows(snapshot);
			}
		}

		fn complete_rows(snapshot: McEpochNumber) {
			CurrentRows::<T>::kill();
			StakeRowsComplete::<T>::insert(snapshot, true);
			Self::deposit_event(Event::<T>::StakeRowsCompleted { snapshot });
			Self::ready_if_complete(snapshot);
			let next = McEpochNumber(snapshot.0.saturating_add(1));
			if PoolStakeCount::<T>::contains_key(next) {
				NextRowsSnapshot::<T>::kill();
				Self::start_rows(next);
			} else {
				NextRowsSnapshot::<T>::put(next);
			}
		}

		/// Where Phase 2 stands, for the node to read on from.
		pub fn next_stake_rows() -> Option<StakeRowsRequest> {
			let cursor = CurrentRows::<T>::get()?;
			let pools = RowsPools::<T>::get(cursor.snapshot)?;
			Some(StakeRowsRequest {
				snapshot: cursor.snapshot,
				pools: pools.into_iter().skip(cursor.pool_index as usize).collect(),
				after: cursor.after,
				max_rows: T::MaxStakeRowsPerBlock::get(),
			})
		}

		/// Walks `rows` from the cursor, as storing them would: the cursor after them, and
		/// each pool's rows with the chunk index they go to. `None`, logged, when they do
		/// not continue the cursor or do not fit their headers.
		#[allow(clippy::type_complexity)]
		fn walk_stake_rows(
			snapshot: McEpochNumber,
			rows: &[StakeRow],
		) -> Option<(
			RowsCursor,
			Vec<(MainchainKeyHash, u32, Vec<(StakeCredential, u64)>)>,
			Vec<(MainchainKeyHash, u32)>,
		)> {
			let refuse = |why: &str| {
				log::error!(
					target: "snapshot",
					"Refusing the stake rows of snapshot {}: {why}.",
					snapshot.0,
				);
				None
			};
			let Some(mut cursor) = CurrentRows::<T>::get().filter(|c| c.snapshot == snapshot)
			else {
				return refuse("its rows are not due");
			};
			if rows.is_empty() {
				return refuse("an empty page");
			}
			let pools = RowsPools::<T>::get(snapshot).unwrap_or_default();
			let header = |pool: &MainchainKeyHash| PoolStakes::<T>::get(snapshot, pool);

			let mut chunks: Vec<(MainchainKeyHash, u32, Vec<(StakeCredential, u64)>)> = Vec::new();
			// Pools whose rows this page completes, with their chunk count.
			let mut completed: Vec<(MainchainKeyHash, u32)> = Vec::new();
			for row in rows {
				let Some(pool) = pools.get(cursor.pool_index as usize).copied() else {
					return refuse("rows past the last pool");
				};
				if row.pool_id != pool {
					return refuse("a row of another pool than the one in progress");
				}
				if cursor.after.is_some_and(|after| row.credential <= after) {
					return refuse("rows not ascending by credential");
				}
				let Some(stake) = header(&pool) else {
					return refuse("a pool without a header");
				};
				cursor.after = Some(row.credential);
				cursor.rows += 1;
				cursor.lovelace = match cursor.lovelace.checked_add(row.lovelace) {
					Some(sum) if sum <= stake.ada => sum,
					_ => return refuse("a pool's rows exceed its ADA stake"),
				};
				if cursor.rows > stake.delegator_count {
					return refuse("a pool's rows exceed its delegator count");
				}
				match chunks.last_mut() {
					Some((p, _, chunk)) if *p == pool => chunk.push((row.credential, row.lovelace)),
					_ => chunks.push((
						pool,
						cursor.chunks,
						alloc::vec![(row.credential, row.lovelace)],
					)),
				}
				if cursor.rows == stake.delegator_count {
					if cursor.lovelace != stake.ada {
						return refuse("a pool's rows do not add up to its ADA stake");
					}
					completed.push((pool, cursor.chunks + 1));
					cursor.pool_index += 1;
					cursor.after = None;
					cursor.rows = 0;
					cursor.lovelace = 0;
					cursor.chunks = 0;
				}
			}
			// A pool the page left unfinished has one more chunk stored.
			if chunks.last().is_some_and(|(p, _, _)| {
				pools.get(cursor.pool_index as usize) == Some(p) && cursor.rows > 0
			}) {
				cursor.chunks += 1;
			}
			Some((cursor, chunks, completed))
		}

		fn checked_stake_rows(snapshot: McEpochNumber, rows: &[StakeRow]) -> Option<()> {
			Self::walk_stake_rows(snapshot, rows).map(|_| ())
		}

		fn store_stake_rows(snapshot: McEpochNumber, rows: StakeRowsBatch<T>) {
			// Checked by `checked_stake_rows` against this same state.
			let Some((cursor, chunks, completed)) = Self::walk_stake_rows(snapshot, &rows) else {
				return;
			};
			// Fixed with the headers, which come before any row.
			let weights = SnapshotStakeWeights::<T>::get(snapshot);
			for (pool, index, chunk) in chunks {
				if let Some(weights) = weights {
					let (ada_stake, reward_stake) =
						chunk.iter().fold((0u128, 0u128), |(stake, reward), (_, lovelace)| {
							(
								stake.saturating_add(weights.ada_term(*lovelace)),
								reward.saturating_add(weights.ada_reward_term(*lovelace)),
							)
						});
					PoolAdaStake::<T>::mutate(snapshot, pool, |sum| {
						*sum = sum.saturating_add(ada_stake)
					});
					PoolAdaRewardStake::<T>::mutate(snapshot, pool, |sum| {
						*sum = sum.saturating_add(reward_stake)
					});
				}
				StakeRows::<T>::insert(
					(snapshot, pool, index),
					StakeRowsChunk::<T>::truncate_from(chunk),
				);
			}
			for (pool, count) in completed {
				StakeRowsChunks::<T>::insert(snapshot, pool, count);
			}
			let total = RowsPools::<T>::decode_len(snapshot).unwrap_or(0) as u32;
			if cursor.pool_index >= total {
				Self::complete_rows(snapshot);
			} else {
				CurrentRows::<T>::put(cursor);
			}
		}

		/// The candidates of `snapshot`, ascending by pool, once its headers are stored;
		/// each one's cNIGHT once the lock pass has walked all of them.
		pub fn pool_stake(snapshot: McEpochNumber) -> Option<Vec<SnapshotPool>> {
			PoolStakeCount::<T>::get(snapshot)?;
			let locks_complete = LocksComplete::<T>::get(snapshot);
			let ready = locks_complete && StakeRowsComplete::<T>::get(snapshot);
			let mut pools: Vec<SnapshotPool> = PoolStakes::<T>::iter_prefix(snapshot)
				.map(|(pool_id, stake)| SnapshotPool {
					header: PoolStakeHeader {
						pool_id,
						ada: stake.ada,
						delegator_count: stake.delegator_count,
						status: stake.status,
						margin: stake.margin,
						owners: stake.owners.into_inner(),
					},
					terms: stake.terms,
					cnight: locks_complete.then(|| PoolCnight::<T>::get(snapshot, pool_id)),
					virtual_stake: ready.then(|| {
						if stake.status.is_registered() {
							Self::virtual_stake(snapshot, pool_id)
						} else {
							0
						}
					}),
				})
				.collect();
			pools.sort_by_key(|p| p.header.pool_id);
			Some(pools)
		}

		/// The locks that count for `pool_id` in `snapshot`, ascending by UTXO, once the
		/// lock pass has walked all of the snapshot's candidates.
		pub fn snapshot_locks(
			snapshot: McEpochNumber,
			pool_id: MainchainKeyHash,
		) -> Option<Vec<SnapshotLock>> {
			if !LocksComplete::<T>::get(snapshot) {
				return None;
			}
			PoolStakes::<T>::get(snapshot, pool_id)?;
			Some(SnapshotLocks::<T>::iter_prefix_values((snapshot, pool_id)).collect())
		}

		/// The rows of `pool_id` in `snapshot`, ascending by credential, once all of the
		/// snapshot's rows are in. A candidate with no delegators has none.
		pub fn stake_rows(
			snapshot: McEpochNumber,
			pool_id: MainchainKeyHash,
		) -> Option<Vec<(StakeCredential, u64)>> {
			if !StakeRowsComplete::<T>::get(snapshot) {
				return None;
			}
			PoolStakes::<T>::get(snapshot, pool_id)?;
			let chunks = StakeRowsChunks::<T>::get(snapshot, pool_id).unwrap_or(0);
			Some(
				(0..chunks)
					.flat_map(|i| StakeRows::<T>::get((snapshot, pool_id, i)).unwrap_or_default())
					.collect(),
			)
		}
	}

	#[cfg(feature = "runtime-benchmarks")]
	impl<T: Config> Pallet<T> {
		/// Stores `pool` as a registered candidate of `snapshot`, which is then ready and
		/// complete: its header with `terms`, `margin` and `owners`, `rows` as its stake rows,
		/// `locks` as its counting locks, each of `addresses` as the one address a credential's
		/// address locks name for the pool and across pools, and `weights`.
		#[allow(clippy::too_many_arguments)]
		pub fn set_up_benchmark_pool(
			snapshot: McEpochNumber,
			pool: MainchainKeyHash,
			terms: CandidateTerms,
			margin: (u64, u64),
			owners: Vec<[u8; 28]>,
			rows: Vec<(StakeCredential, u64)>,
			locks: Vec<SnapshotLock>,
			addresses: Vec<(StakeCredential, [u8; 32])>,
			weights: StakeWeights,
		) {
			SnapshotStakeWeights::<T>::insert(snapshot, weights);
			PoolStakes::<T>::insert(
				snapshot,
				pool,
				PoolStake {
					ada: rows.iter().map(|(_, lovelace)| *lovelace).sum(),
					delegator_count: rows.len() as u32,
					status: PoolStatus::Registered,
					margin,
					owners: BoundedVec::truncate_from(owners),
					terms,
				},
			);
			let ada_reward: u128 =
				rows.iter().map(|(_, lovelace)| weights.ada_reward_term(*lovelace)).sum();
			let lock_reward: u128 =
				locks.iter().map(|lock| weights.cnight_reward_term(lock.cnight)).sum();
			PoolAdaRewardStake::<T>::insert(snapshot, pool, ada_reward);
			PoolLockRewardStake::<T>::insert(snapshot, pool, lock_reward);
			let chunk_len = T::MaxStakeRowsPerBlock::get().max(1) as usize;
			let mut chunks = 0;
			for (index, chunk) in rows.chunks(chunk_len).enumerate() {
				StakeRows::<T>::insert(
					(snapshot, pool, index as u32),
					StakeRowsChunk::<T>::truncate_from(chunk.to_vec()),
				);
				chunks += 1;
			}
			StakeRowsChunks::<T>::insert(snapshot, pool, chunks);
			for lock in locks {
				SnapshotLocks::<T>::insert((snapshot, pool, lock.utxo), lock);
			}
			for (credential, address) in addresses {
				DelegatorAddresses::<T>::insert(
					(snapshot, pool, credential),
					LockAddresses::Single(address),
				);
				OwnerAddresses::<T>::insert(snapshot, credential, LockAddresses::Single(address));
			}
			PoolStakeCount::<T>::insert(snapshot, 1);
			StakeRowsComplete::<T>::insert(snapshot, true);
			LocksComplete::<T>::insert(snapshot, true);
			ReadySnapshots::<T>::put((snapshot, snapshot));
		}

		/// Holds `amount` in escrow under `credential`, released with `snapshot` to `address`.
		pub fn set_up_benchmark_escrow(
			snapshot: McEpochNumber,
			credential: StakeCredential,
			amount: u128,
			address: [u8; 32],
		) {
			Escrow::<T>::insert(credential, amount);
			OwnerAddresses::<T>::insert(snapshot, credential, LockAddresses::Single(address));
			LocksComplete::<T>::insert(snapshot, true);
		}
	}

	/// How many pools a Phase 2 page touches: its rows come grouped by pool.
	pub(crate) fn pools_on_page(rows: &[StakeRow]) -> u32 {
		let changes = rows.windows(2).filter(|w| w[0].pool_id != w[1].pool_id).count() as u32;
		if rows.is_empty() { 0 } else { changes + 1 }
	}

	/// One more lock's address on top of what the owner's other locks named.
	fn merge_address(seen: Option<LockAddresses>, address: [u8; 32]) -> LockAddresses {
		match seen {
			None => LockAddresses::Single(address),
			Some(LockAddresses::Single(previous)) if previous == address => {
				LockAddresses::Single(address)
			},
			Some(_) => LockAddresses::Conflict,
		}
	}
}
