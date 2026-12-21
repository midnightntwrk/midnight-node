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
use crate::{
	CurrentLocks, CurrentRows, Error, LocksComplete, NextSnapshot, PoolStakeCount,
	StakeRowsComplete,
};
use frame_support::{
	assert_noop, assert_ok, inherent::ProvideInherent, pallet_prelude::*, traits::Hooks,
};
use midnight_primitives_snapshot::{
	INHERENT_IDENTIFIER, InherentError, PoolStakeHeader, PoolStakeHeaders, PoolStatus,
	SnapshotObservation, StakeCredential, StakeRow, StakeRowsPage,
};
use sidechain_domain::{MainchainKeyHash, McEpochNumber};

fn pool(byte: u8) -> MainchainKeyHash {
	MainchainKeyHash([byte; 28])
}

/// Pool `byte`'s header: `delegators` delegators of 10 lovelace each.
fn header_with(byte: u8, delegators: u32) -> PoolStakeHeader {
	PoolStakeHeader {
		pool_id: pool(byte),
		ada: 10 * u64::from(delegators),
		delegator_count: delegators,
		status: PoolStatus::Registered,
		margin: (1, 10),
	}
}

fn header(byte: u8) -> PoolStakeHeader {
	header_with(byte, 0)
}

fn headers(snapshot: u32, pools: &[u8]) -> PoolStakeHeaders {
	PoolStakeHeaders {
		snapshot: McEpochNumber(snapshot),
		pools: pools.iter().map(|p| header(*p)).collect(),
	}
}

/// Row `n` of pool `byte`: 10 lovelace from key `n`, which owns the pool when `n` is `byte`.
fn row(byte: u8, n: u8) -> StakeRow {
	StakeRow {
		pool_id: pool(byte),
		credential: StakeCredential::Key([n; 28]),
		lovelace: 10,
		is_owner: n == byte,
	}
}

fn page(snapshot: u32, rows: Vec<StakeRow>) -> StakeRowsPage {
	StakeRowsPage { snapshot: McEpochNumber(snapshot), rows }
}

fn data(observation: &SnapshotObservation) -> InherentData {
	let mut data = InherentData::new();
	data.put_data(INHERENT_IDENTIFIER, observation).unwrap();
	data
}

/// Applies an observation as one block's inherent.
fn apply_parts(
	pool_stake: Option<PoolStakeHeaders>,
	stake_rows: Option<StakeRowsPage>,
) -> DispatchResultWithPostInfo {
	let result = Snapshot::apply_snapshot(
		RuntimeOrigin::none(),
		pool_stake.map(|h| (h.snapshot, h.pools.try_into().unwrap())),
		stake_rows.map(|p| (p.snapshot, p.rows.try_into().unwrap())),
	);
	Snapshot::on_finalize(System::block_number());
	result
}

fn apply(headers: PoolStakeHeaders) -> DispatchResultWithPostInfo {
	apply_parts(Some(headers), None)
}

fn apply_rows(page: StakeRowsPage) -> DispatchResultWithPostInfo {
	apply_parts(None, Some(page))
}

mod phase_1 {
	use super::*;

	#[test]
	fn the_first_snapshot_is_the_latest_complete_one_and_the_rest_follow_in_order() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			assert_eq!(
				Snapshot::next_pool_stake(),
				Some((McEpochNumber(12), vec![pool(1), pool(2)]))
			);
			assert_ok!(apply(headers(12, &[1, 2])));
			assert_eq!(PoolStakeCount::<Test>::get(McEpochNumber(12)), Some(2));
			assert_eq!(NextSnapshot::<Test>::get(), Some(McEpochNumber(13)));
			assert_eq!(Snapshot::next_pool_stake(), None, "13's registrations are not complete");

			set_registrations(Some(14), &[1, 2]);
			assert_eq!(Snapshot::next_pool_stake().unwrap().0, McEpochNumber(13), "none skipped");
			assert_noop!(apply(headers(14, &[1, 2])), Error::<Test>::UnexpectedPoolStake);
			assert_ok!(apply(headers(13, &[1, 2])));
		});
	}

	#[test]
	fn headers_must_name_exactly_the_candidates_in_order() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			for pools in [&[1][..], &[1, 2, 3], &[2, 1], &[1, 1]] {
				assert_noop!(apply(headers(12, pools)), Error::<Test>::UnexpectedPoolStake);
			}
		});
	}

	#[test]
	fn margins_are_checked() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			let mut bad = headers(12, &[1]);
			bad.pools[0].margin = (1, 0);
			assert_noop!(apply(bad.clone()), Error::<Test>::UnexpectedPoolStake);
			bad.pools[0].margin = (2, 1);
			assert_noop!(apply(bad), Error::<Test>::UnexpectedPoolStake);
		});
	}

	#[test]
	fn a_snapshot_with_no_candidates_is_still_taken() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[]);
			assert_ok!(apply(headers(12, &[])));
			assert_eq!(Snapshot::pool_stake(McEpochNumber(12)), Some(vec![]));
			assert_eq!(Snapshot::pool_stake(McEpochNumber(11)), None);
		});
	}

	#[test]
	fn stored_headers_read_back_ascending() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[3, 1, 2]);
			assert_ok!(apply(headers(12, &[1, 2, 3])));
			let stored: Vec<PoolStakeHeader> = Snapshot::pool_stake(McEpochNumber(12))
				.unwrap()
				.into_iter()
				.map(|p| p.header)
				.collect();
			assert_eq!(stored, headers(12, &[1, 2, 3]).pools);
		});
	}
}

mod phase_2 {
	use super::*;

	/// Stores snapshot 12's headers: pool 1 with `a` delegators, pool 2 with `b`.
	fn snapshot_12(a: u32, b: u32) {
		set_registrations(Some(12), &[1, 2]);
		let pools = vec![header_with(1, a), header_with(2, b)];
		assert_ok!(apply(PoolStakeHeaders { snapshot: McEpochNumber(12), pools }));
	}

	fn rows_of(snapshot: u32, byte: u8) -> Option<Vec<u8>> {
		Snapshot::stake_rows(McEpochNumber(snapshot), pool(byte)).map(|rows| {
			rows.into_iter()
				.map(|row| match row.credential {
					StakeCredential::Key(k) | StakeCredential::Script(k) => k[0],
				})
				.collect()
		})
	}

	#[test]
	fn rows_follow_the_cursor_across_pages_and_pools() {
		new_test_ext().execute_with(|| {
			snapshot_12(2, 3);
			let request = Snapshot::next_stake_rows().unwrap();
			assert_eq!(
				(request.snapshot, request.pools.clone(), request.after),
				(McEpochNumber(12), vec![pool(1), pool(2)], None)
			);

			// A page ends inside pool 2; the next continues it.
			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2), row(2, 1)])));
			let request = Snapshot::next_stake_rows().unwrap();
			assert_eq!(
				(request.pools, request.after),
				(vec![pool(2)], Some(StakeCredential::Key([1; 28])))
			);
			assert_eq!(rows_of(12, 1), None, "not until every row is in");

			assert_ok!(apply_rows(page(12, vec![row(2, 2), row(2, 3)])));
			assert!(StakeRowsComplete::<Test>::get(McEpochNumber(12)));
			assert_eq!(Snapshot::next_stake_rows(), None);
			assert_eq!(rows_of(12, 1), Some(vec![1, 2]));
			assert_eq!(rows_of(12, 2), Some(vec![1, 2, 3]), "across two chunks");
		});
	}

	#[test]
	fn rows_that_do_not_continue_the_cursor_or_fit_the_headers_are_refused() {
		new_test_ext().execute_with(|| {
			snapshot_12(2, 1);
			let refused = |rows: Vec<StakeRow>| {
				assert_noop!(apply_rows(page(12, rows)), Error::<Test>::UnexpectedStakeRows);
			};
			refused(vec![row(2, 1)]); // pool 1 is first
			refused(vec![row(1, 2), row(1, 1)]); // not ascending
			refused(vec![row(1, 1), row(1, 1)]); // a repeated credential
			refused(vec![row(1, 1), row(1, 2), row(1, 3)]); // more rows than pool 1 has
			refused(vec![row(1, 1), StakeRow { lovelace: 11, ..row(1, 2) }]); // over its ADA
			refused(vec![row(1, 1), StakeRow { lovelace: 9, ..row(1, 2) }]); // short of its ADA
			refused(vec![StakeRow { credential: StakeCredential::Script([1; 28]), ..row(1, 1) }]); // a script owner
			refused(vec![]);
			assert_noop!(apply_rows(page(13, vec![row(1, 1)])), Error::<Test>::UnexpectedStakeRows);
		});
	}

	#[test]
	fn pools_without_delegators_are_skipped_and_an_empty_snapshot_completes_at_once() {
		new_test_ext().execute_with(|| {
			snapshot_12(0, 1);
			assert_eq!(Snapshot::next_stake_rows().unwrap().pools, vec![pool(2)]);
			assert_ok!(apply_rows(page(12, vec![row(2, 1)])));
			assert_eq!(rows_of(12, 1), Some(vec![]));

			set_registrations(Some(13), &[1, 2]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(13),
				pools: vec![header(1), header(2)],
			}));
			assert!(StakeRowsComplete::<Test>::get(McEpochNumber(13)));
			assert_eq!(CurrentRows::<Test>::get(), None);
		});
	}

	#[test]
	fn the_next_snapshot_s_rows_follow_once_the_older_ones_are_in() {
		new_test_ext().execute_with(|| {
			snapshot_12(1, 0);
			set_registrations(Some(13), &[1, 2]);
			// One block: snapshot 13's headers while 12's rows finish.
			assert_ok!(apply_parts(
				Some(PoolStakeHeaders {
					snapshot: McEpochNumber(13),
					pools: vec![header_with(1, 1), header(2)],
				}),
				Some(page(12, vec![row(1, 1)])),
			));
			assert!(StakeRowsComplete::<Test>::get(McEpochNumber(12)));
			assert_eq!(Snapshot::next_stake_rows().unwrap().snapshot, McEpochNumber(13));
		});
	}
}

mod inherent {
	use super::*;

	#[test]
	fn one_inherent_per_block_and_only_unsigned() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			let part = || Some((McEpochNumber(12), headers(12, &[1]).pools.try_into().unwrap()));
			assert_noop!(
				Snapshot::apply_snapshot(RuntimeOrigin::signed(1), part(), None),
				sp_runtime::traits::BadOrigin
			);
			assert_ok!(Snapshot::apply_snapshot(RuntimeOrigin::none(), part(), None));
			assert_noop!(
				Snapshot::apply_snapshot(RuntimeOrigin::none(), None, None),
				Error::<Test>::InherentAlreadyExecuted
			);
		});
	}

	#[test]
	fn a_proposable_observation_is_created_required_and_checked() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			let ours = data(&SnapshotObservation {
				pool_stake: Some(headers(12, &[1, 2])),
				stake_rows: None,
			});
			let call = Snapshot::create_inherent(&ours).unwrap();
			assert_eq!(Snapshot::is_inherent_required(&ours), Ok(Some(InherentError::Missing)));
			assert_ok!(Snapshot::check_inherent(&call, &ours));

			let mut other = headers(12, &[1, 2]);
			other.pools[0].ada += 1;
			let theirs = Snapshot::create_inherent(&data(&SnapshotObservation {
				pool_stake: Some(other),
				stake_rows: None,
			}))
			.unwrap();
			assert_eq!(Snapshot::check_inherent(&theirs, &ours), Err(InherentError::Mismatch));
		});
	}

	#[test]
	fn a_part_the_runtime_refuses_is_left_out_and_nothing_left_is_not_required() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			let wrong = data(&SnapshotObservation {
				pool_stake: Some(headers(12, &[1])),
				stake_rows: Some(page(12, vec![row(1, 1)])),
			});
			assert!(Snapshot::create_inherent(&wrong).is_none());
			assert_eq!(Snapshot::is_inherent_required(&wrong), Ok(None));
		});
	}
}

mod candidates {
	use super::*;

	#[test]
	fn a_pool_retired_on_cardano_gets_no_rows_and_no_locks() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			set_locks(12, &[(1, 0x10, 5), (2, 0x20, 7)]);
			let mut retired = header_with(1, 2);
			retired.status = PoolStatus::PoolRetiredOnCardano;
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![retired, header_with(2, 1)],
			}));

			assert_eq!(Snapshot::next_stake_rows().unwrap().pools, vec![pool(2)]);
			run_lock_pass();
			assert_eq!(Snapshot::snapshot_locks(McEpochNumber(12), pool(1)), Some(vec![]));
			let stored = Snapshot::pool_stake(McEpochNumber(12)).unwrap();
			assert_eq!(stored[0].header.status, PoolStatus::PoolRetiredOnCardano);
			assert_eq!((stored[0].cnight, stored[1].cnight), (Some(0), Some(7)));
		});
	}

	#[test]
	fn each_candidate_keeps_the_terms_the_registrations_gave_it() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			assert_ok!(apply(headers(12, &[1, 2])));
			let stored = Snapshot::pool_stake(McEpochNumber(12)).unwrap();
			assert_eq!(stored[0].terms, terms(&pool(1)));
			assert_eq!(stored[1].terms, terms(&pool(2)));

			// They stay, whatever the registrations say later.
			set_registrations(Some(12), &[]);
			assert_eq!(Snapshot::pool_stake(McEpochNumber(12)).unwrap()[0].terms, terms(&pool(1)));
		});
	}
}

/// Runs the lock pass block by block until it has nothing left to do.
fn run_lock_pass() {
	for _ in 0..20 {
		if CurrentLocks::<Test>::get().is_none() {
			return;
		}
		System::set_block_number(System::block_number() + 1);
		Snapshot::on_initialize(System::block_number());
	}
	panic!("the lock pass did not finish");
}

mod lock_pass {
	use super::*;

	fn utxos(snapshot: u32, byte: u8) -> Option<Vec<u8>> {
		Snapshot::snapshot_locks(McEpochNumber(snapshot), pool(byte))
			.map(|locks| locks.into_iter().map(|l| l.utxo.tx_hash.0[0]).collect())
	}

	#[test]
	fn walks_every_candidate_s_locks_in_bounded_pages() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			// Pool 1 has three locks: two pages of at most two.
			set_locks(12, &[(1, 0x13, 3), (1, 0x11, 1), (1, 0x12, 2), (2, 0x21, 10)]);
			assert_ok!(apply(headers(12, &[1, 2])));
			assert_eq!(utxos(12, 1), None, "not until the pass is done");

			run_lock_pass();
			assert!(LocksComplete::<Test>::get(McEpochNumber(12)));
			assert_eq!(utxos(12, 1), Some(vec![0x11, 0x12, 0x13]));
			assert_eq!(utxos(12, 2), Some(vec![0x21]));
			let stored = Snapshot::pool_stake(McEpochNumber(12)).unwrap();
			assert_eq!((stored[0].cnight, stored[1].cnight), (Some(6), Some(10)));
		});
	}

	#[test]
	fn waits_until_lock_events_are_read_through_the_snapshot_point() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(11, &[(1, 0x11, 1)]);
			assert_ok!(apply(headers(12, &[1])));
			for _ in 0..3 {
				System::set_block_number(System::block_number() + 1);
				Snapshot::on_initialize(System::block_number());
			}
			assert!(!LocksComplete::<Test>::get(McEpochNumber(12)));

			set_locks(12, &[(1, 0x11, 1)]);
			run_lock_pass();
			assert_eq!(utxos(12, 1), Some(vec![0x11]));
		});
	}

	#[test]
	fn locks_count_only_for_a_pool_with_an_active_node_at_the_snapshot_point() {
		new_test_ext().execute_with(|| {
			set_registrations_with(Some(12), &[(1, false), (2, true)]);
			set_locks(12, &[(1, 0x11, 1), (2, 0x21, 2)]);
			assert_ok!(apply(headers(12, &[1, 2])));
			run_lock_pass();
			assert_eq!(utxos(12, 1), Some(vec![]));
			assert_eq!(utxos(12, 2), Some(vec![0x21]));
		});
	}

	#[test]
	fn snapshots_are_walked_in_order() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(13), &[1]);
			set_locks(13, &[(1, 0x11, 1)]);
			assert_ok!(apply(headers(12, &[1])));
			assert_ok!(apply(headers(13, &[1])));
			run_lock_pass();
			assert!(LocksComplete::<Test>::get(McEpochNumber(12)));
			assert!(LocksComplete::<Test>::get(McEpochNumber(13)));
		});
	}
}

mod stake_weights {
	use super::*;
	use crate::{PoolAdaRewardStake, PoolAdaStake, PoolLockRewardStake, StakeWeightsHistory};

	/// Starts the next block.
	fn block() {
		System::set_block_number(System::block_number() + 1);
		Snapshot::on_initialize(System::block_number());
	}

	fn weight_of(snapshot: u32) -> (u64, u64) {
		Snapshot::stake_weights_of(McEpochNumber(snapshot)).cnight
	}

	#[test]
	fn the_reward_weights_are_fixed_with_the_snapshot_and_sum_apart_from_virtual_stake() {
		new_test_ext().execute_with(|| {
			set_ada_weight((1, 3));
			set_cnight_weight((1, 2));
			set_ada_reward_weight((1, 2));
			set_cnight_reward_weight((3, 1));
			set_read_through(8);
			block();
			block();
			set_registrations(Some(12), &[1]);
			set_locks(12, &[(1, 0x11, 3), (1, 0x12, 5)]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 3)],
			}));
			// A change now counts from the next snapshot only.
			set_ada_reward_weight((7, 1));
			assert_eq!(Snapshot::ada_reward_weight(McEpochNumber(12)), Some((1, 2)));
			assert_eq!(Snapshot::cnight_reward_weight(McEpochNumber(12)), Some((3, 1)));

			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2), row(1, 3)])));
			run_lock_pass();
			let s = McEpochNumber(12);
			// Virtual stake: 3 × floor(10 / 3) + floor(3 / 2) + floor(5 / 2).
			assert_eq!(PoolAdaStake::<Test>::get(s, pool(1)), 9);
			assert_eq!(Snapshot::pool_stake(s).unwrap()[0].virtual_stake, Some(9 + 3));
			// The split's s: 3 × floor(10 / 2) + 3 × 3 + 3 × 5.
			assert_eq!(PoolAdaRewardStake::<Test>::get(s, pool(1)), 15);
			assert_eq!(PoolLockRewardStake::<Test>::get(s, pool(1)), 24);
			assert_eq!(Snapshot::reward_stake(s, pool(1)), 39);
		});
	}

	#[test]
	fn a_zero_stake_weight_zeroes_its_reward_weight_in_the_snapshot() {
		new_test_ext().execute_with(|| {
			set_ada_weight((0, 1));
			set_ada_reward_weight((5, 1));
			set_cnight_reward_weight((2, 1));
			set_read_through(8);
			block();
			block();
			set_registrations(Some(12), &[1]);
			set_locks(12, &[(1, 0x11, 4)]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 1)],
			}));
			assert_eq!(Snapshot::ada_reward_weight(McEpochNumber(12)), Some((0, 1)));
			assert_eq!(Snapshot::cnight_reward_weight(McEpochNumber(12)), Some((2, 1)));
			assert_ok!(apply_rows(page(12, vec![row(1, 1)])));
			run_lock_pass();
			assert_eq!(Snapshot::reward_stake(McEpochNumber(12), pool(1)), 8, "the lock only");
		});
	}

	#[test]
	fn a_change_counts_only_from_the_next_epoch_reached() {
		new_test_ext().execute_with(|| {
			set_read_through(8);
			block();
			block();
			assert_eq!(StakeWeightsHistory::<Test>::get(McEpochNumber(8)), Some(UNIT_WEIGHTS));

			// Governance changes the weight in the block that reaches epoch 9: the value at
			// that block's start is what epoch 9 records.
			set_cnight_weight((1, 2));
			set_read_through(9);
			block();
			block();
			set_read_through(10);
			block();

			assert_eq!(weight_of(12), (1, 1), "snapshot point at the end of 8");
			assert_eq!(weight_of(13), (1, 1), "the change came in the block that reached 9");
			assert_eq!(weight_of(14), (1, 2));
		});
	}

	#[test]
	fn a_snapshot_older_than_every_record_takes_the_oldest() {
		new_test_ext().execute_with(|| {
			set_cnight_weight((3, 4));
			set_read_through(8);
			block();
			block();
			set_cnight_weight((5, 6));
			assert_eq!(weight_of(5), (3, 4));
		});
	}

	#[test]
	fn an_epoch_a_catch_up_skipped_takes_the_next_record() {
		new_test_ext().execute_with(|| {
			set_read_through(8);
			block();
			block();
			set_cnight_weight((1, 3));
			block();
			set_read_through(12);
			block();
			assert_eq!(weight_of(14), (1, 3), "epoch 10 was skipped: 12's record serves it");
		});
	}

	#[test]
	fn the_lock_pass_weighs_each_lock_into_virtual_stake() {
		new_test_ext().execute_with(|| {
			set_cnight_weight((1, 2));
			set_read_through(8);
			block();
			block();
			set_registrations(Some(12), &[1, 2]);
			// floor(3 / 2) + floor(5 / 2) = 3 for pool 1: each lock is floored on its own.
			set_locks(12, &[(1, 0x11, 3), (1, 0x12, 5), (2, 0x21, 4)]);
			let mut retired = header_with(2, 1);
			retired.status = PoolStatus::PoolRetiredOnCardano;
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 2), retired],
			}));
			assert_eq!(Snapshot::cnight_weight(McEpochNumber(12)), Some((1, 2)));
			assert_eq!(Snapshot::pool_stake(McEpochNumber(12)).unwrap()[0].virtual_stake, None);

			run_lock_pass();
			assert_eq!(
				Snapshot::pool_stake(McEpochNumber(12)).unwrap()[0].virtual_stake,
				None,
				"the rows wait"
			);
			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2)])));
			let pools = Snapshot::pool_stake(McEpochNumber(12)).unwrap();
			assert_eq!(pools[0].virtual_stake, Some(20 + 3));
			assert_eq!(pools[1].virtual_stake, Some(0), "not a candidate of the snapshot");
		});
	}

	#[test]
	fn ada_weight_counts_from_the_next_snapshot_with_cnight_weight() {
		new_test_ext().execute_with(|| {
			set_read_through(8);
			block();
			block();
			set_ada_weight((0, 1));
			set_read_through(9);
			block();
			block();

			let ada = |snapshot: u32| Snapshot::stake_weights_of(McEpochNumber(snapshot)).ada;
			assert_eq!(ada(12), (1, 1));
			assert_eq!(ada(13), (1, 1), "the change came in the block that reached 9");
			set_read_through(10);
			block();
			assert_eq!(ada(14), (0, 1));
			assert_eq!(weight_of(14), (1, 1), "cnight_weight is untouched");
		});
	}

	#[test]
	fn selection_floors_each_row_before_summing() {
		new_test_ext().execute_with(|| {
			set_ada_weight((1, 3));
			set_read_through(8);
			block();
			block();
			set_registrations(Some(12), &[1]);
			set_locks(12, &[(1, 0x11, 4)]);
			// Three delegators of 10 lovelace each: 30 lovelace.
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 3)],
			}));
			assert_eq!(Snapshot::ada_weight(McEpochNumber(12)), Some((1, 3)));
			run_lock_pass();

			// Selection waits for the rows.
			assert_eq!(Snapshot::pool_stake(McEpochNumber(12)).unwrap()[0].virtual_stake, None);
			assert_eq!(Snapshot::selection_stake(McEpochNumber(12)), None);

			// The rows are floored one by one: 3 × floor(10 / 3), over two pages.
			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2)])));
			assert_eq!(PoolAdaStake::<Test>::get(McEpochNumber(12), pool(1)), 6);
			assert_eq!(Snapshot::selection_stake(McEpochNumber(12)), None);
			assert_ok!(apply_rows(page(12, vec![row(1, 3)])));
			assert_eq!(PoolAdaStake::<Test>::get(McEpochNumber(12), pool(1)), 9);

			// 9 + the lock's 4, not floor(30 / 3) + 4.
			assert_eq!(
				Snapshot::pool_stake(McEpochNumber(12)).unwrap()[0].virtual_stake,
				Some(9 + 4)
			);
			assert_eq!(
				Snapshot::selection_stake(McEpochNumber(12)),
				Some((McEpochNumber(12), vec![(pool(1), 13)]))
			);
		});
	}

	#[test]
	fn ada_weight_zero_leaves_only_the_locks() {
		new_test_ext().execute_with(|| {
			set_ada_weight((0, 1));
			set_read_through(8);
			block();
			block();
			set_registrations(Some(12), &[1, 2]);
			set_locks(12, &[(1, 0x11, 4)]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 2), header_with(2, 2)],
			}));
			run_lock_pass();
			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2), row(2, 1)])));
			assert_ok!(apply_rows(page(12, vec![row(2, 2)])));

			// Pool 2 has ADA only, which now weighs nothing: it is left out of selection.
			assert_eq!(
				Snapshot::selection_stake(McEpochNumber(12)),
				Some((McEpochNumber(12), vec![(pool(1), 4)]))
			);
		});
	}
}

mod selection {
	use super::*;

	/// Stores the headers and rows of `snapshot` for pools 1 and 2 and runs its lock pass.
	fn ready(snapshot: u32) {
		set_registrations(Some(snapshot), &[1, 2]);
		set_locks(snapshot, &[]);
		assert_ok!(apply(PoolStakeHeaders {
			snapshot: McEpochNumber(snapshot),
			pools: vec![header_with(1, 1), header_with(2, 2)],
		}));
		assert_ok!(apply_rows(page(snapshot, vec![row(1, 1), row(2, 1), row(2, 2)])));
		run_lock_pass();
	}

	#[test]
	fn a_snapshot_is_ready_once_its_rows_are_in_after_its_lock_pass() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(12, &[]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 2)],
			}));
			run_lock_pass();
			assert!(!Snapshot::is_ready(McEpochNumber(12)), "the rows wait");
			assert_eq!(Snapshot::selection_stake(McEpochNumber(12)), None);

			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2)])));
			assert!(Snapshot::is_ready(McEpochNumber(12)));
			System::assert_has_event(
				crate::Event::SnapshotReady { snapshot: McEpochNumber(12) }.into(),
			);
		});
	}

	#[test]
	fn a_snapshot_is_ready_once_its_headers_and_lock_pass_are_in() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(11, &[]);
			assert_ok!(apply(headers(12, &[1])));
			assert!(!Snapshot::is_ready(McEpochNumber(12)), "the lock pass waits");
			assert_eq!(Snapshot::selection_stake(McEpochNumber(12)), None);

			set_locks(12, &[]);
			run_lock_pass();
			assert!(Snapshot::is_ready(McEpochNumber(12)));
			System::assert_has_event(
				crate::Event::SnapshotReady { snapshot: McEpochNumber(12) }.into(),
			);
		});
	}

	#[test]
	fn selection_takes_only_its_own_snapshot() {
		new_test_ext().execute_with(|| {
			ready(12);
			assert_eq!(Snapshot::selection_snapshot(McEpochNumber(11)), None, "none that old");
			assert_eq!(Snapshot::selection_snapshot(McEpochNumber(12)), Some(McEpochNumber(12)));
			assert_eq!(
				Snapshot::selection_snapshot(McEpochNumber(13)),
				None,
				"13 is not ready, and 12 does not stand in for it"
			);
			assert_eq!(Snapshot::selection_stake(McEpochNumber(13)), None);

			ready(13);
			assert_eq!(Snapshot::selection_snapshot(McEpochNumber(12)), Some(McEpochNumber(12)));
			assert_eq!(Snapshot::selection_snapshot(McEpochNumber(13)), Some(McEpochNumber(13)));
		});
	}

	#[test]
	fn retired_pools_and_pools_without_virtual_stake_are_left_out() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2, 3]);
			set_locks(12, &[]);
			let mut retired = header_with(2, 1);
			retired.status = PoolStatus::PoolRetiredOnCardano;
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 1), retired, header_with(3, 0)],
			}));
			assert_ok!(apply_rows(page(12, vec![row(1, 1)])));
			run_lock_pass();
			assert_eq!(
				Snapshot::selection_stake(McEpochNumber(12)),
				Some((McEpochNumber(12), vec![(pool(1), 10)]))
			);
		});
	}

	#[test]
	fn virtual_stake_above_u64_saturates() {
		new_test_ext().execute_with(|| {
			set_cnight_weight((u64::MAX, 1));
			set_read_through(8);
			System::set_block_number(2);
			Snapshot::on_initialize(2);
			System::set_block_number(3);
			Snapshot::on_initialize(3);
			set_registrations(Some(12), &[1]);
			set_locks(12, &[(1, 0x11, 1_000)]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 1)],
			}));
			assert_ok!(apply_rows(page(12, vec![row(1, 1)])));
			run_lock_pass();
			assert_eq!(
				Snapshot::selection_stake(McEpochNumber(12)),
				Some((McEpochNumber(12), vec![(pool(1), u64::MAX)]))
			);
		});
	}
}

mod payees {
	use super::*;
	use crate::Escrow;
	use midnight_primitives_snapshot::{DelegatorPayee, DelegatorPayout};

	fn key(byte: u8) -> StakeCredential {
		StakeCredential::Key([byte; 28])
	}

	/// Snapshot 12: pool 1 has four delegators, keys 1 to 4, 10 lovelace each; key 1 is its
	/// owner. Key 2 has one address lock on pool 1 and one on pool 2, both naming 0xa0, and a
	/// staking lock on pool 1 naming 0xd0; key 3 has two address locks on pool 1 naming
	/// different addresses; key 4 has only a staking lock on pool 1, naming 0xc0.
	fn snapshot_12() {
		set_registrations(Some(12), &[1, 2]);
		set_owned_locks(
			12,
			&[
				(1, 0x11, 0, 2, 0xa0),
				(2, 0x12, 0, 2, 0xa0),
				(1, 0x13, 0, 3, 0xb0),
				(1, 0x14, 0, 3, 0xb1),
				(1, 0x15, 50, 4, 0xc0),
				(1, 0x16, 70, 2, 0xd0),
			],
		);
		assert_ok!(apply(PoolStakeHeaders {
			snapshot: McEpochNumber(12),
			pools: vec![header_with(1, 4), header_with(2, 0)],
		}));
		assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2), row(1, 3)])));
		assert_ok!(apply_rows(page(12, vec![row(1, 4)])));
		run_lock_pass();
	}

	#[test]
	fn each_delegator_s_share_goes_to_its_address_locks_address_or_to_escrow() {
		new_test_ext().execute_with(|| {
			snapshot_12();
			let payees = Snapshot::pool_payees(McEpochNumber(12), pool(1)).unwrap();
			assert_eq!(payees.pledge, 10, "key 1 owns the pool: its row is the pledge");
			assert_eq!(
				payees.delegators,
				vec![
					DelegatorPayee {
						credential: key(2),
						lovelace: 10,
						payout: DelegatorPayout::Address([0xa0; 32]),
					},
					DelegatorPayee {
						credential: key(3),
						lovelace: 10,
						payout: DelegatorPayout::Escrow,
					},
					DelegatorPayee {
						credential: key(4),
						lovelace: 10,
						payout: DelegatorPayout::Escrow,
					},
				]
			);
		});
	}

	#[test]
	fn an_owner_without_stake_in_the_pool_has_a_row_of_0_and_no_share() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(12, &[]);
			let header = PoolStakeHeader { ada: 10, delegator_count: 2, ..header(1) };
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header]
			}));
			assert_ok!(apply_rows(page(
				12,
				vec![StakeRow { lovelace: 0, ..row(1, 1) }, row(1, 2)]
			)));
			run_lock_pass();
			let payees = Snapshot::pool_payees(McEpochNumber(12), pool(1)).unwrap();
			assert_eq!(payees.pledge, 0);
			assert_eq!(
				payees.delegators.iter().map(|d| d.credential).collect::<Vec<_>>(),
				vec![key(2)]
			);
		});
	}

	#[test]
	fn payees_are_known_only_once_rows_and_locks_are_in() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(12, &[]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 1)],
			}));
			run_lock_pass();
			assert_eq!(Snapshot::pool_payees(McEpochNumber(12), pool(1)), None, "rows pending");
			assert_ok!(apply_rows(page(12, vec![row(1, 2)])));
			assert!(Snapshot::pool_payees(McEpochNumber(12), pool(1)).is_some());
		});
	}

	#[test]
	fn escrow_is_released_to_the_one_address_all_of_its_address_locks_name() {
		new_test_ext().execute_with(|| {
			snapshot_12();
			Snapshot::credit_escrow(key(2), 7);
			Snapshot::credit_escrow(key(3), 5);
			Snapshot::credit_escrow(key(4), 3);

			assert_eq!(
				Snapshot::release_escrow(McEpochNumber(12), key(2)),
				Some(([0xa0; 32], 7)),
				"both of its address locks, on two pools, name 0xa0; its staking lock does not count"
			);
			assert_eq!(Escrow::<Test>::get(key(2)), 0);
			assert_eq!(
				Snapshot::release_escrow(McEpochNumber(12), key(3)),
				None,
				"its address locks disagree"
			);
			assert_eq!(
				Snapshot::release_escrow(McEpochNumber(12), key(4)),
				None,
				"a staking lock is no address lock"
			);
			assert_eq!((Escrow::<Test>::get(key(3)), Escrow::<Test>::get(key(4))), (5, 3));
			assert_eq!(Snapshot::release_escrow(McEpochNumber(12), key(2)), None, "nothing left");
		});
	}
}

mod pruning {
	use super::*;
	use crate::{
		DelegatorAddresses, Escrow, LockPools, OwnerAddresses, PoolAdaRewardStake, PoolAdaStake,
		PoolCnight, PoolLockRewardStake, PoolLockStake, PoolStakes, PruneNext, RowsPools,
		SnapshotLocks, SnapshotStakeWeights, StakeRows, StakeRowsChunks,
	};

	/// Snapshot `snapshot`, complete: one pool without delegators, its lock pass done.
	fn complete(snapshot: u32) {
		set_registrations(Some(snapshot), &[1]);
		set_locks(snapshot, &[]);
		assert_ok!(apply(headers(snapshot, &[1])));
		run_lock_pass();
	}

	fn pruned_through(snapshot: u32) -> bool {
		PruneNext::<Test>::get().is_some_and(|next| next.0 > snapshot)
	}

	fn blocks(n: u32) {
		for _ in 0..n {
			System::set_block_number(System::block_number() + 1);
			Snapshot::on_initialize(System::block_number());
		}
	}

	#[test]
	fn a_settled_snapshot_is_removed_entry_by_entry_and_escrow_stays() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1, 2]);
			set_owned_locks(12, &[(1, 0x11, 5, 2, 0xa0), (2, 0x12, 7, 3, 0xb0)]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 3), header_with(2, 1)],
			}));
			assert_ok!(apply_rows(page(12, vec![row(1, 1), row(1, 2), row(1, 3)])));
			assert_ok!(apply_rows(page(12, vec![row(2, 1)])));
			run_lock_pass();
			Snapshot::credit_escrow(StakeCredential::Key([4; 28]), 9);
			assert!(Snapshot::is_ready(McEpochNumber(12)));

			blocks(30);
			assert!(Snapshot::is_ready(McEpochNumber(12)), "nothing is removed before settlement");

			Snapshot::prune_through(McEpochNumber(12));
			assert!(!Snapshot::is_ready(McEpochNumber(12)), "selection no longer takes it");
			blocks(30);
			assert!(pruned_through(12), "pruning did not finish");

			let s = McEpochNumber(12);
			assert_eq!(PoolStakes::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(StakeRows::<Test>::iter_prefix((s,)).count(), 0);
			assert_eq!(StakeRowsChunks::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(SnapshotLocks::<Test>::iter_prefix((s,)).count(), 0);
			assert_eq!(PoolCnight::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(PoolLockStake::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(PoolAdaStake::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(PoolLockRewardStake::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(PoolAdaRewardStake::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(DelegatorAddresses::<Test>::iter_prefix((s,)).count(), 0);
			assert_eq!(OwnerAddresses::<Test>::iter_prefix(s).count(), 0);
			assert_eq!(PoolStakeCount::<Test>::get(s), None);
			assert_eq!(RowsPools::<Test>::get(s), None);
			assert_eq!(LockPools::<Test>::get(s), None);
			assert_eq!(SnapshotStakeWeights::<Test>::get(s), None);
			assert!(!StakeRowsComplete::<Test>::get(s));
			assert!(!LocksComplete::<Test>::get(s));
			assert_eq!(Snapshot::pool_stake(s), None);
			assert_eq!(Escrow::<Test>::get(StakeCredential::Key([4; 28])), 9);
			System::assert_has_event(crate::Event::SnapshotPruned { snapshot: s }.into());
		});
	}

	#[test]
	fn a_snapshot_still_being_built_waits_until_it_is_complete() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_owned_locks(12, &[(1, 0x11, 5, 2, 0xa0)]);
			assert_ok!(apply(PoolStakeHeaders {
				snapshot: McEpochNumber(12),
				pools: vec![header_with(1, 2)],
			}));
			assert_ok!(apply_rows(page(12, vec![row(1, 1)])));
			run_lock_pass();
			assert!(!Snapshot::is_ready(McEpochNumber(12)), "its rows are not all in");

			Snapshot::prune_through(McEpochNumber(12));
			blocks(10);
			assert!(!pruned_through(12), "its rows are still coming in");
			assert!(PoolStakes::<Test>::get(McEpochNumber(12), pool(1)).is_some());

			assert_ok!(apply_rows(page(12, vec![row(1, 2)])));
			assert!(!Snapshot::is_ready(McEpochNumber(12)), "settled, so never ready");
			blocks(30);
			assert!(pruned_through(12));
		});
	}

	#[test]
	fn settling_an_epoch_removes_every_snapshot_up_to_it_in_order() {
		new_test_ext().execute_with(|| {
			complete(12);
			complete(13);
			complete(14);
			blocks(10);

			Snapshot::prune_through(McEpochNumber(13));
			blocks(60);
			assert!(pruned_through(13));
			assert_eq!(PruneNext::<Test>::get(), Some(McEpochNumber(14)));
			assert!(Snapshot::is_ready(McEpochNumber(14)), "a later snapshot stays");
			let pruned: Vec<_> = System::events()
				.into_iter()
				.filter_map(|r| match r.event {
					RuntimeEvent::Snapshot(crate::Event::SnapshotPruned { snapshot }) => {
						Some(snapshot.0)
					},
					_ => None,
				})
				.collect();
			assert_eq!(pruned, vec![12, 13]);
		});
	}
}

mod pruning_locks_and_registrations {
	use super::*;
	use crate::{LockPruneTarget, RegistrationPruneTarget};

	fn block() {
		System::set_block_number(System::block_number() + 1);
		Snapshot::on_initialize(System::block_number());
	}

	#[test]
	fn a_pruned_snapshot_s_spent_locks_are_pruned_until_none_is_left() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(12, &[]);
			assert_ok!(apply(headers(12, &[1])));
			// MaxPrunedPerBlock is 2: a full call, then a short one that finishes.
			set_spent_locks_to_prune(&[2, 1]);

			Snapshot::prune_through(McEpochNumber(12));
			for _ in 0..20 {
				block();
			}
			assert_eq!(prune_spent_calls(), vec![(12, 2), (12, 2)]);
			assert_eq!(LockPruneTarget::<Test>::get(), None);
		});
	}

	#[test]
	fn a_pruned_snapshot_s_inactive_registrations_are_pruned_until_none_is_left() {
		new_test_ext().execute_with(|| {
			set_registrations(Some(12), &[1]);
			set_locks(12, &[]);
			assert_ok!(apply(headers(12, &[1])));
			set_inactive_registrations_to_prune(&[2, 2, 0]);

			Snapshot::prune_through(McEpochNumber(12));
			for _ in 0..20 {
				block();
			}
			assert_eq!(prune_inactive_calls(), vec![(12, 2), (12, 2), (12, 2)]);
			assert_eq!(RegistrationPruneTarget::<Test>::get(), None);
		});
	}
}

#[test]
fn a_page_s_pool_count_is_its_runs_of_one_pool() {
	assert_eq!(crate::pallet::pools_on_page(&[]), 0);
	assert_eq!(crate::pallet::pools_on_page(&[row(1, 1), row(1, 2)]), 1);
	assert_eq!(crate::pallet::pools_on_page(&[row(1, 1), row(2, 1), row(2, 2), row(3, 1)]), 3);
}
