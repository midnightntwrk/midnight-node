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

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

/// Edit this file to define custom logic or remove it if it is not needed.
/// Learn more about FRAME and the core library of Substrate FRAME pallets:
/// <https://docs.substrate.io/reference/frame-pallets/>
// Re-export pallet items so that they can be accessed from the crate namespace.
pub use pallet::*;

pub mod migrations;

mod runtime_api;
pub use runtime_api::*;

pub use midnight_primitives::{
	LedgerMutFn, LedgerStateProvider, LedgerStateProviderMut, TransactionType, TransactionTypeV2,
};

pub use midnight_node_ledger::types::active_version::LedgerApiError;

#[cfg(any(test, feature = "test-utils"))]
pub mod mock;

#[cfg(test)]
mod tests;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use crate::alloc::string::ToString;
	use frame_support::dispatch::GetDispatchInfo;
	use frame_support::{ensure, pallet_prelude::*, sp_runtime::traits::UniqueSaturatedInto};
	use frame_system::pallet_prelude::*;
	use midnight_primitives::LedgerBlockContextProvider;
	use scale_info::prelude::{string::String, vec::Vec};
	use sidechain_domain::byte_string::BoundedString;

	use midnight_node_ledger::types::{
		self as LedgerTypes, GasCost, Tx as LedgerTx, UtxoInfo, active_ledger_bridge as LedgerApi,
		active_version::{
			BlockContext, DeserializationError, LedgerApiError, MalformedError, SerializationError,
			TransactionError,
		},
	};
	use sp_runtime::Weight;

	impl<T: Config> super::LedgerStateProvider for Pallet<T> {
		fn get_ledger_state_key() -> Vec<u8> {
			StateKey::<T>::get()
		}
	}

	impl<T: Config> super::LedgerStateProviderMut for Pallet<T> {
		#[allow(clippy::unwrap_in_result)] // generic error type E cannot be constructed here
		fn mut_ledger_state<F, E, R>(f: F) -> Result<R, E>
		where
			F: FnOnce(Vec<u8>) -> Result<(Vec<u8>, R), E>,
		{
			let state_key = StateKey::<T>::get();

			let (new_state_key, custom_result) = f(state_key)?;

			StateKey::<T>::put(new_state_key);

			Ok(custom_result)
		}
	}

	/// Ledger work a runtime runs at the end of each block, after every extrinsic and before
	/// the ledger's post-block update. Unlike `on_initialize`, it sees the block's own timestamp,
	/// the `tblock` the toolkit replays system transactions with: a system transaction applied
	/// before the timestamp inherent records the parent's time, in replay protection for one.
	pub trait BeforePostBlockUpdate {
		fn before_post_block_update();
	}

	impl BeforePostBlockUpdate for () {
		fn before_post_block_update() {}
	}

	impl<T: Config> LedgerBlockContextProvider for Pallet<T> {
		fn get_block_context() -> BlockContext {
			let parent_hash = <frame_system::Pallet<T>>::parent_hash();
			let now_ms = <pallet_timestamp::Pallet<T>>::get();

			let now_s = now_ms / <T as pallet_timestamp::Config>::Moment::from(1_000u32);
			let drift_s = 30; // (from private const MAX_TIMESTAMP_DRIFT_MILLIS in substrate/frame/timestamp/src/lib.rs)

			let last_block_time = ParentTimestamp::<T>::get();

			BlockContext {
				tblock: now_s.unique_saturated_into(),
				tblock_err: drift_s as u32,
				parent_block_hash: parent_hash.as_ref().to_vec(),
				last_block_time,
			}
		}
	}

	// v3: ledger v9 -> v10 state translation (see `migrations::v3`). A ledger-9 runtime is
	// at on-chain version 2; a fresh ledger-10 genesis starts at version 3.
	const STORAGE_VERSION: StorageVersion = StorageVersion::new(3);

	// Manually add ~1% of block weight
	pub const EXTRA_WEIGHT_TX_SIZE: Weight = Weight::from_parts(20_000_000_000, 0);

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::genesis_config]
	#[derive(frame_support::DefaultNoBound)]
	pub struct GenesisConfig<T: Config> {
		pub network_id: String,
		pub genesis_state_key: Vec<u8>,
		#[serde(skip)]
		pub _config: PhantomData<T>,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			Pallet::<T>::initialize_state(&self.network_id, &self.genesis_state_key);
		}
	}

	/// Configure the pallet by specifying the parameters and types on which it depends.
	#[pallet::config]
	pub trait Config: frame_system::Config + pallet_timestamp::Config {
		/// Block reward getter.
		type BlockReward: Get<(u128, Option<LedgerTypes::Hash>)>;

		#[pallet::constant]
		type SlotDuration: Get<<Self as pallet_timestamp::Config>::Moment>;

		/// Maximum number of operations and identifiers (each, independently) that
		/// `get_decoded_transaction` will materialize from a transaction.
		#[pallet::constant]
		type MaxDecodedTxItems: Get<u32>;

		/// Runtime work that changes the ledger at the end of the block, before its post-block
		/// update.
		type BeforePostBlockUpdate: BeforePostBlockUpdate;
	}

	// The pallet's runtime storage items.
	// https://docs.substrate.io/main-docs/build/runtime-storage/

	/// Maximum length for the serialized ledger state key.
	///
	/// Derivation (from midnight-ledger):
	/// - Tag prefix: "midnight:storage-key(ledger-state[vXX]):" = ~40 bytes
	/// - GLOBAL_TAG "midnight:" (9) + "storage-key(" (12) + "ledger-state[vXX]" (17) + "):" (2)
	/// - ArenaKey discriminant: 1 byte
	/// - DirectChildNode max size: SMALL_OBJECT_LIMIT = 1024 bytes
	///
	/// Theoretical maximum: 40 + 1 + 1024 = 1065 bytes
	pub type StateKeyLength = ConstU32<1065>;
	/// Lower bound on DAG nodes per operation; the latest ledger module's
	/// `byte_limited_payload_cannot_declare_unbounded_work` asserts it.
	pub const NODES_PER_OPERATION: u32 = 4;
	type MaxNetworkIdLength = ConstU32<64>;
	// Tagged arena key of the ledger's `Ledger` wrapper, whose `block_fullness` is zero at the end
	// of every block; external consumers such as the indexer reproduce it from the ledger state.
	// A plain comment keeps this note out of the runtime metadata.
	#[pallet::storage]
	#[pallet::getter(fn state_key)]
	/// It is safe to keep the state key unbounded as its size can not be influenced by external users.
	/// We might want still to verify the bounded length for genesis build due it may be not set by a ledger.
	/// Handling of the case that state key will go out of boundaries during runtime operation is unrecoverable.
	#[pallet::unbounded]
	pub type StateKey<T> = StorageValue<_, Vec<u8>, ValueQuery>;

	#[pallet::type_value]
	pub fn DefaultParentTimestamp() -> u64 {
		0
	}

	#[pallet::storage]
	pub type ParentTimestamp<T> = StorageValue<_, u64, ValueQuery, DefaultParentTimestamp>;

	#[pallet::storage]
	pub type NetworkId<T> = StorageValue<_, BoundedString<MaxNetworkIdLength>, ValueQuery>;

	#[pallet::type_value]
	pub fn DefaultWeight() -> Weight {
		EXTRA_WEIGHT_TX_SIZE
	}

	#[pallet::type_value]
	pub fn DefaultMaxSkippedSlots() -> u8 {
		1
	}

	#[pallet::storage]
	#[pallet::getter(fn configurable_transaction_size_weight)]
	pub type ConfigurableTransactionSizeWeight<T> =
		StorageValue<_, Weight, ValueQuery, DefaultWeight>;

	#[pallet::storage]
	pub type ConfigurableOnInitializeWeight<T> = StorageValue<_, Weight, ValueQuery, DefaultWeight>;

	#[pallet::storage]
	pub type ConfigurableOnRuntimeUpgradeWeight<T> =
		StorageValue<_, Weight, ValueQuery, DefaultWeight>;

	#[pallet::storage]
	pub type MaxSkippedSlots<T> = StorageValue<_, u8, ValueQuery, DefaultMaxSkippedSlots>;

	/// 4x the largest real transaction (2,023 nodes, mainnet), and above what compactc
	/// already generates for state-heavy calls (6,287).
	#[pallet::type_value]
	pub fn DefaultMaxTransactionNodes() -> u32 {
		8192
	}

	/// Maximum number of DAG nodes a transaction may declare before the ledger will
	/// deserialize it at all.
	#[pallet::storage]
	pub type MaxTransactionNodes<T> = StorageValue<_, u32, ValueQuery, DefaultMaxTransactionNodes>;

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct TxAppliedDetails {
		pub tx_hash: LedgerTypes::Hash,
	}

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct MaintainDetails {
		pub tx_hash: LedgerTypes::Hash,
		pub contract_address: Vec<u8>,
	}

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct DeploymentDetails {
		pub tx_hash: LedgerTypes::Hash,
		pub contract_address: Vec<u8>,
	}

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct CallDetails {
		pub tx_hash: LedgerTypes::Hash,
		pub contract_address: Vec<u8>,
	}

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct ClaimRewardsDetails {
		pub tx_hash: LedgerTypes::Hash,
		pub value: u128,
	}

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct PayoutDetails {
		pub amount: u128,
		pub receiver: Vec<u8>,
	}

	#[derive(Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
	pub struct UnshieldedTokensDetails {
		pub spent: Vec<UtxoInfo>,
		pub created: Vec<UtxoInfo>,
	}

	// grcov-excl-start
	// Pallets use events to inform users when important changes are made.
	// https://docs.substrate.io/main-docs/build/events-errors/
	#[pallet::event]
	#[pallet::generate_deposit(pub (super) fn deposit_event)]
	pub enum Event {
		/// A contract was called.
		ContractCall(CallDetails),
		/// A contract has been deployed.
		ContractDeploy(DeploymentDetails),
		/// A transaction has been applied (both the guaranteed and conditional part).
		TxApplied(TxAppliedDetails),
		/// Contract ownership changes to enable snark upgrades
		ContractMaintain(MaintainDetails),
		/// New payout minted.
		PayoutMinted(PayoutDetails),
		/// Payout was claimed.
		ClaimRewards(ClaimRewardsDetails),
		/// Unshielded Tokens Trasfers
		UnshieldedTokens(UnshieldedTokensDetails),
		/// Partial Success.
		TxPartialSuccess(TxAppliedDetails),
	}

	// Errors inform users that something went wrong.
	#[pallet::error]
	pub enum Error<T> {
		#[codec(index = 0)]
		NewStateOutOfBounds,
		#[codec(index = 1)]
		Deserialization(DeserializationError),
		#[codec(index = 2)]
		Serialization(SerializationError),
		#[codec(index = 3)]
		Transaction(TransactionError),
		#[codec(index = 4)]
		LedgerCacheError,
		#[codec(index = 5)]
		NoLedgerState,
		#[codec(index = 6)]
		LedgerStateScaleDecodingError,
		#[codec(index = 7)]
		ContractCallCostError,
		#[codec(index = 8)]
		BlockLimitExceededError,
		#[codec(index = 9)]
		FeeCalculationError,
		#[codec(index = 10)]
		HostApiError,
		#[codec(index = 11)]
		NetworkIdNotString,
		#[codec(index = 12)]
		GetTransactionContextError,
		#[codec(index = 13)]
		ContractNotPresent,
		#[codec(index = 14)]
		BeneficiaryNotFound,
		/// The node cap would admit more operations than `MaxDecodedTxItems`, so the item
		/// cap would refuse transactions blocks can carry.
		#[codec(index = 15)]
		MaxTransactionNodesExceedsItemCap,
	}
	// grcov-excl-stop

	impl<T: Config> From<LedgerApiError> for Error<T> {
		fn from(value: LedgerApiError) -> Self {
			match value {
				LedgerApiError::Deserialization(error) => Error::<T>::Deserialization(error),
				LedgerApiError::Serialization(error) => Error::<T>::Serialization(error),
				LedgerApiError::Transaction(error) => Error::<T>::Transaction(error),
				LedgerApiError::LedgerCacheError => Error::<T>::LedgerCacheError,
				LedgerApiError::NoLedgerState => Error::<T>::NoLedgerState,
				LedgerApiError::LedgerStateScaleDecodingError => {
					Error::<T>::LedgerStateScaleDecodingError
				},
				LedgerApiError::ContractCallCostError => Error::<T>::ContractCallCostError,
				LedgerApiError::BlockLimitExceededError => Error::<T>::BlockLimitExceededError,
				LedgerApiError::FeeCalculationError => Error::<T>::FeeCalculationError,
				LedgerApiError::HostApiError => Error::<T>::HostApiError,
				LedgerApiError::GetTransactionContextError => {
					Error::<T>::GetTransactionContextError
				},
				LedgerApiError::ContractNotPresent => Error::<T>::ContractNotPresent,
				LedgerApiError::BeneficiaryNotFound => Error::<T>::BeneficiaryNotFound,
			}
		}
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn on_initialize(_block: BlockNumberFor<T>) -> Weight {
			// Ensure ledger storage is initialized for current runtime version.
			let reinitialized = LedgerApi::ensure_storage_initialized();
			if reinitialized {
				log::info!("Ledger storage (re)initialized");
			}

			// Get the Timestamp
			// Timestamp inherent hasn't been executed yet, so this will == parent block's timestamp
			let parent_ms = <pallet_timestamp::Pallet<T>>::get();
			let parent_s = parent_ms / <T as pallet_timestamp::Config>::Moment::from(1_000u32);
			let parent_s = parent_s.unique_saturated_into();
			ParentTimestamp::<T>::set(parent_s);

			ConfigurableOnInitializeWeight::<T>::get()
		}

		fn on_finalize(_block: BlockNumberFor<T>) {
			T::BeforePostBlockUpdate::before_post_block_update();

			// Post Block Ledger Update
			let state_key = StateKey::<T>::get();
			let block_context = Self::get_block_context();

			let state_root = LedgerApi::apply_post_block_update(&state_key, block_context.clone())
				.expect("FATAL: Apply post block update failed");

			StateKey::<T>::put(state_root);

			// Flush ledger storage changes to disk
			LedgerApi::flush_storage();
		}

		fn on_runtime_upgrade() -> Weight {
			// Ensure ledger storage is initialized for current runtime version.
			// Storage initialization is also handled in on_initialize for rollback-safety.
			let reinitialized = LedgerApi::ensure_storage_initialized();
			if reinitialized {
				log::info!("Ledger storage (re)initialized");
			}

			ConfigurableOnRuntimeUpgradeWeight::<T>::get()
		}
	}

	// Dispatchable functions allows users to interact with the pallet and invoke state changes.
	// These functions materialize as "extrinsics", which are often compared to transactions.
	// Dispatchable functions must be annotated with a weight and must return a DispatchResult.
	//todo example of custom transaction type (extrinsic) transaction has to be signed to call it
	#[pallet::call]
	impl<T: Config> Pallet<T> {
		#[pallet::call_index(0)]
		#[pallet::weight(Pallet::<T>::get_tx_weight(midnight_tx))]
		pub fn send_mn_transaction(_origin: OriginFor<T>, midnight_tx: Vec<u8>) -> DispatchResult {
			let state_key = StateKey::<T>::get();
			let block_context = Self::get_block_context();
			let runtime_version = <frame_system::Pallet<T>>::runtime_version().spec_version;

			let result = LedgerApi::apply_transaction(
				&state_key,
				&midnight_tx,
				block_context,
				runtime_version,
			)
			.map_err(Error::<T>::from)?;

			let new_state_key = result.state_root;
			StateKey::<T>::put(new_state_key);

			let tx_hash = result.tx_hash;
			for address in result.call_addresses {
				let call_event =
					Event::ContractCall(CallDetails { tx_hash, contract_address: address });
				Self::deposit_event(call_event);
			}

			for address in result.deploy_addresses {
				let deploy_event =
					Event::ContractDeploy(DeploymentDetails { tx_hash, contract_address: address });
				Self::deposit_event(deploy_event);
			}

			for address in result.maintain_addresses {
				let maintain_event =
					Event::ContractMaintain(MaintainDetails { tx_hash, contract_address: address });
				Self::deposit_event(maintain_event);
			}

			for value in result.claim_rewards {
				let claim_event = Event::ClaimRewards(ClaimRewardsDetails { tx_hash, value });
				Self::deposit_event(claim_event);
			}

			if !result.unshielded_utxos_created.is_empty()
				|| !result.unshielded_utxos_spent.is_empty()
			{
				Self::deposit_event(Event::UnshieldedTokens(UnshieldedTokensDetails {
					spent: result.unshielded_utxos_spent,
					created: result.unshielded_utxos_created,
				}));
			}

			if result.all_applied {
				Self::deposit_event(Event::TxApplied(TxAppliedDetails { tx_hash }));
			} else {
				Self::deposit_event(Event::TxPartialSuccess(TxAppliedDetails { tx_hash }));
			}

			Ok(())
		}

		#[pallet::call_index(1)]
		#[pallet::weight((T::DbWeight::get().writes(1), DispatchClass::Operational))]
		// A system transaction for configuring contract call weights
		pub fn set_tx_size_weight(origin: OriginFor<T>, new_weight: Weight) -> DispatchResult {
			ensure_root(origin)?;
			ConfigurableTransactionSizeWeight::<T>::set(new_weight);
			Ok(())
		}

		#[pallet::call_index(2)]
		#[pallet::weight((T::DbWeight::get().writes(1), DispatchClass::Operational))]
		pub fn set_max_transaction_nodes(origin: OriginFor<T>, nodes: u32) -> DispatchResult {
			ensure_root(origin)?;
			ensure!(
				nodes / NODES_PER_OPERATION < T::MaxDecodedTxItems::get(),
				Error::<T>::MaxTransactionNodesExceedsItemCap
			);
			MaxTransactionNodes::<T>::put(nodes);
			Ok(())
		}
	}

	#[pallet::validate_unsigned]
	#[allow(deprecated)]
	impl<T: Config> ValidateUnsigned for Pallet<T> {
		type Call = Call<T>;
		fn validate_unsigned(_source: TransactionSource, call: &Self::Call) -> TransactionValidity {
			let mut block_context = Self::get_block_context();
			let slot_duration: u64 = T::SlotDuration::get().unique_saturated_into();
			let slot_duration_secs = slot_duration.saturating_div(1000);

			// Simulate the expected next block time during validation.
			// This is needed to avoid potential `OutOfDustValidityWindow` tx validation errors where `ctime > tblock`.
			// During transaction pool validation, the stored Timestamp still corresponds to the last produced block.
			// Validity is increased by `slot_duration_secs * MaxSkippedSlots` to prevent the node
			// from rejecting potentially valid transactions if an AURA block production slots are skipped.
			let skipped_slots_margin =
				slot_duration_secs.saturating_mul(MaxSkippedSlots::<T>::get() as u64);
			block_context.tblock = block_context
				.tblock
				.saturating_add(slot_duration_secs)
				.saturating_add(skipped_slots_margin);

			Self::validate_unsigned(call, block_context)
		}

		fn pre_dispatch(call: &Self::Call) -> Result<(), TransactionValidityError> {
			let Call::send_mn_transaction { midnight_tx } = call else {
				return Err(Self::invalid_transaction(Default::default()));
			};

			// Substrate's Bare extrinsic path runs pallet pre_dispatch before the
			// CheckWeight extension, so we pre-check here to avoid expensive ledger
			// validation for txs that won't fit in the block.
			Self::check_weight(call)?;

			let block_context = Self::get_block_context();
			let state_key = StateKey::<T>::get();
			let runtime_version = <frame_system::Pallet<T>>::runtime_version().spec_version;

			Self::ensure_declared_nodes_within_limit(midnight_tx)
				.map_err(|e| Self::invalid_transaction(e.into()))?;

			LedgerApi::validate_guaranteed_execution(
				&state_key,
				midnight_tx,
				block_context,
				runtime_version,
			)
			.map_err(|e| Self::invalid_transaction(e.into()))?;
			Ok(())
		}
	}

	// grcov-excl-start
	impl<T: Config> Pallet<T> {
		pub fn initialize_state(network_id: &str, state_key: &[u8]) {
			//todo add checks
			// It is correct to call expect for genesis initialization
			let genesis_state_key: BoundedVec<u8, StateKeyLength> =
				state_key.to_vec().try_into().expect("Genesis state key size out of boundaries");
			StateKey::<T>::put(genesis_state_key);

			// It is correct to call expect for genesis initialization
			let network_id = BoundedString::<MaxNetworkIdLength>::try_from(network_id)
				.expect("Network Id size out of boundaries");
			NetworkId::<T>::put(network_id);
		}

		pub fn get_contract_state(contract_address: &[u8]) -> Result<Vec<u8>, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_contract_state(&state_key, contract_address)
		}

		/// Refuse a payload declaring more structure than any real transaction has, before
		/// the ledger deserializes it. Reachable with arbitrary bytes over the runtime API
		/// and, via `validate_unsigned`, once per submitted extrinsic ahead of any fee.
		fn ensure_declared_nodes_within_limit(tx: &[u8]) -> Result<(), LedgerApiError> {
			match LedgerTypes::declared_node_count(tx) {
				Ok(nodes) if nodes > MaxTransactionNodes::<T>::get() => {
					Err(LedgerApiError::Transaction(TransactionError::Malformed(
						MalformedError::TransactionTooLarge,
					)))
				},
				Err(e) => match e {
					LedgerTypes::NodeCountError::TagNotFound => {
						Err(LedgerApiError::Deserialization(DeserializationError::Transaction))
					},
					LedgerTypes::NodeCountError::CountDecodeFailed => {
						Err(LedgerApiError::Deserialization(DeserializationError::Transaction))
					},
				},
				_ => Ok(()),
			}
		}

		pub fn get_decoded_transaction(
			midnight_transaction: &[u8],
		) -> Result<LedgerTx, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			Self::ensure_declared_nodes_within_limit(midnight_transaction)?;
			LedgerApi::get_decoded_transaction(
				&state_key,
				midnight_transaction,
				T::MaxDecodedTxItems::get(),
			)
		}

		pub fn get_ledger_version() -> Vec<u8> {
			LedgerApi::get_version()
		}

		// grcov-excl-start
		pub fn get_network_id() -> String {
			NetworkId::<T>::get().to_string()
		}

		pub fn get_zswap_chain_state(contract_address: &[u8]) -> Result<Vec<u8>, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_zswap_chain_state(&state_key, contract_address)
		}
		// grcov-excl-stop

		/// Early block weight check to avoid expensive ledger validation for
		/// transactions that won't fit. It is slightly more relaxed than
		/// `frame_system::extensions::check_weight::calculate_consumed_weight`.
		/// Assumes that Dispatch class has both max_total and reserved limits set.
		/// Assumes that `frame_system::extensions::check_weight::calculate_consumed_weight` is
		/// called later
		fn check_weight(call: &Call<T>) -> Result<(), TransactionValidityError> {
			let info = call.get_dispatch_info();
			let maximum_weight = T::BlockWeights::get();
			let mut all_weight = <frame_system::Pallet<T>>::block_weight();

			let limit_per_class = maximum_weight.get(info.class);
			let extrinsic_weight =
				info.total_weight().saturating_add(limit_per_class.base_extrinsic);

			let (max_total_limit, reserved_limit) =
				match (limit_per_class.max_total, limit_per_class.reserved) {
					(Some(max_total), Some(reserved)) => (max_total, reserved),
					_ => return Ok(()),
				};

			all_weight
				.checked_accrue(extrinsic_weight, info.class)
				.map_err(|_| InvalidTransaction::ExhaustsResources)?;

			let per_class = *all_weight.get(info.class);
			let class_limit_hit = per_class.any_gt(max_total_limit);
			let block_limit_hit = all_weight.total().any_gt(maximum_weight.max_block)
				&& per_class.any_gt(reserved_limit);

			ensure!(!class_limit_hit && !block_limit_hit, InvalidTransaction::ExhaustsResources);
			Ok(())
		}

		//todo annotate with exclude for non test runs
		fn invalid_transaction(error_code: u8) -> TransactionValidityError {
			TransactionValidityError::Invalid(InvalidTransaction::Custom(error_code))
		}

		fn validate_unsigned(call: &Call<T>, block_context: BlockContext) -> TransactionValidity {
			if let Call::send_mn_transaction { midnight_tx } = call {
				let state_key = StateKey::<T>::get();
				let runtime_version = <frame_system::Pallet<T>>::runtime_version().spec_version;
				let max_weight = T::BlockWeights::get().max_block.ref_time();

				Self::ensure_declared_nodes_within_limit(midnight_tx)
					.map_err(|e| Self::invalid_transaction(e.into()))?;

				let tx_hash = LedgerApi::validate_transaction(
					&state_key,
					midnight_tx,
					block_context,
					runtime_version,
					max_weight,
				)
				.map_err(|e| Self::invalid_transaction(e.into()))?;

				ValidTransaction::with_tag_prefix("Midnight")
					// Transactions can live in the pool for max 600 blocks before they must be revalidated
					.longevity(600)
					.and_provides(tx_hash)
					.build()
			} else {
				// grcov-excl-start
				Err(Self::invalid_transaction(Default::default()))
				// grcov-excl-stop
			}
		}

		pub fn get_unclaimed_amount(beneficiary: &[u8]) -> Result<u128, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_unclaimed_amount(&state_key, beneficiary)
		}

		pub fn get_ledger_parameters() -> Result<Vec<u8>, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_ledger_parameters(&state_key)
		}

		pub fn get_c_to_m_bridge_min_amount() -> Result<u128, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_c_to_m_bridge_min_amount(&state_key)
		}

		pub fn get_transaction_cost(tx: &[u8]) -> Result<GasCost, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			let block_context = Self::get_block_context();
			let weights = T::BlockWeights::get();
			let max_weight = weights
				.get(frame_support::dispatch::DispatchClass::Normal)
				.max_total
				.unwrap_or(weights.max_block)
				.ref_time();
			Self::ensure_declared_nodes_within_limit(tx)?;
			LedgerApi::get_transaction_cost(&state_key, tx, block_context, max_weight)
		}

		pub fn get_zswap_state_root() -> Result<Vec<u8>, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_zswap_state_root(&state_key)
		}

		pub fn get_ledger_state_root() -> Result<Vec<u8>, LedgerApiError> {
			let state_key = StateKey::<T>::get();
			LedgerApi::get_ledger_state_root(&state_key)
		}

		// Helper for the weight macro
		pub fn get_tx_weight(tx: &[u8]) -> Weight {
			Self::get_transaction_cost(tx)
				.map(|gas_cost| Weight::from_parts(gas_cost, 0))
				.unwrap_or(crate::EXTRA_WEIGHT_TX_SIZE)
				+ ConfigurableTransactionSizeWeight::<T>::get()
		}
	}
}
