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

// grcov-excl-start
#![allow(deprecated)]

use super::*;
use crate::mock::{self, RuntimeOrigin, Test};
use assert_matches::assert_matches;
use frame_support::{
	assert_err, assert_ok,
	dispatch::{GetDispatchInfo as _, PostDispatchInfo},
	pallet_prelude::Weight,
	traits::{OnFinalize, OnInitialize, PalletInfoAccess},
};
use frame_system::RawOrigin;
use midnight_node_ledger::types::active_version::{
	BlockContext, DeserializationError, LedgerApiError, MalformedError, TransactionError,
};
use midnight_node_res::{
	networks::{MidnightNetwork, UndeployedNetwork},
	undeployed::transactions::{
		CHECK_TX, CONTRACT_ADDR, DEPLOY_TX, MAINTENANCE_TX, STORE_TX, ZSWAP_TX,
	},
};
use parity_scale_codec::Encode as _;
use sp_runtime::{
	ApplyExtrinsicResultWithInfo, ModuleInvalidity,
	traits::DispatchTransaction as _,
	transaction_validity::{InvalidTransaction, TransactionSource, TransactionValidityError},
};
use test_log::test;

fn init_ledger_state(block_context: BlockContext) {
	let path_buf = tempfile::tempdir().unwrap().keep();
	let state_key = midnight_node_ledger::latest::storage::init_storage_paritydb_separate(
		&path_buf,
		UndeployedNetwork.genesis_state(),
		1024 * 1024,
	);

	sp_tracing::try_init_simple();
	mock::Midnight::initialize_state(UndeployedNetwork.id(), &state_key);
	mock::System::set_block_number(1);
	mock::Timestamp::set_timestamp(block_context.tblock * 1000);
}

fn process_block(block_number: u64, block_context: BlockContext) {
	mock::Midnight::on_finalize(block_number);
	mock::System::set_block_number(block_number + 1);
	mock::Timestamp::set_timestamp(block_context.tblock * 1000);
}

/// Drives the start of a block the way a real one is built: `on_initialize` records the parent
/// block's timestamp (which becomes the ledger's `last_block_time`) while `pallet_timestamp`
/// still holds it, and only then does the timestamp inherent set the block's own.
fn begin_block(block_number: u64, parent_ts: u64, block_ts: u64) {
	mock::System::set_block_number(block_number);
	mock::Timestamp::set_timestamp(parent_ts * 1000);
	<mock::Midnight as OnInitialize<u64>>::on_initialize(block_number);
	mock::Timestamp::set_timestamp(block_ts * 1000);
}

/// The correction's fixed offset (`slot_duration_secs * (1 + MaxSkippedSlots)`), hardcoded in
/// `midnight-node-ledger`. The tests below subtract it from the parent timestamp they want the
/// correction to *produce*; the arithmetic itself is covered by the `well_formed_tblock` unit
/// tests in that crate.
const TBLOCK_CORRECTION_OFFSET_SECS: u64 = 12;

/// A block timestamp shortly after `block_context`'s, distinct on every call.
///
/// The strict transaction-validation cache is a process-global static keyed by
/// `(ledger state hash, tx hash, block timestamp)`, and every `tblock_correction` test below
/// validates the same fixture against the same genesis state. Handing out a distinct block
/// timestamp per assertion keeps them from serving each other's cached `well_formed` results —
/// which would make an assertion pass without ever running the code it is testing. The
/// timestamps stay well inside the fixture's validity window.
fn uncached_block_ts(block_context: &BlockContext) -> u64 {
	static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(101);
	block_context.tblock + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn apply_midnight_tx(midnight_tx: Vec<u8>) -> ApplyExtrinsicResultWithInfo<PostDispatchInfo> {
	let tx_ext = frame_system::AuthorizeCall::<Test>::new();

	let call = mock::RuntimeCall::Midnight(crate::Call::send_mn_transaction { midnight_tx });
	let info = call.get_dispatch_info();
	let len = call.encoded_size();
	tx_ext.dispatch_transaction(RuntimeOrigin::none(), call, &info, len, 0)
}

fn validate_in_block(midnight_tx: Vec<u8>) -> Result<(), TransactionValidityError> {
	let call = mock::RuntimeCall::Midnight(crate::Call::send_mn_transaction { midnight_tx });
	frame_system::AuthorizeCall::<Test>::new()
		.validate_only(
			RuntimeOrigin::none(),
			&call,
			&call.get_dispatch_info(),
			call.encoded_size(),
			TransactionSource::InBlock,
			0,
		)
		.map(|_| ())
}

fn module_invalidity(error: LedgerApiError) -> TransactionValidityError {
	TransactionValidityError::Invalid(InvalidTransaction::Module(ModuleInvalidity {
		index: <Pallet<Test> as PalletInfoAccess>::index() as u8,
		error: u8::from(error).into(),
	}))
}

#[test]
fn test_send_mn_transaction() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
		init_ledger_state(block_context.into());

		assert_matches!(apply_midnight_tx(tx), Ok(Ok(_)));

		// Check emitted events
		let events = mock::midnight_events();
		assert_matches!(events[0], Event::ContractDeploy(_));
		assert_matches!(events[1], Event::TxApplied(_));
	})
}

#[test]
fn test_send_mn_transaction_malformed_tx() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let bytes = vec![1, 2, 3];
		let err =
			module_invalidity(LedgerApiError::Deserialization(DeserializationError::Transaction));
		assert_err!(apply_midnight_tx(bytes.clone()), err);

		// Check emitted events
		assert!(mock::midnight_events().is_empty());
	})
}

#[test]
fn test_send_mn_transaction_invalid_tx() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(STORE_TX);
		init_ledger_state(block_context.into());

		let err = module_invalidity(LedgerApiError::Transaction(TransactionError::Malformed(
			MalformedError::ContractNotPresent,
		)));
		assert_err!(apply_midnight_tx(tx), err);

		// Check emitted events
		assert!(mock::midnight_events().is_empty());
	})
}

/// The extension rejects these bytes before dispatch, so the call's own error path is only
/// reachable by forging the origin the extension would have granted.
#[test]
fn test_send_mn_transaction_dispatch_error() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let origin: RuntimeOrigin = RawOrigin::Authorized.into();
		assert_err!(
			mock::Midnight::send_mn_transaction(origin, vec![1, 2, 3]),
			Error::<Test>::Deserialization(DeserializationError::Transaction)
		);

		assert!(mock::midnight_events().is_empty());
	})
}

#[test]
fn test_send_mn_transaction_requires_authorized_origin() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
		init_ledger_state(block_context.into());

		for origin in [RuntimeOrigin::none(), RawOrigin::Root.into()] {
			assert_err!(
				mock::Midnight::send_mn_transaction(origin, tx.clone()),
				sp_runtime::DispatchError::BadOrigin
			);
		}

		assert!(mock::midnight_events().is_empty());
	})
}

#[test]
fn test_get_contract_state() {
	mock::new_test_ext().execute_with(|| {
		let (tx_deploy, block_context_deploy) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
		let (tx_store, block_context_store) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(STORE_TX);
		let (tx_check, block_context_check) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(CHECK_TX);
		let (tx_maintenance, block_context_maintenance) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(MAINTENANCE_TX);

		init_ledger_state(block_context_deploy.into());

		assert_matches!(apply_midnight_tx(tx_deploy), Ok(Ok(_)));
		process_block(2, block_context_store.into());

		assert_matches!(apply_midnight_tx(tx_store), Ok(Ok(_)));
		process_block(3, block_context_check.into());

		assert_matches!(apply_midnight_tx(tx_check), Ok(Ok(_)));
		process_block(4, block_context_maintenance.into());

		assert_matches!(apply_midnight_tx(tx_maintenance), Ok(Ok(_)));

		let addr = hex::decode(CONTRACT_ADDR).expect("Address should be a valid hex code");

		let result = mock::Midnight::get_contract_state(&addr);
		assert!(result.is_ok(), "Failed calling `get_contract_state`");
	})
}

#[test]
fn test_get_contract_state_not_present() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		// A random address that hasn't been deployed
		let addr = hex::decode(CONTRACT_ADDR).expect("Address should be a valid hex code");

		let result = mock::Midnight::get_contract_state(&addr);
		assert_err!(result, LedgerApiError::ContractNotPresent);
	})
}

#[test]
fn test_get_unclaimed_amount_beneficiary_not_found() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		// A 32-byte address that has never had any unclaimed rewards in the genesis state
		let addr = [0u8; 32];
		let result = mock::Midnight::get_unclaimed_amount(&addr);
		assert_err!(result, LedgerApiError::BeneficiaryNotFound);
	})
}

/// `AuthorizeCall` runs `authorize` only for an unauthorized origin, so a `Signed` origin
/// stays `Signed` and the call's `ensure_authorized` refuses it.
#[test]
fn test_signed_origin_is_not_authorized() {
	let (midnight_tx, block_context) =
		midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);

	let call = mock::RuntimeCall::Midnight(crate::Call::send_mn_transaction { midnight_tx });
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(block_context.into());

		let signed: RuntimeOrigin = frame_system::RawOrigin::Signed(Default::default()).into();
		let (_, _, origin) = frame_system::AuthorizeCall::<Test>::new()
			.validate_only(
				signed,
				&call,
				&call.get_dispatch_info(),
				call.encoded_size(),
				TransactionSource::External,
				0,
			)
			.expect("a signed origin is passed through");
		assert!(frame_system::ensure_authorized(origin).is_err(), "Signed must not pass");
	})
}

/// In a block, a transaction that cannot fit is refused before any ledger work: garbage bytes
/// fail with `ExhaustsResources`, not with a deserialization error.
#[test]
fn test_in_block_authorize_checks_block_fullness_first() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());
		let max = <Test as frame_system::Config>::BlockWeights::get().max_block;
		frame_system::Pallet::<Test>::register_extra_weight_unchecked(
			max,
			frame_support::dispatch::DispatchClass::Normal,
		);

		assert_err!(
			validate_in_block(vec![1, 2, 3]),
			TransactionValidityError::Invalid(InvalidTransaction::ExhaustsResources)
		);
	});
}

#[test]
fn test_validation_works() {
	let (midnight_tx, block_context) =
		midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);

	let call = mock::RuntimeCall::Midnight(crate::Call::send_mn_transaction { midnight_tx });
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(block_context.into());

		let auth = frame_system::AuthorizeCall::<Test>::new();
		let (_valid_tx, _val, origin) = auth
			.validate_only(
				RuntimeOrigin::none(),
				&call,
				&call.get_dispatch_info(),
				call.encoded_size(),
				TransactionSource::External,
				0,
			)
			.expect("validation failed");

		frame_system::ensure_authorized(origin).expect("origin != Authorized");
	})
}

#[test]
fn test_validation_fails() {
	let call = mock::RuntimeCall::Midnight(crate::Call::send_mn_transaction {
		midnight_tx: vec![1, 2, 3],
	});

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let auth = frame_system::AuthorizeCall::<Test>::new();
		let res = auth.validate_only(
			RuntimeOrigin::none(),
			&call,
			&call.get_dispatch_info(),
			call.encoded_size(),
			TransactionSource::External,
			0,
		);

		let expected_err =
			module_invalidity(LedgerApiError::Deserialization(DeserializationError::Transaction));

		assert_eq!(res.err(), Some(expected_err));
	});
}

#[test]
fn test_in_block_validation_accepts_valid_transaction() {
	let (midnight_tx, block_context) =
		midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(block_context.into());

		let res = validate_in_block(midnight_tx);

		assert_ok!(res);
	})
}

#[test]
fn test_in_block_validation_rejects_contract_not_present() {
	// STORE_TX requires a deployed contract, so without DEPLOY_TX it will fail
	// This tests the DDoS mitigation: transactions that would fail the guaranteed
	// part are rejected by in-block validation, before consuming blockspace.
	let (midnight_tx, block_context) =
		midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(STORE_TX);

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(block_context.into());
		// Note: DEPLOY_TX not applied - contract doesn't exist

		let res = validate_in_block(midnight_tx);

		assert!(
			res.is_err(),
			"in-block validation should reject transaction with missing contract dependency"
		);
	});
}

#[test]
fn test_in_block_validation_rejects_malformed_transaction() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		assert_err!(
			validate_in_block(vec![1, 2, 3]),
			module_invalidity(LedgerApiError::Deserialization(DeserializationError::Transaction))
		);
	});
}

/// PR367-TC-0003-02: ReplayProtection Rejection
/// Verify that a replayed transaction is rejected by in-block validation.
#[test]
fn test_in_block_validation_rejects_replay_attack() {
	mock::new_test_ext().execute_with(|| {
		// Set up ledger state and deploy contract
		let (deploy_tx, block_context_deploy) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
		let (store_tx, block_context_store) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(STORE_TX);

		init_ledger_state(block_context_deploy.into());

		// Step 1: Deploy the contract
		assert_matches!(apply_midnight_tx(deploy_tx), Ok(Ok(_)));

		// Process block and advance to store transaction context
		process_block(2, block_context_store.into());

		// Step 2: Apply STORE_TX successfully
		let store_tx_clone = store_tx.clone();
		assert_matches!(apply_midnight_tx(store_tx), Ok(Ok(_)));

		// Step 3: Try to replay the same STORE_TX via in-block validation
		// This should fail because the replay protection counter has been consumed
		let result = validate_in_block(store_tx_clone);

		assert!(result.is_err(), "in-block validation should reject replayed transaction");
	});
}

/// PR367-TC-0003-05: Validation Does Not Modify State
/// Verify that `validate_guaranteed_execution` (via in-block validation) is read-only.
#[test]
fn test_in_block_validation_does_not_modify_state() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);

		init_ledger_state(block_context.into());

		// Record state before validation
		let state_root_before =
			mock::Midnight::get_zswap_state_root().expect("Should be able to get state root");

		let _result = validate_in_block(tx);

		// Record state after validation
		let state_root_after =
			mock::Midnight::get_zswap_state_root().expect("Should be able to get state root");

		// State should be unchanged - validation must be read-only
		assert_eq!(
			state_root_before, state_root_after,
			"State should not be modified by in-block validation"
		);
	});
}

/// PR367-TC-0003-05 (variant): Verify validation doesn't modify state even for failing validation
#[test]
fn test_in_block_validation_does_not_modify_state_on_failure() {
	mock::new_test_ext().execute_with(|| {
		// STORE_TX will fail (no contract deployed) but should not modify state
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(STORE_TX);

		init_ledger_state(block_context.into());

		// Record state before validation
		let state_root_before =
			mock::Midnight::get_zswap_state_root().expect("Should be able to get state root");

		let result = validate_in_block(tx);
		assert!(result.is_err(), "in-block validation should fail for missing contract");

		// Record state after validation
		let state_root_after =
			mock::Midnight::get_zswap_state_root().expect("Should be able to get state root");

		// State should be unchanged - even failed validation must be read-only
		assert_eq!(
			state_root_before, state_root_after,
			"State should not be modified by failed in-block validation"
		);
	});
}

#[test]
fn sets_extra_transaction_size_weight() {
	mock::new_test_ext().execute_with(|| {
		let before_weight = mock::Midnight::configurable_transaction_size_weight();

		assert_eq!(before_weight, crate::EXTRA_WEIGHT_TX_SIZE);

		let new_weight = Weight::from_parts(42, 0);

		mock::Midnight::set_tx_size_weight(RawOrigin::Root.into(), new_weight).unwrap();

		let after_weight = mock::Midnight::configurable_transaction_size_weight();

		assert_eq!(after_weight, new_weight);
	});
}

#[test]
fn test_get_mn_transaction_fee() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);

		init_ledger_state(block_context.into());

		let gas_cost = mock::Midnight::get_transaction_cost(&tx).unwrap();

		// Assert the transaction has some associated cost
		assert!(gas_cost > 0);
	});
}

#[test]
fn test_get_decoded_transaction() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);

		init_ledger_state(block_context.into());

		let decoded = mock::Midnight::get_decoded_transaction(&tx).unwrap();

		assert!(!decoded.operations.is_empty());
	});
}

/// A real transaction whose untagged body is padded one byte past `transaction_byte_limit`.
/// Genuine leading bytes pass the node-count check, so the byte limit is what rejects it.
fn oversized_tx() -> Vec<u8> {
	let (mut tx, _) = midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
	let (tag, _) = midnight_node_ledger::types::split_tag(&tx).expect("DEPLOY_TX is tagged");
	tx.resize(tag.len() + (1 << 20) + 1, 0);
	tx
}

#[test]
fn test_get_decoded_transaction_rejects_oversized_tx() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		assert_eq!(
			mock::Midnight::get_decoded_transaction(&oversized_tx()).unwrap_err(),
			LedgerApiError::Transaction(TransactionError::Malformed(
				MalformedError::TransactionTooLarge
			))
		);
	});
}

#[test]
fn test_get_transaction_cost_rejects_oversized_tx() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		assert_eq!(
			mock::Midnight::get_transaction_cost(&oversized_tx()).unwrap_err(),
			LedgerApiError::Transaction(TransactionError::Malformed(
				MalformedError::TransactionTooLarge
			))
		);
	});
}

#[test]
fn test_get_ledger_parameters() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let parameters = mock::Midnight::get_ledger_parameters();

		assert_ok!(parameters);
	});
}

#[test]
#[ignore = "Cannot update ZSWAP_TX because we have no test tokens in genesis"]
fn test_send_zswap_tx() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(ZSWAP_TX);

		init_ledger_state(block_context.into());

		assert_matches!(apply_midnight_tx(tx), Ok(Ok(_)));
	});
}

#[test]
#[ignore = "Cannot update ZSWAP_TX because we have no test tokens in genesis"]
fn test_get_zswap_state_root() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(ZSWAP_TX);

		init_ledger_state(block_context.into());

		let root = mock::Midnight::get_zswap_state_root().unwrap();

		assert_matches!(apply_midnight_tx(tx), Ok(Ok(_)));

		mock::System::set_block_number(2);

		let new_root = mock::Midnight::get_zswap_state_root().unwrap();

		assert_ne!(new_root, root);
	});
}

#[test]
fn test_get_ledger_state_root() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let root = mock::Midnight::get_ledger_state_root();

		assert_ok!(&root);
		assert!(!root.unwrap().is_empty());
	});
}

#[test]
fn test_get_ledger_state_root_differs_from_zswap_state_root() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let ledger_root = mock::Midnight::get_ledger_state_root().unwrap();
		let zswap_root = mock::Midnight::get_zswap_state_root().unwrap();

		assert_ne!(ledger_root, zswap_root);
	});
}

/// The parent timestamp that makes the correction land a minute before the block context the
/// DEPLOY_TX fixture was built for — a point at which its intent no longer verifies, while the
/// block's own timestamp still does (the shape of mainnet #1788980).
fn parent_ts_that_the_correction_rejects(block_context: &BlockContext) -> u64 {
	block_context.tblock - 60 - TBLOCK_CORRECTION_OFFSET_SECS
}

/// The runtime this node ships imports version 2 of the host function, which does not correct:
/// a block whose first transaction the correction would have rejected is verified against its own
/// timestamp and accepted. This is the loophole closing — it is gated on the runtime upgrade,
/// nothing else.
///
/// Version 1's side of the split is only reachable for ledger 8 (the pallet here runs ledger 9,
/// which never skews), so it is covered by the `well_formed_tblock` / `strict_cache_key` unit
/// tests in `midnight-node-ledger` rather than from a pallet test.
///
/// See <https://github.com/midnightntwrk/midnight-node/issues/1924>
#[test]
fn test_tblock_correction_not_applied_by_the_current_runtime() {
	let (tx, block_context) =
		midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
	let block_context: BlockContext = block_context.into();
	let parent_ts = parent_ts_that_the_correction_rejects(&block_context);

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(block_context.clone());
		begin_block(1, parent_ts, uncached_block_ts(&block_context));
		let origin: RuntimeOrigin = RawOrigin::Authorized.into();

		assert_ok!(mock::Midnight::send_mn_transaction(origin, tx));
	});
}

/// Mempool ingress must not be corrected: the extension's `validate` already skews the block context it
/// passes to the ledger by `slot_duration * (1 + MaxSkippedSlots)`, so correcting there too would
/// double-count a slot and reject valid transactions.
#[test]
fn test_tblock_correction_does_not_affect_mempool_validation() {
	let (tx, block_context) =
		midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
	let block_context: BlockContext = block_context.into();
	let parent_ts = parent_ts_that_the_correction_rejects(&block_context);

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(block_context.clone());
		begin_block(1, parent_ts, uncached_block_ts(&block_context));

		let call =
			mock::RuntimeCall::Midnight(crate::Call::send_mn_transaction { midnight_tx: tx });
		assert_ok!(frame_system::AuthorizeCall::<Test>::new().validate_only(
			RuntimeOrigin::none(),
			&call,
			&call.get_dispatch_info(),
			call.encoded_size(),
			TransactionSource::External,
			0,
		));
	});
}

/// Asserts the contract external consumers such as the indexer rely on: `StateKey` points at a
/// `Ledger` with zero `block_fullness`, so it can be recomputed from the ledger state alone.
fn assert_state_key_is_block_start() {
	let state_key = StateKey::<Test>::get();
	assert_eq!(midnight_node_ledger::is_block_start(false, &state_key), Ok(true));
	assert_eq!(midnight_node_ledger::block_start_state_key(false, &state_key), Ok(state_key));
}

/// Guards the assertion above against passing vacuously: inside a block the fullness is non-zero.
fn assert_state_key_is_mid_block() {
	let state_key = StateKey::<Test>::get();
	assert_eq!(midnight_node_ledger::is_block_start(false, &state_key), Ok(false));
}

type ApplySystemTransactionFn =
	fn(
		&[u8],
		&[u8],
		BlockContext,
		u32,
	)
		-> Result<midnight_node_ledger::types::SystemTransactionAppliedStateRoot, LedgerApiError>;

/// Applies a system transaction the way `pallet-midnight-system` does for cNIGHT and the bridge.
fn apply_system_transaction(apply: ApplySystemTransactionFn, tx: Vec<u8>) {
	<mock::Midnight as LedgerStateProviderMut>::mut_ledger_state(|state_key| {
		let block_context =
			<mock::Midnight as midnight_primitives::LedgerBlockContextProvider>::get_block_context(
			);
		let runtime_version = <frame_system::Pallet<Test>>::runtime_version().spec_version;
		apply(&state_key, &tx, block_context, runtime_version).map(|result| (result.state_root, ()))
	})
	.unwrap_or_else(|err| panic!("system transaction failed: {err:?}"));
}

#[test]
fn state_key_is_block_start_at_genesis() {
	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());
		assert_state_key_is_block_start();
	})
}

#[test]
fn state_key_is_block_start_after_a_block_with_a_transaction() {
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
		init_ledger_state(block_context.into());

		assert_matches!(apply_midnight_tx(tx), Ok(Ok(_)));
		assert_state_key_is_mid_block();

		mock::Midnight::on_finalize(1);
		assert_state_key_is_block_start();
	})
}

#[test]
fn state_key_is_block_start_after_a_block_with_system_transactions() {
	use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;
	use midnight_node_ledger_helpers::{DustPublicKey, Fr, serialize_untagged};

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());

		let owner = serialize_untagged(&DustPublicKey(Fr::from(7u64))).unwrap();
		let event =
			LedgerApi::construct_cnight_generates_dust_event(1_000, &owner, 0, 0, [0u8; 32])
				.unwrap();
		let cnight_tx = LedgerApi::construct_cnight_generates_dust_system_tx(vec![event]).unwrap();
		apply_system_transaction(LedgerApi::apply_cnight_system_transaction, cnight_tx);
		assert_state_key_is_mid_block();

		let bridge_txs = [
			LedgerApi::construct_unlock_to_treasury_system_tx(0).unwrap(),
			LedgerApi::construct_distribute_reserve_system_tx(0).unwrap(),
			LedgerApi::construct_distribute_night_cardano_bridge_system_tx(
				0, &[0u8; 32], [0u8; 32],
			)
			.unwrap(),
		];
		for tx in bridge_txs {
			apply_system_transaction(LedgerApi::apply_bridge_system_transaction, tx);
		}
		assert_state_key_is_mid_block();

		mock::Midnight::on_finalize(1);
		assert_state_key_is_block_start();
	})
}

/// What the ledger answers for a system transaction applied through `apply`.
fn try_apply_system_transaction(
	apply: ApplySystemTransactionFn,
	tx: Vec<u8>,
) -> Result<(), LedgerApiError> {
	let state_key = StateKey::<Test>::get();
	let block_context =
		<mock::Midnight as midnight_primitives::LedgerBlockContextProvider>::get_block_context();
	let runtime_version = <frame_system::Pallet<Test>>::runtime_version().spec_version;
	let result = apply(&state_key, &tx, block_context, runtime_version)?;
	StateKey::<Test>::put(result.state_root);
	Ok(())
}

#[test]
fn rewards_settlement_credits_unclaimed_rewards_and_pays_the_treasury_out_of_the_pool() {
	use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());
		// A mirrored Reserve release fills `block_reward_pool` with 1,000 STAR.
		apply_system_transaction(
			LedgerApi::apply_bridge_system_transaction,
			LedgerApi::construct_distribute_reserve_system_tx(1_000).unwrap(),
		);

		let (alice, bob) = ([0xa1u8; 32], [0xb0u8; 32]);
		let credits = LedgerApi::construct_distribute_night_reward_system_tx(vec![
			(600, alice, [1u8; 32]),
			(300, bob, [2u8; 32]),
		])
		.unwrap();
		assert_ok!(try_apply_system_transaction(
			LedgerApi::apply_rewards_system_transaction,
			credits
		));
		assert_ok!(try_apply_system_transaction(
			LedgerApi::apply_rewards_system_transaction,
			LedgerApi::construct_pay_block_rewards_to_treasury_system_tx(100).unwrap(),
		));

		let state_key = StateKey::<Test>::get();
		assert_eq!(LedgerApi::get_unclaimed_amount(&state_key, &alice), Ok(600));
		assert_eq!(LedgerApi::get_unclaimed_amount(&state_key, &bob), Ok(300));

		// The pool is empty now: a further credit is refused.
		let too_much =
			LedgerApi::construct_distribute_night_reward_system_tx(vec![(1, alice, [3u8; 32])])
				.unwrap();
		assert!(
			try_apply_system_transaction(LedgerApi::apply_rewards_system_transaction, too_much)
				.is_err()
		);
	})
}

#[test]
fn a_rolled_back_storage_transaction_undoes_an_applied_reward_credit() {
	use frame_support::storage::{TransactionOutcome, with_transaction};
	use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());
		apply_system_transaction(
			LedgerApi::apply_bridge_system_transaction,
			LedgerApi::construct_distribute_reserve_system_tx(1_000).unwrap(),
		);
		let alice = [0xa1u8; 32];
		let credit = |nonce| {
			LedgerApi::construct_distribute_night_reward_system_tx(vec![(500, alice, nonce)])
		};

		// As a refused settlement chunk is: applied, then rolled back with its storage transaction.
		let _ =
			with_transaction(|| -> TransactionOutcome<Result<(), sp_runtime::DispatchError>> {
				assert_ok!(try_apply_system_transaction(
					LedgerApi::apply_rewards_system_transaction,
					credit([1u8; 32]).unwrap()
				));
				TransactionOutcome::Rollback(Ok(()))
			});
		let state_key = StateKey::<Test>::get();
		assert_eq!(
			LedgerApi::get_unclaimed_amount(&state_key, &alice),
			Err(LedgerApiError::BeneficiaryNotFound)
		);

		// Retried with the same nonce, it applies once.
		assert_ok!(try_apply_system_transaction(
			LedgerApi::apply_rewards_system_transaction,
			credit([1u8; 32]).unwrap()
		));
		assert_eq!(LedgerApi::get_unclaimed_amount(&StateKey::<Test>::get(), &alice), Ok(500));
	})
}

#[test]
fn the_rewards_and_bridge_paths_each_refuse_the_other_s_system_transactions() {
	use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;
	use midnight_node_ledger::types::active_version::SystemTransactionError;

	mock::new_test_ext().execute_with(|| {
		init_ledger_state(BlockContext::default());
		let not_allowed = |result: Result<(), LedgerApiError>| {
			matches!(
				result,
				Err(LedgerApiError::Transaction(TransactionError::SystemTransaction(
					SystemTransactionError::NotAllowedForCaller
				)))
			)
		};

		for bridge_tx in [
			LedgerApi::construct_distribute_reserve_system_tx(0).unwrap(),
			LedgerApi::construct_unlock_to_treasury_system_tx(0).unwrap(),
			LedgerApi::construct_distribute_night_cardano_bridge_system_tx(
				0, &[0u8; 32], [0u8; 32],
			)
			.unwrap(),
		] {
			assert!(not_allowed(try_apply_system_transaction(
				LedgerApi::apply_rewards_system_transaction,
				bridge_tx
			)));
		}
		for rewards_tx in [
			LedgerApi::construct_distribute_night_reward_system_tx(vec![(0, [0u8; 32], [0u8; 32])])
				.unwrap(),
			LedgerApi::construct_pay_block_rewards_to_treasury_system_tx(0).unwrap(),
		] {
			assert!(not_allowed(try_apply_system_transaction(
				LedgerApi::apply_bridge_system_transaction,
				rewards_tx
			)));
		}
	})
}
// grcov-excl-stop

/// A payload far inside the byte limit is still refused when it declares too many nodes.
#[test]
fn declared_node_count_is_capped() {
	mock::new_test_ext().execute_with(|| {
		// Declares 20,000 nodes in a few dozen bytes, so only the node cap can reject it.
		let mut dense = b"midnight:transaction[v12](proof):".to_vec();
		dense.extend(((20_000u32 << 2) | 0b10).to_le_bytes());

		assert_matches!(
			mock::Midnight::get_decoded_transaction(&dense),
			Err(LedgerApiError::Transaction(TransactionError::Malformed(
				MalformedError::TransactionTooLarge
			)))
		);

		// A realistic count gets past the cap and fails on content instead.
		let mut sparse = b"midnight:transaction[v12](proof):".to_vec();
		sparse.extend(((43u32 << 2) | 0b10).to_le_bytes());
		assert_matches!(
			mock::Midnight::get_decoded_transaction(&sparse),
			Err(LedgerApiError::Deserialization(_))
		);
	});
}

/// The node cap must bind first, or the item cap would refuse transactions the ledger accepts
/// and blocks can carry.
#[test]
fn the_node_cap_binds_before_the_item_cap() {
	use sp_core::Get;

	mock::new_test_ext().execute_with(|| {
		let items = <<Test as crate::Config>::MaxDecodedTxItems as Get<u32>>::get();
		assert!(crate::MaxTransactionNodes::<Test>::get() / crate::NODES_PER_OPERATION < items);

		let too_many = items * crate::NODES_PER_OPERATION;
		frame_support::assert_noop!(
			mock::Midnight::set_max_transaction_nodes(RawOrigin::Root.into(), too_many),
			crate::Error::<Test>::MaxTransactionNodesExceedsItemCap
		);
		assert_ok!(mock::Midnight::set_max_transaction_nodes(RawOrigin::Root.into(), too_many - 1));
	});
}

#[test]
fn governance_can_lower_the_node_cap() {
	mock::new_test_ext().execute_with(|| {
		let mut tx = b"midnight:transaction[v12](proof):".to_vec();
		tx.extend(((100u16 << 2) | 0b01).to_le_bytes());

		frame_support::assert_noop!(
			mock::Midnight::set_max_transaction_nodes(RuntimeOrigin::none(), 99),
			sp_runtime::DispatchError::BadOrigin
		);
		assert_ok!(mock::Midnight::set_max_transaction_nodes(RawOrigin::Root.into(), 99));
		assert_matches!(
			mock::Midnight::get_decoded_transaction(&tx),
			Err(LedgerApiError::Transaction(TransactionError::Malformed(
				MalformedError::TransactionTooLarge
			)))
		);
	});
}

#[test]
fn tx_cost_bounded_by_normal_dispatch_budget() {
	// send_mn_transaction is DispatchClass::Normal (the default).
	// Normal extrinsics are limited to NORMAL_DISPATCH_RATIO (75%) of max_block.
	//
	// get_transaction_cost maps ledger normalized cost to Substrate weight by
	// scaling against a weight budget. That budget must be the Normal dispatch
	// class max_total, not max_block, otherwise:
	// - A tx at >75% of any ledger dimension gets weight exceeding the Normal cap
	// - Substrate rejects it even though the ledger considers it valid
	// - post_block_update fullness for user-only blocks can never exceed ~75%
	//
	// The maximum possible gas_cost is the budget parameter itself (when a tx
	// saturates a ledger dimension). Verify real transactions are within bounds.
	mock::new_test_ext().execute_with(|| {
		let (tx, block_context) =
			midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
		init_ledger_state(block_context.into());

		let gas_cost = mock::Midnight::get_transaction_cost(&tx).unwrap();

		let weights =
			<<Test as frame_system::Config>::BlockWeights as frame_support::traits::Get<
				frame_system::limits::BlockWeights,
			>>::get();
		let normal_budget = weights
			.get(frame_support::dispatch::DispatchClass::Normal)
			.max_total
			.unwrap_or(weights.max_block)
			.ref_time();

		assert!(
			gas_cost <= normal_budget,
			"Transaction gas cost ({gas_cost}) exceeds Normal dispatch budget ({normal_budget}). \
			 get_transaction_cost must scale against the Normal class budget, not max_block."
		);
	});
}
