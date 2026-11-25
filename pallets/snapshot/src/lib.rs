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
//! Snapshot `S` is filled in phases, each an inherent every node checks against its own
//! db-sync, as registrations and locks are. This pallet holds Phase 1 so far: one
//! [`PoolStakeHeader`] per registered candidate of `S`, sent once `S`'s registration point
//! is final, since that decides the candidates.
//!
//! ## Which snapshot comes next
//!
//! Snapshots are taken in order, none skipped, starting from the latest one whose
//! registrations are complete when the chain first has any. A node that lags takes the
//! snapshots it missed one block at a time.
//!
//! ## What the runtime checks
//!
//! The candidates are the runtime's own: a header set is accepted only if it names every
//! registered candidate of the snapshot and nothing else, in ascending order. The stake
//! and the certificates are Cardano's, which only db-sync can state, so for those the
//! block's author and every verifier compare their own reading.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use frame_support::{
	dispatch::{Pays, PostDispatchInfo},
	pallet_prelude::*,
};
use frame_system::pallet_prelude::*;
use midnight_primitives_snapshot::{INHERENT_IDENTIFIER, InherentError, PoolStakeHeaders};
pub use pallet::*;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

pub mod weights;

/// The registered candidates of each snapshot, as the registrations pallet holds them.
pub trait SnapshotCandidates {
	/// The pools that are registered candidates of `snapshot` (MIP rule 18), or `None`
	/// while its registrations are not complete.
	fn candidates(snapshot: McEpochNumber) -> Option<alloc::vec::Vec<MainchainKeyHash>>;

	/// The latest snapshot whose registrations are complete, if any.
	fn latest_complete() -> Option<McEpochNumber>;
}

use sidechain_domain::{MainchainKeyHash, McEpochNumber};

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use super::*;
	use crate::weights::WeightInfo;
	use alloc::vec::Vec;
	use midnight_primitives_snapshot::PoolStakeHeader;

	/// One block's Phase 1 batch: every candidate of one snapshot.
	pub type PoolStakeBatch<T> = BoundedVec<PoolStakeHeader, <T as Config>::MaxPoolsPerSnapshot>;

	const STORAGE_VERSION: StorageVersion = StorageVersion::new(0);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// Who the registered candidates of a snapshot are.
		type Candidates: SnapshotCandidates;

		/// How many candidates one snapshot may hold: Phase 1 carries them all in one
		/// inherent.
		#[pallet::constant]
		type MaxPoolsPerSnapshot: Get<u32>;

		/// How many owners a pool's certificate may name.
		#[pallet::constant]
		type MaxOwnersPerPool: Get<u32>;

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
		/// Whether Cardano no longer held the pool as registered at the snapshot point.
		pub retired: bool,
		/// The certificate's margin, numerator then denominator.
		pub margin: (u64, u64),
		/// The certificate's owners, ascending.
		pub owners: BoundedVec<[u8; 28], MaxOwners>,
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
	}

	#[pallet::error]
	pub enum Error<T> {
		/// Only one snapshot inherent is allowed per block.
		InherentAlreadyExecuted,
		/// The headers are not the next snapshot's, or do not name exactly its candidates.
		UnexpectedPoolStake,
	}

	#[pallet::inherent]
	impl<T: Config> ProvideInherent for Pallet<T> {
		type Call = Call<T>;
		type Error = InherentError;
		const INHERENT_IDENTIFIER: InherentIdentifier = INHERENT_IDENTIFIER;

		fn create_inherent(data: &InherentData) -> Option<Self::Call> {
			let headers = match Self::headers_from_inherent_data(data) {
				Ok(Some(headers)) => headers,
				Ok(None) => return None,
				Err(e) => {
					log::error!(target: "snapshot", "Failed to decode inherent data: {e:?}");
					return None;
				},
			};
			let (snapshot, pools) = Self::proposable(headers)?;
			Some(Call::set_pool_stake { snapshot, pools })
		}

		fn check_inherent(call: &Self::Call, data: &InherentData) -> Result<(), Self::Error> {
			let Call::set_pool_stake { snapshot, pools } = call else {
				return Ok(());
			};
			let headers =
				Self::headers_from_inherent_data(data)?.ok_or(InherentError::Unexpected)?;
			// Compared against what this node would itself propose: an observation it
			// would not propose is one it does not accept either.
			let (expected_snapshot, expected) =
				Self::proposable(headers).ok_or(InherentError::Unexpected)?;
			if expected_snapshot != *snapshot || expected.as_slice() != pools.as_slice() {
				return Err(InherentError::Mismatch);
			}
			Ok(())
		}

		fn is_inherent(call: &Self::Call) -> bool {
			matches!(call, Call::set_pool_stake { .. })
		}

		fn is_inherent_required(data: &InherentData) -> Result<Option<Self::Error>, Self::Error> {
			let Some(headers) = Self::headers_from_inherent_data(data)? else {
				return Ok(None);
			};
			// Required exactly when proposable, or a node that drops the inherent
			// rejects its own block.
			Ok(Self::proposable(headers).map(|_| InherentError::Missing))
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
			// Pre-account for the on_finalize write that clears the flag.
			T::DbWeight::get().writes(1)
		}

		fn on_finalize(_n: BlockNumberFor<T>) {
			InherentExecutedThisBlock::<T>::kill();
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Stores the pool stake headers of `snapshot` (Phase 1) and moves on to the
		/// next snapshot.
		#[pallet::call_index(0)]
		#[pallet::weight((
			T::WeightInfo::set_pool_stake(pools.len() as u32),
			DispatchClass::Mandatory
		))]
		pub fn set_pool_stake(
			origin: OriginFor<T>,
			snapshot: McEpochNumber,
			pools: PoolStakeBatch<T>,
		) -> DispatchResultWithPostInfo {
			ensure_none(origin)?;
			ensure!(!InherentExecutedThisBlock::<T>::get(), Error::<T>::InherentAlreadyExecuted);
			// Unreachable through the inherent, which `proposable` already checks.
			ensure!(
				Self::proposable(PoolStakeHeaders { snapshot, pools: pools.to_vec() }).is_some(),
				Error::<T>::UnexpectedPoolStake
			);
			InherentExecutedThisBlock::<T>::put(true);

			let count = pools.len() as u32;
			for header in pools {
				PoolStakes::<T>::insert(
					snapshot,
					header.pool_id,
					PoolStake {
						ada: header.ada,
						delegator_count: header.delegator_count,
						retired: header.retired,
						margin: header.margin,
						// Bounded by `proposable`.
						owners: BoundedVec::truncate_from(header.owners),
					},
				);
			}
			PoolStakeCount::<T>::insert(snapshot, count);
			NextSnapshot::<T>::put(McEpochNumber(snapshot.0.saturating_add(1)));
			Self::deposit_event(Event::<T>::PoolStakeStored { snapshot, pools: count });

			Ok(PostDispatchInfo {
				actual_weight: Some(T::WeightInfo::set_pool_stake(count)),
				pays_fee: Pays::No,
			})
		}
	}

	impl<T: Config> Pallet<T> {
		fn headers_from_inherent_data(
			data: &InherentData,
		) -> Result<Option<PoolStakeHeaders>, InherentError> {
			data.get_data::<PoolStakeHeaders>(&INHERENT_IDENTIFIER)
				.map_err(|_| InherentError::DecodeFailed)
		}

		/// The snapshot whose Phase 1 the runtime takes next, with its candidates
		/// ascending, or `None` while there is none to take.
		pub fn next_pool_stake() -> Option<(McEpochNumber, Vec<MainchainKeyHash>)> {
			let snapshot = match NextSnapshot::<T>::get() {
				Some(next) => next,
				None => T::Candidates::latest_complete()?,
			};
			let mut candidates = T::Candidates::candidates(snapshot)?;
			candidates.sort();
			Some((snapshot, candidates))
		}

		/// The call these headers should become, if they should become one: the single
		/// condition behind `create_inherent`, `check_inherent` and `is_inherent_required`.
		fn proposable(headers: PoolStakeHeaders) -> Option<(McEpochNumber, PoolStakeBatch<T>)> {
			let PoolStakeHeaders { snapshot, pools } = headers;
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
			let Some(mut candidates) = T::Candidates::candidates(snapshot) else {
				return refuse("its registrations are not complete");
			};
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
			Some((snapshot, pools))
		}

		/// The pool stake headers of `snapshot`, ascending by pool, once stored.
		pub fn pool_stake(snapshot: McEpochNumber) -> Option<Vec<PoolStakeHeader>> {
			PoolStakeCount::<T>::get(snapshot)?;
			let mut pools: Vec<PoolStakeHeader> = PoolStakes::<T>::iter_prefix(snapshot)
				.map(|(pool_id, stake)| PoolStakeHeader {
					pool_id,
					ada: stake.ada,
					delegator_count: stake.delegator_count,
					retired: stake.retired,
					margin: stake.margin,
					owners: stake.owners.into_inner(),
				})
				.collect();
			pools.sort_by_key(|p| p.pool_id);
			Some(pools)
		}
	}
}
