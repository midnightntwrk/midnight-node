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

/// One Cardano Reserve release, as the bridge mirrored it on Midnight with `DistributeReserve`.
///
/// The Reserve MIP's `ReserveReleaseObservationV1`, as the transaction stated it. The fields read
/// from the Reserve state are `None` when the transaction had no such state.
/// TODO: classify the release and recompute `release_delta_star` from the state before it.
///
/// Amounts are `u128` as the MIP's record has them; `u64` would hold any sum, since all NIGHT
/// is 2.4 × 10^16 STAR.
#[cfg(feature = "decentralization")]
#[derive(
	Clone, Debug, Decode, Encode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, PartialEq, Eq,
)]
pub struct ReserveReleaseObservation {
	/// The Cardano transaction that released it.
	pub cardano_transaction_id: sidechain_domain::McTxHash,
	/// The Reserve state UTXO it spent.
	pub reserve_input_reference: Option<sidechain_domain::UtxoId>,
	/// POSIX time in milliseconds at which the released interval starts.
	pub interval_start_ms: Option<u64>,
	/// NIGHT released, in STAR.
	pub release_delta_star: u128,
	/// NIGHT released by this and every earlier release, in STAR: `L` after it.
	pub cumulative_released_star: u128,
	/// NIGHT the release curve has not released after it, in STAR.
	pub curve_remaining_star: Option<u128>,
	/// The Cardano block that holds the transaction.
	pub cardano_block_hash: sidechain_domain::McBlockHash,
	/// Number of that Cardano block.
	pub cardano_block_number: u64,
	/// The Midnight block that applied it.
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
		BridgeTransferV1, ReserveRelease, SubminimalTransfersConfig, TransferRecipient,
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
	}

	/// Provides access to the minimum bridge transfer amount from the Midnight ledger.
	pub trait MinBridgeAmountProvider {
		/// Returns the minimum bridge transfer amount, in STARS, from the ledger parameters.
		fn get_c_to_m_bridge_min_amount() -> Result<u128, LedgerApiError>;
	}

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

	// NOTE: `block_reward_pool` and `reserve_pool` are the ledger's, and `L - S` is what their
	// balances already say (native rewards MIP, `unassigned_released`). Getters for them in the
	// ledger API would keep that data in one place, and let the runtime check this copy
	// against it instead of trusting it.

	/// Reserve releases, in the order they were applied, from 0.
	#[cfg(feature = "decentralization")]
	#[pallet::storage]
	pub type ReserveReleases<T: Config> =
		StorageMap<_, Twox64Concat, u32, ReserveReleaseObservation, OptionQuery>;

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

	/// Genesis configuration of the pallet.
	#[pallet::genesis_config]
	pub struct GenesisConfig<T: Config> {
		/// Initial subminimal transfers configuration.
		pub subminimal_transfers_config: SubminimalTransfersConfig,
		/// Mainchain transaction hashes to pre-approve at genesis.
		#[serde(default)]
		pub approved_txs: Vec<McTxHash>,
		#[allow(missing_docs)]
		pub _marker: PhantomData<T>,
	}

	impl<T: Config> Default for GenesisConfig<T> {
		fn default() -> Self {
			Self {
				subminimal_transfers_config: SubminimalTransfersConfig::default(),
				approved_txs: Vec::new(),
				_marker: Default::default(),
			}
		}
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			let GenesisConfig { subminimal_transfers_config, approved_txs, _marker } = self;
			SubminimalTransfersConfiguration::<T>::put(subminimal_transfers_config.clone());
			for hash in approved_txs {
				ApprovedMcTxHashes::<T>::insert(*hash, ());
			}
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
		// TODO: called by the settlement executor, which does not exist yet.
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
		pub fn reserve_releases(from: u32, max: u32) -> Vec<ReserveReleaseObservation> {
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

		fn handle_reserve_transfer(
			mc_tx_hash: McTxHash,
			amount: u64,
			#[cfg_attr(not(feature = "decentralization"), allow(unused_variables))]
			release: ReserveRelease,
		) -> Result<(), TransferHandlerError> {
			Self::execute_serialized_tx(
				LedgerApi::construct_distribute_reserve_system_tx(amount.into()),
				|midnight_tx_hash| Event::ReserveTransfer { mc_tx_hash, amount, midnight_tx_hash },
				&alloc::format!("'Reserve' transfer of {} from Cardano Tx: {}", amount, mc_tx_hash),
			)?;
			#[cfg(feature = "decentralization")]
			Self::record_reserve_release(mc_tx_hash, amount, release);
			Ok(())
		}

		/// Records a release `DistributeReserve` has applied.
		#[cfg(feature = "decentralization")]
		fn record_reserve_release(mc_tx_hash: McTxHash, amount: u64, release: ReserveRelease) {
			use frame_support::sp_runtime::traits::UniqueSaturatedInto;
			let cumulative = CumulativeReleased::<T>::mutate(|released| {
				*released = released.saturating_add(amount.into());
				*released
			});
			let index = ReserveReleaseCount::<T>::mutate(|count| {
				let index = *count;
				*count = count.saturating_add(1);
				index
			});
			ReserveReleases::<T>::insert(
				index,
				ReserveReleaseObservation {
					cardano_transaction_id: mc_tx_hash,
					reserve_input_reference: release.reserve_input,
					interval_start_ms: release.state_before.map(|s| s.next_interval_start_ms),
					release_delta_star: amount.into(),
					cumulative_released_star: cumulative,
					curve_remaining_star: release.state_after.map(|s| s.curve_remaining_star),
					cardano_block_hash: release.cardano_block_hash,
					cardano_block_number: release.cardano_block_number.into(),
					observed_at_midnight_block: frame_system::Pallet::<T>::block_number()
						.unique_saturated_into(),
				},
			);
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
