//!  Pallet for setting the Partner Chain validators using inherent data
//!
//! *Important*: It is recommended that when `pallet_session` is wired into the runtime, its
//! extrinsics are disabled, using `#[runtime::disable_call]` (or `exclude_parts { Call }` with
//! `construct_runtime!`) like so:
//! ```rust,ignore
//! construct_runtime!(
//! 	pub struct Runtime {
//! 		System: frame_system,
//! 		SessionCommitteeManagement: pallet_session_validator_management,
//!         // ..other pallets
//! 		Session: pallet_session exclude_parts { Call },
//!     }
//! };
//! ```
//! This ensures that chain users can't manually register their keys in the pallet and so the
//! registrations done on Cardano remain the sole source of truth about key ownership.

#![cfg_attr(not(feature = "std"), no_std)]
#![allow(clippy::type_complexity)]
#![deny(missing_docs)]

/// [`pallet_session`] integration.
pub mod pallet_session_support;

pub mod migrations;

pub use pallet::*;

#[cfg(test)]
mod mock;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;

#[cfg(test)]
mod tests;

pub mod weights;

pub use sp_session_validator_management::CommitteeMember;
pub use weights::WeightInfo;

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use super::*;
	use crate::pallet_session_support::provide_committee_accounts;
	use frame_support::pallet_prelude::*;
	use frame_system::pallet_prelude::*;
	use log::{info, warn};
	use sidechain_domain::byte_string::SizedByteString;
	use sidechain_domain::{MainchainAddress, McEpochNumber, PolicyId};
	use sp_crypto_hashing::blake2_256;
	use sp_runtime::traits::{MaybeSerializeDeserialize, One, Zero};
	use sp_session_validator_management::*;
	use sp_std::fmt::Display;
	use sp_std::{ops::Add, vec::Vec};

	const STORAGE_VERSION: StorageVersion = StorageVersion::new(3);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config {
		#[pallet::constant]
		/// Maximum amount of validators.
		type MaxValidators: Get<u32>;
		/// Type identifying authorities.
		type AuthorityId: Member
			+ Parameter
			+ MaybeSerializeDeserialize
			+ MaxEncodedLen
			+ Ord
			+ Into<Self::AccountId>;
		/// Type of authority keys.
		type AuthorityKeys: Parameter + Member + MaybeSerializeDeserialize + Ord + MaxEncodedLen;
		/// Type of input data used by `select_authorities` to select a committee.
		type AuthoritySelectionInputs: Parameter;
		/// Type of the epoch number used by the partner chain.
		type ScEpochNumber: Parameter
			+ MaxEncodedLen
			+ Zero
			+ Display
			+ Add
			+ One
			+ Default
			+ Ord
			+ Copy
			+ From<u64>
			+ Into<u64>;

		/// Type of committee members returned by `select_authorities`.
		type CommitteeMember: Parameter
			+ Member
			+ MaybeSerializeDeserialize
			+ MaxEncodedLen
			+ CommitteeMember<AuthorityId = Self::AuthorityId, AuthorityKeys = Self::AuthorityKeys>;

		/// Origin for governance calls
		type MainChainScriptsOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Should select a committee for `sidechain_epoch` based on selection inputs `input`.
		/// Should return [None] if selection was impossible for the given input.
		fn select_authorities(
			input: Self::AuthoritySelectionInputs,
			sidechain_epoch: Self::ScEpochNumber,
		) -> Option<BoundedVec<Self::CommitteeMember, Self::MaxValidators>>;

		/// Should return the current partner chain epoch.
		fn current_epoch_number() -> Self::ScEpochNumber;

		/// Weight functions needed for pallet_session_validator_management.
		type WeightInfo: WeightInfo;

		/// Helper for creating mock data used by benchmarks
		#[cfg(feature = "runtime-benchmarks")]
		type BenchmarkHelper: benchmarking::BenchmarkHelper<Self>;
	}

	#[pallet::event]
	pub enum Event<T: Config> {}

	use frame_support::{BoundedVec, CloneNoBound};
	use parity_scale_codec::{Decode, Encode, MaxEncodedLen};
	use scale_info::TypeInfo;

	#[derive(CloneNoBound, Encode, Decode, TypeInfo, MaxEncodedLen)]
	#[scale_info(skip_type_params(MaxValidators))]
	/// Committee info type used on-chain.
	pub struct CommitteeInfo<ScEpochNumber: Clone, CommitteeMember: Clone, MaxValidators> {
		/// Epoch number the committee is selected for.
		pub epoch: ScEpochNumber,
		/// List of committee members.
		pub committee: BoundedVec<CommitteeMember, MaxValidators>,
		/// Cardano epoch `E` whose stake snapshot selected the members, built from the data of
		/// `E − 2`: the one the selecting block's slot is in. A block of this committee belongs to
		/// `E`, whichever Cardano epoch its own slot is in. [None] only for the genesis committee
		/// and committees stored before storage version 3. A kept committee keeps its members'
		/// epoch; one without takes the epoch of the selection that kept it.
		pub mc_epoch: Option<McEpochNumber>,
	}

	impl<ScEpochNumber: Clone, CommitteeMember: Clone, MaxValidators>
		CommitteeInfo<ScEpochNumber, CommitteeMember, MaxValidators>
	{
		/// Returns committee info as a pair of epoch number and list of committee members
		pub fn as_pair(self) -> (ScEpochNumber, Vec<CommitteeMember>) {
			(self.epoch, self.committee.to_vec())
		}
	}

	impl<ScEpochNumber, CommitteeMember, MaxValidators> Default
		for CommitteeInfo<ScEpochNumber, CommitteeMember, MaxValidators>
	where
		CommitteeMember: Clone,
		ScEpochNumber: Clone + Zero,
	{
		fn default() -> Self {
			Self { epoch: ScEpochNumber::zero(), committee: BoundedVec::new(), mc_epoch: None }
		}
	}

	/// The committee whose keys form the effective validator set of the current session, i.e.
	/// the committee actively producing blocks.
	///
	/// Its `epoch` field is stamped at promotion from [`QueuedCommittee`] with the epoch it
	/// starts serving in: the committee's selection epoch + 1, or the current epoch when the
	/// rotation comes late (after epochs without blocks). It never lags the current epoch.
	#[pallet::storage]
	pub type CurrentCommittee<T: Config> = StorageValue<
		_,
		CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators>,
		ValueQuery,
	>;

	/// The most recently rotated committee, queued in the session machinery. It becomes the
	/// effective validator set — and is promoted to [`CurrentCommittee`] — at the next session
	/// rotation.
	///
	/// This is the anchor of the selection pipeline: the inherent selects [`NextCommittee`] for
	/// the epoch following this committee's epoch, and [`pallet_session::ShouldEndSession`]
	/// rotates when the current epoch is past it. Its `epoch` is the committee's selection
	/// epoch, lifted to the current epoch when the rotation came late, so that skipped epochs
	/// are caught up in a single rotation (see [`Pallet::rotate_committee_to_next_epoch`]).
	#[pallet::storage]
	pub type QueuedCommittee<T: Config> = StorageValue<
		_,
		CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators>,
		ValueQuery,
	>;

	/// The committee selected by the inherent for the upcoming epoch. It is moved to
	/// [`QueuedCommittee`] at the next session rotation.
	#[pallet::storage]
	pub type NextCommittee<T: Config> = StorageValue<
		_,
		CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators>,
		OptionQuery,
	>;

	#[pallet::storage]
	pub type MainChainScriptsConfiguration<T: Config> =
		StorageValue<_, MainChainScripts, ValueQuery>;

	#[pallet::error]
	pub enum Error<T> {
		/// [Pallet::set] has been called with epoch number that is not current epoch + 1
		InvalidEpoch,
		/// [Pallet::set] has been called a second time for the same next epoch
		NextCommitteeAlreadySet,
		/// [Pallet::set] has been called with an empty committee
		EmptyCommittee,
	}

	#[pallet::genesis_config]
	#[derive(frame_support::DefaultNoBound)]
	pub struct GenesisConfig<T: Config> {
		/// Initial committee members of the partner chain.
		pub initial_authorities: Vec<T::CommitteeMember>,
		/// Initial [MainChainScripts] of the partner chain.
		pub main_chain_scripts: MainChainScripts,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			let initial_authorities = BoundedVec::truncate_from(self.initial_authorities.clone());
			provide_committee_accounts::<T>(&initial_authorities);
			let committee_info = CommitteeInfo {
				epoch: T::ScEpochNumber::zero(),
				committee: initial_authorities,
				mc_epoch: None,
			};
			CurrentCommittee::<T>::put(committee_info.clone());
			// The genesis committee is both the active and the queued validator set of the
			// session machinery until the first rotation.
			QueuedCommittee::<T>::put(committee_info);
			MainChainScriptsConfiguration::<T>::put(self.main_chain_scripts.clone());
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		// At genesis both committees are stored with epoch 0 (see `genesis_build`). This hook
		// re-stamps them with the actual current epoch at block 1 so that:
		// - `create_inherent` selects the committee for `current_epoch + 1` rather than epoch 1, and
		// - `should_end_session` (which compares `QueuedCommittee.epoch` against the current epoch)
		//   stays false until the first real epoch boundary, instead of forcing a session rotation
		//   on every block while the epoch counter catches up from 0.
		// With a proper chain-initialization procedure this would not be needed.
		fn on_initialize(block_nr: BlockNumberFor<T>) -> Weight {
			if block_nr.is_one() {
				let epoch = T::current_epoch_number();
				CurrentCommittee::<T>::mutate(|committee| {
					committee.epoch = epoch;
				});
				QueuedCommittee::<T>::mutate(|committee| {
					committee.epoch = epoch;
				});
				T::DbWeight::get().reads_writes(3, 2)
			} else {
				Weight::zero()
			}
		}
	}

	#[pallet::inherent]
	impl<T: Config> ProvideInherent for Pallet<T> {
		type Call = Call<T>;
		type Error = InherentError;
		const INHERENT_IDENTIFIER: InherentIdentifier = INHERENT_IDENTIFIER;

		/// Responsible for calling [Call::set] on each block by the block author, if the validator list changed
		fn create_inherent(data: &InherentData) -> Option<Self::Call> {
			if NextCommittee::<T>::exists() {
				None
			} else {
				let for_epoch_number = QueuedCommittee::<T>::get().epoch + One::one();
				let (authority_selection_inputs, selection_inputs_hash, provided_mc_epoch) =
					Self::inherent_data_to_authority_selection_inputs(data).expect(
					"Committee selection inherent data must be SelectionInherentData: the node predates runtime API version 4",
				);
				if let Some(validators) =
					Self::select_non_empty_authorities(authority_selection_inputs, for_epoch_number)
				{
					Some(Call::set {
						validators,
						for_epoch_number,
						selection_inputs_hash,
						mc_epoch: provided_mc_epoch,
					})
				} else {
					let queued_committee = QueuedCommittee::<T>::get();
					let queued_committee_epoch = queued_committee.epoch;
					warn!(
						"Committee for epoch {for_epoch_number} is the same as for epoch {queued_committee_epoch}"
					);
					let mc_epoch =
						Self::kept_committee_mc_epoch(&queued_committee, provided_mc_epoch);
					let validators = queued_committee.committee;
					Some(Call::set {
						validators,
						for_epoch_number,
						selection_inputs_hash,
						mc_epoch,
					})
				}
			}
		}

		// TODO make this call run by every full node, so it can be relied upon for ensuring that the block is correct
		fn check_inherent(call: &Self::Call, data: &InherentData) -> Result<(), Self::Error> {
			let (
				validators_param,
				for_epoch_number_param,
				call_selection_inputs_hash,
				call_mc_epoch,
			) = match call {
				Call::set { validators, for_epoch_number, selection_inputs_hash, mc_epoch } => {
					(validators, for_epoch_number, selection_inputs_hash, mc_epoch)
				},
				_ => return Ok(()),
			};

			let (authority_selection_inputs, computed_selection_inputs_hash, provided_mc_epoch) =
				Self::inherent_data_to_authority_selection_inputs(data)?;
			let (validators, expected_mc_epoch) = match Self::select_non_empty_authorities(
				authority_selection_inputs,
				*for_epoch_number_param,
			) {
				Some(validators) => (validators, provided_mc_epoch),
				None => {
					// Proposed block should keep the same committee if calculation of new one was impossible.
					// This is code is executed before the committee rotation, so the NextCommittee should be used.
					let committee_info = NextCommittee::<T>::get()
						// Needed only for verification of the block no 1, before any `set` call is executed.
						.unwrap_or_else(QueuedCommittee::<T>::get);
					let mc_epoch =
						Self::kept_committee_mc_epoch(&committee_info, provided_mc_epoch);
					(committee_info.committee, mc_epoch)
				},
			};

			if *validators_param != validators {
				if *call_selection_inputs_hash == computed_selection_inputs_hash {
					return Err(InherentError::InvalidValidatorsMatchingHash(
						computed_selection_inputs_hash,
					));
				} else {
					return Err(InherentError::InvalidValidatorsHashMismatch(
						computed_selection_inputs_hash,
						call_selection_inputs_hash.clone(),
					));
				}
			}

			if *call_mc_epoch != expected_mc_epoch {
				return Err(InherentError::InvalidMcEpoch(*call_mc_epoch, expected_mc_epoch));
			}

			Ok(())
		}

		fn is_inherent(call: &Self::Call) -> bool {
			matches!(call, Call::set { .. })
		}

		fn is_inherent_required(_: &InherentData) -> Result<Option<Self::Error>, Self::Error> {
			if !NextCommittee::<T>::exists() {
				Ok(Some(InherentError::CommitteeNeedsToBeStoredOneEpochInAdvance)) // change error
			} else {
				Ok(None)
			}
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// 'for_epoch_number' parameter is needed only for validation purposes, because we need to make sure that
		/// check_inherent uses the same epoch_number as was used to create inherent data.
		/// Alternative approach would be to put epoch number inside InherentData. However, sidechain
		/// epoch number is set in Runtime, thus, inherent data provider doesn't have to know about it.
		/// On top of that, the latter approach is slightly more complicated to code.
		///
		/// `mc_epoch` is the Cardano epoch whose stake snapshot selected `validators`.
		#[pallet::call_index(0)]
		#[pallet::weight((
		T::WeightInfo::set(validators.len() as u32),
		DispatchClass::Mandatory
		))]
		pub fn set(
			origin: OriginFor<T>,
			validators: BoundedVec<T::CommitteeMember, T::MaxValidators>,
			for_epoch_number: T::ScEpochNumber,
			selection_inputs_hash: SizedByteString<32>,
			mc_epoch: McEpochNumber,
		) -> DispatchResult {
			ensure_none(origin)?;
			let expected_epoch_number = QueuedCommittee::<T>::get().epoch + One::one();
			ensure!(for_epoch_number == expected_epoch_number, Error::<T>::InvalidEpoch);
			ensure!(!NextCommittee::<T>::exists(), Error::<T>::NextCommitteeAlreadySet);
			// GRANDPA does not accept an empty authority set.
			ensure!(!validators.is_empty(), Error::<T>::EmptyCommittee);
			let len = validators.len();
			info!(
				"💼 Storing committee of size {len} for epoch {for_epoch_number}, input data hash: {}",
				selection_inputs_hash.to_hex_string()
			);
			NextCommittee::<T>::put(CommitteeInfo {
				epoch: for_epoch_number,
				committee: validators,
				mc_epoch: Some(mc_epoch),
			});
			Ok(())
		}

		/// Changes the main chain scripts used for committee rotation.
		///
		/// This extrinsic must be run either using `sudo` or some other chain governance mechanism.
		#[pallet::call_index(1)]
		#[pallet::weight(T::WeightInfo::set_main_chain_scripts())]
		pub fn set_main_chain_scripts(
			origin: OriginFor<T>,
			committee_candidate_address: MainchainAddress,
			d_parameter_policy_id: PolicyId,
			permissioned_candidates_policy_id: PolicyId,
		) -> DispatchResult {
			T::MainChainScriptsOrigin::ensure_origin(origin)?;
			let new_scripts = MainChainScripts {
				committee_candidate_address,
				d_parameter_policy_id,
				permissioned_candidates_policy_id,
			};
			MainChainScriptsConfiguration::<T>::put(new_scripts);
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Returns epoch number for which next committee hasn't been set yet.
		pub fn get_next_unset_epoch_number() -> T::ScEpochNumber {
			NextCommittee::<T>::get()
				.map(|next_committee| next_committee.epoch + One::one())
				.unwrap_or(QueuedCommittee::<T>::get().epoch + One::one())
		}

		/// Returns the epoch that the next block selects a committee for, if that block is in
		/// `current_epoch`. Call it on the parent block's state.
		///
		/// [Self::get_next_unset_epoch_number] does not know the next block's epoch. If epochs
		/// were skipped, the session rotation at the start of that block moves the target
		/// forward (see [Self::rotate_committee_to_next_epoch]). This function applies the same
		/// rule, so the node can fetch selection inputs for the epoch the inherent uses.
		///
		/// For block 1 the target is `current_epoch + 1`: its `on_initialize` stamps the genesis
		/// committees with `current_epoch`.
		pub fn selection_target_epoch_at(current_epoch: T::ScEpochNumber) -> T::ScEpochNumber {
			if frame_system::Pallet::<T>::block_number().is_zero() {
				return current_epoch + One::one();
			}
			match NextCommittee::<T>::get() {
				// `rotate_committee_to_next_epoch` and `skip_unregistered_next_committee` both
				// stamp the queued committee with this epoch, and the inherent then selects for
				// the epoch after it.
				Some(next) if Self::rotation_due_at(current_epoch) => {
					Self::caught_up_epoch_at(next.epoch, current_epoch) + One::one()
				},
				// No rotation in the next block, and NextCommittee is set, so no selection either.
				Some(next) => next.epoch + One::one(),
				None => QueuedCommittee::<T>::get().epoch + One::one(),
			}
		}

		/// Whether a block in `current_epoch` rotates the session. See
		/// [`pallet_session::ShouldEndSession`].
		pub(crate) fn rotation_due_at(current_epoch: T::ScEpochNumber) -> bool {
			current_epoch > QueuedCommittee::<T>::get().epoch && NextCommittee::<T>::exists()
		}

		/// Returns current committee from storage. See [`CurrentCommittee`].
		pub fn current_committee_storage()
		-> CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators> {
			CurrentCommittee::<T>::get()
		}

		/// Returns the queued committee from storage, i.e. the committee that becomes active at
		/// the next session rotation. See [`QueuedCommittee`].
		pub fn queued_committee_storage()
		-> CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators> {
			QueuedCommittee::<T>::get()
		}

		/// Returns next committee from storage.
		pub fn next_committee_storage()
		-> Option<CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators>> {
			NextCommittee::<T>::get()
		}

		/// Returns the `AuthorityId`s of next committee from storage.
		///
		/// This function's result should be always defined after inherent call of 1st block of each epoch
		pub fn next_committee() -> Option<BoundedVec<T::AuthorityId, T::MaxValidators>> {
			Some(BoundedVec::truncate_from(
				NextCommittee::<T>::get()?
					.committee
					.into_iter()
					.map(|member| member.authority_id())
					.collect::<Vec<T::AuthorityId>>(),
			))
		}

		/// A kept committee keeps the Cardano epoch of its members. One stored before storage
		/// version 3 has none, and takes the one provided for this selection instead.
		fn kept_committee_mc_epoch(
			kept: &CommitteeInfo<T::ScEpochNumber, T::CommitteeMember, T::MaxValidators>,
			provided: McEpochNumber,
		) -> McEpochNumber {
			kept.mc_epoch.unwrap_or(provided)
		}

		/// Decodes the inherent data, the [SelectionInherentData] of runtime API version 4. The
		/// selection inputs hash covers the inputs alone, as before version 4.
		fn inherent_data_to_authority_selection_inputs(
			data: &InherentData,
		) -> Result<(T::AuthoritySelectionInputs, SizedByteString<32>, McEpochNumber), InherentError>
		{
			let SelectionInherentData { inputs, mc_epoch } = data
				.get_data::<SelectionInherentData<T::AuthoritySelectionInputs>>(
					&INHERENT_IDENTIFIER,
				)
				.map_err(|_| InherentError::UndecodableSelectionInherentData)?
				.expect("Validator inherent data must be provided");
			let data_hash = SizedByteString(blake2_256(&inputs.encode()));

			Ok((inputs, data_hash, mc_epoch))
		}

		/// Calculates committee using configured `select_authorities` function
		pub fn calculate_committee(
			authority_selection_inputs: T::AuthoritySelectionInputs,
			sidechain_epoch: T::ScEpochNumber,
		) -> Option<Vec<T::CommitteeMember>> {
			Self::select_non_empty_authorities(authority_selection_inputs, sidechain_epoch)
				.map(|c| c.to_vec())
		}

		/// Runs `select_authorities`, treating an empty committee as a failed selection so that
		/// the queued committee is kept instead.
		fn select_non_empty_authorities(
			authority_selection_inputs: T::AuthoritySelectionInputs,
			sidechain_epoch: T::ScEpochNumber,
		) -> Option<BoundedVec<T::CommitteeMember, T::MaxValidators>> {
			let selected = T::select_authorities(authority_selection_inputs, sidechain_epoch)?;
			if selected.is_empty() {
				warn!("Selected committee for epoch {sidechain_epoch} is empty");
				return None;
			}
			Some(selected)
		}

		/// Rotates the committees one step: [QueuedCommittee] — whose keys the session machinery
		/// applies as the effective validator set at this rotation — is promoted to
		/// [CurrentCommittee] with its epoch stamped to the epoch it starts serving in, and, if
		/// [NextCommittee] is defined, its value is moved to [QueuedCommittee]. Returns the value
		/// taken from [NextCommittee].
		///
		/// A late rotation — one or more epochs passed without a block — is caught up here in one
		/// step: the committee moved to [QueuedCommittee] is stamped with the *current* epoch
		/// rather than its selection epoch, so the inherent selects the following committee for
		/// the epoch after the current one and [`pallet_session::ShouldEndSession`] does not ask
		/// for another rotation until the next epoch. The alternative, one rotation per block
		/// until the stamps catch up, announces several BABE epoch changes within one BABE epoch,
		/// which the BABE client rejects — and with it every later block. The committee that was
		/// due in a skipped epoch serves the current one instead; nothing is dropped.
		pub fn rotate_committee_to_next_epoch() -> Option<Vec<T::CommitteeMember>> {
			Self::promote_queued_committee_to_current();

			let mut next_committee = NextCommittee::<T>::take()?;
			next_committee.epoch = Self::caught_up_epoch(next_committee.epoch);

			QueuedCommittee::<T>::put(next_committee.clone());

			let validators = next_committee.committee.to_vec();
			let len = validators.len();
			info!(
				"Committee rotated: Returning {len} validators, stored in epoch {}",
				next_committee.epoch
			);
			Some(validators)
		}

		/// Drops [NextCommittee] without handing it to `pallet_session` after session-key
		/// registration failed for any member.
		///
		/// The previously queued committee has just become the effective validator set, so it is
		/// still promoted to [CurrentCommittee]. [QueuedCommittee] keeps those same members —
		/// matching `pallet_session` keeping the previous authorities when `new_session` returns
		/// [`None`] — and is stamped with the skipped committee's epoch (lifted to the current
		/// epoch if the rotation came late) so [`pallet_session::ShouldEndSession`] does not
		/// retry every block.
		pub(crate) fn skip_unregistered_next_committee() {
			Self::promote_queued_committee_to_current();

			if let Some(next_committee) = NextCommittee::<T>::take() {
				QueuedCommittee::<T>::mutate(|queued| {
					queued.epoch = Self::caught_up_epoch(next_committee.epoch);
				});
				warn!(
					"Skipped committee for epoch {}: session key registration failed; keeping previous validator set",
					next_committee.epoch
				);
			}
		}

		/// Promotes [QueuedCommittee] to [CurrentCommittee].
		///
		/// The queued committee has just become the effective validator set. `get` rather than
		/// `take`: the queued value must remain in place as the anchor of the selection pipeline
		/// (see [QueuedCommittee]).
		///
		/// The promoted committee is stamped with its selection epoch + 1: the epoch it was due
		/// to start serving. In normal operation this is the epoch the rotation happens in, but
		/// after skipped epochs (catch-up rotations in consecutive blocks) it keeps each
		/// recovered committee's label unique and in recovery order, instead of collapsing them
		/// all onto the current epoch.
		fn promote_queued_committee_to_current() {
			let mut promoted = QueuedCommittee::<T>::get();
			// The epoch it starts serving in: the one after its selection epoch, or the current
			// epoch when the rotation comes late.
			promoted.epoch = Self::caught_up_epoch(promoted.epoch + One::one());
			CurrentCommittee::<T>::put(promoted);
		}

		/// `epoch`, lifted to the current epoch if it is behind it (a late rotation), logging
		/// the catch-up.
		fn caught_up_epoch(epoch: T::ScEpochNumber) -> T::ScEpochNumber {
			let current_epoch = T::current_epoch_number();
			if epoch < current_epoch {
				warn!(
					"Late committee rotation: committee stamped for epoch {epoch} is applied in \
					 epoch {current_epoch}; skipped epochs are caught up in this single rotation"
				);
			}
			Self::caught_up_epoch_at(epoch, current_epoch)
		}

		fn caught_up_epoch_at(
			epoch: T::ScEpochNumber,
			current_epoch: T::ScEpochNumber,
		) -> T::ScEpochNumber {
			epoch.max(current_epoch)
		}

		/// Returns main chain scripts.
		pub fn get_main_chain_scripts() -> MainChainScripts {
			MainChainScriptsConfiguration::<T>::get()
		}
	}
}
