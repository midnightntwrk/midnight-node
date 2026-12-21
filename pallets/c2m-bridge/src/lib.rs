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

//! cNight Cardano-to-Midnight bridge transfer handling.
//!
//! This pallet implements the [`pallet_partner_chains_bridge::TransferHandler`] trait
//! with Midnight-specific logic.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
#[cfg(test)]
mod mock;
mod runtime_api;
#[cfg(test)]
mod tests;
pub mod weights;

use frame_support::pallet_prelude::*;
pub use pallet::*;
pub use runtime_api::*;
pub use weights::WeightInfo;

/// Maximum number of approved mainchain transaction hashes that can be added in a single batch.
pub const MAX_APPROVALS_PER_BATCH: u32 = 32;

/// Hash of a Midnight ledger transaction, returned by the system transaction executor.
pub type MidnightTxHash = [u8; 32];

/// One Cardano Reserve release, as the bridge mirrored it on Midnight with `DistributeReserve`:
/// the Reserve MIP's `ReserveReleaseObservationV1`, whose fields, order and SCALE encoding it
/// matches. It is stored and returned as [`VersionedReserveReleaseObservation`], which adds the
/// leading version tag.
///
/// The bridge mirrors a release only if the node classified it as one, by its Reserve input,
/// the forever NFT, the NIGHT asset, the continuing state and the ICS output, if it continues the
/// previous one, and if its amount is what the Reserve's schedule draws from the state before it
/// ([`ReleaseSchedule`]). Any other spend of the Reserve comes as an unexpected one, and halts
/// settlement.
#[cfg(feature = "decentralization")]
#[derive(
	Clone, Debug, Decode, Encode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, PartialEq, Eq,
)]
pub struct ReserveReleaseObservationV1 {
	/// The Cardano transaction that released it.
	pub cardano_transaction_id: sidechain_domain::McTxHash,
	/// POSIX time in milliseconds at which the released interval starts: the
	/// `next_interval_start_ms` of the Reserve state before the release.
	pub interval_start_ms: u64,
	/// NIGHT released, in STAR.
	pub release_delta_star: u128,
	/// NIGHT the Reserve has released by this release, in STAR, as its state after it says.
	pub cumulative_released_star: u128,
	/// NIGHT the release curve has left after it, in STAR, as its state after it says.
	pub curve_remaining_star: u128,
	/// The Cardano block that holds the transaction.
	pub cardano_block_hash: sidechain_domain::McBlockHash,
	/// Number of that Cardano block.
	pub cardano_block_number: u64,
	/// The Midnight block that applied it.
	pub observed_at_midnight_block: u64,
}

/// A Reserve release observation with its version tag, the leading byte of its encoding. A record
/// of an unknown version does not decode.
#[cfg(feature = "decentralization")]
#[derive(
	Clone, Debug, Decode, Encode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, PartialEq, Eq,
)]
pub enum VersionedReserveReleaseObservation {
	/// Version 1.
	#[codec(index = 1)]
	V1(ReserveReleaseObservationV1),
}

/// The Cardano Reserve's release schedule, the constants of its `reserve_logic_v2`
/// (`aiken.toml`): each release draws `min(c, ceil(c × release_factor_n / release_factor_d))`
/// of `c`, the curve left before it, and the next interval starts `release_interval_ms` later.
#[derive(
	Clone,
	Copy,
	Debug,
	Decode,
	Encode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
	PartialEq,
	Eq,
	frame_support::Serialize,
	frame_support::Deserialize,
)]
#[serde(crate = "frame_support::__private::serde")]
pub struct ReleaseSchedule {
	/// The fraction of the curve left that a release draws, numerator.
	pub release_factor_n: u128,
	/// Its denominator, above 0.
	pub release_factor_d: u128,
	/// The length of a release interval, in milliseconds.
	pub release_interval_ms: u64,
}

/// The schedule of every network but `local`: `R_a = 21/250` a year over six-hour intervals.
pub const DEFAULT_RELEASE_SCHEDULE: ReleaseSchedule = ReleaseSchedule {
	release_factor_n: 57_534_246_576,
	release_factor_d: 1_000_000_000_000_000,
	release_interval_ms: 21_600_000,
};

impl ReleaseSchedule {
	/// What a release draws from `curve_remaining`; `None` if the arithmetic overflows or the
	/// denominator is 0.
	pub fn release_delta(&self, curve_remaining: u128) -> Option<u128> {
		let ceiling = curve_remaining
			.checked_mul(self.release_factor_n)?
			.checked_add(self.release_factor_d.checked_sub(1)?)?
			.checked_div(self.release_factor_d)?;
		Some(ceiling.min(curve_remaining))
	}
}

/// A Reserve release the bridge did not mirror, because it failed a check or came after one that
/// did, or an unexpected spend of the Reserve.
/// It waits for governance to mirror or drop it, oldest first.
#[cfg(feature = "decentralization")]
#[derive(
	Clone, Debug, Decode, Encode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, PartialEq, Eq,
)]
pub struct UnmirroredRelease {
	/// The Cardano transaction that released it.
	pub cardano_transaction_id: sidechain_domain::McTxHash,
	/// NIGHT the transaction moved out of the Reserve, in STAR.
	pub amount: u64,
	/// The release as the transaction stated it.
	pub release: sp_partner_chains_bridge::ReserveRelease,
	/// Why it was not mirrored.
	pub fault: pallet_rewards::HaltReason,
	/// The Midnight block that received it.
	pub observed_at_midnight_block: u64,
}

/// Settlement of more NIGHT than has been released and not yet settled.
#[cfg(feature = "decentralization")]
#[derive(Debug, PartialEq, Eq)]
pub struct SettlementExceedsReleased;

#[derive(Debug, Decode, Encode, Default, TypeInfo, MaxEncodedLen, PartialEq, Eq)]
pub struct SubminimalTransfersState {
	count: u32,
	sum: u64,
}

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use super::*;
	use alloc::vec::Vec;
	use frame_system::pallet_prelude::*;
	use midnight_node_ledger::types::{
		active_ledger_bridge as LedgerApi, active_version::LedgerApiError,
	};
	use midnight_primitives::{BridgeRecipient, MidnightSystemTransactionBridgeExecutor};
	use pallet_partner_chains_bridge::TransferHandlerError;
	use sidechain_domain::McTxHash;
	use sp_core::hexdisplay::HexDisplay;
	use sp_partner_chains_bridge::{
		BridgeTransferV1, ReserveRelease, ReserveSpendKind, SubminimalTransfersConfig,
		TransferRecipient,
	};

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config {
		/// Provides access to the Midnight system transaction executor.
		type MidnightSystemTransactionExecutor: MidnightSystemTransactionBridgeExecutor;

		/// Provides access to the ledger's `c_to_m_bridge_min_amount` parameter.
		type MinBridgeAmountProvider: MinBridgeAmountProvider;

		/// Origin for governance extrinsic calls.
		type GovernanceOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Weight information for this pallet's extrinsics.
		type WeightInfo: crate::weights::WeightInfo;

		/// Halts native settlement on a Reserve release the bridge does not mirror.
		#[cfg(feature = "decentralization")]
		type SettlementHalt: pallet_rewards::SettlementHalt;
	}

	/// Provides access to the minimum bridge transfer amount from the Midnight ledger.
	pub trait MinBridgeAmountProvider {
		/// Returns the minimum bridge transfer amount, in STARS, from the ledger parameters.
		fn get_c_to_m_bridge_min_amount() -> Result<u128, LedgerApiError>;
	}

	/// Events emitted for each handled bridge transfer.
	///
	/// `midnight_tx_hash` is the hash of the Midnight system transaction the handler
	/// applied, not an identifier of the event. Equal system transactions hash equally:
	/// `UnlockToTreasury { amount }` and `DistributeReserve { amount }` carry nothing but the
	/// amount, so `InvalidTransfer`, `UnapprovedTransfer` and `SubminimalFlushTransfer` events
	/// with the same amount share a `midnight_tx_hash`, as do `ReserveTransfer` events with the
	/// same amount, within a block and across blocks.
	///
	/// An indexer that links a `midnight_tx_hash` to the event that produced it must key events
	/// by block and event index within the block, never by `midnight_tx_hash` alone.
	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// Emitted for each handled bridge transfer.
		UserTransfer {
			/// Main chain transaction hash for correlation of PC with MC.
			mc_tx_hash: McTxHash,
			/// Amount of tokens that were transferred.
			amount: u64,
			/// Beneficiary of the transfer.
			recipient: BridgeRecipient,
			/// Hash of the Midnight system transaction produced by the handler.
			midnight_tx_hash: MidnightTxHash,
		},
		ReserveTransfer {
			/// Main chain transaction hash for correlation of PC with MC.
			mc_tx_hash: McTxHash,
			/// Amount of tokens that were transferred.
			amount: u64,
			/// Hash of the Midnight system transaction produced by the handler.
			midnight_tx_hash: MidnightTxHash,
		},
		InvalidTransfer {
			/// Main chain transaction hash for correlation of PC with MC.
			mc_tx_hash: McTxHash,
			/// Amount of tokens that were transferred.
			amount: u64,
			/// Hash of the Midnight system transaction produced by the handler.
			midnight_tx_hash: MidnightTxHash,
		},
		UnapprovedTransfer {
			/// Main chain transaction hash for correlation of PC with MC.
			mc_tx_hash: McTxHash,
			/// Amount of tokens that were transferred.
			amount: u64,
			/// Beneficiary of the transfer.
			recipient: BridgeRecipient,
			/// Hash of the Midnight system transaction produced by the handler.
			midnight_tx_hash: MidnightTxHash,
		},
		/// A Reserve release was not mirrored, and native settlement halts.
		#[cfg(feature = "decentralization")]
		ReserveReleaseNotMirrored {
			/// Main chain transaction hash for correlation of PC with MC.
			mc_tx_hash: McTxHash,
			/// Amount of tokens the transaction released.
			amount: u64,
			/// Why it was not mirrored.
			fault: pallet_rewards::HaltReason,
		},
		/// Governance dropped the oldest release not mirrored: it is never mirrored.
		#[cfg(feature = "decentralization")]
		UnmirroredReleaseDropped {
			/// Main chain transaction hash for correlation of PC with MC.
			mc_tx_hash: McTxHash,
			/// Amount of tokens the transaction released.
			amount: u64,
		},
		SubminimalFlushTransfer {
			/// Amount of tokens that were transferred.
			amount: u64,
			/// Number of subminimal transfer that contributed to this flush.
			count: u32,
			/// Hash of the Midnight system transaction produced by the handler.
			midnight_tx_hash: MidnightTxHash,
		},
	}

	#[pallet::storage]
	pub type SubminimalTransfersConfiguration<T: Config> =
		StorageValue<_, SubminimalTransfersConfig, ValueQuery>;

	#[pallet::storage]
	pub type SubminimalTransfers<T: Config> = StorageValue<_, SubminimalTransfersState, ValueQuery>;

	/// Block-scoped counter used for deterministic nonce generation per transfer.
	/// Because on_finalize kill call, it doesn't cost any storage operations.
	#[pallet::storage]
	pub type TransferCounter<T: Config> = StorageValue<_, u32, ValueQuery>;

	/// Set of mainchain transaction hashes pre-approved by governance for crediting
	/// mNIGHT to the recipient. Modeled as a map-with-unit-value: presence of a key
	/// denotes membership; absence denotes non-membership.
	#[pallet::storage]
	pub type ApprovedMcTxHashes<T: Config> =
		StorageMap<_, Blake2_128Concat, McTxHash, (), OptionQuery>;

	// NOTE: `L - S` duplicates what the ledger's `block_reward_pool` and `reserve_pool` balances
	// say. The ledger API has no getters for them, so this copy is trusted, not checked.

	/// Reserve releases, in the order they were applied, from 0.
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type ReserveReleases<T: Config> =
		StorageMap<_, Twox64Concat, u32, VersionedReserveReleaseObservation, OptionQuery>;

	/// Number of [`ReserveReleases`].
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type ReserveReleaseCount<T: Config> = StorageValue<_, u32, ValueQuery>;

	/// `L`: NIGHT moved from `reserve_pool` to `block_reward_pool` by releases, in STAR. It
	/// trails Cardano's own total by releases not yet stable there.
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type CumulativeReleased<T: Config> = StorageValue<_, u128, ValueQuery>;

	/// `S`: NIGHT native settlement has paid out of `block_reward_pool`, in STAR. Never above
	/// [`CumulativeReleased`].
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type CumulativeSettled<T: Config> = StorageValue<_, u128, ValueQuery>;

	/// The Reserve state after the last release mirrored or dropped: what the next release's
	/// state before must be. `None` before the first.
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type LastReleaseState<T: Config> =
		StorageValue<_, sp_partner_chains_bridge::ReserveRewardState, OptionQuery>;

	/// The Cardano Reserve's release schedule, when genesis set one; otherwise
	/// [`DEFAULT_RELEASE_SCHEDULE`].
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type ReserveReleaseSchedule<T: Config> = StorageValue<_, ReleaseSchedule, OptionQuery>;

	/// Reserve releases not mirrored, by the order they came in.
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type UnmirroredReleases<T: Config> =
		StorageMap<_, Twox64Concat, u32, UnmirroredRelease, OptionQuery>;

	/// The oldest and the next free index of [`UnmirroredReleases`]; none waits when they are
	/// equal.
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type UnmirroredRange<T: Config> = StorageValue<_, (u32, u32), ValueQuery>;

	/// Genesis configuration of the pallet.
	#[pallet::genesis_config]
	pub struct GenesisConfig<T: Config> {
		/// Initial subminimal transfers configuration.
		pub subminimal_transfers_config: SubminimalTransfersConfig,
		/// Mainchain transaction hashes to pre-approve at genesis.
		#[serde(default)]
		pub approved_txs: Vec<McTxHash>,
		/// The Cardano Reserve's release schedule, when it is not
		/// [`DEFAULT_RELEASE_SCHEDULE`]. Read only with the `decentralization` feature.
		#[serde(default)]
		pub reserve_release_schedule: Option<ReleaseSchedule>,
		#[allow(missing_docs)]
		pub _marker: PhantomData<T>,
	}

	impl<T: Config> Default for GenesisConfig<T> {
		fn default() -> Self {
			Self {
				subminimal_transfers_config: SubminimalTransfersConfig::default(),
				approved_txs: Vec::new(),
				reserve_release_schedule: None,
				_marker: Default::default(),
			}
		}
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			let GenesisConfig {
				subminimal_transfers_config,
				approved_txs,
				reserve_release_schedule,
				_marker,
			} = self;
			SubminimalTransfersConfiguration::<T>::put(subminimal_transfers_config.clone());
			for hash in approved_txs {
				ApprovedMcTxHashes::<T>::insert(*hash, ());
			}
			#[cfg(feature = "decentralization")]
			if let Some(schedule) = reserve_release_schedule {
				assert!(schedule.release_factor_d > 0, "release_factor_d must not be 0");
				ReserveReleaseSchedule::<T>::put(schedule);
			}
			#[cfg(not(feature = "decentralization"))]
			let _ = reserve_release_schedule;
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		// TransferCounter is absent at both block boundaries, so this kill never reaches
		// the trie and needs no weight reserved for it in on_initialize.
		fn on_finalize(_n: BlockNumberFor<T>) {
			TransferCounter::<T>::kill();
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Update the subminimal transfers configuration.
		///
		/// Must be called via governance (e.g. `sudo` or council).
		#[pallet::call_index(0)]
		#[pallet::weight(<T as Config>::WeightInfo::set_subminimal_transfers_config())]
		pub fn set_subminimal_transfers_config(
			origin: OriginFor<T>,
			config: SubminimalTransfersConfig,
		) -> DispatchResult {
			T::GovernanceOrigin::ensure_origin(origin)?;
			SubminimalTransfersConfiguration::<T>::put(config);
			Ok(())
		}

		/// Add a batch of mainchain transaction hashes to the approval set.
		///
		/// Must be called via governance.
		#[pallet::call_index(1)]
		#[pallet::weight(<T as Config>::WeightInfo::add_approved_mc_tx_hashes(hashes.len() as u32))]
		pub fn add_approved_mc_tx_hashes(
			origin: OriginFor<T>,
			hashes: BoundedVec<McTxHash, ConstU32<MAX_APPROVALS_PER_BATCH>>,
		) -> DispatchResult {
			T::GovernanceOrigin::ensure_origin(origin)?;
			for hash in hashes {
				ApprovedMcTxHashes::<T>::insert(hash, ());
			}
			Ok(())
		}

		/// Mirrors the oldest Reserve release the bridge left unmirrored, as the incident
		/// reconciliation decided: applies its `DistributeReserve` and records it, whatever
		/// its fault, and takes its state after as the one the next release must continue. An
		/// unexpected spend of the Reserve is no release and can only be dropped.
		#[cfg(feature = "decentralization")]
		#[pallet::call_index(2)]
		#[pallet::weight(T::DbWeight::get().reads_writes(5, 6).saturating_add(Weight::from_parts(50_000_000, 0)))]
		pub fn mirror_unmirrored_release(origin: OriginFor<T>) -> DispatchResult {
			T::GovernanceOrigin::ensure_origin(origin)?;
			let unmirrored = Self::oldest_unmirrored().ok_or(Error::<T>::NoUnmirroredRelease)?;
			let UnmirroredRelease { cardano_transaction_id, amount, release, .. } = unmirrored;
			ensure!(release.kind == ReserveSpendKind::Release, Error::<T>::NotARelease);
			ensure!(
				release.state_before.is_some() && release.state_after.is_some(),
				Error::<T>::ReleaseWithoutState
			);
			Self::mirror(cardano_transaction_id, amount, release)
				.map_err(|_| Error::<T>::LedgerRejectedRelease)?;
			Self::pop_unmirrored();
			Ok(())
		}

		/// Drops the oldest Reserve release the bridge left unmirrored, as the incident
		/// reconciliation decided: it is never mirrored, and its NIGHT stays in
		/// `reserve_pool`. Its state after is the one the next release must continue.
		#[cfg(feature = "decentralization")]
		#[pallet::call_index(3)]
		#[pallet::weight(T::DbWeight::get().reads_writes(2, 3))]
		pub fn drop_unmirrored_release(origin: OriginFor<T>) -> DispatchResult {
			T::GovernanceOrigin::ensure_origin(origin)?;
			let unmirrored = Self::oldest_unmirrored().ok_or(Error::<T>::NoUnmirroredRelease)?;
			if let Some(after) = unmirrored.release.state_after {
				LastReleaseState::<T>::put(after);
			}
			Self::pop_unmirrored();
			Self::deposit_event(Event::UnmirroredReleaseDropped {
				mc_tx_hash: unmirrored.cardano_transaction_id,
				amount: unmirrored.amount,
			});
			Ok(())
		}
	}

	#[pallet::error]
	pub enum Error<T> {
		/// No Reserve release waits to be mirrored or dropped.
		NoUnmirroredRelease,
		/// The ledger refused the release's `DistributeReserve`.
		LedgerRejectedRelease,
		/// The release has no Reserve state before and after it to record: it can only be
		/// dropped.
		ReleaseWithoutState,
		/// An unexpected spend of the Reserve, not a release: it can only be dropped.
		NotARelease,
	}

	impl<T: Config> Pallet<T> {
		/// Returns the current subminimal transfers configuration.
		pub fn get_subminimal_transfers_config() -> SubminimalTransfersConfig {
			SubminimalTransfersConfiguration::<T>::get()
		}

		/// Returns the full set of mainchain transaction hashes pre-approved by governance.
		pub fn get_approved_mc_tx_hashes() -> Vec<McTxHash> {
			ApprovedMcTxHashes::<T>::iter_keys().collect()
		}

		/// Released NIGHT available to settle, in STAR: `L - S` (native rewards MIP,
		/// `unassigned_released`).
		#[cfg(feature = "decentralization")]
		pub fn unassigned_released() -> u128 {
			CumulativeReleased::<T>::get().saturating_sub(CumulativeSettled::<T>::get())
		}

		/// Records `amount` paid out of `block_reward_pool` by native settlement. Refused,
		/// changing nothing, when it is more than [`Self::unassigned_released`].
		#[cfg(feature = "decentralization")]
		pub fn note_settled(amount: u128) -> Result<(), SettlementExceedsReleased> {
			if amount > Self::unassigned_released() {
				return Err(SettlementExceedsReleased);
			}
			CumulativeSettled::<T>::mutate(|settled| *settled = settled.saturating_add(amount));
			Ok(())
		}

		/// Up to `max` releases, in the order they were applied, from the `from`th.
		#[cfg(feature = "decentralization")]
		pub fn reserve_releases(from: u32, max: u32) -> Vec<VersionedReserveReleaseObservation> {
			(from..ReserveReleaseCount::<T>::get())
				.take(max as usize)
				.filter_map(ReserveReleases::<T>::get)
				.collect()
		}

		/// Generate a deterministic unique nonce for a bridge transfer.
		///
		/// Uses the parent hash (unique per block) combined with an
		/// increasing counter (unique within a block) to guarantee uniqueness.
		fn generate_nonce() -> [u8; 32] {
			let counter = TransferCounter::<T>::get();
			TransferCounter::<T>::put(counter + 1);
			let parent_hash = frame_system::Pallet::<T>::parent_hash();
			let mut data = Vec::new();
			data.extend(b"midnight:bridge-transfer-nonce:");
			data.extend(parent_hash.as_ref());
			data.extend(&counter.to_le_bytes());
			sp_crypto_hashing::blake2_256(&data)
		}

		fn execute_serialized_tx<F>(
			result: Result<Vec<u8>, LedgerApiError>,
			make_event: F,
			description: &str,
		) -> Result<(), TransferHandlerError>
		where
			F: FnOnce([u8; 32]) -> Event<T>,
		{
			match result {
				Ok(serialized_tx) => {
					log::debug!("Serialized transaction for {}", description);
					match T::MidnightSystemTransactionExecutor::execute_system_transaction(
						serialized_tx,
					) {
						Ok(tx_hash) => {
							log::debug!("Executed system transaction for {}", description);
							let event = make_event(tx_hash);
							Self::deposit_event(event);
							Ok(())
						},
						Err(e) => {
							log::error!(
								"Failed to execute system transaction for {}: {e:?}",
								description
							);
							Err(TransferHandlerError::Retriable)
						},
					}
				},
				Err(e) => {
					log::error!("Failed to serialize transaction for {}: {e:?}", description);
					// Surely a bug, we will retry it until runtime code is fixed and able
					// to serialize tx
					Err(TransferHandlerError::Retriable)
				},
			}
		}

		fn handle_subminimal_transfer(
			transfer: BridgeTransferV1<BridgeRecipient>,
		) -> Result<(), TransferHandlerError> {
			let SubminimalTransfersState { count, sum } = SubminimalTransfers::<T>::get();
			let config = SubminimalTransfersConfiguration::<T>::get();

			// Safe, because all existing cNight fits in u64.
			let sum = sum.saturating_add(transfer.amount);
			let count = count.saturating_add(1);
			if sum > config.subminimal_transfers_flush_threshold {
				Self::execute_serialized_tx(
					LedgerApi::construct_unlock_to_treasury_system_tx(sum.into()),
					|midnight_tx_hash| Event::SubminimalFlushTransfer {
						amount: sum,
						count,
						midnight_tx_hash,
					},
					&alloc::format!("subminimal transfers flush of total {}", sum),
				)?;
				SubminimalTransfers::<T>::kill();
			} else {
				SubminimalTransfers::<T>::put(SubminimalTransfersState { count, sum });
			}
			Ok(())
		}

		fn handle_regular_transfer(
			transfer: BridgeTransferV1<BridgeRecipient>,
		) -> Result<(), TransferHandlerError> {
			let amount = transfer.amount;
			let mc_tx_hash = transfer.mc_tx_hash;
			match transfer.recipient {
				TransferRecipient::Invalid => Self::handle_invalid_transfer(mc_tx_hash, amount),
				TransferRecipient::Reserve { release } => {
					Self::handle_reserve_transfer(mc_tx_hash, amount, release)
				},
				TransferRecipient::Address { recipient } => {
					Self::handle_user_transfer(mc_tx_hash, amount, recipient)
				},
			}
		}

		fn handle_invalid_transfer(
			mc_tx_hash: McTxHash,
			amount: u64,
		) -> Result<(), TransferHandlerError> {
			Self::execute_serialized_tx(
				LedgerApi::construct_unlock_to_treasury_system_tx(amount.into()),
				|midnight_tx_hash| Event::InvalidTransfer { mc_tx_hash, amount, midnight_tx_hash },
				&alloc::format!("'Invalid' transfer of {} from Cardano Tx: {}", amount, mc_tx_hash),
			)
		}

		/// Moves a release's NIGHT to `block_reward_pool`. An unexpected spend of the Reserve is
		/// not a release: nothing moves, and it is only logged.
		#[cfg(not(feature = "decentralization"))]
		fn handle_reserve_transfer(
			mc_tx_hash: McTxHash,
			amount: u64,
			release: ReserveRelease,
		) -> Result<(), TransferHandlerError> {
			if release.kind == ReserveSpendKind::Unexpected {
				log::error!(
					"Unexpected spend of the Reserve in Cardano Tx {mc_tx_hash}, {amount} NIGHT \
					 out of it: not mirrored"
				);
				return Ok(());
			}
			Self::distribute_reserve(mc_tx_hash, amount)
		}

		/// Mirrors a release that continues the last one. One that does not, and every release
		/// after it until governance mirrors or drops it, is left unmirrored and halts
		/// settlement, but is still accepted so the bridge's other transfers go on.
		#[cfg(feature = "decentralization")]
		fn handle_reserve_transfer(
			mc_tx_hash: McTxHash,
			amount: u64,
			release: ReserveRelease,
		) -> Result<(), TransferHandlerError> {
			let fault = if release.kind == ReserveSpendKind::Unexpected {
				Some(pallet_rewards::HaltReason::UnexpectedReserveSpend)
			} else if Self::oldest_unmirrored().is_some() {
				Some(pallet_rewards::HaltReason::ReleaseAfterUnmirrored)
			} else {
				Self::release_fault(amount, &release)
			};
			let Some(fault) = fault else {
				return Self::mirror(mc_tx_hash, amount, release);
			};
			log::error!(
				"'Reserve' transfer of {amount} from Cardano Tx {mc_tx_hash} is not mirrored: \
				 {fault:?}"
			);
			UnmirroredRange::<T>::mutate(|(_, next)| {
				UnmirroredReleases::<T>::insert(
					*next,
					UnmirroredRelease {
						cardano_transaction_id: mc_tx_hash,
						amount,
						release,
						fault,
						observed_at_midnight_block: Self::block_number(),
					},
				);
				*next = next.saturating_add(1);
			});
			<T::SettlementHalt as pallet_rewards::SettlementHalt>::halt(fault, Some(mc_tx_hash));
			Self::deposit_event(Event::ReserveReleaseNotMirrored { mc_tx_hash, amount, fault });
			Ok(())
		}

		/// Why a release is not to be mirrored, if it is not: it must have the Reserve state
		/// before and after it, releases not paused, the state before the last one's state
		/// after (or, for the first, its cumulative release Midnight's `L`), the amount what
		/// the two states differ by, and that amount and the next interval what the schedule
		/// gives.
		#[cfg(feature = "decentralization")]
		fn release_fault(
			amount: u64,
			release: &ReserveRelease,
		) -> Option<pallet_rewards::HaltReason> {
			use pallet_rewards::HaltReason;
			let (Some(before), Some(after)) = (&release.state_before, &release.state_after) else {
				return Some(HaltReason::ReleaseWithoutState);
			};
			if before.paused || after.paused {
				return Some(HaltReason::ReleaseWhilePaused);
			}
			let continues = match LastReleaseState::<T>::get() {
				Some(last) => last == *before,
				None => before.cumulative_released_star == CumulativeReleased::<T>::get(),
			};
			if !continues {
				return Some(HaltReason::ReleaseNotContinuous);
			}
			let amount = u128::from(amount);
			let released =
				after.cumulative_released_star.checked_sub(before.cumulative_released_star);
			let drawn = before.curve_remaining_star.checked_sub(after.curve_remaining_star);
			if released != Some(amount)
				|| drawn != Some(amount)
				|| after.next_interval_start_ms <= before.next_interval_start_ms
			{
				return Some(HaltReason::ReleaseAmountMismatch);
			}
			let schedule = Self::release_schedule();
			let next_interval =
				before.next_interval_start_ms.checked_add(schedule.release_interval_ms);
			if before.curve_remaining_star == 0
				|| schedule.release_delta(before.curve_remaining_star) != Some(amount)
				|| next_interval != Some(after.next_interval_start_ms)
			{
				return Some(HaltReason::ReleaseNotScheduled);
			}
			None
		}

		/// The Cardano Reserve's release schedule.
		#[cfg(feature = "decentralization")]
		pub fn release_schedule() -> ReleaseSchedule {
			ReserveReleaseSchedule::<T>::get().unwrap_or(DEFAULT_RELEASE_SCHEDULE)
		}

		/// Applies a release's `DistributeReserve` and records it.
		#[cfg(feature = "decentralization")]
		/// Only for a release with the Reserve state before and after it, which every caller
		/// has checked: a release without them is never mirrored.
		fn mirror(
			mc_tx_hash: McTxHash,
			amount: u64,
			release: ReserveRelease,
		) -> Result<(), TransferHandlerError> {
			let (Some(before), Some(after)) = (&release.state_before, &release.state_after) else {
				return Err(TransferHandlerError::Retriable);
			};
			Self::distribute_reserve(mc_tx_hash, amount)?;
			CumulativeReleased::<T>::mutate(|released| {
				*released = released.saturating_add(amount.into())
			});
			let index = ReserveReleaseCount::<T>::mutate(|count| {
				let index = *count;
				*count = count.saturating_add(1);
				index
			});
			ReserveReleases::<T>::insert(
				index,
				VersionedReserveReleaseObservation::V1(ReserveReleaseObservationV1 {
					cardano_transaction_id: mc_tx_hash,
					interval_start_ms: before.next_interval_start_ms,
					release_delta_star: amount.into(),
					cumulative_released_star: after.cumulative_released_star,
					curve_remaining_star: after.curve_remaining_star,
					cardano_block_hash: release.cardano_block_hash,
					cardano_block_number: release.cardano_block_number.into(),
					observed_at_midnight_block: Self::block_number(),
				}),
			);
			LastReleaseState::<T>::put(after.clone());
			Ok(())
		}

		fn distribute_reserve(
			mc_tx_hash: McTxHash,
			amount: u64,
		) -> Result<(), TransferHandlerError> {
			Self::execute_serialized_tx(
				LedgerApi::construct_distribute_reserve_system_tx(amount.into()),
				|midnight_tx_hash| Event::ReserveTransfer { mc_tx_hash, amount, midnight_tx_hash },
				&alloc::format!("'Reserve' transfer of {} from Cardano Tx: {}", amount, mc_tx_hash),
			)
		}

		/// The oldest release not mirrored, if any.
		#[cfg(feature = "decentralization")]
		pub fn oldest_unmirrored() -> Option<UnmirroredRelease> {
			let (oldest, next) = UnmirroredRange::<T>::get();
			(oldest < next).then(|| UnmirroredReleases::<T>::get(oldest)).flatten()
		}

		/// Every release not mirrored, oldest first.
		#[cfg(feature = "decentralization")]
		pub fn unmirrored_releases() -> Vec<UnmirroredRelease> {
			let (oldest, next) = UnmirroredRange::<T>::get();
			(oldest..next).filter_map(UnmirroredReleases::<T>::get).collect()
		}

		#[cfg(feature = "decentralization")]
		fn pop_unmirrored() {
			UnmirroredRange::<T>::mutate(|(oldest, _)| {
				UnmirroredReleases::<T>::remove(*oldest);
				*oldest = oldest.saturating_add(1);
			});
		}

		#[cfg(feature = "decentralization")]
		fn block_number() -> u64 {
			use frame_support::sp_runtime::traits::UniqueSaturatedInto;
			frame_system::Pallet::<T>::block_number().unique_saturated_into()
		}

		fn handle_user_transfer(
			mc_tx_hash: McTxHash,
			amount: u64,
			recipient: BridgeRecipient,
		) -> Result<(), TransferHandlerError> {
			if !ApprovedMcTxHashes::<T>::contains_key(mc_tx_hash) {
				// Not pre-approved by governance — redirect funds to the Treasury.
				return Self::execute_serialized_tx(
					LedgerApi::construct_unlock_to_treasury_system_tx(amount.into()),
					|midnight_tx_hash| Event::UnapprovedTransfer {
						mc_tx_hash,
						amount,
						recipient: recipient.clone(),
						midnight_tx_hash,
					},
					&alloc::format!(
						"Unapproved 'User' transfer of {} NIGHT to {} from Cardano Tx: {}",
						amount,
						HexDisplay::from(&recipient.as_ref()),
						mc_tx_hash
					),
				);
			}

			let nonce = Self::generate_nonce();
			Self::execute_serialized_tx(
				LedgerApi::construct_distribute_night_cardano_bridge_system_tx(
					amount.into(),
					recipient.as_bytes(),
					nonce,
				),
				|midnight_tx_hash| Event::UserTransfer {
					mc_tx_hash,
					amount,
					recipient: recipient.clone(),
					midnight_tx_hash,
				},
				&alloc::format!(
					"'User' transfer of {} NIGHT to {} from Cardano Tx: {}",
					amount,
					HexDisplay::from(&recipient.as_ref()),
					mc_tx_hash
				),
			)?;
			// Approval is single-use, but it is only consumed once the transfer has actually been
			// applied to the ledger.
			ApprovedMcTxHashes::<T>::remove(mc_tx_hash);
			Ok(())
		}
	}

	impl<T: Config> pallet_partner_chains_bridge::TransferHandler<BridgeRecipient> for Pallet<T> {
		fn handle_incoming_transfer(
			transfer: BridgeTransferV1<BridgeRecipient>,
		) -> Result<(), TransferHandlerError> {
			// A 'Reserve' transfer is not paid out to any address, so the ledger's minimum
			// bridge amount does not apply to it and it is never subminimal.
			if let TransferRecipient::Reserve { release } = &transfer.recipient {
				return Self::handle_reserve_transfer(
					transfer.mc_tx_hash,
					transfer.amount,
					release.clone(),
				);
			}

			match T::MinBridgeAmountProvider::get_c_to_m_bridge_min_amount() {
				Ok(min_amount) => {
					if u128::from(transfer.amount) < min_amount {
						Self::handle_subminimal_transfer(transfer)
					} else {
						Self::handle_regular_transfer(transfer)
					}
				},
				Err(e) => {
					// If ledger read fails, then subminimal transfers functionality is bypassed.
					// Most likely, if ledger reads fail, the code will never succeed making a transaction.
					log::error!("Failed to read c_to_m_bridge_min_amount from ledger: {e:?}");
					Self::handle_regular_transfer(transfer)
				},
			}
		}
	}
}
