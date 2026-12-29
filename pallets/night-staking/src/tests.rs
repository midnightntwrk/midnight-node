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

use frame_support::{assert_noop, assert_ok, pallet_prelude::*, traits::Hooks};
use midnight_primitives_night_staking::{
	CardanoTxPosition, LockObservation, LockOwner, LockRef, LockTerms, ObservedLockEvent,
	RewardAddressBytes, StakingAction,
};
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};
use sp_runtime::traits::BadOrigin;

use crate::mock::*;
use crate::{
	Error, Event, InherentExecutedThisBlock, Locks, NextCardanoPosition, PrunedThrough,
	ReadThroughEpoch, SpentIn,
};

const POOL: MainchainKeyHash = MainchainKeyHash([7; 28]);

fn lock_ref(tx: u8) -> LockRef {
	LockRef { pool_id: POOL, utxo: UtxoId::new([tx; 32], 0) }
}

fn terms(cnight: u128) -> LockTerms {
	LockTerms {
		owner: LockOwner::Key([1; 28]),
		cnight,
		reward_address: RewardAddressBytes([2; 32]),
	}
}

/// The event of the transaction at block `block` of Cardano epoch `epoch`, which
/// spends the lock of transaction `spent` and creates one under its own number.
fn event(
	block: u32,
	epoch: u32,
	action: StakingAction,
	spent: Option<u8>,
	creates: bool,
) -> ObservedLockEvent {
	ObservedLockEvent {
		position: CardanoTxPosition::new(block, 0),
		mc_epoch: McEpochNumber(epoch),
		action,
		spent: spent.map(lock_ref),
		created: creates.then(|| (lock_ref(block as u8), terms(block.into()))),
	}
}

fn lock(block: u32, epoch: u32) -> ObservedLockEvent {
	event(block, epoch, StakingAction::Lock, None, true)
}

/// Applies `events` as one block's inherent, reading Cardano through `through`.
fn apply(events: Vec<ObservedLockEvent>, through: u32) {
	let next = events.last().map_or(NextCardanoPosition::<Test>::get(), |e| e.position.next());
	assert_ok!(NightStaking::apply_lock_events(
		RuntimeOrigin::none(),
		events.try_into().unwrap(),
		next,
		Some(McEpochNumber(through)),
	));
	NightStaking::on_finalize(System::block_number());
}

fn stored(tx: u8) -> Option<midnight_primitives_night_staking::LockEntry> {
	let lock = lock_ref(tx);
	Locks::<Test>::get(lock.pool_id, lock.utxo)
}

fn counted(snapshot: u32) -> Vec<u8> {
	NightStaking::locks_of_pool(McEpochNumber(snapshot), POOL, None, 100)
		.unwrap()
		.locks
		.into_iter()
		.map(|(utxo, _)| utxo.tx_hash.0[0])
		.collect()
}

#[test]
fn a_lock_counts_from_the_snapshot_four_epochs_after_its_own() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10)], 20);
		assert!(counted(13).is_empty());
		assert_eq!(counted(14), vec![1]);
	});
}

#[test]
fn a_spent_lock_counts_through_the_third_snapshot_after_its_spend() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10), event(2, 12, StakingAction::Unbond, Some(1), false)], 20);
		assert_eq!(stored(1).unwrap().spent_in, Some(McEpochNumber(12)));
		assert_eq!(counted(15), vec![1]);
		assert!(counted(16).is_empty());
	});
}

#[test]
fn an_update_hands_over_from_the_old_lock_to_the_new_one() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10), event(2, 12, StakingAction::Update, Some(1), true)], 20);
		assert_eq!(counted(15), vec![1]);
		assert_eq!(counted(16), vec![2]);
	});
}

#[test]
fn a_lock_spent_in_its_own_epoch_is_removed_at_once() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10), event(2, 10, StakingAction::Unlock, Some(1), false)], 20);
		assert_eq!(stored(1), None);
		assert_eq!(SpentIn::<Test>::iter().count(), 0);
	});
}

#[test]
fn spending_a_lock_never_stored_is_ignored() {
	new_test_ext().execute_with(|| {
		apply(vec![event(2, 10, StakingAction::Unlock, Some(9), false)], 20);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(2, 1));
	});
}

#[test]
fn spending_a_spent_lock_halts_on_it() {
	new_test_ext().execute_with(|| {
		apply(
			vec![
				lock(1, 10),
				event(2, 11, StakingAction::Unbond, Some(1), false),
				event(3, 11, StakingAction::Unbond, Some(1), false),
				lock(4, 11),
			],
			20,
		);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(3, 0));
		assert_eq!(ReadThroughEpoch::<Test>::get(), None);
		assert_eq!(stored(4), None);
		System::assert_has_event(
			Event::IllegalLockEvent { lock: lock_ref(1), action: StakingAction::Unbond }.into(),
		);
	});
}

#[test]
fn locks_are_served_only_once_read_through_the_snapshot_point() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10)], 11);
		assert!(NightStaking::locks_of_pool(McEpochNumber(14), POOL, None, 10).is_some());
		assert!(NightStaking::locks_of_pool(McEpochNumber(15), POOL, None, 10).is_none());
	});
}

#[test]
fn a_page_is_bounded_by_entries_visited() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10), event(2, 10, StakingAction::Lock, None, true), lock(3, 10)], 20);
		apply(vec![event(4, 11, StakingAction::Unbond, Some(2), false)], 20);

		// Snapshot 16 counts locks 1 and 3; lock 2 was spent in 11.
		let first = NightStaking::locks_of_pool(McEpochNumber(16), POOL, None, 2).unwrap();
		assert_eq!(first.locks.len(), 1);
		let second = NightStaking::locks_of_pool(McEpochNumber(16), POOL, first.next, 2).unwrap();
		assert_eq!(second.locks.len(), 1);
		assert_eq!(second.next, None);
	});
}

#[test]
fn pruning_removes_locks_once_no_snapshot_reads_them() {
	new_test_ext().execute_with(|| {
		apply(
			vec![
				lock(1, 10),
				lock(2, 10),
				event(3, 12, StakingAction::Unbond, Some(1), false),
				event(4, 13, StakingAction::Unbond, Some(2), false),
			],
			20,
		);
		assert_eq!(NightStaking::prune_spent(McEpochNumber(14), 10), 0);
		assert_eq!(NightStaking::prune_spent(McEpochNumber(15), 10), 1);
		assert_eq!(stored(1), None);
		assert!(stored(2).is_some());
		assert_eq!(PrunedThrough::<Test>::get(), Some(McEpochNumber(12)));
		assert_eq!(NightStaking::prune_spent(McEpochNumber(16), 10), 1);
		assert_eq!(stored(2), None);
	});
}

#[test]
fn pruning_stops_at_its_bound_and_resumes() {
	new_test_ext().execute_with(|| {
		apply(vec![lock(1, 10), lock(2, 10)], 20);
		apply(
			vec![
				event(3, 12, StakingAction::Unbond, Some(1), false),
				event(4, 12, StakingAction::Unbond, Some(2), false),
			],
			20,
		);
		assert_eq!(NightStaking::prune_spent(McEpochNumber(15), 1), 1);
		assert_eq!(NightStaking::prune_spent(McEpochNumber(15), 1), 1);
		assert_eq!(NightStaking::prune_spent(McEpochNumber(15), 1), 0);
		assert_eq!(Locks::<Test>::iter().count(), 0);
	});
}

#[test]
fn one_inherent_per_block_and_only_unsigned() {
	new_test_ext().execute_with(|| {
		let empty = || Vec::new().try_into().unwrap();
		assert_noop!(
			NightStaking::apply_lock_events(
				RuntimeOrigin::signed(1),
				empty(),
				CardanoTxPosition::default(),
				None
			),
			BadOrigin
		);
		assert_ok!(NightStaking::apply_lock_events(
			RuntimeOrigin::none(),
			empty(),
			CardanoTxPosition::default(),
			None
		));
		assert!(InherentExecutedThisBlock::<Test>::get());
		assert_noop!(
			NightStaking::apply_lock_events(
				RuntimeOrigin::none(),
				empty(),
				CardanoTxPosition::default(),
				None
			),
			Error::<Test>::InherentAlreadyExecuted
		);
	});
}

mod inherent {
	use super::*;
	use frame_support::inherent::ProvideInherent;
	use midnight_primitives_night_staking::{INHERENT_IDENTIFIER, InherentError};

	fn data(observation: &LockObservation) -> InherentData {
		let mut data = InherentData::new();
		data.put_data(INHERENT_IDENTIFIER, observation).unwrap();
		data
	}

	fn observation(events: Vec<ObservedLockEvent>) -> LockObservation {
		let next_position = events.last().map_or(Default::default(), |e| e.position.next());
		LockObservation { events, next_position, read_through_epoch: Some(McEpochNumber(10)) }
	}

	#[test]
	fn a_proposable_observation_is_created_required_and_checked() {
		new_test_ext().execute_with(|| {
			let data = data(&observation(vec![lock(1, 10)]));
			let call = NightStaking::create_inherent(&data).unwrap();
			assert_eq!(NightStaking::is_inherent_required(&data), Ok(Some(InherentError::Missing)));
			assert_ok!(NightStaking::check_inherent(&call, &data));
		});
	}

	/// A lock whose datum Midnight did not take was never stored: spending it names nothing.
	#[test]
	fn spending_a_lock_that_never_counted_is_proposable() {
		new_test_ext().execute_with(|| {
			for action in [StakingAction::Update, StakingAction::Unbond, StakingAction::Unlock] {
				let data = data(&observation(vec![event(1, 10, action, None, false)]));
				assert!(NightStaking::create_inherent(&data).is_some(), "{action:?}");
			}
		});
	}

	#[test]
	fn a_malformed_event_makes_the_observation_unproposable() {
		new_test_ext().execute_with(|| {
			let bad = event(1, 10, StakingAction::Unbond, Some(1), true);
			let data = data(&observation(vec![bad]));
			assert!(NightStaking::create_inherent(&data).is_none());
			assert_eq!(NightStaking::is_inherent_required(&data), Ok(None));
		});
	}

	/// Dijkstra sub-transactions share their parent's position, so events may repeat one; the
	/// cursor still has to pass it, and positions still only ascend.
	#[test]
	fn events_may_share_a_position_that_the_cursor_then_passes() {
		new_test_ext().execute_with(|| {
			let sub_tx = |tx: u8| ObservedLockEvent {
				created: Some((lock_ref(tx), terms(1))),
				..lock(2, 10)
			};
			let shared = || vec![lock(1, 10), sub_tx(0x20), sub_tx(0x21)];
			assert!(NightStaking::create_inherent(&data(&observation(shared()))).is_some());

			let mut stays = observation(shared());
			stays.next_position = CardanoTxPosition::new(2, 0);
			assert!(NightStaking::create_inherent(&data(&stays)).is_none());

			let descending = vec![sub_tx(0x20), lock(1, 10)];
			assert!(NightStaking::create_inherent(&data(&observation(descending))).is_none());
		});
	}

	#[test]
	fn an_oversized_batch_is_not_proposed() {
		new_test_ext().execute_with(|| {
			let events = (1..=5).map(|b| lock(b, 10)).collect();
			assert!(NightStaking::create_inherent(&data(&observation(events))).is_none());
		});
	}

	#[test]
	fn a_differing_inherent_is_a_mismatch() {
		new_test_ext().execute_with(|| {
			let ours = data(&observation(vec![lock(1, 10)]));
			let theirs =
				NightStaking::create_inherent(&data(&observation(vec![lock(2, 10)]))).unwrap();
			assert_eq!(NightStaking::check_inherent(&theirs, &ours), Err(InherentError::Mismatch));
		});
	}
}
