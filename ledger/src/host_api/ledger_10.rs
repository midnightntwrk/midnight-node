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

#[cfg(feature = "std")]
use crate::ledger_10::Bridge;
use crate::{
	boundary::types::{
		GasCost, Hash, SystemTransactionAppliedStateRoot, TransactionAppliedStateRoot, Tx,
	},
	ledger_10::{BlockContext, types::LedgerApiError},
};
use alloc::vec::Vec;
use sp_runtime_interface::pass_by::{
	AllocateAndReturnByCodec, AllocateAndReturnFatPointer, PassFatPointerAndDecode,
	PassFatPointerAndRead,
};
use sp_runtime_interface::runtime_interface;

#[cfg(feature = "std")]
use {
	crate::ephemeral::{EphemeralDb, ensure_storage, is_onchain},
	crate::host_api::migration_9_to_10,
	midnight_primitives_ledger::{LedgerStorageDb, LedgerStorageExt},
	sp_externalities::{Externalities, ExternalitiesExt},
};

#[cfg(feature = "std")]
type Signature = crate::ledger_10::TransactionSignature;

// `Bridge<S, D>` instantiates `default_storage::<D>()` lookups against
// `Storage<D>`'s TypeId. The two storage modes register storages with different
// `D`s — separate uses the default ParityDb (column offset 0); unified uses
// ParityDb with column offset = NUM_COLUMNS_POLKADOT, sharing one parity-db
// instance with substrate state. Each host call therefore reads
// `LedgerStorageExt` and dispatches to the matching `D`.
#[cfg(feature = "std")]
type DbSeparate = crate::ledger_10::ledger_storage_local::db::ParityDb;
#[cfg(feature = "std")]
type DbUnified = crate::ledger_10::ledger_storage_local::db::ParityDb<
	storage_sha2::Sha256,
	crate::ledger_10::ledger_storage_local::db::paritydb::OwnedDb,
	{ LedgerStorageExt::COLUMN_OFFSET },
>;

#[cfg(feature = "std")]
fn is_unified(mut ext: &mut dyn Externalities) -> bool {
	matches!(
		ext.extension::<LedgerStorageExt>().map(|e| &e.0.db),
		Some(LedgerStorageDb::UnifiedDb(_)),
	)
}

/// Whether a test chose [`crate::suite_storage::SuiteDb`] with
/// [`crate::suite_storage::SuiteStorageExt`].
#[cfg(feature = "std")]
fn is_suite(mut _ext: &mut dyn Externalities) -> bool {
	#[cfg(feature = "suite-storage")]
	return _ext.extension::<crate::suite_storage::SuiteStorageExt>().is_some();
	#[cfg(not(feature = "suite-storage"))]
	false
}

/// Evaluate `$body` with `$db` naming the ledger storage's `DB` type for this call.
#[cfg(feature = "std")]
macro_rules! with_db {
	($ext:expr, $db:ident => $body:expr) => {
		match (is_suite($ext), is_unified($ext)) {
			#[cfg(feature = "suite-storage")]
			(true, _) => {
				type $db = crate::suite_storage::SuiteDb;
				$body
			},
			(_, true) => {
				type $db = DbUnified;
				$body
			},
			(_, false) => {
				type $db = DbSeparate;
				$body
			},
		}
	};
}

/// Call `Bridge::$call` instantiated for this call's storage mode, over the shared ledger
/// storage, or over the ephemeral one when `$ephemeral` (see [`crate::ephemeral`]).
#[cfg(feature = "std")]
macro_rules! with_bridge {
	($bridge:ident<$sig:ty>, $ext:expr, $ephemeral:expr, $call:ident($($arg:expr),* $(,)?)) => {
		with_db!($ext, Db => if $ephemeral {
			ensure_storage::<Db>($ext);
			$bridge::<$sig, EphemeralDb<Db>>::$call($($arg),*)
		} else {
			$bridge::<$sig, Db>::$call($($arg),*)
		})
	};
}

/// Shared body of every `apply_transaction` host-function version.
#[cfg(feature = "std")]
fn apply_transaction_inner(
	ext: &mut dyn Externalities,
	state_key: &[u8],
	tx: &[u8],
	block_context: BlockContext,
	runtime_version: u32,
	filter_only_failed_segments: bool,
	net_intra_tx_utxos: bool,
) -> Result<TransactionAppliedStateRoot, LedgerApiError> {
	with_bridge!(
		Bridge<Signature>,
		ext,
		!is_onchain(ext),
		apply_transaction(
			ext,
			state_key,
			tx,
			block_context,
			filter_only_failed_segments,
			net_intra_tx_utxos,
			runtime_version,
			/* skew_tblock */ false,
		)
	)
}

/// Shared body of both `validate_transaction` host-function versions.
#[cfg(feature = "std")]
fn validate_transaction_inner(
	ext: &mut dyn Externalities,
	state_key: &[u8],
	tx: &[u8],
	block_context: BlockContext,
	runtime_version: u32,
	max_weight: u64,
	check_utxos: bool,
) -> Result<Hash, LedgerApiError> {
	// Off-chain this deserializes a caller-supplied transaction and caches its
	// `VerifiedTransaction`, so it uses the ephemeral storage like the other transaction paths.
	with_bridge!(
		Bridge<Signature>,
		ext,
		!is_onchain(ext),
		validate_transaction(
			ext,
			state_key,
			tx,
			block_context,
			runtime_version,
			max_weight,
			/* get_tx_details */ false,
			check_utxos,
		)
	)
	.map(|(hash, _)| hash)
}

/// Shared body of both `validate_guaranteed_execution` host-function versions.
#[cfg(feature = "std")]
fn validate_guaranteed_execution_inner(
	ext: &mut dyn Externalities,
	state_key: &[u8],
	tx: &[u8],
	block_context: BlockContext,
	runtime_version: u32,
	check_utxos: bool,
) -> Result<(), LedgerApiError> {
	with_bridge!(
		Bridge<Signature>,
		ext,
		!is_onchain(ext),
		validate_guaranteed_execution(
			ext,
			state_key,
			tx,
			block_context,
			runtime_version,
			/* skew_tblock */ false,
			check_utxos,
		)
	)
}

#[runtime_interface]
pub trait Ledger10Bridge {
	fn set_default_storage(&mut self) {
		with_db!(*self, Db => Bridge::<Signature, Db>::set_default_storage(*self))
	}

	fn flush_storage(&mut self) {
		with_db!(*self, Db => Bridge::<Signature, Db>::flush_storage(*self))
	}

	fn post_block_update(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			post_block_update(*self, state_key, block_context)
		)
	}

	fn apply_post_block_update(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_post_block_update(*self, state_key, block_context)
		)
	}

	// Current Enabled Version
	fn get_version(&mut self) -> AllocateAndReturnFatPointer<Vec<u8>> {
		// Dispatch on storage mode even though `get_version` doesn't read storage today —
		// avoids a footgun if it grows a storage dependency later.
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::get_version()
		} else {
			Bridge::<Signature, DbSeparate>::get_version()
		}
	}

	/*
	 * apply_transaction()
	 *
	 * `skew_tblock` is always false here: the tblock correction only covers blocks produced
	 * before the runtime upgrade that closed it, all of which are ledger 8 or older.
	 * See <https://github.com/midnightntwrk/midnight-node/issues/1924>
	 *
	 * Behaves as `Ledger9Bridge::apply_transaction` v3: contract events are withheld only for
	 * failed segments, and a UTXO created and spent within the tx is netted out before the
	 * integrity check.
	 */
	fn apply_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<TransactionAppliedStateRoot, LedgerApiError>> {
		apply_transaction_inner(
			*self,
			state_key,
			tx,
			block_context,
			runtime_version,
			/* filter_only_failed_segments */ true,
			/* net_intra_tx_utxos */ true,
		)
	}

	fn apply_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_system_transaction(*self, state_key, tx, block_context)
		)
	}

	fn apply_governance_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_governance_system_transaction(*self, state_key, tx, block_context)
		)
	}

	fn apply_cnight_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_cnight_system_transaction(*self, state_key, tx, block_context)
		)
	}

	fn apply_rewards_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_rewards_system_transaction(*self, state_key, tx, block_context)
		)
	}

	fn apply_bridge_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_bridge_system_transaction(*self, state_key, tx, block_context)
		)
	}

	/*
	 * validate_transaction()
	 *
	 * Runs the guaranteed-segment UTXO integrity check, so a tx `apply_transaction` would
	 * reject never enters the pool.
	 */
	fn validate_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		runtime_version: u32,
		// The Runtime's max weight as of now
		max_weight: u64,
	) -> AllocateAndReturnByCodec<Result<Hash, LedgerApiError>> {
		validate_transaction_inner(
			*self,
			state_key,
			tx,
			block_context,
			runtime_version,
			max_weight,
			/* check_utxos */ true,
		)
	}

	/*
	 * validate_guaranteed_execution()
	 *
	 * Validates that the guaranteed part of a transaction will succeed.
	 * Used by pre_dispatch to reject transactions that would fail without paying fees.
	 *
	 * Runs the guaranteed-segment UTXO integrity check. A pre_dispatch rejection decides
	 * block validity, so this is consensus state like `apply_transaction`.
	 */
	fn validate_guaranteed_execution(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<(), LedgerApiError>> {
		validate_guaranteed_execution_inner(
			*self,
			state_key,
			tx,
			block_context,
			runtime_version,
			/* check_utxos */ true,
		)
	}

	/*
	 * get_contract_state()
	 */
	// Current Enabled Version
	fn get_contract_state(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		contract_address: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_contract_state(state_key, contract_address)
		)
	}

	/*
	 * get_decoded_transaction()
	 *
	 * Stateful: rejects transactions above the on-chain `transaction_byte_limit` before
	 * deserialization, and caps decoded operations/identifiers at `max_items` (the runtime's
	 * `MaxDecodedTxItems` pallet constant).
	 */
	// Current Enabled Version
	fn get_decoded_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		transaction_bytes: PassFatPointerAndRead<&[u8]>,
		max_items: u32,
	) -> AllocateAndReturnByCodec<Result<Tx, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_decoded_transaction(state_key, transaction_bytes, max_items)
		)
	}

	/*
	 * get_zswap_chain_state()
	 */
	// Current Enabled Version
	fn get_zswap_chain_state(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		contract_address: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_zswap_chain_state(state_key, contract_address)
		)
	}

	/*
	 * Returns the unclaimed amount for a provided beneficiary address
	 */
	// Current Enabled Version
	fn get_unclaimed_amount(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		beneficiary: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<u128, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_unclaimed_amount(state_key, beneficiary)
		)
	}

	/*
	 * Returns the unclaimed Cardano-bridge transfer amount for a provided beneficiary address
	 */
	// Current Enabled Version
	fn get_bridge_receiving_amount(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		beneficiary: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<u128, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_bridge_receiving_amount(state_key, beneficiary)
		)
	}

	/*
	 * Returns the Ledger Parameters
	 */
	// Current Enabled Version
	fn get_ledger_parameters(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(Bridge<Signature>, *self, !is_onchain(*self), get_ledger_parameters(state_key))
	}

	/*
	 * Returns the minimum bridge transfer amount from ledger parameters
	 * This is denominated in STARs (atomic night units)
	 */
	fn get_c_to_m_bridge_min_amount(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<u128, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_c_to_m_bridge_min_amount(state_key)
		)
	}

	/*
	 * Returns the expected fee to pay for a submitting a transaction
	 *
	 * `tx` is a `Transaction` or a `SystemTransaction`: dispatched on the serialized
	 * header tag.
	 */
	// Current Enabled Version
	fn get_transaction_cost(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		max_weight: u64,
	) -> AllocateAndReturnByCodec<Result<GasCost, LedgerApiError>> {
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_any_transaction_cost(state_key, tx, &block_context, max_weight)
		)
	}

	/*
	 * Returns the Zsawp state root
	 */
	// Current Enabled Version
	fn get_zswap_state_root(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(Bridge<Signature>, *self, !is_onchain(*self), get_zswap_state_root(state_key))
	}

	fn is_governance_allowed_system_tx(&mut self, system_tx: PassFatPointerAndRead<&[u8]>) -> bool {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::is_governance_allowed_system_tx(system_tx)
		} else {
			Bridge::<Signature, DbSeparate>::is_governance_allowed_system_tx(system_tx)
		}
	}

	/*
	 * Returns the pure ledger state root (without StorableLedgerState wrapping)
	 */
	fn get_ledger_state_root(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		with_bridge!(Bridge<Signature>, *self, !is_onchain(*self), get_ledger_state_root(state_key))
	}

	fn construct_cnight_generates_dust_event(
		&mut self,
		value: PassFatPointerAndDecode<u128>,
		owner: PassFatPointerAndRead<&[u8]>,
		time: u64,
		action: u8,
		nonce: PassFatPointerAndDecode<[u8; 32]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_cnight_generates_dust_event(
				value, owner, time, action, nonce,
			)
		} else {
			Bridge::<Signature, DbSeparate>::construct_cnight_generates_dust_event(
				value, owner, time, action, nonce,
			)
		}
	}

	fn construct_cnight_generates_dust_system_tx(
		&mut self,
		events: PassFatPointerAndDecode<Vec<Vec<u8>>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_cnight_generates_dust_system_tx(events)
		} else {
			Bridge::<Signature, DbSeparate>::construct_cnight_generates_dust_system_tx(events)
		}
	}

	fn construct_distribute_night_cardano_bridge_system_tx(
		&mut self,
		amount: PassFatPointerAndDecode<u128>,
		target_address_bytes: PassFatPointerAndRead<&[u8]>,
		nonce_bytes: PassFatPointerAndDecode<[u8; 32]>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_distribute_night_cardano_bridge_system_tx(
				amount,
				target_address_bytes,
				nonce_bytes,
			)
		} else {
			Bridge::<Signature, DbSeparate>::construct_distribute_night_cardano_bridge_system_tx(
				amount,
				target_address_bytes,
				nonce_bytes,
			)
		}
	}

	fn construct_distribute_night_reward_system_tx(
		&mut self,
		outputs: PassFatPointerAndDecode<Vec<(u128, [u8; 32], [u8; 32])>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_distribute_night_reward_system_tx(outputs)
		} else {
			Bridge::<Signature, DbSeparate>::construct_distribute_night_reward_system_tx(outputs)
		}
	}

	fn construct_pay_block_rewards_to_treasury_system_tx(
		&mut self,
		amount: PassFatPointerAndDecode<u128>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_pay_block_rewards_to_treasury_system_tx(
				amount,
			)
		} else {
			Bridge::<Signature, DbSeparate>::construct_pay_block_rewards_to_treasury_system_tx(
				amount,
			)
		}
	}

	fn construct_distribute_reserve_system_tx(
		&mut self,
		amount: PassFatPointerAndDecode<u128>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_distribute_reserve_system_tx(amount)
		} else {
			Bridge::<Signature, DbSeparate>::construct_distribute_reserve_system_tx(amount)
		}
	}

	fn construct_unlock_to_treasury_system_tx(
		&mut self,
		amount: PassFatPointerAndDecode<u128>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_unlock_to_treasury_system_tx(amount)
		} else {
			Bridge::<Signature, DbSeparate>::construct_unlock_to_treasury_system_tx(amount)
		}
	}

	/// Ensures the correct ledger storage is initialized for this runtime version.
	/// Handles rollback: if new version's storage is initialized but we need this version's storage,
	/// drops new version's storage and initializes normal storage.
	/// Returns true if storage was (re)initialized, false if already correct.
	fn ensure_storage_initialized(&mut self) -> bool {
		use crate::ledger_10::ledger_storage_local::storage::try_get_default_storage;

		// If normal storage already exists, we're good
		if with_db!(*self, Db => try_get_default_storage::<Db>().is_some()) {
			return false;
		}

		assert!(!is_suite(*self), "the runtime ran before the test set the suite storage");
		crate::drop_all_default_storage();
		// Initialize normal storage
		with_db!(*self, Db => Bridge::<Signature, Db>::set_default_storage(*self));
		true
	}

	/// Translate the ledger state from ledger-v9 format to ledger-v10 format.
	///
	/// Called by `pallet_midnight`'s v9->v10 storage migration during the runtime
	/// upgrade that crosses into ledger-10. `state_key` is the pallet's `StateKey`
	/// (a v9 arena root); returns the new v10 arena root to store back, together
	/// with the synthetic cost (picoseconds) the translation consumed against
	/// the ledger's cost model, for the pallet to charge as this migration's
	/// weight.
	fn migrate_state_v9_to_v10(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<(Vec<u8>, u64), LedgerApiError>> {
		// The migration runs before pallet_midnight's on_initialize has (re)initialized
		// storage this block. `set_default_storage` is idempotent: a no-op if the pre-fork
		// ledger-9 blocks already set it (v9 and v10 share one parity-db arena).
		let ephemeral = !is_onchain(*self);
		with_db!(*self, Db => {
			Bridge::<Signature, Db>::set_default_storage(*self);
			if ephemeral {
				ensure_storage::<Db>(*self);
				migration_9_to_10::migrate_state_v9_to_v10::<EphemeralDb<Db>>(*self, state_key)
			} else {
				migration_9_to_10::migrate_state_v9_to_v10::<Db>(*self, state_key)
			}
		})
	}

	/// Initialize a process-wide temporary ledger ParityDb seeded with the
	/// undeployed-network genesis state.
	///
	/// Seeding with the undeployed genesis state is required because the
	/// chain-spec's `StateKey<T>` is derived from that exact byte payload;
	/// any other seed would produce a different arena root and host calls
	/// like `get_c_to_m_bridge_min_amount` would not resolve.
	///
	/// `init_storage_paritydb_separate` internally calls the storage-core's
	/// once-set `set_default_storage`, so subsequent calls across benchmark
	/// iterations are effectively no-ops; we still gate with a `OnceLock`
	/// to avoid the re-alloc + parity-db lock churn that would otherwise
	/// happen each iteration.
	#[cfg(feature = "runtime-benchmarks")]
	fn register_benchmark_ledger_storage(&mut self) {
		// Can't use `midnight-node-res` dependency, because it transitively depends
		// on this crate (via `pallet-cnight-observation`).
		const GENESIS_STATE_UNDEPLOYED: &[u8] =
			include_bytes!("../../../res/genesis/genesis_state_undeployed.mn");
		use std::sync::OnceLock;

		// Benchmarks run off-chain, but the weights they produce are for block execution.
		let _ = self.register_extension(midnight_primitives_ledger::LedgerOnchainExt::default());

		static INIT: OnceLock<()> = OnceLock::new();
		INIT.get_or_init(|| {
			let mut dir = std::env::temp_dir();
			dir.push(format!("midnight-bench-ledger-{}", std::process::id()));
			let _ = std::fs::create_dir_all(&dir);
			let _state_key = crate::ledger_10::storage::init_storage_paritydb_separate(
				dir,
				GENESIS_STATE_UNDEPLOYED,
				10_000,
			);
		});
	}
}
