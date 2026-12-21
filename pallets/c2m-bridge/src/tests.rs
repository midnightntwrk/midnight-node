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
				kind: ReserveSpendKind::Release,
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
		recipient: TransferRecipient::Reserve {
			release: ReserveRelease {
				cardano_block_hash: McBlockHash([8; 32]),
				cardano_block_number: 80,
				reserve_input: Some(UtxoId::new([5; 32], 0)),
				// A first release of a fifth of 450 left.
				state_before: Some(ReserveRewardState {
					curve_remaining_star: 450,
					cumulative_released_star: 0,
					next_interval_start_ms: 21_600_000,
					paused: false,
				}),
				state_after: Some(ReserveRewardState {
					curve_remaining_star: 360,
					cumulative_released_star: 90,
					next_interval_start_ms: 43_200_000,
					paused: false,
				}),
				kind: ReserveSpendKind::Release,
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

/// Without decentralization a release is moved as it comes, but an unexpected spend is not.
#[cfg(not(feature = "decentralization"))]
#[test]
fn an_unexpected_reserve_spend_moves_nothing() {
	new_test_ext().execute_with(|| {
		let mut transfer = reserve_transfer();
		if let TransferRecipient::Reserve { release } = &mut transfer.recipient {
			release.kind = ReserveSpendKind::Unexpected;
		}
		let applied = mock::mock_pallet::TransfersCount::<Test>::get();
		assert_ok!(C2MBridge::handle_incoming_transfer(transfer));
		assert_eq!(mock::mock_pallet::TransfersCount::<Test>::get(), applied);
		assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
		assert_eq!(mock::mock_pallet::TransfersCount::<Test>::get(), applied + 1);
	});
}

#[cfg(feature = "decentralization")]
mod reserve_releases {
	use super::*;
	use crate::{
		LastReleaseState, ReserveReleaseObservationV1, SettlementExceedsReleased,
		UnmirroredRelease, VersionedReserveReleaseObservation,
	};
	use pallet_rewards::HaltReason;
	use parity_scale_codec::{Decode, Encode};

	/// A release by Cardano transaction `[byte; 32]` of `amount` between two Reserve states.
	fn release(
		byte: u8,
		amount: u64,
		before: Option<ReserveRewardState>,
		after: Option<ReserveRewardState>,
	) -> BridgeTransferV1<BridgeRecipient> {
		BridgeTransferV1 {
			amount,
			mc_tx_hash: McTxHash([byte; 32]),
			recipient: TransferRecipient::Reserve {
				release: ReserveRelease {
					cardano_block_hash: McBlockHash([byte; 32]),
					cardano_block_number: u32::from(byte),
					reserve_input: Some(UtxoId::new([byte; 32], 0)),
					state_before: before,
					state_after: after,
					kind: ReserveSpendKind::Release,
				},
			},
		}
	}

	/// An unexpected spend of the Reserve by Cardano transaction `[byte; 32]`, of `amount` out of
	/// it, between two Reserve states.
	fn unexpected(
		byte: u8,
		amount: u64,
		before: Option<ReserveRewardState>,
		after: Option<ReserveRewardState>,
	) -> BridgeTransferV1<BridgeRecipient> {
		let mut transfer = release(byte, amount, before, after);
		if let TransferRecipient::Reserve { release } = &mut transfer.recipient {
			release.kind = ReserveSpendKind::Unexpected;
		}
		transfer
	}

	/// The release after [`reserve_transfer`]: a fifth of 800, from 800 left to 640.
	fn second_release() -> BridgeTransferV1<BridgeRecipient> {
		release(10, 160, Some(reserve_state(800, 43_200_000)), Some(reserve_state(640, 64_800_000)))
	}

	fn distributions() -> u32 {
		u32::from(mock::mock_pallet::TransfersCount::<Test>::get())
	}

	#[test]
	fn each_release_is_recorded_with_the_running_total() {
		new_test_ext().execute_with(|| {
			assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
			frame_system::Pallet::<Test>::set_block_number(2);
			assert_ok!(C2MBridge::handle_incoming_transfer(second_release()));

			assert_eq!(
				C2MBridge::reserve_releases(0, 10),
				vec![
					VersionedReserveReleaseObservation::V1(ReserveReleaseObservationV1 {
						cardano_transaction_id: McTxHash([2; 32]),
						interval_start_ms: 21_600_000,
						release_delta_star: 200,
						cumulative_released_star: 200,
						curve_remaining_star: 800,
						cardano_block_hash: McBlockHash([7; 32]),
						cardano_block_number: 70,
						observed_at_midnight_block: 1,
					}),
					VersionedReserveReleaseObservation::V1(ReserveReleaseObservationV1 {
						cardano_transaction_id: McTxHash([10; 32]),
						interval_start_ms: 43_200_000,
						release_delta_star: 160,
						cumulative_released_star: 360,
						curve_remaining_star: 640,
						cardano_block_hash: McBlockHash([10; 32]),
						cardano_block_number: 10,
						observed_at_midnight_block: 2,
					}),
				]
			);
			assert_eq!(C2MBridge::reserve_releases(1, 10).len(), 1);
			assert_eq!(C2MBridge::reserve_releases(0, 1).len(), 1);
			assert_eq!(C2MBridge::unassigned_released(), 360);
			assert_eq!(LastReleaseState::<Test>::get(), Some(reserve_state(640, 64_800_000)));
			assert!(halts().is_empty());
		});
	}

	/// Asserts that `transfer` is accepted, not mirrored, queued and halts for `fault`.
	fn not_mirrored(transfer: BridgeTransferV1<BridgeRecipient>, fault: HaltReason) {
		let (mc_tx_hash, amount) = (transfer.mc_tx_hash, transfer.amount);
		let released = C2MBridge::unassigned_released();
		let applied = distributions();
		assert_ok!(C2MBridge::handle_incoming_transfer(transfer));
		assert_eq!(distributions(), applied, "no DistributeReserve");
		assert_eq!(C2MBridge::unassigned_released(), released);
		assert_eq!(halts().last(), Some(&(fault, Some(mc_tx_hash))));
		let queued = C2MBridge::unmirrored_releases();
		assert_eq!(
			queued.last().map(|u| (u.cardano_transaction_id, u.amount, u.fault)),
			Some((mc_tx_hash, amount, fault))
		);
	}

	#[test]
	fn a_release_without_states_is_not_mirrored() {
		new_test_ext().execute_with(|| {
			not_mirrored(release(3, 90, None, None), HaltReason::ReleaseWithoutState);
		});
	}

	#[test]
	fn a_paused_release_is_not_mirrored() {
		new_test_ext().execute_with(|| {
			let mut before = reserve_state(1_000, 21_600_000);
			before.paused = true;
			not_mirrored(
				release(3, 200, Some(before), Some(reserve_state(800, 43_200_000))),
				HaltReason::ReleaseWhilePaused,
			);
		});
	}

	#[test]
	fn a_repeated_or_skipping_release_is_not_mirrored() {
		new_test_ext().execute_with(|| {
			assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
			// The same release again, as after a Cardano rollback replayed it.
			not_mirrored(reserve_transfer(), HaltReason::ReleaseNotContinuous);
		});
		new_test_ext().execute_with(|| {
			// A first release that does not start where Midnight's `L` stands.
			not_mirrored(second_release(), HaltReason::ReleaseNotContinuous);
		});
	}

	#[test]
	fn a_release_of_another_amount_than_its_states_say_is_not_mirrored() {
		new_test_ext().execute_with(|| {
			not_mirrored(
				release(
					3,
					300,
					Some(reserve_state(1_000, 21_600_000)),
					Some(reserve_state(800, 43_200_000)),
				),
				HaltReason::ReleaseAmountMismatch,
			);
		});
		new_test_ext().execute_with(|| {
			// The interval does not move on.
			not_mirrored(
				release(
					3,
					200,
					Some(reserve_state(1_000, 21_600_000)),
					Some(reserve_state(800, 21_600_000)),
				),
				HaltReason::ReleaseAmountMismatch,
			);
		});
	}

	#[test]
	fn a_release_off_the_schedule_is_not_mirrored() {
		new_test_ext().execute_with(|| {
			// Consistent states, but 150 where a fifth of 1,000 is 200.
			not_mirrored(
				release(
					3,
					150,
					Some(reserve_state(1_000, 21_600_000)),
					Some(reserve_state(850, 43_200_000)),
				),
				HaltReason::ReleaseNotScheduled,
			);
		});
		new_test_ext().execute_with(|| {
			// The right amount, but the next interval two intervals on.
			not_mirrored(
				release(
					3,
					200,
					Some(reserve_state(1_000, 21_600_000)),
					Some(reserve_state(800, 64_800_000)),
				),
				HaltReason::ReleaseNotScheduled,
			);
		});
	}

	#[test]
	fn the_schedule_draws_the_ceiling_and_never_more_than_is_left() {
		let default = crate::DEFAULT_RELEASE_SCHEDULE;
		// The first release of the mainnet Reserve.
		assert_eq!(default.release_delta(6_000_000_000_873_988), Some(345_205_479_507));
		assert_eq!(default.release_delta(1), Some(1), "the last STAR is released whole");
		assert_eq!(default.release_delta(0), Some(0));
		let all = crate::ReleaseSchedule { release_factor_n: 3, release_factor_d: 2, ..default };
		assert_eq!(all.release_delta(10), Some(10), "never more than is left");
		let broken = crate::ReleaseSchedule { release_factor_d: 0, ..default };
		assert_eq!(broken.release_delta(10), None);
	}

	#[test]
	fn genesis_sets_a_schedule_and_without_one_the_default_holds() {
		let mut t = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();
		let local = crate::ReleaseSchedule {
			release_factor_n: 159_817_352,
			release_factor_d: 1_000_000_000_000_000,
			release_interval_ms: 60_000,
		};
		crate::GenesisConfig::<Test> {
			reserve_release_schedule: Some(local),
			..Default::default()
		}
		.assimilate_storage(&mut t)
		.unwrap();
		sp_io::TestExternalities::from(t).execute_with(|| {
			assert_eq!(C2MBridge::release_schedule(), local);
		});
		sp_io::TestExternalities::from(
			frame_system::GenesisConfig::<Test>::default().build_storage().unwrap(),
		)
		.execute_with(|| {
			assert_eq!(C2MBridge::release_schedule(), crate::DEFAULT_RELEASE_SCHEDULE);
		});
	}

	#[test]
	fn an_unexpected_spend_halts_even_when_it_looks_like_the_next_release() {
		new_test_ext().execute_with(|| {
			// States and amount of a valid first release, but not the shape of one on Cardano.
			not_mirrored(
				unexpected(
					3,
					200,
					Some(reserve_state(1_000, 21_600_000)),
					Some(reserve_state(800, 43_200_000)),
				),
				HaltReason::UnexpectedReserveSpend,
			);
			// The release after it waits for the reconciliation.
			not_mirrored(reserve_transfer(), HaltReason::ReleaseAfterUnmirrored);
		});
	}

	#[test]
	fn an_unexpected_spend_that_moves_no_night_still_halts() {
		new_test_ext().execute_with(|| {
			not_mirrored(
				unexpected(3, 0, Some(reserve_state(1_000, 21_600_000)), None),
				HaltReason::UnexpectedReserveSpend,
			);
		});
	}

	#[test]
	fn an_unexpected_spend_can_only_be_dropped_and_the_next_release_continues_its_state() {
		new_test_ext().execute_with(|| {
			not_mirrored(
				unexpected(
					3,
					200,
					Some(reserve_state(1_000, 21_600_000)),
					Some(reserve_state(800, 43_200_000)),
				),
				HaltReason::UnexpectedReserveSpend,
			);
			assert_noop!(
				C2MBridge::mirror_unmirrored_release(RuntimeOrigin::root()),
				Error::<Test>::NotARelease
			);
			assert_ok!(C2MBridge::drop_unmirrored_release(RuntimeOrigin::root()));
			assert_eq!(C2MBridge::unassigned_released(), 0);
			assert_eq!(LastReleaseState::<Test>::get(), Some(reserve_state(800, 43_200_000)));

			// What Cardano released next continues the state the spend left.
			let halted = halts().len();
			assert_ok!(C2MBridge::handle_incoming_transfer(second_release()));
			assert_eq!(C2MBridge::unassigned_released(), 160);
			assert_eq!(halts().len(), halted);
		});
	}

	#[test]
	fn every_release_after_one_not_mirrored_waits_too() {
		new_test_ext().execute_with(|| {
			not_mirrored(release(3, 90, None, None), HaltReason::ReleaseWithoutState);
			// A valid first release, which would otherwise be mirrored.
			not_mirrored(reserve_transfer(), HaltReason::ReleaseAfterUnmirrored);
			assert_eq!(C2MBridge::unmirrored_releases().len(), 2);
		});
	}

	#[test]
	fn governance_mirrors_or_drops_the_oldest_and_the_next_continues_from_it() {
		new_test_ext().execute_with(|| {
			assert_noop!(
				C2MBridge::mirror_unmirrored_release(RuntimeOrigin::root()),
				Error::<Test>::NoUnmirroredRelease
			);
			// A stateless release, then the first real one, wait.
			not_mirrored(release(3, 50, None, None), HaltReason::ReleaseWithoutState);
			not_mirrored(reserve_transfer(), HaltReason::ReleaseAfterUnmirrored);
			assert_noop!(
				C2MBridge::drop_unmirrored_release(RuntimeOrigin::signed(1)),
				sp_runtime::DispatchError::BadOrigin
			);

			// The reconciliation drops the first: its NIGHT is never mirrored.
			assert_ok!(C2MBridge::drop_unmirrored_release(RuntimeOrigin::root()));
			assert_eq!(C2MBridge::unassigned_released(), 0);
			// And mirrors the second.
			let applied = distributions();
			assert_ok!(C2MBridge::mirror_unmirrored_release(RuntimeOrigin::root()));
			assert_eq!(distributions(), applied + 1);
			assert_eq!(C2MBridge::unassigned_released(), 200);
			assert!(C2MBridge::unmirrored_releases().is_empty());
			assert_eq!(C2MBridge::reserve_releases(0, 10).len(), 1);

			// The next release continues the mirrored one, and is mirrored as usual.
			let halted = halts().len();
			assert_ok!(C2MBridge::handle_incoming_transfer(second_release()));
			assert_eq!(C2MBridge::unassigned_released(), 360);
			assert_eq!(halts().len(), halted);
		});
	}

	#[test]
	fn the_record_has_the_mips_fields_in_order_behind_version_tag_1() {
		new_test_ext().execute_with(|| {
			assert_ok!(C2MBridge::handle_incoming_transfer(reserve_transfer()));
			let record = C2MBridge::reserve_releases(0, 1).remove(0);
			let mut expected = vec![1u8];
			expected.extend([2u8; 32]);
			expected.extend(21_600_000u64.to_le_bytes());
			expected.extend(200u128.to_le_bytes());
			expected.extend(200u128.to_le_bytes());
			expected.extend(800u128.to_le_bytes());
			expected.extend([7u8; 32]);
			expected.extend(70u64.to_le_bytes());
			expected.extend(1u64.to_le_bytes());
			assert_eq!(record.encode(), expected);

			let mut unknown = expected.clone();
			unknown[0] = 2;
			assert!(VersionedReserveReleaseObservation::decode(&mut &unknown[..]).is_err());
		});
	}

	#[test]
	fn the_record_takes_the_cumulative_release_from_the_reserve_state() {
		new_test_ext().execute_with(|| {
			not_mirrored(release(3, 50, None, None), HaltReason::ReleaseWithoutState);
			not_mirrored(reserve_transfer(), HaltReason::ReleaseAfterUnmirrored);
			not_mirrored(second_release(), HaltReason::ReleaseAfterUnmirrored);
			assert_ok!(C2MBridge::drop_unmirrored_release(RuntimeOrigin::root()));
			assert_ok!(C2MBridge::drop_unmirrored_release(RuntimeOrigin::root()));
			assert_ok!(C2MBridge::mirror_unmirrored_release(RuntimeOrigin::root()));

			// Midnight mirrored 160 of the Reserve's 360.
			assert_eq!(C2MBridge::unassigned_released(), 160);
			let VersionedReserveReleaseObservation::V1(record) =
				C2MBridge::reserve_releases(0, 1).remove(0);
			assert_eq!(record.cumulative_released_star, 360);
			assert_eq!(record.curve_remaining_star, 640);
		});
	}

	#[test]
	fn a_release_without_states_can_only_be_dropped() {
		new_test_ext().execute_with(|| {
			not_mirrored(release(3, 50, None, None), HaltReason::ReleaseWithoutState);
			assert_noop!(
				C2MBridge::mirror_unmirrored_release(RuntimeOrigin::root()),
				Error::<Test>::ReleaseWithoutState
			);
			assert_ok!(C2MBridge::drop_unmirrored_release(RuntimeOrigin::root()));
		});
	}

	#[test]
	fn a_queued_release_keeps_what_it_needs_to_be_mirrored_later() {
		new_test_ext().execute_with(|| {
			frame_system::Pallet::<Test>::set_block_number(4);
			assert_ok!(C2MBridge::handle_incoming_transfer(release(3, 50, None, None)));
			let queued: Vec<UnmirroredRelease> = C2MBridge::unmirrored_releases();
			assert_eq!(queued[0].observed_at_midnight_block, 4);
			assert_eq!(queued[0].release.cardano_block_number, 3);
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
