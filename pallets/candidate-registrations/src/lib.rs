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
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/31c4deddf56b6acc6ccd88f7ddbf56fcf9550a94/mips/mip-xxxx-night-staking-on-cardano.md>.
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
//! 3. **Superseded is final.** A replaced record is gone. The latest event
//!    decides about the state.
//!
//! An invalid registration is still stored. Only a pool's cold key can
//! register it, so the map holds at most one record per pool whether or not
//! that pool's registration is valid. The operator can read back what was
//! wrong with it.
//!
//! ## Session keys
//!
//! Operators do not submit `pallet_session::set_keys` themselves; the runtime
//! does it on their behalf. This pallet calls it at admission, which is what
//! turns a key conflict into a property of the registration — decided once,
//! recorded, visible — rather than a committee hand-off that fails at
//! rotation. The pallet deliberately keeps no cross-chain-key-to-session-key
//! index of its own: `pallet_session` already is that index.
//!
//! `purge_keys` is never called, so a session key is not necessarily released
//! from the account it was bound to. Two consequences follow:
//! a key that has been registered once can, possibly, never be registered again by
//! anyone else, and rotating the cross-chain key — which moves the account the
//! keys hang on — requires rotating every session key with it. A registration
//! that rotates only the cross-chain key collides with the pool's *own*
//! previous registration.
//!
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
pub mod pallet {
	use alloc::vec::Vec;
	use frame_support::sp_runtime::TransactionOutcome;
	use frame_support::storage::transactional::with_transaction;
	use midnight_primitives_candidate_registrations::{
		CARDANO_BECH32_ADDRESS_MAX_LENGTH, CardanoTxPosition, CrchBytes, CrossChainAccount,
		KeyCollision, ObservedRegistration, RegistrationDatum, RegistrationEvent,
		RegistrationEventKind, RegistrationInvalidReason, RegistrationMessage, RegistrationNode,
		RegistrationRecord, RegistrationState, SessionKeyAuthority,
	};
	use sidechain_domain::{MainchainKeyHash, cardano_address::validate_enterprise_script_address};
	use sp_runtime::traits::OpaqueKeys;

	use crate::config::CandidateRegistrationsGenesis;
	use crate::validation;
	use crate::weights::WeightInfo;

	use super::*;

	/// The runtime's `SessionKeys`, reached through the authority that both
	/// assembles and binds them.
	pub type KeysOf<T> = <<T as Config>::SessionKeyAuthority as SessionKeyAuthority<
		<T as frame_system::Config>::AccountId,
	>>::Keys;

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
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// Verifies a registration's session keys and binds them to its
		/// account.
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
		/// the map, marked inactive.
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
	#[pallet::storage]
	pub type Registrations<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		MainchainKeyHash,
		RegistrationRecord<KeysOf<T>>,
		OptionQuery,
	>;

	/// Which pool registered each `crch`: how a deactivation, which carries only
	/// the node's `crch`, finds its pool.
	///
	/// One entry per pool, for its latest registration: a registration under a
	/// new `crch` drops the pool's previous entry, so the index is no larger
	/// than [`Registrations`]. A deactivated pool keeps its entry, so a second
	/// deactivation still reaches the `Inactive` record and halts.
	#[pallet::storage]
	pub type PoolOfCrch<T: Config> =
		StorageMap<_, Blake2_128Concat, CrchBytes, MainchainKeyHash, OptionQuery>;

	/// Size of [`Registrations`], kept so the map bound can be enforced
	/// without counting the map.
	#[pallet::storage]
	pub type RegistrationCount<T: Config> = StorageValue<_, u32, ValueQuery>;

	/// The first Cardano transaction not yet applied.
	#[pallet::storage]
	pub type NextCardanoPosition<T: Config> = StorageValue<_, CardanoTxPosition, ValueQuery>;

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
		/// Where on Cardano to observe, and how much per block.
		pub config: CandidateRegistrationsGenesis,
		#[serde(skip)]
		/// Unused; present so the config can be generic over `T`.
		pub _marker: PhantomData<T>,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			// Substrate genesis fail-fast convention: `build` returns `()`, so
			// invalid chain-spec input panics rather than producing state that
			// is quietly wrong. The panic names the camelCase JSON path the
			// operator edits.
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

			let (registrations, next_position) = Self::proposable_batch(observation)?;
			Some(Call::apply_registrations { registrations, next_position })
		}

		fn check_inherent(call: &Self::Call, data: &InherentData) -> Result<(), Self::Error> {
			let Call::apply_registrations { registrations, next_position } = call else {
				return Ok(());
			};

			let observation =
				Self::observation_from_inherent_data(data)?.ok_or(InherentError::Unexpected)?;

			// Compare against what this node would itself have proposed, not
			// against the raw observation: an observation this node would not
			// propose is one it will not accept either.
			let (expected, expected_position) =
				Self::proposable_batch(observation).ok_or(InherentError::Unexpected)?;

			if expected.as_slice() != registrations.as_slice()
				|| expected_position != *next_position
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
		/// advances the cursor.
		#[pallet::call_index(0)]
		#[pallet::weight((
			T::WeightInfo::apply_registrations(registrations.len() as u32),
			DispatchClass::Mandatory
		))]
		pub fn apply_registrations(
			origin: OriginFor<T>,
			registrations: RegistrationBatch<T>,
			next_position: CardanoTxPosition,
		) -> DispatchResultWithPostInfo {
			ensure_none(origin)?;

			ensure!(!InherentExecutedThisBlock::<T>::get(), Error::<T>::InherentAlreadyExecuted);

			// Unreachable through the inherent:
			// `proposable_batch` refuses a batch that does not start at the
			// cursor and ascend from there. Kept as the assertion that says so.
			let prev_position = NextCardanoPosition::<T>::get();
			ensure!(next_position >= prev_position, Error::<T>::CursorRegression);

			// Every rejection is above this line, so a refused batch leaves no
			// trace at all.
			InherentExecutedThisBlock::<T>::put(true);

			// A halt leaves the cursor on the offending deposit rather than
			// past it.
			let mut applied = 0u32;
			let mut cursor = next_position;
			for registration in registrations.iter() {
				if Self::apply_one(registration) == Applied::Halt {
					cursor = registration.position.max(prev_position);
					break;
				}
				applied += 1;
			}

			NextCardanoPosition::<T>::set(cursor);

			Ok(PostDispatchInfo {
				actual_weight: Some(T::WeightInfo::apply_registrations(applied)),
				pays_fee: Pays::No,
			})
		}
	}

	/// Whether the batch may carry on past a deposit.
	#[derive(PartialEq, Eq)]
	enum Applied {
		/// Everthing works as expected, continue.
		Continue,
		/// A deposit contradicted something Cardano was supposed to guarantee.
		/// Stop, and leave the cursor pointing at it.
		Halt,
	}

	/// Admission's own failure type.
	///
	/// [`with_transaction`] insists on an error it can build from a
	/// [`DispatchError`]; admission's verdicts are not dispatch errors, so the
	/// two are carried side by side and the dispatch arm is unreachable.
	enum AdmissionError {
		/// `bind` refused. Which key, and whose it is, is decided after the
		/// storage layer has been rolled back — see
		/// [`Pallet::classify_collision`].
		Collision,
		Dispatch(DispatchError),
	}

	impl From<DispatchError> for AdmissionError {
		fn from(value: DispatchError) -> Self {
			Self::Dispatch(value)
		}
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
		) -> Option<(RegistrationBatch<T>, CardanoTxPosition)> {
			let count = observation.registrations.len();
			let next_position = observation.next_position;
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

			// Keep ordering, prevent double observations.
			let cursor = NextCardanoPosition::<T>::get();
			let mut expected_from = cursor;
			for registration in registrations.iter() {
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
				expected_from = registration.position.next();
			}

			if next_position < expected_from {
				log::error!(
					target: "candidate-registrations",
					"Observation moves the cursor to {next_position} without clearing its own \
					 last deposit ({expected_from} or later). Refusing the observation.",
				);
				return None;
			}

			Some((registrations, next_position))
		}

		/// The record a pool currently holds, valid or not.
		pub fn registration(pool_id: &MainchainKeyHash) -> Option<RegistrationRecord<KeysOf<T>>> {
			Registrations::<T>::get(pool_id)
		}

		/// Whether this pool currently holds an active registration.
		pub fn is_active_candidate(pool_id: &MainchainKeyHash) -> bool {
			Registrations::<T>::get(pool_id).is_some_and(|record| record.is_active())
		}

		/// Every pool that currently holds an active registration, with what
		/// committee selection needs from this pallet.
		///
		/// Stake is not here. It is Cardano's, it changes every epoch, and it
		/// arrives through the selection inherent — which is also why a pool
		/// the stake list does not name is simply not a candidate that epoch,
		/// without anything here having to change.
		/// The keys are the ones admission assembled and bound, not a fresh
		/// reading of the datum's bytes. Rebuilding them here would be a second
		/// assembly that could disagree with what `pallet_session` holds, and
		/// the committee hand-off binds whatever this returns.
		pub fn active_candidates() -> Vec<(MainchainKeyHash, T::AccountId, KeysOf<T>)> {
			Registrations::<T>::iter()
				.filter_map(|(pool_id, record)| match record {
					RegistrationRecord::Active { cross_chain_pub_key, session_keys, .. } => {
						let account = T::CrossChainAccount::account_id(&cross_chain_pub_key);
						Some((pool_id, account, session_keys))
					},
					_ => None,
				})
				.collect()
		}

		/// Runs admission against current state without changing it.
		///
		/// `None` means the datum would be admitted as valid. This is the
		/// answer an operator wants before posting a registration, and the one
		/// they want afterwards when it did not take.
		pub fn validate_registration(
			datum: &RegistrationDatum,
		) -> Option<RegistrationInvalidReason> {
			let outcome = with_transaction(|| {
				TransactionOutcome::Rollback(Ok::<_, DispatchError>(Self::check(datum).err()))
			});

			match outcome {
				Ok(reason) => reason,
				// `with_transaction` only returns `Err` for what the closure
				// returns, and the closure returns `Ok` unconditionally.
				Err(_) => Some(RegistrationInvalidReason::SessionBindingFailed),
			}
		}

		/// Applies one observed change, as the registration state machine
		/// allows or does not.
		///
		/// The match is the state machine written out, mirroring what the
		/// validator allows (rule 10, Changes). A Create is allowed for a pool
		/// with no active node: none recorded, or one it deactivated. An Update
		/// is allowed on the pool's active node, valid or not, and keeps its
		/// crch; with no record it is a pool that registered before observation
		/// started. A Deactivate is applied to the pool that registered its
		/// crch, and ignored for a crch this chain never saw. Anything else is
		/// a change Cardano should have refused, so processing stops.
		fn apply_one(observed: &ObservedRegistration) -> Applied {
			match &observed.event {
				RegistrationEvent::Created(node) => {
					let pool_id = node.pool_id();
					match Registrations::<T>::get(pool_id) {
						// A Create for a pool whose node is still active on
						// Cardano: valid or not, the record stands for an
						// active node, and the validator keeps one per pool.
						current @ Some(
							RegistrationRecord::Active { .. } | RegistrationRecord::Invalid { .. },
						) => Self::halt_on_illegal_transition(pool_id, observed, current),
						// A first registration, or one after a deactivation.
						_ => Self::register(node, observed),
					}
				},

				RegistrationEvent::Updated(node) => {
					let pool_id = node.pool_id();
					match Registrations::<T>::get(pool_id) {
						// The validator updates only an active node, and never
						// its crch.
						current @ Some(RegistrationRecord::Inactive { .. }) => {
							Self::halt_on_illegal_transition(pool_id, observed, current)
						},
						Some(current) if current.crch() != node.crch() => {
							Self::halt_on_illegal_transition(pool_id, observed, Some(current))
						},
						// The newest state of the pool's node wins, valid over
						// invalid and invalid over valid alike. No record means
						// a pool that registered before observation started.
						_ => Self::register(node, observed),
					}
				},

				RegistrationEvent::Deactivated { crch } => {
					// A crch this chain never saw a registration of. Covers a
					// pool that registered before observation started and
					// deactivated after.
					let Some(pool_id) = PoolOfCrch::<T>::get(crch) else {
						log::debug!(
							target: "candidate-registrations",
							"Ignoring deactivation at {} of unknown crch 0x{}",
							observed.position,
							sp_core::hexdisplay::HexDisplay::from(&crch.as_slice()),
						);
						return Applied::Continue;
					};

					match Registrations::<T>::get(pool_id) {
						// Deactivating a registration that is already down.
						current @ Some(RegistrationRecord::Inactive { .. }) => {
							Self::halt_on_illegal_transition(pool_id, observed, current)
						},
						// Deactivating whatever the pool last registered.
						Some(_) => Self::inactivate(pool_id, crch.clone(), observed),
						// The index never names a pool without a record.
						None => Self::halt_on_illegal_transition(pool_id, observed, None),
					}
				},
			}
		}

		/// A deactivation. The pallet keeps only the state the latest event
		/// left behind, and for this event that is `Inactive`.
		fn inactivate(
			pool_id: MainchainKeyHash,
			crch: CrchBytes,
			observed: &ObservedRegistration,
		) -> Applied {
			Registrations::<T>::insert(
				pool_id,
				RegistrationRecord::<KeysOf<T>>::inactivated(observed, crch),
			);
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

		/// Records the node a Create or an Update left, under its pool.
		fn register(node: &RegistrationNode, observed: &ObservedRegistration) -> Applied {
			let pool_id = node.pool_id();
			let crch = node.crch();
			// Admission runs only once the map has room, because it is the
			// expensive part and the only one that writes.
			let admit = || match node {
				RegistrationNode::Readable(datum) => {
					Self::check(datum).map(|keys| (datum.cross_chain_pub_key, keys))
				},
				RegistrationNode::Malformed { .. } => {
					Err(RegistrationInvalidReason::MalformedDatum)
				},
			};

			let current = Registrations::<T>::get(pool_id);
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
			let event = match &outcome {
				Ok(_) => Event::<T>::Registered { pool_id, utxo: observed.utxo },
				Err(reason) => {
					Event::<T>::RegisteredInvalid { pool_id, utxo: observed.utxo, reason: *reason }
				},
			};

			// The pool's previous crch no longer leads anywhere, unless the
			// index already hands it to another pool.
			if let Some(previous) = current.map(|record| record.crch()).filter(|c| *c != crch) {
				PoolOfCrch::<T>::mutate_exists(&previous, |owner| {
					if *owner == Some(pool_id) {
						*owner = None;
					}
				});
			}
			PoolOfCrch::<T>::insert(&crch, pool_id);

			Registrations::<T>::insert(
				pool_id,
				RegistrationRecord::admitted(observed, crch, outcome),
			);
			if !replaces_existing {
				RegistrationCount::<T>::mutate(|count| *count = count.saturating_add(1));
			}

			Self::deposit_event(event);
			Applied::Continue
		}

		/// The checks, in order. The order is a security property, each step is more expensive
		/// than the last, and only the last one writes.
		fn check(datum: &RegistrationDatum) -> Result<KeysOf<T>, RegistrationInvalidReason> {
			// Phase A — free. No crypto, no state read, no state change.
			validation::check_canonical_keys(&datum.keys)?;

			// A key of a type this runtime does not define is ignored, not
			// rejected (MIP rule 13, Datum validation), so a registration can
			// carry a key a later runtime will require. It is not verified,
			// only covered by the other keys' proofs through the message.
			//
			// A registration is admitted once, when it is applied, and never
			// re-read. One admitted by a runtime that does not yet define a key
			// type has ignored that key for good: once a runtime that requires
			// it is in force, the pool must post an Update to be admitted with
			// it.
			validation::check_session_keys_present(&datum.keys, KeysOf::<T>::key_ids())?;

			// Phase B — one proof of possession per key, plus one ECDSA
			// verification, over messages rebuilt here from canonical form
			// rather than taken as the datum laid them out. The keys' proofs
			// cover the keys; `crch_signature` covers only what an Update
			// cannot change (rule 21, Signature).
			let message = RegistrationMessage::from_datum(datum);
			let session_keys = T::SessionKeyAuthority::verify_and_assemble(
				&datum.keys,
				&message.to_signed_bytes(),
			)?;
			validation::verify_cross_chain_signature(
				&datum.cross_chain_pub_key,
				&datum.cross_chain_signature,
				&message.cross_chain_key_message().to_signed_bytes(),
			)?;

			// Phase C — the only step that writes, and the only one that can
			// see a conflict. `pallet_session` is the index of who holds which
			// session key; asking it to bind these keys is how that question
			// gets answered, and a rejection here is the conflict that would
			// otherwise surface as a failed committee hand-off.
			Self::bind_session_keys(datum, session_keys.clone())?;
			Ok(session_keys)
		}

		fn bind_session_keys(
			datum: &RegistrationDatum,
			session_keys: KeysOf<T>,
		) -> Result<(), RegistrationInvalidReason> {
			let account = T::CrossChainAccount::account_id(&datum.cross_chain_pub_key);

			let outcome =
				with_transaction(|| match T::SessionKeyAuthority::bind(&account, session_keys) {
					Ok(()) => TransactionOutcome::Commit(Ok(())),
					Err(KeyCollision) => {
						TransactionOutcome::Rollback(Err(AdmissionError::Collision))
					},
				});

			match outcome {
				Ok(()) => Ok(()),
				Err(AdmissionError::Collision) => Err(Self::classify_collision(datum, &account)),
				Err(AdmissionError::Dispatch(e)) => {
					// Unreachable: the closure never returns a dispatch error.
					log::error!(
						target: "candidate-registrations",
						"Unexpected dispatch error binding session keys: {e:?}",
					);
					Err(RegistrationInvalidReason::SessionBindingFailed)
				},
			}
		}

		fn classify_collision(
			datum: &RegistrationDatum,
			account: &T::AccountId,
		) -> RegistrationInvalidReason {
			for key in datum.keys.iter() {
				match T::SessionKeyAuthority::key_owner(key.id, key.bytes.as_slice()) {
					Some(owner) if owner == *account => continue,
					Some(_) => return RegistrationInvalidReason::SessionKeyReuse,
					None => continue,
				}
			}

			// Nothing in the registration is held elsewhere, so whatever the
			// session pallet refused for, it was not key reuse.
			RegistrationInvalidReason::SessionBindingFailed
		}
	}
}
