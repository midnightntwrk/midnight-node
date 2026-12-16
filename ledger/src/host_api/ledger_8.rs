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
use crate::ledger_8::Bridge;
use crate::{
	boundary::types::{
		GasCost, Hash, SystemTransactionAppliedStateRoot, TransactionAppliedStateRoot, Tx,
	},
	ledger_8::{BlockContext, types::LedgerApiError},
};
use alloc::vec::Vec;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode};
use sp_runtime_interface::pass_by::{
	AllocateAndReturnByCodec, AllocateAndReturnFatPointer, PassFatPointerAndDecode,
	PassFatPointerAndRead,
};
use sp_runtime_interface::runtime_interface;

#[cfg(feature = "std")]
use {
	crate::ephemeral::{EphemeralDb, ensure_storage, is_onchain},
	midnight_primitives_ledger::{LedgerStorageDb, LedgerStorageExt},
	sp_externalities::{Externalities, ExternalitiesExt},
	std::sync::LazyLock,
};

#[cfg(feature = "std")]
type Signature = crate::ledger_8::base_crypto_local::signatures::Signature;

/// A still-generating cNIGHT dust entry, read back out of the pre-fork
/// (ledger-8) dust state by [`Ledger8Bridge::dust_generation_values`].
#[derive(Encode, Decode, DecodeWithMemTracking, Debug, Clone, PartialEq)]
pub struct DustGenerationEntry {
	/// The entry's night value.
	pub value: u128,
	/// The (untagged) serialized `DustPublicKey`, i.e. exactly what
	/// `construct_cnight_generates_dust_event` accepts for `owner`.
	pub owner: Vec<u8>,
}

/// The result of one batched [`Ledger8Bridge::dust_generation_values`] read.
#[derive(Encode, Decode, DecodeWithMemTracking, Debug, Clone, PartialEq)]
pub struct DustGenerationValues {
	/// The dust parameters' `time_to_cap`, in seconds.
	pub time_to_cap: u64,
	/// One per requested nonce and positionally aligned with them; `None` when
	/// the nonce is not tracked, or has already been destroyed.
	pub entries: Vec<Option<DustGenerationEntry>>,
}

// `Bridge<S, D>` instantiates `default_storage::<D>()` lookups against
// `Storage<D>`'s TypeId. The two storage modes register storages with different
// `D`s — separate uses the default ParityDb (column offset 0); unified uses
// ParityDb with column offset = NUM_COLUMNS_POLKADOT, sharing one parity-db
// instance with substrate state. Each host call therefore reads
// `LedgerStorageExt` and dispatches to the matching `D`.
#[cfg(feature = "std")]
type DbSeparate = crate::ledger_8::ledger_storage_local::db::ParityDb;
#[cfg(feature = "std")]
type DbUnified = crate::ledger_8::ledger_storage_local::db::ParityDb<
	storage_sha2::Sha256,
	crate::ledger_8::ledger_storage_local::db::paritydb::OwnedDb,
	{ LedgerStorageExt::COLUMN_OFFSET },
>;

#[cfg(feature = "std")]
fn is_unified(mut ext: &mut dyn Externalities) -> bool {
	matches!(
		ext.extension::<LedgerStorageExt>().map(|e| &e.0.db),
		Some(LedgerStorageDb::UnifiedDb(_)),
	)
}

/// Call `Bridge::$call` instantiated for this call's storage mode, over the shared ledger
/// storage, or over the ephemeral one when `$ephemeral` (see [`crate::ephemeral`]).
#[cfg(feature = "std")]
macro_rules! with_bridge {
	($bridge:ident<$sig:ty>, $ext:expr, $ephemeral:expr, $call:ident($($arg:expr),* $(,)?)) => {
		match (is_unified($ext), $ephemeral) {
			(true, false) => $bridge::<$sig, DbUnified>::$call($($arg),*),
			(false, false) => $bridge::<$sig, DbSeparate>::$call($($arg),*),
			(true, true) => {
				ensure_storage::<DbUnified>($ext);
				$bridge::<$sig, EphemeralDb<DbUnified>>::$call($($arg),*)
			},
			(false, true) => {
				ensure_storage::<DbSeparate>($ext);
				$bridge::<$sig, EphemeralDb<DbSeparate>>::$call($($arg),*)
			},
		}
	};
}

/// Set (to anything) to let ledger 8 take transactions off-chain again.
///
/// For the fork test only, which runs this node with a ledger-8 runtime live so that it can
/// transact before upgrading. Temporary: remove it once that test starts from ledger 9.
#[cfg(feature = "std")]
pub const ALLOW_OFFCHAIN_TRANSACTIONS_ENV: &str = "MIDNIGHT_LEDGER_8_OFFCHAIN_TRANSACTIONS";

#[cfg(feature = "std")]
static OFFCHAIN_TRANSACTIONS_ALLOWED: LazyLock<bool> = LazyLock::new(|| {
	let allowed = std::env::var_os(ALLOW_OFFCHAIN_TRANSACTIONS_ENV).is_some();
	if allowed {
		log::warn!(
			target: "midnight::ledger_8",
			"{ALLOW_OFFCHAIN_TRANSACTIONS_ENV} is set: ledger 8 takes transactions off-chain. \
			 Test use only; unset it on any node that serves RPC."
		);
	}
	allowed
});

/// Refuse a caller-supplied transaction outside block execution.
///
/// Ledger 8 is never the live runtime of a chain this node runs: it executes blocks when
/// syncing, and off-chain it is reached only by a query at a historical block, which has no
/// use for a transaction processed there. The refusal is the generic `HostApiError` because
/// runtimes already on chain cannot decode a new variant.
/// `is_governance_allowed_system_tx` has no error channel and answers `false`.
#[cfg(feature = "std")]
fn refuse_offchain(ext: &mut dyn Externalities, call: &str) -> Result<(), LedgerApiError> {
	if is_onchain(ext) || *OFFCHAIN_TRANSACTIONS_ALLOWED {
		return Ok(());
	}
	log::debug!(target: "midnight::ledger_8", "Refused ledger-8 `{call}` off-chain");
	Err(LedgerApiError::HostApiError)
}

/// The body of version 1 of `apply_transaction`, which skews the `tblock` of a block's first
/// ledger transaction (see the trait below).
///
/// Public because `sp-runtime-interface` keeps its generated `apply_transaction_version_1` shim
/// private to the generated module, and the bare `apply_transaction` dispatches to the latest
/// version on the std side — so this is the only way to reach the pre-upgrade behaviour by name.
#[cfg(feature = "std")]
pub fn apply_transaction_v1(
	externalities: &mut dyn Externalities,
	state_key: &[u8],
	tx: &[u8],
	block_context: BlockContext,
	runtime_version: u32,
) -> Result<TransactionAppliedStateRoot, LedgerApiError> {
	refuse_offchain(externalities, "apply_transaction")?;
	with_bridge!(
		Bridge<Signature>,
		externalities,
		!is_onchain(externalities),
		apply_transaction(
			externalities,
			state_key,
			tx,
			block_context,
			true,
			runtime_version,
			/* skew_tblock */ true
		)
	)
}

/// Shared body of both versions of `validate_guaranteed_execution`; they differ only in
/// `skew_tblock` (see the trait below).
#[cfg(feature = "std")]
fn validate_guaranteed_execution_inner(
	externalities: &mut dyn Externalities,
	state_key: &[u8],
	tx: &[u8],
	block_context: BlockContext,
	runtime_version: u32,
	skew_tblock: bool,
) -> Result<(), LedgerApiError> {
	refuse_offchain(externalities, "validate_guaranteed_execution")?;
	with_bridge!(
		Bridge<Signature>,
		externalities,
		!is_onchain(externalities),
		validate_guaranteed_execution(
			externalities,
			state_key,
			tx,
			block_context,
			runtime_version,
			skew_tblock
		)
	)
}

#[runtime_interface]
pub trait Ledger8Bridge {
	fn set_default_storage(&mut self) {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::set_default_storage(*self)
		} else {
			Bridge::<Signature, DbSeparate>::set_default_storage(*self)
		}
	}

	fn flush_storage(&mut self) {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::flush_storage(*self)
		} else {
			Bridge::<Signature, DbSeparate>::flush_storage(*self)
		}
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
	 * v1 skews the `tblock` of a block's first ledger transaction to
	 * `parent_block_time + 12s`, reproducing the timestamp the producing node's warm strict
	 * cache had verified it at. v2 does not. Which one runs is decided by whichever runtime
	 * was on-chain at that height, so historical blocks keep importing while every block from
	 * the `set_code` onward is verified against its own timestamp.
	 *
	 * See <https://github.com/midnightntwrk/midnight-node/issues/1924>
	 */
	fn apply_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<TransactionAppliedStateRoot, LedgerApiError>> {
		apply_transaction_v1(*self, state_key, tx, block_context, runtime_version)
	}

	#[version(2)]
	fn apply_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<TransactionAppliedStateRoot, LedgerApiError>> {
		refuse_offchain(*self, "apply_transaction")?;
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_transaction(
				*self,
				state_key,
				tx,
				block_context,
				true,
				runtime_version,
				/* skew_tblock */ false
			)
		)
	}

	fn apply_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		refuse_offchain(*self, "apply_system_transaction")?;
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
		refuse_offchain(*self, "apply_governance_system_transaction")?;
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
		refuse_offchain(*self, "apply_cnight_system_transaction")?;
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_cnight_system_transaction(*self, state_key, tx, block_context)
		)
	}

	fn apply_bridge_system_transaction(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		_runtime_version: u32,
	) -> AllocateAndReturnByCodec<Result<SystemTransactionAppliedStateRoot, LedgerApiError>> {
		refuse_offchain(*self, "apply_bridge_system_transaction")?;
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			apply_bridge_system_transaction(*self, state_key, tx, block_context)
		)
	}

	/*
	 * validate_transaction()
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
		refuse_offchain(*self, "validate_transaction")?;
		// Off-chain this deserializes a caller-supplied transaction and caches its
		// `VerifiedTransaction`, so it uses the ephemeral storage like the other transaction
		// paths.
		let (hash, _) = with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			validate_transaction(
				*self,
				state_key,
				tx,
				block_context,
				runtime_version,
				max_weight,
				false
			)
		)?;

		Ok(hash)
	}

	/*
	 * validate_guaranteed_execution()
	 *
	 * Validates that the guaranteed part of a transaction will succeed.
	 * Used by pre_dispatch to reject transactions that would fail without paying fees.
	 *
	 * v1/v2 differ only in the `tblock` skew — see `apply_transaction` above.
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
			true,
		)
	}

	#[version(2)]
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
			false,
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
	 * Only reachable from ledger-8 runtimes (the new runtime uses the ledger-9 bridge), and
	 * refused off-chain (`refuse_offchain`). Bounded by the hardcoded ledger defaults, which
	 * equal the on-chain limits at every ledger-8 block.
	 */
	// Current Enabled Version
	fn get_decoded_transaction(
		&mut self,
		transaction_bytes: PassFatPointerAndRead<&[u8]>,
	) -> AllocateAndReturnByCodec<Result<Tx, LedgerApiError>> {
		refuse_offchain(*self, "get_decoded_transaction")?;
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_decoded_transaction_v1(transaction_bytes)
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
	 * Only reachable from ledger-8 runtimes, and refused off-chain (`refuse_offchain`). The
	 * hardcoded default byte limit equals the on-chain limit at every ledger-8 block.
	 */
	fn get_transaction_cost(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		tx: PassFatPointerAndRead<&[u8]>,
		block_context: PassFatPointerAndDecode<BlockContext>,
		max_weight: u64,
	) -> AllocateAndReturnByCodec<Result<GasCost, LedgerApiError>> {
		refuse_offchain(*self, "get_transaction_cost")?;
		with_bridge!(
			Bridge<Signature>,
			*self,
			!is_onchain(*self),
			get_transaction_cost_v1(state_key, tx, &block_context, max_weight)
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
		if refuse_offchain(*self, "is_governance_allowed_system_tx").is_err() {
			return false;
		}
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::is_governance_allowed_system_tx(system_tx)
		} else {
			Bridge::<Signature, DbSeparate>::is_governance_allowed_system_tx(system_tx)
		}
	}

	/*
	 * Returns the pure ledger state root: the untagged-serialized typed-key of
	 * `LedgerState<D>` (without the surrounding `Ledger` block_fullness wrapper).
	 * Untagged, like `get_zswap_state_root`: the wire shape since #663.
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
		refuse_offchain(*self, "construct_cnight_generates_dust_event")?;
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
		refuse_offchain(*self, "construct_cnight_generates_dust_system_tx")?;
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
		refuse_offchain(*self, "construct_distribute_night_cardano_bridge_system_tx")?;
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

	/// The ledger-8 runtime imports this to pay block rewards to the treasury.
	/// Retained (removed for v9) so the current node can execute the ledger-8
	/// WASM across the 8->9 hardfork boundary.
	fn construct_distribute_treasury_system_tx(
		&mut self,
		amount: PassFatPointerAndDecode<u128>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, LedgerApiError>> {
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::construct_distribute_treasury_system_tx(amount)
		} else {
			Bridge::<Signature, DbSeparate>::construct_distribute_treasury_system_tx(amount)
		}
	}

	/// Each requested nonce's still-generating entry in the *pre-fork*
	/// (ledger-8) dust state, plus that state's dust `time_to_cap`.
	///
	/// Called by `pallet-cnight-observation`'s dust re-apply migration, which
	/// rebuilds the cNIGHT generation entries the ledger 8 -> 9 hardfork wipes
	/// and backdates their `ctime` by `time_to_cap`. `state_key` is the v8 arena
	/// root it saved during the upgrade block; `Err(NoLedgerState)` means that
	/// root no longer resolves, or is not a ledger-8 root at all.
	fn dust_generation_values(
		&mut self,
		state_key: PassFatPointerAndRead<&[u8]>,
		nonces: PassFatPointerAndDecode<Vec<[u8; 32]>>,
	) -> AllocateAndReturnByCodec<Result<DustGenerationValues, LedgerApiError>> {
		// `set_default_storage` is idempotent, so this stays callable from
		// anywhere in the block.
		use crate::host_api::dust_generation::dust_generation_values;

		let ephemeral = !is_onchain(*self);
		if is_unified(*self) {
			Bridge::<Signature, DbUnified>::set_default_storage(*self);
			if ephemeral {
				ensure_storage::<DbUnified>(*self);
				dust_generation_values::<EphemeralDb<DbUnified>>(state_key, &nonces)
			} else {
				dust_generation_values::<DbUnified>(state_key, &nonces)
			}
		} else {
			Bridge::<Signature, DbSeparate>::set_default_storage(*self);
			if ephemeral {
				ensure_storage::<DbSeparate>(*self);
				dust_generation_values::<EphemeralDb<DbSeparate>>(state_key, &nonces)
			} else {
				dust_generation_values::<DbSeparate>(state_key, &nonces)
			}
		}
	}

	/// Ensures the correct ledger storage is initialized for this runtime version.
	/// Handles rollback: if new version's storage is initialized but we need this version's storage,
	/// drops new version's storage and initializes normal storage.
	/// Returns true if storage was (re)initialized, false if already correct.
	fn ensure_storage_initialized(&mut self) -> bool {
		use ledger_storage_ledger_8::storage::try_get_default_storage;

		let unified = is_unified(*self);

		// If normal storage already exists, we're good
		let already_initialized = if unified {
			try_get_default_storage::<DbUnified>().is_some()
		} else {
			try_get_default_storage::<DbSeparate>().is_some()
		};
		if already_initialized {
			return false;
		}

		crate::drop_all_default_storage();
		// Initialize normal storage
		if unified {
			Bridge::<Signature, DbUnified>::set_default_storage(*self);
		} else {
			Bridge::<Signature, DbSeparate>::set_default_storage(*self);
		}
		true
	}
}
