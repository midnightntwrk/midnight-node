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

//! # Candidate Registrations Pallet
//!
//! Maintains the permissionless part of Ariadne's candidate pool: Cardano SPOs
//! that have registered keys on Cardano and are eligible for a committee seat
//! on the strength of their ADA stake.
//!
//! ## Specification
//!
//! Implemented against the NIGHT Staking on Cardano MIP at
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/774a0503298c2c89be1a1accdf061f50d090abe7/mips/mip-xxxx-night-staking-on-cardano.md>.
//! Rule numbers in this crate ("rule 20", …) refer to that revision. When the
//! MIP changes, diff it against this revision to find what to update here.
//!
//! Registrations are event-sourced. On Cardano they are the nodes of the NIGHT
//! registration set, kept by midnight-reserve-contracts' `night_registration`
//! validator. The node watches the set's transactions since a stored cursor,
//! reads from each what it did — a pool registered or updated, or deactivated —
//! and hands a bounded batch of those events to [`Pallet::apply_registrations`]
//! as an inherent. The cursor is a Cardano transaction position; one
//! transaction is at most one event, so nothing finer is needed.
//!
//! Each pool's state is kept per Cardano epoch. Snapshot `E` reads which pools are
//! candidates, with their keys, at the registration point, the start of `E - 1`, and
//! their reward address and fixed cost at the snapshot point, the start of `E - 3`
//! (MIP rule 16). It is served only once its registrations are complete: once a
//! Cardano block of `E - 1` or later has been read in full, which the observation
//! reports with each batch (rule 17).
//!
//! What is upstream of this pallet is Cardano's: the validator admits a
//! registration only with the pool's cold key signing the transaction and a
//! delegation to that pool, keeps one active registration per pool and one
//! node per cross-chain key. What Cardano does not check is the cross-chain key
//! and the session keys — so proving possession of those is this pallet's job.
//!
//! ## Three rules decide what the map holds
//!
//! 1. **Newest attributed registration wins.** A registration attributed to
//!    pool `P` replaces `P`'s entry, even an invalid one over a valid one.
//! 2. **Validity is decided once**, from the facts at the position where the
//!    registration was observed, and never revisited.
//! 3. **Superseded is final.** A replaced record never becomes current again;
//!    the latest event decides the state. Past states are kept only for
//!    snapshots to read.
//!
//! An invalid registration is still stored. Only a pool's cold key can
//! register it, so the map holds at most one record per pool whether or not
//! that pool's registration is valid. The operator can read back what was
//! wrong with it.
//!
//! An inactive record stays until no snapshot still kept reads it, then
//! [`Pallet::prune_inactive`] removes it with its [`PoolOfCrch`] entry. A
//! pruned pool reads as one that never registered, which is what every later
//! snapshot made of the inactive record anyway. One check is lost with it: a
//! second deactivation of the pruned `crch` is ignored as unknown instead of
//! halting.
//!
//! ## Activation
//!
//! Observation starts at the Cardano position the pallet is configured with, and whatever
//! the validator address held before it is disregarded: a pool registered earlier is not a
//! candidate until it posts an Update, and a deactivation of its earlier registration is
//! ignored. No data is migrated in. The runtime upgrade that adds the pallet starts the
//! filling, and a snapshot becomes ready only once its registrations, locks and stake have
//! been read. Committee selection takes registered candidates from ready snapshots only;
//! until the first one, it selects from permissioned candidates alone. They are assumed to
//! be present for as long as that takes and until permissionless candidates register.
//!
//! ## Session keys
//!
//! This pallet never writes `pallet_session`. The committee hand-off is the
//! only writer of session keys: at each rotation it sets the keys the next
//! committee was selected with. Registration writing them too would give one
//! key slot two writers working from different moments — an Update between a
//! pool's selection and its hand-off would be silently overwritten, and the key
//! it released could be claimed by another registration, failing the hand-off
//! for the whole committee.
//!
//! What admission settles instead is uniqueness, in an index of its own,
//! [`SessionKeyOwners`]: every session key a registration was admitted with,
//! and the account it belongs to (the one derived from the registration's
//! `crch`). An entry is never removed. A key is admitted only for the account
//! the index already names, or for any account if the index names none, so a
//! key used once belongs to that account for good:
//!
//! - no other pool can register it, whoever holds the private key;
//! - rotating the cross-chain key, which moves the account, requires rotating
//!   every session key with it. The MIP says only SHOULD (rule 10, Changes);
//!   this pallet makes it a must, because the old account's keys stay in
//!   `pallet_session` and the hand-off would refuse them for a new account.
//!
//! The index grows by one entry per new key ever admitted. Only SPOs can add
//! to it, each entry costs a Cardano transaction, and the read bound caps it
//! per block, so its growth is not a practical concern.
//!
//! Admission also refuses a key `pallet_session` holds for another account,
//! which covers every key the hand-off has set: permissioned candidates'
//! included.
//!
//! ### Accepted: a permissioned candidate can stop committee rotation
//!
//! Permissioned candidates' keys reach `pallet_session` only at the hand-off,
//! and are not in [`SessionKeyOwners`]. If a permissioned candidate is added
//! with a session key a registered candidate already registered, the hand-off
//! of every committee containing it fails with `DuplicatedKey`. The hand-off is
//! all or nothing, so the previous committee keeps producing blocks and
//! committee rotation stops until governance corrects the permissioned list.
//! This is accepted behavior: registering a key needs its private key, so only
//! the key's holder can cause it, and the permissioned list is governance's to
//! keep free of keys already in use.
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use frame_support::{
	dispatch::{Pays, PostDispatchInfo},
	pallet_prelude::*,
};
use frame_system::pallet_prelude::*;
use midnight_primitives_candidate_registrations::{
	INHERENT_IDENTIFIER, InherentError, RegistrationsObservation,
};
pub use pallet::*;

pub mod config;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

pub mod validation;
pub mod weights;

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use alloc::vec::Vec;
	use midnight_primitives_candidate_registrations::{
		ActiveRegistration, CARDANO_BECH32_ADDRESS_MAX_LENGTH, CardanoTxPosition, CrchHash,
		CrossChainAccount, CrossChainKeyMessage, CrossChainPublicKeyBytes, KeyBytes,
		KeyTypeIdBytes, ObservedRegistration, PoolTerms, RegistrationDatum, RegistrationEntry,
		RegistrationEvent, RegistrationEventKind, RegistrationHistory, RegistrationInvalidReason,
		RegistrationNode, RegistrationRecord, RegistrationState, SessionKeyAuthority,
		snapshot_complete,
	};
	use sidechain_domain::{
		MainchainKeyHash, McEpochNumber, cardano_address::validate_enterprise_script_address,
	};
	use sp_runtime::traits::OpaqueKeys;

	use crate::config::CandidateRegistrationsGenesis;
	use crate::validation;
	use crate::weights::WeightInfo;

	use super::*;

	/// The runtime's `SessionKeys`, reached through the authority that
	/// assembles them.
	pub type KeysOf<T> = <<T as Config>::SessionKeyAuthority as SessionKeyAuthority<
		<T as frame_system::Config>::AccountId,
	>>::Keys;

	/// A registered candidate of a snapshot: its pool, cross-chain key and session keys
	/// at the registration point, and its reward address and fixed cost at the snapshot
	/// point.
	pub type SnapshotCandidate<T> =
		(MainchainKeyHash, CrossChainPublicKeyBytes, KeysOf<T>, PoolTerms);

	/// Bech32 Cardano address, bounded for storage.
	pub type BoundedCardanoAddress = BoundedVec<u8, ConstU32<CARDANO_BECH32_ADDRESS_MAX_LENGTH>>;

	/// One block's batch of registration events.
	pub type RegistrationBatch<T> =
		BoundedVec<ObservedRegistration, <T as Config>::MaxRegistrationEventsPerBlock>;

	const STORAGE_VERSION: StorageVersion = StorageVersion::new(0);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config:
		frame_system::Config<RuntimeEvent: From<Event<Self>>, Hash = sp_core::H256>
	{
		/// Verifies a registration's session keys, and says who
		/// `pallet_session` holds a key for.
		///
		/// The runtime owns both halves because it is the only place that
		/// knows what `SessionKeys` is made of. The pallet learns the session
		/// key types from `Keys::key_ids()` and never has to repeat the list.
		type SessionKeyAuthority: SessionKeyAuthority<Self::AccountId>;

		/// Ceiling on how many pools the map may hold.
		///
		/// Should be sized above Cardano's pool count, so it never binds in practice.
		/// Overflow is treated as a bug - processing of registrations stops
		/// and waits for fix.
		#[pallet::constant]
		type MaxRegistrations: Get<u32>;

		/// How many registration events one block may carry.
		#[pallet::constant]
		type MaxRegistrationEventsPerBlock: Get<u32>;

		/// Derives a candidate's `AccountId` from their cross-chain key.
		type CrossChainAccount: CrossChainAccount<Self::AccountId>;

		/// Weight information for this pallet's extrinsics.
		type WeightInfo: WeightInfo;
	}

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// A pool registered keys that passed admission. It is a candidate
		/// from this block on.
		Registered {
			/// blake2b-224 of the pool's cold key.
			pool_id: MainchainKeyHash,
			/// The output that carried the registration.
			utxo: sidechain_domain::UtxoId,
		},
		/// A pool registered keys that did not pass admission. The record is
		/// stored anyway, so the operator can see why.
		RegisteredInvalid {
			/// blake2b-224 of the pool's cold key.
			pool_id: MainchainKeyHash,
			/// The output that carried the registration.
			utxo: sidechain_domain::UtxoId,
			/// What was wrong with it.
			reason: RegistrationInvalidReason,
		},
		/// A pool inactivated its registration on Cardano. The record stays in
		/// the map, marked inactive, until [`Pallet::prune_inactive`] removes it.
		Inactivated {
			/// blake2b-224 of the pool's cold key.
			pool_id: MainchainKeyHash,
			/// The output carrying the inactive datum.
			utxo: sidechain_domain::UtxoId,
		},
		/// A change Cardano should not have let happen, so registration
		/// processing deliberately stops: there is a bug to fix somewhere.
		IllegalStateTransition {
			/// blake2b-224 of the pool's cold key.
			pool_id: MainchainKeyHash,
			/// The output that carried the change.
			utxo: sidechain_domain::UtxoId,
			/// The pool's state before it, `None` for no record.
			from: Option<RegistrationState>,
			/// The change.
			event: RegistrationEventKind,
		},
		/// The map is full and this pool is not already in it.
		RegistrationRejectedMapFull {
			/// blake2b-224 of the pool's cold key.
			pool_id: MainchainKeyHash,
			/// The output that carried the registration.
			utxo: sidechain_domain::UtxoId,
		},
		/// Cardano has been read in full through a block of `mc_epoch`, so the
		/// registrations of every snapshot up to `mc_epoch + REGISTRATION_EPOCH_OFFSET`
		/// are complete.
		ReadThrough {
			/// The epoch of the last Cardano block read in full.
			mc_epoch: McEpochNumber,
		},
	}

	#[pallet::error]
	pub enum Error<T> {
		/// Only one registration inherent is allowed per block.
		InherentAlreadyExecuted,
		/// The inherent's cursor does not advance beyond the stored one.
		CursorRegression,
		/// A Cardano address longer than the longest possible Bech32 one.
		MaxCardanoAddressLengthExceeded,
	}

	/// What the pallet knows about each pool, keyed by blake2b-224 of its cold
	/// key — the same pool id Cardano's stake distribution is keyed by, so the
	/// per-epoch stake join needs no translation.
	///
	/// Each pool's current state, and the past states committee selection may
	/// still read (see [`RegistrationHistory`]).
	#[pallet::storage]
	pub type Registrations<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		MainchainKeyHash,
		RegistrationHistory<KeysOf<T>>,
		OptionQuery,
	>;

	/// Which pool registered each `crch`, by its hash: how a deactivation,
	/// which carries only the node's `crch`, finds its pool.
	///
	/// One entry per pool, for its latest registration: a registration under a
	/// new `crch` drops the pool's previous entry, so the index is no larger
	/// than [`Registrations`]. A deactivated pool keeps its entry, so a second
	/// deactivation still reaches the `Inactive` record and halts, until the
	/// record is pruned.
	#[pallet::storage]
	pub type PoolOfCrch<T: Config> =
		StorageMap<_, Blake2_128Concat, CrchHash, MainchainKeyHash, OptionQuery>;

	/// Every session key a registration was admitted with, and the account it
	/// belongs to. Never cleared: see the crate docs, Session keys.
	#[pallet::storage]
	pub type SessionKeyOwners<T: Config> =
		StorageMap<_, Blake2_128Concat, (KeyTypeIdBytes, KeyBytes), T::AccountId, OptionQuery>;

	/// Pools whose current record is `Inactive`, by the Cardano epoch that
	/// deactivated them: what [`Pallet::prune_inactive`] removes without scanning
	/// [`Registrations`].
	#[pallet::storage]
	pub type InactiveSince<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Blake2_128Concat,
		MainchainKeyHash,
		(),
		OptionQuery,
	>;

	/// The last epoch whose inactive records [`Pallet::prune_inactive`] has removed in
	/// full.
	#[pallet::storage]
	pub type InactivePrunedThrough<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// Size of [`Registrations`], kept so the map bound can be enforced
	/// without counting the map.
	#[pallet::storage]
	pub type RegistrationCount<T: Config> = StorageValue<_, u32, ValueQuery>;

	/// The first Cardano transaction not yet applied.
	#[pallet::storage]
	pub type NextCardanoPosition<T: Config> = StorageValue<_, CardanoTxPosition, ValueQuery>;

	/// The Cardano epoch of the last block whose registrations have all been
	/// applied; decides which snapshots are complete (see
	/// [`snapshot_complete`]).
	/// Never moves backwards.
	#[pallet::storage]
	pub type ReadThroughEpoch<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// Bech32 enterprise script address of the candidates validator on
	/// Cardano. Empty while unconfigured.
	///
	/// By design the validator and the Registration Token minting policy are
	/// one script, so the policy id is not stored: it is the script hash in
	/// this address's payment credential, and the node derives it from here.
	#[pallet::storage]
	pub type ValidatorAddress<T: Config> = StorageValue<_, BoundedCardanoAddress, ValueQuery>;

	#[pallet::storage]
	pub type InherentExecutedThisBlock<T: Config> = StorageValue<_, bool, ValueQuery>;

	#[pallet::genesis_config]
	#[derive(frame_support::DefaultNoBound)]
	pub struct GenesisConfig<T: Config> {
		/// Where on Cardano to observe, and from which position.
		pub config: CandidateRegistrationsGenesis,
		#[serde(skip)]
		/// Unused; present so the config can be generic over `T`.
		pub _marker: PhantomData<T>,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			// `build` returns `()`, so invalid chain-spec input panics rather
			// than leave quietly wrong state. The message names the JSON path
			// the operator edits.
			//
			// An empty address means unset, so that the default config still
			// builds. Anything else must be an address the node can derive the
			// policy id from: an undecodable one would fail every node's
			// observation, and with it block production.
			let validator_address = &self.config.validator_address;
			if let (false, Err(e)) = (
				validator_address.is_empty(),
				validate_enterprise_script_address(validator_address.as_bytes()),
			) {
				panic!("genesis: candidateRegistrations.config.validatorAddress is invalid: {e:?}");
			}
			ValidatorAddress::<T>::set(
				validator_address.as_bytes().to_vec().try_into().unwrap_or_else(|v: Vec<u8>| {
					panic!(
						"genesis: candidateRegistrations.config.validatorAddress length {} \
							 bytes exceeds maximum {}",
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
			midnight_primitives_candidate_registrations::INHERENT_IDENTIFIER;

		fn create_inherent(data: &InherentData) -> Option<Self::Call> {
			let observation = match Self::observation_from_inherent_data(data) {
				Ok(Some(observation)) => observation,
				Ok(None) => return None,
				Err(e) => {
					log::error!(target: "candidate-registrations", "Failed to decode inherent data: {e:?}");
					return None;
				},
			};

			let (registrations, next_position, read_through_epoch) =
				Self::proposable_batch(observation)?;
			Some(Call::apply_registrations { registrations, next_position, read_through_epoch })
		}

		fn check_inherent(call: &Self::Call, data: &InherentData) -> Result<(), Self::Error> {
			let Call::apply_registrations { registrations, next_position, read_through_epoch } =
				call
			else {
				return Ok(());
			};

			let observation =
				Self::observation_from_inherent_data(data)?.ok_or(InherentError::Unexpected)?;

			// Compare against what this node would itself have proposed, not
			// against the raw observation: an observation this node would not
			// propose is one it will not accept either.
			let (expected, expected_position, expected_read_through) =
				Self::proposable_batch(observation).ok_or(InherentError::Unexpected)?;

			if expected.as_slice() != registrations.as_slice()
				|| expected_position != *next_position
				|| expected_read_through != *read_through_epoch
			{
				return Err(InherentError::Mismatch);
			}
			Ok(())
		}

		fn is_inherent(call: &Self::Call) -> bool {
			matches!(call, Call::apply_registrations { .. })
		}

		fn is_inherent_required(data: &InherentData) -> Result<Option<Self::Error>, Self::Error> {
			let Some(observation) = Self::observation_from_inherent_data(data)? else {
				return Ok(None);
			};

			// Required exactly when it is proposable. The two have to answer
			// from the same condition: an inherent this node drops but still
			// reports as required is one it cannot author a block without, so
			// the block it just built is rejected — including by itself.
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
		/// Applies one block's worth of observed registration deposits and
		/// advances the cursor, and with it the epoch Cardano has been read
		/// through.
		#[pallet::call_index(0)]
		#[pallet::weight((
			T::WeightInfo::apply_registrations(registrations.len() as u32),
			DispatchClass::Mandatory
		))]
		pub fn apply_registrations(
			origin: OriginFor<T>,
			registrations: RegistrationBatch<T>,
			next_position: CardanoTxPosition,
			read_through_epoch: Option<McEpochNumber>,
		) -> DispatchResultWithPostInfo {
			ensure_none(origin)?;

			ensure!(!InherentExecutedThisBlock::<T>::get(), Error::<T>::InherentAlreadyExecuted);

			// Unreachable through the inherent: `proposable_batch` refuses a
			// batch that does not start at the cursor and ascend from there.
			let prev_position = NextCardanoPosition::<T>::get();
			ensure!(next_position >= prev_position, Error::<T>::CursorRegression);

			// Every rejection is above this line, so a refused batch leaves no
			// trace at all.
			InherentExecutedThisBlock::<T>::put(true);

			// A halt leaves the cursor on the offending deposit rather than
			// past it.
			let mut applied = 0u32;
			let mut cursor = next_position;
			let mut halted = false;
			for registration in registrations.iter() {
				if Self::apply_one(registration) == Applied::Halt {
					cursor = registration.position.max(prev_position);
					halted = true;
					break;
				}
				applied += 1;
			}

			NextCardanoPosition::<T>::set(cursor);
			// A halt leaves the cursor short of `next_position`, so the epoch
			// read through stays where it was.
			if !halted
				&& let Some(mc_epoch) = read_through_epoch
				&& ReadThroughEpoch::<T>::get().is_none_or(|stored| mc_epoch > stored)
			{
				ReadThroughEpoch::<T>::put(mc_epoch);
				Self::deposit_event(Event::<T>::ReadThrough { mc_epoch });
			}

			Ok(PostDispatchInfo {
				actual_weight: Some(T::WeightInfo::apply_registrations(applied)),
				pays_fee: Pays::No,
			})
		}
	}

	/// Whether the batch may carry on past a deposit.
	#[derive(PartialEq, Eq)]
	enum Applied {
		/// Everything works as expected, continue.
		Continue,
		/// A deposit contradicted something Cardano was supposed to guarantee.
		/// Stop, and leave the cursor pointing at it.
		Halt,
	}

	impl<T: Config> Pallet<T> {
		fn observation_from_inherent_data(
			data: &InherentData,
		) -> Result<Option<RegistrationsObservation>, InherentError> {
			data.get_data::<RegistrationsObservation>(&INHERENT_IDENTIFIER)
				.map_err(|_| InherentError::DecodeFailed)
		}

		/// The call this observation should become, if it should become one.
		///
		/// The single condition behind `create_inherent`, `check_inherent` and
		/// `is_inherent_required`. They must agree: an inherent that is not
		/// proposed must not be required, or a node that drops one cannot
		/// author at all, and an observation a node would not propose is one it
		/// must not accept from someone else either.
		///
		/// `None` means the node handed over an observation it was not supposed
		/// to build.
		fn proposable_batch(
			observation: RegistrationsObservation,
		) -> Option<(RegistrationBatch<T>, CardanoTxPosition, Option<McEpochNumber>)> {
			let count = observation.registrations.len();
			let next_position = observation.next_position;
			let read_through_epoch = observation.read_through_epoch;
			let Ok(registrations) = RegistrationBatch::<T>::try_from(observation.registrations)
			else {
				log::error!(
					target: "candidate-registrations",
					"Observation carries {count} events against a published limit of {}: this \
					 node did not bound its query by `max_registration_events_per_block`. \
					 Refusing the observation. Registration processing stalls at {} until the \
					 node is fixed; block production is unaffected.",
					T::MaxRegistrationEventsPerBlock::get(),
					NextCardanoPosition::<T>::get(),
				);
				return None;
			};

			// Keep ordering, prevent double observations. Positions repeat for Dijkstra
			// sub-transactions, which share their parent's `block_index`; the node reads those
			// by transaction hash, so one transaction cannot come twice.
			let cursor = NextCardanoPosition::<T>::get();
			let mut expected_from = cursor;
			let mut last_position = None;
			let mut last_tx = None;
			for registration in registrations.iter() {
				let repeats = last_position == Some(registration.position)
					&& last_tx.is_some_and(|tx: [u8; 32]| registration.utxo.tx_hash.0 <= tx);
				if repeats {
					log::error!(
						target: "candidate-registrations",
						"Observation carries deposits at {} out of transaction hash order, or one \
						 transaction twice. Refusing the observation.",
						registration.position,
					);
					return None;
				}
				if registration.position < expected_from {
					log::error!(
						target: "candidate-registrations",
						"Observation carries a deposit at {} where {expected_from} or later was \
						 expected (cursor {cursor}): this node re-sent an applied deposit, or \
						 did not order the batch. Refusing the observation.",
						registration.position,
					);
					return None;
				}
				expected_from = registration.position;
				last_position = Some(registration.position);
				last_tx = Some(registration.utxo.tx_hash.0);
			}

			// Past its own last deposit, or, for an empty batch, not behind the cursor.
			if next_position < last_position.map_or(cursor, CardanoTxPosition::next) {
				log::error!(
					target: "candidate-registrations",
					"Observation moves the cursor to {next_position} without clearing its own \
					 last deposit. Refusing the observation.",
				);
				return None;
			}

			let stored = ReadThroughEpoch::<T>::get();
			if stored.is_some_and(|stored| read_through_epoch.is_none_or(|read| read < stored)) {
				log::error!(
					target: "candidate-registrations",
					"Observation reports Cardano read through epoch {read_through_epoch:?}, behind \
					 the {stored:?} already applied. Refusing the observation.",
				);
				return None;
			}

			Some((registrations, next_position, read_through_epoch))
		}

		/// Whether the NIGHT registration set held an active node for `pool_id` at the
		/// snapshot point of `snapshot`, the start of `snapshot - SNAPSHOT_EPOCH_OFFSET`:
		/// one in a valid or an invalid state alike, since both are active on Cardano.
		/// Locks naming the pool count for the snapshot only then (MIP rule 14).
		pub fn active_node_at_snapshot_point(
			pool_id: &MainchainKeyHash,
			snapshot: McEpochNumber,
		) -> bool {
			Registrations::<T>::get(pool_id).is_some_and(|history| {
				history
					.at_start_of(McEpochNumber(snapshot.0.saturating_sub(
						midnight_primitives_candidate_registrations::SNAPSHOT_EPOCH_OFFSET,
					)))
					.is_some_and(|record| !record.is_inactive())
			})
		}

		/// The record a pool currently holds, valid or not.
		pub fn registration(pool_id: &MainchainKeyHash) -> Option<RegistrationRecord<KeysOf<T>>> {
			Registrations::<T>::get(pool_id).map(|history| history.current.record)
		}

		/// Whether this pool currently holds an active registration.
		pub fn is_active_candidate(pool_id: &MainchainKeyHash) -> bool {
			Self::registration(pool_id).is_some_and(|record| record.is_active())
		}

		/// Every pool that currently holds an active registration, with what
		/// committee selection needs from this pallet: the cross-chain key the
		/// candidate's authority id is, and its session keys.
		pub fn active_candidates() -> Vec<(MainchainKeyHash, CrossChainPublicKeyBytes, KeysOf<T>)> {
			Self::candidates(|history| Some(history.current()))
		}

		/// Every pool that held an active and valid registration at the registration
		/// point of snapshot `for_mc_epoch`, the start of Cardano epoch `for_mc_epoch -
		/// REGISTRATION_EPOCH_OFFSET`, with its cross-chain key and session keys from
		/// there and its reward address and fixed cost from the snapshot point (MIP rule
		/// 16, Snapshot points, and rule 18, Pools at the snapshot). `None` while those
		/// registrations are not complete.
		///
		/// Stake is not here. It is Cardano's, it changes every epoch, and the
		/// node joins it to these when it builds the selection inputs.
		/// The keys are the ones admission assembled and verified, not a fresh
		/// reading of the datum's bytes.
		pub fn active_candidates_for(
			for_mc_epoch: McEpochNumber,
		) -> Option<Vec<SnapshotCandidate<T>>> {
			if !snapshot_complete(for_mc_epoch, ReadThroughEpoch::<T>::get()) {
				return None;
			}
			Some(
				Registrations::<T>::iter()
					.filter_map(|(pool_id, history)| {
						let RegistrationRecord::Active {
							cross_chain_pub_key, session_keys, ..
						} = history.registration_for(for_mc_epoch)?
						else {
							return None;
						};
						let terms = history.terms_for(for_mc_epoch)?;
						Some((pool_id, *cross_chain_pub_key, session_keys.clone(), terms))
					})
					.collect(),
			)
		}

		fn candidates(
			state: impl Fn(&RegistrationHistory<KeysOf<T>>) -> Option<&RegistrationRecord<KeysOf<T>>>,
		) -> Vec<(MainchainKeyHash, CrossChainPublicKeyBytes, KeysOf<T>)> {
			Registrations::<T>::iter()
				.filter_map(|(pool_id, history)| match state(&history)? {
					RegistrationRecord::Active { cross_chain_pub_key, session_keys, .. } => {
						Some((pool_id, *cross_chain_pub_key, session_keys.clone()))
					},
					_ => None,
				})
				.collect()
		}

		/// [`Self::active_candidates_for`] with the session keys as raw bytes by
		/// key type id, as the runtime API hands them to the node.
		pub fn active_registrations(
			for_mc_epoch: McEpochNumber,
		) -> Option<Vec<ActiveRegistration>> {
			Some(
				Self::active_candidates_for(for_mc_epoch)?
					.into_iter()
					.map(|(pool_id, cross_chain_pub_key, session_keys, terms)| ActiveRegistration {
						pool_id,
						cross_chain_pub_key,
						keys: KeysOf::<T>::key_ids()
							.iter()
							.map(|id| (id.0, session_keys.get_raw(*id).to_vec()))
							.collect(),
						terms,
					})
					.collect(),
			)
		}

		/// Runs admission against current state without changing it.
		///
		/// `None` means the datum would be admitted as valid. This is the
		/// answer an operator wants before posting a registration, and the one
		/// they want afterwards when it did not take.
		pub fn validate_registration(
			datum: &RegistrationDatum,
		) -> Option<RegistrationInvalidReason> {
			Self::check(datum).err()
		}

		/// Applies one observed node state, as the registration state machine
		/// allows or does not.
		///
		/// Only the datum is read (MIP rule 12), so an active node is not told
		/// apart as a `Create` or an `Update`: whatever produced it, it is the
		/// pool's newest registration and replaces the previous one, valid over
		/// invalid and invalid over valid alike (rule 20). A deactivation is
		/// applied to the pool that registered its crch, and ignored for a crch
		/// this chain never saw. Deactivating a registration that is already
		/// inactive is a change Cardano should have refused, so processing
		/// stops.
		fn apply_one(observed: &ObservedRegistration) -> Applied {
			match &observed.event {
				RegistrationEvent::Registered(node) => Self::register(node, observed),

				RegistrationEvent::Deactivated { crch_hash } => {
					// A crch this chain never saw a registration of. Covers a
					// pool that registered before observation started and
					// deactivated after.
					let Some(pool_id) = PoolOfCrch::<T>::get(crch_hash) else {
						log::debug!(
							target: "candidate-registrations",
							"Ignoring deactivation at {} of unknown crch hash 0x{}",
							observed.position,
							sp_core::hexdisplay::HexDisplay::from(&crch_hash.0),
						);
						return Applied::Continue;
					};

					match Self::registration(&pool_id) {
						// Deactivating a registration that is already down.
						current @ Some(RegistrationRecord::Inactive { .. }) => {
							Self::halt_on_illegal_transition(pool_id, observed, current)
						},
						Some(_) => Self::inactivate(pool_id, *crch_hash, observed),
						// The index never names a pool without a record.
						None => Self::halt_on_illegal_transition(pool_id, observed, None),
					}
				},
			}
		}

		/// A deactivation: the pool's state from now on is `Inactive`.
		fn inactivate(
			pool_id: MainchainKeyHash,
			crch_hash: CrchHash,
			observed: &ObservedRegistration,
		) -> Applied {
			Self::store(
				pool_id,
				observed,
				RegistrationRecord::<KeysOf<T>>::inactivated(observed, crch_hash),
			);
			InactiveSince::<T>::insert(observed.mc_epoch, pool_id, ());
			// Pruning starts from the first epoch anything was deactivated in, not from 0.
			if !InactivePrunedThrough::<T>::exists() {
				InactivePrunedThrough::<T>::put(McEpochNumber(
					observed.mc_epoch.0.saturating_sub(1),
				));
			}
			Self::deposit_event(Event::<T>::Inactivated { pool_id, utxo: observed.utxo });
			Applied::Continue
		}

		fn halt_on_illegal_transition(
			pool_id: MainchainKeyHash,
			observed: &ObservedRegistration,
			current: Option<RegistrationRecord<KeysOf<T>>>,
		) -> Applied {
			let from = current.map(|record| record.state());
			log::error!(
				target: "candidate-registrations",
				"{:?} at {} of pool {pool_id} in state {from:?} is not a change the registration \
				 state machine allows; Cardano should have made this impossible. \
				 Halting registration processing.",
				observed.event.kind(),
				observed.position,
			);
			Self::deposit_event(Event::<T>::IllegalStateTransition {
				pool_id,
				utxo: observed.utxo,
				from,
				event: observed.event.kind(),
			});
			Applied::Halt
		}

		/// Records an active node as its pool's registration.
		fn register(node: &RegistrationNode, observed: &ObservedRegistration) -> Applied {
			let pool_id = node.pool_id();
			let crch_hash = node.crch_hash();
			// Admission runs only once the map has room, because it is the
			// expensive part and the only one that writes.
			let admit = || match node {
				RegistrationNode::Readable(datum) => Self::check(datum).map(|keys| (datum, keys)),
				RegistrationNode::Malformed { reason, .. } => Err(*reason),
			};

			let history = Registrations::<T>::get(pool_id);
			let current = history.as_ref().map(|history| history.current().clone());
			let replaces_existing = current.is_some();

			if !replaces_existing && RegistrationCount::<T>::get() >= T::MaxRegistrations::get() {
				log::error!(
					target: "candidate-registrations",
					"Registration map is full ({}) at {}; the bound was sized above Cardano's \
					 pool count, so this should not happen. Halting registration processing.",
					T::MaxRegistrations::get(),
					observed.position,
				);
				Self::deposit_event(Event::<T>::RegistrationRejectedMapFull {
					pool_id,
					utxo: observed.utxo,
				});
				return Applied::Halt;
			}

			let outcome = admit();
			if let Ok((datum, session_keys)) = &outcome {
				let account = T::CrossChainAccount::account_id(&datum.cross_chain_pub_key);
				for id in KeysOf::<T>::key_ids() {
					let key = session_key(id.0, session_keys.get_raw(*id));
					SessionKeyOwners::<T>::insert(key, &account);
				}
			}
			let event = match &outcome {
				Ok(_) => Event::<T>::Registered { pool_id, utxo: observed.utxo },
				Err(reason) => {
					Event::<T>::RegisteredInvalid { pool_id, utxo: observed.utxo, reason: *reason }
				},
			};

			// The pool's previous crch no longer leads anywhere, unless the
			// index already hands it to another pool.
			if let Some(previous) =
				current.as_ref().map(|record| record.crch_hash()).filter(|c| *c != crch_hash)
			{
				PoolOfCrch::<T>::mutate_exists(previous, |owner| {
					if *owner == Some(pool_id) {
						*owner = None;
					}
				});
			}
			PoolOfCrch::<T>::insert(crch_hash, pool_id);
			// A pool registering again is no longer one to prune.
			if let Some(history) = history.filter(|history| history.current().is_inactive()) {
				InactiveSince::<T>::remove(history.current.mc_epoch, pool_id);
			}

			Self::store(
				pool_id,
				observed,
				RegistrationRecord::admitted(
					observed,
					crch_hash,
					node.terms(),
					outcome,
					current.as_ref(),
				),
			);
			if !replaces_existing {
				RegistrationCount::<T>::mutate(|count| *count = count.saturating_add(1));
			}

			Self::deposit_event(event);
			Applied::Continue
		}

		/// Removes inactive records no snapshot after `settled` reads any more: those of pools
		/// deactivated in epoch `settled - SNAPSHOT_EPOCH_OFFSET` or earlier, with their
		/// [`PoolOfCrch`] entries. Removes at most `max` and returns how many; call again until
		/// it returns fewer.
		///
		/// A pool deactivated in epoch `Y` is inactive at both read points of every snapshot
		/// from `Y + SNAPSHOT_EPOCH_OFFSET + 1` on, where a pool with no record reads the same.
		/// The caller decides when snapshot `settled` is settled: its rewards paid.
		pub fn prune_inactive(settled: McEpochNumber, max: u32) -> u32 {
			let Some(through) = settled
				.0
				.checked_sub(midnight_primitives_candidate_registrations::SNAPSHOT_EPOCH_OFFSET)
			else {
				return 0;
			};
			let mut removed = 0;
			let first = InactivePrunedThrough::<T>::get().map_or(0, |e| e.0.saturating_add(1));
			for epoch in first..=through {
				let epoch = McEpochNumber(epoch);
				for (pool_id, ()) in InactiveSince::<T>::drain_prefix(epoch) {
					Self::remove_inactive(pool_id, epoch);
					removed += 1;
					if removed == max {
						return removed;
					}
				}
				InactivePrunedThrough::<T>::put(epoch);
			}
			removed
		}

		/// Removes `pool_id`'s record if it is still the inactive one `epoch` left.
		fn remove_inactive(pool_id: MainchainKeyHash, epoch: McEpochNumber) {
			let Some(history) = Registrations::<T>::get(pool_id) else {
				return;
			};
			if !history.current().is_inactive() || history.current.mc_epoch != epoch {
				return;
			}
			let crch_hash = history.current().crch_hash();
			PoolOfCrch::<T>::mutate_exists(crch_hash, |owner| {
				if *owner == Some(pool_id) {
					*owner = None;
				}
			});
			Registrations::<T>::remove(pool_id);
			RegistrationCount::<T>::mutate(|count| *count = count.saturating_sub(1));
		}

		/// Makes `record` the pool's state as of the Cardano epoch it was observed in.
		fn store(
			pool_id: MainchainKeyHash,
			observed: &ObservedRegistration,
			record: RegistrationRecord<KeysOf<T>>,
		) {
			let entry = RegistrationEntry { mc_epoch: observed.mc_epoch, record };
			Registrations::<T>::mutate(pool_id, |history| match history {
				Some(history) => history.record(entry),
				None => *history = Some(RegistrationHistory::new(entry)),
			});
		}

		/// Admission checks. The order is a security property: each step is more expensive
		/// than the last, and none writes.
		fn check(datum: &RegistrationDatum) -> Result<KeysOf<T>, RegistrationInvalidReason> {
			// Phase A — free. No crypto, no state read, no state change.
			if datum.fixed_cost > midnight_primitives_candidate_registrations::MAX_FIXED_COST {
				return Err(RegistrationInvalidReason::FixedCostTooHigh);
			}
			validation::check_unique_key_ids(&datum.keys)?;

			// A key of a type this runtime does not define is ignored, not
			// rejected (MIP rule 13, Datum validation), so a registration can
			// carry a key a later runtime will require. It is carried, not
			// verified: each key's proof stands on its own.
			//
			// A registration is admitted once and never re-read: a key type a
			// later runtime requires stays unchecked for it until the pool posts
			// an Update.
			validation::check_session_keys_present(&datum.keys, KeysOf::<T>::key_ids())?;

			// Phase B — one proof of possession per key, plus one ECDSA
			// verification, over messages rebuilt here from the node (rule 21,
			// Signature). Each key's proof covers the node's crch, hashed as
			// the candidate's account is; `crch_signature` covers only what an
			// Update cannot change, and the network.
			let session_keys = T::SessionKeyAuthority::verify_and_assemble(
				&datum.keys,
				&datum.cross_chain_pub_key,
			)?;
			validation::verify_cross_chain_signature(
				&datum.cross_chain_pub_key,
				&datum.cross_chain_signature,
				&CrossChainKeyMessage::from_datum(datum, Self::genesis_hash()).to_signed_bytes(),
			)?;

			// Phase C — reads only. A key belongs to one account for good, and
			// the hand-off would refuse a key `pallet_session` holds for
			// another (crate docs, Session keys).
			let account = T::CrossChainAccount::account_id(&datum.cross_chain_pub_key);
			for id in KeysOf::<T>::key_ids() {
				let key = session_key(id.0, session_keys.get_raw(*id));
				let held_for_another =
					|owner: Option<T::AccountId>| owner.is_some_and(|owner| owner != account);
				if held_for_another(SessionKeyOwners::<T>::get(&key))
					|| held_for_another(T::SessionKeyAuthority::key_owner(key.0, &key.1))
				{
					return Err(RegistrationInvalidReason::SessionKeyReuse);
				}
			}

			Ok(session_keys)
		}
	}

	impl<T: Config> Pallet<T> {
		/// The hash of this chain's genesis block, which names the network in
		/// the message `crch_signature` covers (rule 21, Signature).
		///
		/// `frame_system` records it when block 1 is initialized and keeps it
		/// for good. Registrations are applied from block 1 on; in the genesis
		/// state itself it is `frame_system`'s placeholder, so
		/// [`Self::validate_registration`] at the genesis block rejects every
		/// `crch_signature`.
		pub fn genesis_hash() -> sp_core::H256 {
			frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero())
		}
	}

	/// The index key of a session key. The runtime's session keys are 32 or
	/// 33 bytes, well within the bound.
	fn session_key(id: KeyTypeIdBytes, bytes: &[u8]) -> (KeyTypeIdBytes, KeyBytes) {
		(id, KeyBytes::truncate_from(bytes.to_vec()))
	}
}
