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

use crate::mock::*;
use crate::*;
use frame_support::{assert_noop, assert_ok, traits::ConstU32};
use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;
use midnight_primitives::BridgeRecipient;
use pallet_partner_chains_bridge::{TransferHandler, TransferHandlerError};
use sidechain_domain::{McBlockHash, McTxHash, UtxoId};
use sp_partner_chains_bridge::*;
use sp_runtime::{BoundedVec, BuildStorage, DispatchError};

fn sort_hashes(mut v: Vec<McTxHash>) -> Vec<McTxHash> {
	v.sort_by_key(|h| h.0);
	v
}

fn recipient() -> BridgeRecipient {
	BridgeRecipient::try_from(Vec::from([2u8; 32])).unwrap()
}

fn addressed_transfer() -> BridgeTransferV1<BridgeRecipient> {
	BridgeTransferV1 {
		amount: 100,
		recipient: TransferRecipient::Address { recipient: recipient() },
		mc_tx_hash: McTxHash([1; 32]),
	}
}

fn reserve_state(curve_remaining_star: u128, next_interval_start_ms: u64) -> ReserveRewardState {
	ReserveRewardState {
		curve_remaining_star,
		cumulative_released_star: 1_000 - curve_remaining_star,
		next_interval_start_ms,
		paused: false,
	}
}

/// A release with the Reserve state before and after it.
fn reserve_transfer() -> BridgeTransferV1<BridgeRecipient> {
	BridgeTransferV1 {
		amount: 200,
		mc_tx_hash: McTxHash([2; 32]),
		recipient: TransferRecipient::Reserve {
			release: ReserveRelease {
				cardano_block_hash: McBlockHash([7; 32]),
				cardano_block_number: 70,
				reserve_input: Some(UtxoId::new([6; 32], 0)),
				state_before: Some(reserve_state(1_000, 21_600_000)),
				state_after: Some(reserve_state(800, 43_200_000)),
			},
		},
	}
}

fn invalid_transfer() -> BridgeTransferV1<BridgeRecipient> {
	BridgeTransferV1 {
		amount: 300,
		mc_tx_hash: McTxHash([3; 32]),
		recipient: TransferRecipient::Invalid,
	}
}

// It is valid from partner-chains-bridge-pallet perspective, but amount is below threshold of 99.
fn subminimal_transfer() -> BridgeTransferV1<BridgeRecipient> {
	BridgeTransferV1 {
		amount: 90,
		mc_tx_hash: McTxHash([4; 32]),
		recipient: TransferRecipient::Address { recipient: recipient() },
	}
}

// A 'Reserve' transfer below the same threshold. The minimum does not apply to it, because
// nothing is paid out to an address, so it must not be treated as subminimal.
fn subminimal_reserve_transfer() -> BridgeTransferV1<BridgeRecipient> {
	BridgeTransferV1 {
		amount: 90,
		mc_tx_hash: McTxHash([5; 32]),
		// A transaction without a Reserve state.
		recipient: TransferRecipient::Reserve {
			release: ReserveRelease {
				cardano_block_hash: McBlockHash([8; 32]),
				cardano_block_number: 80,
				reserve_input: None,
				state_before: None,
				state_after: None,
			},
		},
	}
}

fn approve(hash: McTxHash) {
	pallet::ApprovedMcTxHashes::<Test>::insert(hash, ());
}

#[test]
fn emits_events() {
	new_test_ext().execute_with(|| {
		// Frame system drops events from block 0.
		frame_system::Pallet::<Test>::set_block_number(1);
		approve(McTxHash([1; 32]));
		assert_ok!(C2MBridge::handle_incoming_transfer(addressed_transfer()));
		assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
		assert_ok!(C2MBridge::handle_incoming_transfer(invalid_transfer()));

		let events = frame_system::Pallet::<Test>::read_events_for_pallet::<Event<Test>>();

		let expected = vec![
			Event::UserTransfer {
				mc_tx_hash: McTxHash([1; 32]),
				amount: 100,
				recipient: recipient(),
				midnight_tx_hash: [0u8; 32],
			},
			Event::ReserveTransfer {
				mc_tx_hash: McTxHash([2; 32]),
				amount: 200,
				midnight_tx_hash: [1u8; 32],
			},
			Event::InvalidTransfer {
				mc_tx_hash: McTxHash([3; 32]),
				amount: 300,
				midnight_tx_hash: [2u8; 32],
			},
		];

		assert_eq!(events, expected);
	})
}

#[test]
fn nonce_influences_addressed_transfers() {
	new_test_ext().execute_with(|| {
		let first = BridgeTransferV1 { mc_tx_hash: McTxHash([10; 32]), ..addressed_transfer() };
		let second = BridgeTransferV1 { mc_tx_hash: McTxHash([11; 32]), ..addressed_transfer() };
		approve(first.mc_tx_hash);
		approve(second.mc_tx_hash);
		assert_ok!(C2MBridge::handle_incoming_transfer(first));
		assert_ok!(C2MBridge::handle_incoming_transfer(second));
		let transfers = mock_pallet::Transfers::<Test>::get();
		let [first, second] = transfers.as_slice() else {
			panic!("expected exactly two transfers");
		};
		assert_ne!(first, second);
	})
}

#[test]
fn unapproved_user_transfer_routes_to_treasury() {
	new_test_ext().execute_with(|| {
		frame_system::Pallet::<Test>::set_block_number(1);
		// No approval inserted for `addressed_transfer().mc_tx_hash`.
		assert_ok!(C2MBridge::handle_incoming_transfer(addressed_transfer()));

		let events = frame_system::Pallet::<Test>::read_events_for_pallet::<Event<Test>>();
		assert_eq!(
			events,
			vec![Event::UnapprovedTransfer {
				mc_tx_hash: McTxHash([1; 32]),
				amount: 100,
				recipient: recipient(),
				midnight_tx_hash: [0u8; 32],
			}]
		);
	})
}

#[test]
fn approval_is_consumed_on_user_transfer() {
	new_test_ext().execute_with(|| {
		frame_system::Pallet::<Test>::set_block_number(1);
		let tx = addressed_transfer();
		approve(tx.mc_tx_hash);
		assert!(pallet::ApprovedMcTxHashes::<Test>::contains_key(tx.mc_tx_hash));

		// First delivery is approved -> consumes the approval.
		assert_ok!(C2MBridge::handle_incoming_transfer(tx.clone()));
		assert!(!pallet::ApprovedMcTxHashes::<Test>::contains_key(tx.mc_tx_hash));

		// Second delivery of the same Cardano tx hash is unapproved.
		assert_ok!(C2MBridge::handle_incoming_transfer(tx));

		let events = frame_system::Pallet::<Test>::read_events_for_pallet::<Event<Test>>();
		assert_eq!(
			events,
			vec![
				Event::UserTransfer {
					mc_tx_hash: McTxHash([1; 32]),
					amount: 100,
					recipient: recipient(),
					midnight_tx_hash: [0u8; 32],
				},
				Event::UnapprovedTransfer {
					mc_tx_hash: McTxHash([1; 32]),
					amount: 100,
					recipient: recipient(),
					midnight_tx_hash: [1u8; 32],
				},
			]
		);
	})
}

fn set_executor_fails(fails: bool) {
	mock_pallet::ExecutorFails::<Test>::put(fails);
}

#[test]
fn failed_ledger_execution_is_reported_to_the_bridge_pallet() {
	new_test_ext().execute_with(|| {
		frame_system::Pallet::<Test>::set_block_number(1);
		set_executor_fails(true);

		let tx = addressed_transfer();
		approve(tx.mc_tx_hash);
		assert_eq!(C2MBridge::handle_incoming_transfer(tx), Err(TransferHandlerError::Retriable));
		assert_eq!(
			C2MBridge::handle_incoming_transfer(reserve_transfer()),
			Err(TransferHandlerError::Retriable)
		);
		assert_eq!(
			C2MBridge::handle_incoming_transfer(invalid_transfer()),
			Err(TransferHandlerError::Retriable)
		);
		// An unapproved user transfer is routed to the treasury, which fails the same way.
		assert_eq!(
			C2MBridge::handle_incoming_transfer(BridgeTransferV1 {
				mc_tx_hash: McTxHash([9; 32]),
				..addressed_transfer()
			}),
			Err(TransferHandlerError::Retriable)
		);

		assert!(subminimal_events().is_empty());
	})
}

#[test]
fn approval_is_not_consumed_by_a_failed_user_transfer() {
	new_test_ext().execute_with(|| {
		frame_system::Pallet::<Test>::set_block_number(1);
		let tx = addressed_transfer();
		approve(tx.mc_tx_hash);

		set_executor_fails(true);
		assert_eq!(
			C2MBridge::handle_incoming_transfer(tx.clone()),
			Err(TransferHandlerError::Retriable)
		);

		assert!(pallet::ApprovedMcTxHashes::<Test>::contains_key(tx.mc_tx_hash));

		// Retrying once the ledger accepts transactions again credits the recipient.
		set_executor_fails(false);
		assert_ok!(C2MBridge::handle_incoming_transfer(tx.clone()));
		assert!(!pallet::ApprovedMcTxHashes::<Test>::contains_key(tx.mc_tx_hash));
		assert_eq!(
			subminimal_events(),
			vec![Event::UserTransfer {
				mc_tx_hash: tx.mc_tx_hash,
				amount: 100,
				recipient: recipient(),
				midnight_tx_hash: [0u8; 32],
			}],
		);
	})
}

#[test]
fn failed_subminimal_flush_keeps_the_accumulator() {
	new_test_ext().execute_with(|| {
		frame_system::Pallet::<Test>::set_block_number(1);
		set_flush_threshold(100);

		// sum = 90, no flush yet.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);

		// sum would be 180 > 100, so this one flushes — and the flush fails.
		set_executor_fails(true);
		assert_eq!(
			C2MBridge::handle_incoming_transfer(subminimal_transfer()),
			Err(TransferHandlerError::Retriable)
		);
		// The failing transfer is not accounted for, so re-handling it can't double count it.
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
		assert!(subminimal_events().is_empty());

		// Retry flushes both transfers exactly once.
		set_executor_fails(false);
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 0, sum: 0 }
		);
		assert_eq!(
			subminimal_events(),
			vec![Event::SubminimalFlushTransfer {
				amount: 180,
				count: 2,
				midnight_tx_hash: [0u8; 32],
			}],
		);
	})
}

#[test]
fn subminimal_transfer_handling() {
	new_test_ext().execute_with(|| {
		pallet::SubminimalTransfersConfiguration::<Test>::set(SubminimalTransfersConfig {
			subminimal_transfers_flush_threshold: 250,
		});
		//90
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
		assert!(frame_system::Pallet::<Test>::events().is_empty());
		//180
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 2, sum: 180 }
		);
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
		//270 > 250. Should flush everything in one transfer.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 0, sum: 0 }
		);
		assert_eq!(mock_pallet::Transfers::<Test>::get().len(), 1);

		let events: Vec<_> =
			frame_system::Pallet::<Test>::events().into_iter().map(|e| e.event).collect();
		let expected: Vec<<mock::Test as frame_system::Config>::RuntimeEvent> =
			vec![mock::RuntimeEvent::C2MBridge(Event::SubminimalFlushTransfer {
				amount: 270,
				count: 3,
				midnight_tx_hash: [0u8; 32],
			})];

		assert_eq!(events, expected);
	})
}

fn set_flush_threshold(threshold: u64) {
	pallet::SubminimalTransfersConfiguration::<Test>::set(SubminimalTransfersConfig {
		subminimal_transfers_flush_threshold: threshold,
	});
}

fn subminimal_events() -> Vec<Event<Test>> {
	frame_system::Pallet::<Test>::read_events_for_pallet::<Event<Test>>()
}

#[test]
fn subminimal_no_flush_just_below_threshold() {
	new_test_ext().execute_with(|| {
		// sum = 180, threshold = 181 → 180 > 181 is false, no flush.
		set_flush_threshold(181);
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 2, sum: 180 }
		);
		assert!(subminimal_events().is_empty());
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
	})
}

#[test]
fn subminimal_no_flush_at_exact_threshold() {
	new_test_ext().execute_with(|| {
		// sum = 180, threshold = 180 → strict `sum > threshold` is false, no flush.
		set_flush_threshold(180);
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 2, sum: 180 }
		);
		assert!(subminimal_events().is_empty());
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
	})
}

#[test]
fn subminimal_flushes_just_above_threshold() {
	new_test_ext().execute_with(|| {
		// sum = 180, threshold = 179 → 180 > 179 is true, flush.
		set_flush_threshold(179);
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 0, sum: 0 }
		);
		assert_eq!(mock_pallet::Transfers::<Test>::get().len(), 1);
		assert_eq!(
			subminimal_events(),
			vec![Event::SubminimalFlushTransfer {
				amount: 180,
				count: 2,
				midnight_tx_hash: [0u8; 32],
			}],
		);
	})
}

#[test]
fn subminimal_state_resets_after_flush_and_accumulates_again() {
	new_test_ext().execute_with(|| {
		set_flush_threshold(180);
		// Accumulate to (count=2, sum=180) — no flush at strict equality.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 2, sum: 180 }
		);
		// 3rd transfer pushes sum to 270 > 180 → flush, storage reset.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 0, sum: 0 }
		);
		assert_eq!(mock_pallet::Transfers::<Test>::get().len(), 1);

		// New subminimal after a flush must restart the accumulator from zero,
		// not inherit any residue from the prior cycle.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);
		// Still only the flush from the first cycle — the 4th transfer must
		// not have produced a second system tx.
		assert_eq!(mock_pallet::Transfers::<Test>::get().len(), 1);
		assert_eq!(
			subminimal_events(),
			vec![Event::SubminimalFlushTransfer {
				amount: 270,
				count: 3,
				midnight_tx_hash: [0u8; 32],
			}],
		);
	})
}

#[test]
fn subminimal_invalid_recipient_accumulates_not_unlocks() {
	new_test_ext().execute_with(|| {
		// `handle_incoming_transfer` routes by amount before recipient kind,
		// so a subminimal `Invalid` transfer accumulates rather than emitting
		// `InvalidTransfer` / `UnlockToTreasury`.
		set_flush_threshold(1_000);
		let transfer = BridgeTransferV1 {
			amount: 90,
			mc_tx_hash: McTxHash([42; 32]),
			recipient: TransferRecipient::Invalid,
		};
		assert_ok!(C2MBridge::handle_incoming_transfer(transfer));

		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);
		assert!(subminimal_events().is_empty());
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
	})
}

#[test]
fn subminimal_unapproved_user_accumulates_not_unlocks() {
	new_test_ext().execute_with(|| {
		// Same routing argument as the invalid-recipient case: an addressed
		// subminimal with no governance approval must accumulate, not emit
		// `UnapprovedTransfer`.
		set_flush_threshold(1_000);
		let transfer = BridgeTransferV1 {
			amount: 90,
			mc_tx_hash: McTxHash([7; 32]),
			recipient: TransferRecipient::Address { recipient: recipient() },
		};
		assert!(!pallet::ApprovedMcTxHashes::<Test>::contains_key(transfer.mc_tx_hash));
		assert_ok!(C2MBridge::handle_incoming_transfer(transfer));

		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);
		assert!(subminimal_events().is_empty());
		assert!(mock_pallet::Transfers::<Test>::get().is_empty());
	})
}

#[test]
fn subminimal_reserve_transfer_is_distributed_not_accumulated() {
	new_test_ext().execute_with(|| {
		// Frame system drops events from block 0.
		frame_system::Pallet::<Test>::set_block_number(1);
		set_flush_threshold(1_000);

		// A subminimal addressed transfer accumulates, as it always did.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);

		// A 'Reserve' transfer of the very same amount is distributed straight away.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_reserve_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 },
			"a 'Reserve' transfer must not enter the subminimal accumulator"
		);

		assert_eq!(
			frame_system::Pallet::<Test>::read_events_for_pallet::<Event<Test>>(),
			vec![Event::ReserveTransfer {
				mc_tx_hash: McTxHash([5; 32]),
				amount: 90,
				midnight_tx_hash: [0u8; 32],
			}]
		);
	})
}

#[test]
fn subminimal_reserve_transfer_distributes_the_reserve_rather_than_unlocking_to_treasury() {
	new_test_ext().execute_with(|| {
		set_flush_threshold(1_000);
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_reserve_transfer()));

		// The two system transactions debit different pools, so the one that is produced
		// decides where the amount comes from as well as where it goes. It has to be the
		// reserve distribution, exactly as for a transfer above the minimum.
		let expected: BoundedVec<u8, MaxTxLength> =
			LedgerApi::construct_distribute_reserve_system_tx(90)
				.unwrap()
				.try_into()
				.unwrap();
		assert_eq!(mock_pallet::Transfers::<Test>::get(), vec![expected]);
	})
}

#[test]
fn regular_transfer_does_not_disturb_subminimal_accumulator() {
	new_test_ext().execute_with(|| {
		set_flush_threshold(1_000);
		// Seed the accumulator.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);

		// A regular approved User transfer interleaves; it must take the
		// regular path (system tx + UserTransfer event) and leave the
		// subminimal accumulator untouched.
		let tx = addressed_transfer();
		approve(tx.mc_tx_hash);
		assert_ok!(C2MBridge::handle_incoming_transfer(tx));
		assert_eq!(mock_pallet::Transfers::<Test>::get().len(), 1);
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 1, sum: 90 }
		);

		// Next subminimal continues accumulating from where it left off.
		assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_transfer()));
		assert_eq!(
			pallet::SubminimalTransfers::<Test>::get(),
			SubminimalTransfersState { count: 2, sum: 180 }
		);
		// Still just the one regular system tx — no flush.
		assert_eq!(mock_pallet::Transfers::<Test>::get().len(), 1);
		assert_eq!(
			subminimal_events(),
			vec![Event::UserTransfer {
				mc_tx_hash: McTxHash([1; 32]),
				amount: 100,
				recipient: recipient(),
				midnight_tx_hash: [0u8; 32],
			}],
		);
	})
}

fn batch(hashes: Vec<McTxHash>) -> BoundedVec<McTxHash, ConstU32<MAX_APPROVALS_PER_BATCH>> {
	BoundedVec::try_from(hashes).expect("batch exceeds bound")
}

#[test]
fn add_approved_mc_tx_hashes_requires_governance_origin() {
	new_test_ext().execute_with(|| {
		let hashes = batch(vec![McTxHash([1; 32])]);
		assert_noop!(
			C2MBridge::add_approved_mc_tx_hashes(frame_system::RawOrigin::None.into(), hashes),
			DispatchError::BadOrigin,
		);
	})
}

#[test]
fn add_approved_mc_tx_hashes_inserts_unique_entries() {
	new_test_ext().execute_with(|| {
		let h1 = McTxHash([1; 32]);
		let h2 = McTxHash([2; 32]);
		let h3 = McTxHash([3; 32]);

		assert_ok!(C2MBridge::add_approved_mc_tx_hashes(
			frame_system::RawOrigin::Root.into(),
			batch(vec![h1, h2]),
		));
		// Re-submitting `h1` along with a new `h3` should only newly insert `h3`.
		assert_ok!(C2MBridge::add_approved_mc_tx_hashes(
			frame_system::RawOrigin::Root.into(),
			batch(vec![h1, h3]),
		));

		assert_eq!(
			sort_hashes(C2MBridge::get_approved_mc_tx_hashes()),
			sort_hashes(vec![h1, h2, h3])
		);
	})
}

#[test]
fn genesis_initializes_approved_mc_tx_hashes() {
	let h1 = McTxHash([7; 32]);
	let h2 = McTxHash([8; 32]);

	let mut ext: sp_io::TestExternalities = {
		let mut storage = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();
		pallet::GenesisConfig::<Test> { approved_txs: vec![h1, h2], ..Default::default() }
			.assimilate_storage(&mut storage)
			.unwrap();
		storage.into()
	};

	ext.execute_with(|| {
		assert_eq!(sort_hashes(C2MBridge::get_approved_mc_tx_hashes()), sort_hashes(vec![h1, h2]));
	})
}

#[test]
fn genesis_config_approved_txs_is_optional() {
	// Absent field deserializes to an empty vec.
	let config: pallet::GenesisConfig<Test> = serde_json::from_str(
		r#"{"subminimalTransfersConfig":{"subminimal_transfers_flush_threshold":0},"marker":null}"#,
	)
	.expect("approved_txs must be optional");
	assert!(config.approved_txs.is_empty());
}

#[test]
fn genesis_config_approved_txs_are_hex_encoded() {
	// Present field is an array of hex strings (not an array of numbers).
	let config: pallet::GenesisConfig<Test> = serde_json::from_str(
		r#"{"subminimalTransfersConfig":{"subminimal_transfers_flush_threshold":0},"approvedTxs":["0x0101010101010101010101010101010101010101010101010101010101010101"],"marker":null}"#,
	)
	.expect("hex string array must deserialize");
	assert_eq!(config.approved_txs, vec![McTxHash([1; 32])]);
}

#[cfg(feature = "decentralization")]
mod reserve_releases {
	use super::*;
	use crate::{ReserveReleaseObservation, SettlementExceedsReleased};

	#[test]
	fn each_release_is_recorded_with_the_running_total() {
		new_test_ext().execute_with(|| {
			assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
			frame_system::Pallet::<Test>::set_block_number(2);
			assert_ok!(C2MBridge::handle_incoming_transfer(subminimal_reserve_transfer()));

			assert_eq!(
				C2MBridge::reserve_releases(0, 10),
				vec![
					ReserveReleaseObservation {
						cardano_transaction_id: McTxHash([2; 32]),
						reserve_input_reference: Some(UtxoId::new([6; 32], 0)),
						interval_start_ms: Some(21_600_000),
						release_delta_star: 200,
						cumulative_released_star: 200,
						curve_remaining_star: Some(800),
						cardano_block_hash: McBlockHash([7; 32]),
						cardano_block_number: 70,
						observed_at_midnight_block: 1,
					},
					ReserveReleaseObservation {
						cardano_transaction_id: McTxHash([5; 32]),
						reserve_input_reference: None,
						interval_start_ms: None,
						release_delta_star: 90,
						cumulative_released_star: 290,
						curve_remaining_star: None,
						cardano_block_hash: McBlockHash([8; 32]),
						cardano_block_number: 80,
						observed_at_midnight_block: 2,
					},
				]
			);
			assert_eq!(C2MBridge::reserve_releases(1, 10).len(), 1);
			assert_eq!(C2MBridge::reserve_releases(0, 1).len(), 1);
			assert_eq!(C2MBridge::unassigned_released(), 290);
		});
	}

	#[test]
	fn a_release_the_ledger_did_not_apply_is_not_recorded() {
		new_test_ext().execute_with(|| {
			set_executor_fails(true);
			assert_eq!(
				C2MBridge::handle_incoming_transfer(reserve_transfer()),
				Err(TransferHandlerError::Retriable)
			);
			assert!(C2MBridge::reserve_releases(0, 10).is_empty());
			assert_eq!(C2MBridge::unassigned_released(), 0);
		});
	}

	#[test]
	fn other_transfers_release_nothing() {
		new_test_ext().execute_with(|| {
			approve(McTxHash([1; 32]));
			assert_ok!(C2MBridge::handle_incoming_transfer(addressed_transfer()));
			assert_ok!(C2MBridge::handle_incoming_transfer(invalid_transfer()));
			assert_eq!(C2MBridge::unassigned_released(), 0);
		});
	}

	#[test]
	fn settlement_never_exceeds_what_is_released() {
		new_test_ext().execute_with(|| {
			assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
			assert_eq!(C2MBridge::note_settled(150), Ok(()));
			assert_eq!(C2MBridge::unassigned_released(), 50);
			assert_eq!(C2MBridge::note_settled(51), Err(SettlementExceedsReleased));
			assert_eq!(C2MBridge::unassigned_released(), 50);
		});
	}
}
