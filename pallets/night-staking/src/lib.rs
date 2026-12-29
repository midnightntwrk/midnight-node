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

//! # NIGHT Staking Pallet
//!
//! Observes delegation locks on Cardano and keeps what the stake snapshots read of them.
//!
//! Implemented against the NIGHT Staking on Cardano MIP at
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/774a0503298c2c89be1a1accdf061f50d090abe7/mips/mip-xxxx-night-staking-on-cardano.md>.
//! Rule numbers refer to that revision. Rule 11 places lock reading in
//! `pallet_cnight_observation`; it is a pallet of its own until the two are merged.
//!
//! ## Locked cNIGHT generates no DUST
//!
//! Rule 15 excludes from DUST generation every cNIGHT UTXO whose payment credential is the
//! `night_staking` script, whatever its stake credential. Nothing on Midnight filters on that
//! script: the exclusion rests on the Cardano contract. `night_staking` refuses a lock output
//! with a stake credential (rule 2, Output), so every lock sits at the script's enterprise
//! address, and the cNIGHT observation, which reads cNIGHT only at base addresses (it maps a
//! holder by its stake credential), never sees a lock. A version of the contract that allowed
//! a stake credential on a lock would need that filter in the observation's data source.
//!
//! ## Storage: one entry per lock, no copies
//!
//! A lock is its UTXO, stored under `(pool_id, utxo)` so a pool's locks are one prefix.
//! An entry is written when its lock is created and marked once, with the Cardano epoch
//! that spent it; the lock is never rewritten in place. Snapshot `S` counts every lock
//! created before its snapshot point, the start of Cardano epoch `S - 3`, and not spent
//! by then ([`LockEntry::unspent_at_snapshot_point`]), so every snapshot still to be
//! built reads the same map.
//!
//! - **Lock** creates an entry.
//! - **Update** spends one and creates its replacement.
//! - **Unbond** spends one. Its output is unbonding and counts for nothing (rule 14),
//!   so it is not stored.
//! - **Unlock** spends one if it is stored; the unbonding output it usually spends is
//!   not.
//!
//! A change made in epoch `Y` counts from snapshot `Y + 4`, the first whose snapshot
//! point follows it.
//!
//! ## Activation
//!
//! Observation starts at the Cardano position the pallet is configured with, and locks
//! created before it are disregarded: they count for no snapshot, and spending one is
//! ignored. No data is migrated in; see the candidate registrations pallet's crate docs.
//!
//! ## Removal
//!
//! A lock spent in the epoch that created it is counted by no snapshot and is removed
//! at once. Any other spent lock is still read by snapshots up to `spent_in + 3`, and
//! [`Pallet::prune_spent`] removes it once the caller says that snapshot is settled.
//! The snapshot pallet calls it once it has removed a snapshot.
//!
//! ## Flooding
//!
//! The map is not bounded. Each entry costs its creator a Cardano transaction and the
//! ADA the lock holds, kept across at least one epoch boundary for the entry to outlive
//! its creation epoch; a lock with no cNIGHT can be unlocked at once (rule 4), so that
//! is the whole cost. Reading is bounded per block (rule 27), so a flood delays lock
//! reading and nothing else, and [`Pallet::locks_of_pool`] bounds a page by entries
//! visited, not returned.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use frame_support::{
	dispatch::{Pays, PostDispatchInfo},
	pallet_prelude::*,
};
use frame_system::pallet_prelude::*;
use midnight_primitives_night_staking::{INHERENT_IDENTIFIER, InherentError, LockObservation};
pub use pallet::*;

pub mod config;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

pub mod weights;

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use alloc::vec::Vec;
	use midnight_primitives_night_staking::{
		CARDANO_BECH32_ADDRESS_MAX_LENGTH, CardanoTxPosition, LockEntry, LockRef, LockTerms,
		LocksPage, ObservedLockEvent, SNAPSHOT_EPOCH_OFFSET, StakingAction, snapshot_point_read,
	};
	use sidechain_domain::{
		MainchainKeyHash, McEpochNumber, UtxoId,
		cardano_address::validate_enterprise_script_address,
	};

	use crate::config::NightStakingGenesis;
	use crate::weights::WeightInfo;

	use super::*;

	/// Bech32 Cardano address, bounded for storage.
	pub type BoundedCardanoAddress = BoundedVec<u8, ConstU32<CARDANO_BECH32_ADDRESS_MAX_LENGTH>>;

	/// One block's batch of lock events.
	pub type LockEventBatch<T> =
		BoundedVec<ObservedLockEvent, <T as Config>::MaxLockEventsPerBlock>;

	const STORAGE_VERSION: StorageVersion = StorageVersion::new(0);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// How many lock events one block may carry.
		#[pallet::constant]
		type MaxLockEventsPerBlock: Get<u32>;

		/// Weight information for this pallet's extrinsics.
		type WeightInfo: WeightInfo;
	}

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// A lock was created.
		Locked {
			/// The lock.
			lock: LockRef,
			/// The lock's cNIGHT, in STAR.
			cnight: u128,
		},
		/// A lock was spent by an Update, an Unbond or an Unlock.
		Spent {
			/// The lock.
			lock: LockRef,
			/// What spent it.
			action: StakingAction,
		},
		/// A change Cardano should not have let happen, so lock processing deliberately
		/// stops: there is a bug to fix somewhere.
		IllegalLockEvent {
			/// The lock it concerns.
			lock: LockRef,
			/// What the transaction did.
			action: StakingAction,
		},
		/// Cardano has been read in full through a block of `mc_epoch`, so every lock
		/// event up to the snapshot point of snapshot `mc_epoch + SNAPSHOT_EPOCH_OFFSET`
		/// has been applied.
		ReadThrough {
			/// The epoch of the last Cardano block read in full.
			mc_epoch: McEpochNumber,
		},
	}

	#[pallet::error]
	pub enum Error<T> {
		/// Only one lock inherent is allowed per block.
		InherentAlreadyExecuted,
		/// The inherent's cursor does not advance beyond the stored one.
		CursorRegression,
	}

	/// Every lock a snapshot may still read, by the pool its datum names and its UTXO.
	///
	/// The UTXO is keyed in the clear so a pool's locks iterate in a stable order; it
	/// starts with a transaction hash, which no one can steer.
	#[pallet::storage]
	pub type Locks<T: Config> = StorageDoubleMap<
		_,
		Blake2_128Concat,
		MainchainKeyHash,
		Identity,
		UtxoId,
		LockEntry,
		OptionQuery,
	>;

	/// Spent locks still stored, by the Cardano epoch that spent them: what
	/// [`Pallet::prune_spent`] removes without scanning [`Locks`].
	#[pallet::storage]
	pub type SpentIn<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		LockRef,
		(),
		OptionQuery,
	>;

	/// The last epoch whose spent locks [`Pallet::prune_spent`] has removed in full.
	#[pallet::storage]
	pub type PrunedThrough<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// The first Cardano transaction not yet applied.
	#[pallet::storage]
	pub type NextCardanoPosition<T: Config> = StorageValue<_, CardanoTxPosition, ValueQuery>;

	/// The Cardano epoch of the last block whose lock events have all been applied.
	/// Never moves backwards.
	#[pallet::storage]
	pub type ReadThroughEpoch<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// Bech32 enterprise script address of the `night_staking` script on Cardano. Empty
	/// while unconfigured. The script is also the lock token's policy and the stake
	/// credential of the withdrawal that marks a lock transaction (MIP rules 6, 7 and 12),
	/// so its hash, this address's payment credential, is all the node needs.
	#[pallet::storage]
	pub type ValidatorAddress<T: Config> = StorageValue<_, BoundedCardanoAddress, ValueQuery>;

	#[pallet::storage]
	pub type InherentExecutedThisBlock<T: Config> = StorageValue<_, bool, ValueQuery>;

	#[pallet::genesis_config]
	#[derive(frame_support::DefaultNoBound)]
	pub struct GenesisConfig<T: Config> {
		/// Where on Cardano to observe.
		pub config: NightStakingGenesis,
		#[serde(skip)]
		/// Unused; present so the config can be generic over `T`.
		pub _marker: PhantomData<T>,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			// `build` returns `()`, so invalid chain-spec input panics rather than leaving
			// every node unable to observe.
			let validator_address = &self.config.validator_address;
			if let (false, Err(e)) = (
				validator_address.is_empty(),
				validate_enterprise_script_address(validator_address.as_bytes()),
			) {
				panic!("genesis: nightStaking.config.validatorAddress is invalid: {e:?}");
			}
			ValidatorAddress::<T>::set(
				validator_address.as_bytes().to_vec().try_into().unwrap_or_else(|v: Vec<u8>| {
					panic!(
						"genesis: nightStaking.config.validatorAddress length {} bytes exceeds \
						 maximum {}",
						v.len(),
						BoundedCardanoAddress::bound(),
					)
				}),
			);
			NextCardanoPosition::<T>::set(self.config.next_cardano_position);
		}
	}

	#[pallet::inherent]
	impl<T: Config> ProvideInherent for Pallet<T> {
		type Call = Call<T>;
		type Error = InherentError;
		const INHERENT_IDENTIFIER: InherentIdentifier =
			midnight_primitives_night_staking::INHERENT_IDENTIFIER;

		fn create_inherent(data: &InherentData) -> Option<Self::Call> {
			let observation = match Self::observation_from_inherent_data(data) {
				Ok(Some(observation)) => observation,
				Ok(None) => return None,
				Err(e) => {
					log::error!(target: "night-staking", "Failed to decode inherent data: {e:?}");
					return None;
				},
			};
			let (events, next_position, read_through_epoch) = Self::proposable_batch(observation)?;
			Some(Call::apply_lock_events { events, next_position, read_through_epoch })
		}

		fn check_inherent(call: &Self::Call, data: &InherentData) -> Result<(), Self::Error> {
			let Call::apply_lock_events { events, next_position, read_through_epoch } = call else {
				return Ok(());
			};
			let observation =
				Self::observation_from_inherent_data(data)?.ok_or(InherentError::Unexpected)?;
			// Compared against what this node would itself propose: an observation it
			// would not propose is one it does not accept either.
			let (expected, expected_position, expected_read_through) =
				Self::proposable_batch(observation).ok_or(InherentError::Unexpected)?;
			if expected.as_slice() != events.as_slice()
				|| expected_position != *next_position
				|| expected_read_through != *read_through_epoch
			{
				return Err(InherentError::Mismatch);
			}
			Ok(())
		}

		fn is_inherent(call: &Self::Call) -> bool {
			matches!(call, Call::apply_lock_events { .. })
		}

		fn is_inherent_required(data: &InherentData) -> Result<Option<Self::Error>, Self::Error> {
			let Some(observation) = Self::observation_from_inherent_data(data)? else {
				return Ok(None);
			};
			// Required exactly when proposable, or a node that drops the inherent
			// rejects its own block.
			Ok(Self::proposable_batch(observation).map(|_| InherentError::Missing))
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
		/// Applies one block's worth of observed lock events and advances the cursor, and
		/// with it the epoch Cardano has been read through.
		#[pallet::call_index(0)]
		#[pallet::weight((
			T::WeightInfo::apply_lock_events(events.len() as u32),
			DispatchClass::Mandatory
		))]
		pub fn apply_lock_events(
			origin: OriginFor<T>,
			events: LockEventBatch<T>,
			next_position: CardanoTxPosition,
			read_through_epoch: Option<McEpochNumber>,
		) -> DispatchResultWithPostInfo {
			ensure_none(origin)?;
			ensure!(!InherentExecutedThisBlock::<T>::get(), Error::<T>::InherentAlreadyExecuted);
			// Unreachable through the inherent, which `proposable_batch` already orders.
			let prev_position = NextCardanoPosition::<T>::get();
			ensure!(next_position >= prev_position, Error::<T>::CursorRegression);

			// Every rejection is above this line, so a refused batch leaves no trace.
			InherentExecutedThisBlock::<T>::put(true);

			// A halt leaves the cursor on the offending event rather than past it.
			let mut applied = 0u32;
			let mut cursor = next_position;
			let mut halted = false;
			for event in events.iter() {
				if Self::apply_one(event) == Applied::Halt {
					cursor = event.position.max(prev_position);
					halted = true;
					break;
				}
				applied += 1;
			}

			NextCardanoPosition::<T>::set(cursor);
			if !halted
				&& let Some(mc_epoch) = read_through_epoch
				&& ReadThroughEpoch::<T>::get().is_none_or(|stored| mc_epoch > stored)
			{
				ReadThroughEpoch::<T>::put(mc_epoch);
				Self::deposit_event(Event::<T>::ReadThrough { mc_epoch });
			}

			Ok(PostDispatchInfo {
				actual_weight: Some(T::WeightInfo::apply_lock_events(applied)),
				pays_fee: Pays::No,
			})
		}
	}

	/// Whether the batch may carry on past an event.
	#[derive(PartialEq, Eq)]
	enum Applied {
		Continue,
		/// An event contradicted something Cardano guarantees. Stop, and leave the cursor
		/// pointing at it.
		Halt,
	}

	impl<T: Config> Pallet<T> {
		fn observation_from_inherent_data(
			data: &InherentData,
		) -> Result<Option<LockObservation>, InherentError> {
			data.get_data::<LockObservation>(&INHERENT_IDENTIFIER)
				.map_err(|_| InherentError::DecodeFailed)
		}

		/// The call this observation should become, if it should become one: the single
		/// condition behind `create_inherent`, `check_inherent` and
		/// `is_inherent_required`.
		///
		/// `None` means the node built an observation it was not supposed to.
		fn proposable_batch(
			observation: LockObservation,
		) -> Option<(LockEventBatch<T>, CardanoTxPosition, Option<McEpochNumber>)> {
			let count = observation.events.len();
			let next_position = observation.next_position;
			let read_through_epoch = observation.read_through_epoch;
			let Ok(events) = LockEventBatch::<T>::try_from(observation.events) else {
				log::error!(
					target: "night-staking",
					"Observation carries {count} lock events against a published limit of {}: \
					 this node did not bound its query by `max_lock_events_per_block`. Refusing \
					 the observation; lock processing stalls at {} until the node is fixed.",
					T::MaxLockEventsPerBlock::get(),
					NextCardanoPosition::<T>::get(),
				);
				return None;
			};

			// Positions only ascend, and repeat for Dijkstra sub-transactions, which share their
			// parent's `block_index`.
			let cursor = NextCardanoPosition::<T>::get();
			let mut expected_from = cursor;
			let mut last_position = None;
			for event in events.iter() {
				if event.position < expected_from {
					log::error!(
						target: "night-staking",
						"Observation carries a lock event at {} where {expected_from} or later \
						 was expected (cursor {cursor}). Refusing the observation.",
						event.position,
					);
					return None;
				}
				if !event.is_well_formed() {
					log::error!(
						target: "night-staking",
						"Observation carries a {:?} at {} that spends or creates what that \
						 action cannot. Refusing the observation.",
						event.action,
						event.position,
					);
					return None;
				}
				expected_from = event.position;
				last_position = Some(event.position);
			}

			// Past its own last event, or, for an empty batch, not behind the cursor.
			let cleared = last_position.map_or(cursor, CardanoTxPosition::next);
			if next_position < cleared {
				log::error!(
					target: "night-staking",
					"Observation moves the cursor to {next_position} without clearing its own \
					 last event ({cleared} or later). Refusing the observation.",
				);
				return None;
			}

			let stored = ReadThroughEpoch::<T>::get();
			if stored.is_some_and(|stored| read_through_epoch.is_none_or(|read| read < stored)) {
				log::error!(
					target: "night-staking",
					"Observation reports Cardano read through epoch {read_through_epoch:?}, \
					 behind the {stored:?} already applied. Refusing the observation.",
				);
				return None;
			}

			Some((events, next_position, read_through_epoch))
		}

		/// Applies one lock transaction: the spend first, then the creation.
		fn apply_one(event: &ObservedLockEvent) -> Applied {
			if let Some(spent) = event.spent
				&& Self::spend(spent, event) == Applied::Halt
			{
				return Applied::Halt;
			}
			match &event.created {
				Some((lock, terms)) => Self::create(*lock, terms, event),
				None => Applied::Continue,
			}
		}

		/// Marks a stored lock spent in `event`'s epoch. A lock this chain never stored
		/// (created before observation started, rejected, or unbonding) is ignored.
		fn spend(lock: LockRef, event: &ObservedLockEvent) -> Applied {
			let Some(mut entry) = Locks::<T>::get(lock.pool_id, lock.utxo) else {
				return Applied::Continue;
			};
			if entry.spent_in.is_some() {
				return Self::halt(lock, event, "spends a lock already spent");
			}
			entry.spent_in = Some(event.mc_epoch);
			if entry.never_counted() {
				Locks::<T>::remove(lock.pool_id, lock.utxo);
			} else {
				Locks::<T>::insert(lock.pool_id, lock.utxo, entry);
				SpentIn::<T>::insert(event.mc_epoch, lock, ());
				// Pruning starts from the first epoch anything was spent in, not from 0.
				if !PrunedThrough::<T>::exists() {
					PrunedThrough::<T>::put(McEpochNumber(event.mc_epoch.0.saturating_sub(1)));
				}
			}
			Self::deposit_event(Event::<T>::Spent { lock, action: event.action });
			Applied::Continue
		}

		fn create(lock: LockRef, terms: &LockTerms, event: &ObservedLockEvent) -> Applied {
			if Locks::<T>::contains_key(lock.pool_id, lock.utxo) {
				return Self::halt(lock, event, "creates a lock already stored");
			}
			Locks::<T>::insert(
				lock.pool_id,
				lock.utxo,
				LockEntry { terms: terms.clone(), created_in: event.mc_epoch, spent_in: None },
			);
			Self::deposit_event(Event::<T>::Locked { lock, cnight: terms.cnight });
			Applied::Continue
		}

		fn halt(lock: LockRef, event: &ObservedLockEvent, what: &str) -> Applied {
			log::error!(
				target: "night-staking",
				"{:?} at {} {what}; Cardano should have made this impossible. Halting lock \
				 processing.",
				event.action,
				event.position,
			);
			Self::deposit_event(Event::<T>::IllegalLockEvent { lock, action: event.action });
			Applied::Halt
		}

		/// The locks naming `pool_id` that count for snapshot `snapshot` (MIP rule 14,
		/// apart from its registration condition), one bounded page at a time. `None`
		/// while lock events have not been read through the snapshot point.
		pub fn locks_of_pool(
			snapshot: McEpochNumber,
			pool_id: MainchainKeyHash,
			after: Option<UtxoId>,
			max_visited: u32,
		) -> Option<LocksPage> {
			if !snapshot_point_read(snapshot, ReadThroughEpoch::<T>::get()) {
				return None;
			}
			let mut iter = match after {
				Some(after) => Locks::<T>::iter_prefix_from(
					pool_id,
					Locks::<T>::hashed_key_for(pool_id, after),
				),
				None => Locks::<T>::iter_prefix(pool_id),
			};
			let mut locks = Vec::new();
			let mut last = None;
			for _ in 0..max_visited.max(1) {
				let Some((utxo, entry)) = iter.next() else {
					return Some(LocksPage { locks, next: None });
				};
				if entry.unspent_at_snapshot_point(snapshot) {
					locks.push((utxo, entry.terms));
				}
				last = Some(utxo);
			}
			// A full page: there is a next one only if anything is left.
			Some(LocksPage { locks, next: iter.next().and(last) })
		}

		/// Removes spent locks no snapshot up to `settled` reads any more: those spent
		/// in epoch `settled - SNAPSHOT_EPOCH_OFFSET` or earlier. Removes at most `max`
		/// and returns how many; call again until it returns fewer.
		///
		/// The caller decides when snapshot `settled` is settled: its rewards paid.
		pub fn prune_spent(settled: McEpochNumber, max: u32) -> u32 {
			let Some(through) = settled.0.checked_sub(SNAPSHOT_EPOCH_OFFSET) else {
				return 0;
			};
			let mut removed = 0;
			let first = PrunedThrough::<T>::get().map_or(0, |e| e.0.saturating_add(1));
			for epoch in first..=through {
				let epoch = McEpochNumber(epoch);
				for (lock, ()) in SpentIn::<T>::drain_prefix(epoch) {
					Locks::<T>::remove(lock.pool_id, lock.utxo);
					removed += 1;
					if removed == max {
						return removed;
					}
				}
				PrunedThrough::<T>::put(epoch);
			}
			removed
		}
	}
}
