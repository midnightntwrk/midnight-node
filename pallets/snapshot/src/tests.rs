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
use crate::{Error, NextSnapshot, PoolStakeCount};
use frame_support::{
	assert_noop, assert_ok, inherent::ProvideInherent, pallet_prelude::*, traits::Hooks,
};
use midnight_primitives_snapshot::{
	INHERENT_IDENTIFIER, InherentError, PoolStakeHeader, PoolStakeHeaders,
};
use sidechain_domain::{MainchainKeyHash, McEpochNumber};

fn header(pool: u8) -> PoolStakeHeader {
	PoolStakeHeader {
		pool_id: MainchainKeyHash([pool; 28]),
		ada: u64::from(pool) * 1_000_000,
		delegator_count: u32::from(pool),
		retired: false,
		margin: (1, 10),
		owners: vec![[pool; 28]],
	}
}

fn headers(snapshot: u32, pools: &[u8]) -> PoolStakeHeaders {
	PoolStakeHeaders {
		snapshot: McEpochNumber(snapshot),
		pools: pools.iter().map(|p| header(*p)).collect(),
	}
}

fn data(headers: &PoolStakeHeaders) -> InherentData {
	let mut data = InherentData::new();
	data.put_data(INHERENT_IDENTIFIER, headers).unwrap();
	data
}

/// Applies `headers` as one block's inherent.
fn apply(headers: PoolStakeHeaders) -> DispatchResultWithPostInfo {
	let pools = headers.pools.try_into().unwrap();
	let result = Snapshot::set_pool_stake(RuntimeOrigin::none(), headers.snapshot, pools);
	Snapshot::on_finalize(System::block_number());
	result
}

#[test]
fn the_first_snapshot_is_the_latest_complete_one_and_the_rest_follow_in_order() {
	new_test_ext().execute_with(|| {
		set_registrations(Some(12), &[1, 2]);
		assert_eq!(
			Snapshot::next_pool_stake(),
			Some((McEpochNumber(12), vec![MainchainKeyHash([1; 28]), MainchainKeyHash([2; 28])]))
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
fn margins_and_owners_are_checked() {
	new_test_ext().execute_with(|| {
		set_registrations(Some(12), &[1]);
		let mut bad = headers(12, &[1]);
		bad.pools[0].margin = (1, 0);
		assert_noop!(apply(bad.clone()), Error::<Test>::UnexpectedPoolStake);
		bad.pools[0].margin = (2, 1);
		assert_noop!(apply(bad.clone()), Error::<Test>::UnexpectedPoolStake);
		bad.pools[0].margin = (1, 2);
		bad.pools[0].owners = vec![[2; 28], [1; 28]];
		assert_noop!(apply(bad.clone()), Error::<Test>::UnexpectedPoolStake);
		bad.pools[0].owners = vec![[1; 28], [2; 28], [3; 28]];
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
		assert_eq!(Snapshot::pool_stake(McEpochNumber(12)), Some(headers(12, &[1, 2, 3]).pools));
	});
}

#[test]
fn one_inherent_per_block_and_only_unsigned() {
	new_test_ext().execute_with(|| {
		set_registrations(Some(12), &[1]);
		let pools = || headers(12, &[1]).pools.try_into().unwrap();
		assert_noop!(
			Snapshot::set_pool_stake(RuntimeOrigin::signed(1), McEpochNumber(12), pools()),
			sp_runtime::traits::BadOrigin
		);
		assert_ok!(Snapshot::set_pool_stake(RuntimeOrigin::none(), McEpochNumber(12), pools()));
		assert_noop!(
			Snapshot::set_pool_stake(RuntimeOrigin::none(), McEpochNumber(13), pools()),
			Error::<Test>::InherentAlreadyExecuted
		);
	});
}

#[test]
fn a_proposable_observation_is_created_required_and_checked() {
	new_test_ext().execute_with(|| {
		set_registrations(Some(12), &[1, 2]);
		let ours = data(&headers(12, &[1, 2]));
		let call = Snapshot::create_inherent(&ours).unwrap();
		assert_eq!(Snapshot::is_inherent_required(&ours), Ok(Some(InherentError::Missing)));
		assert_ok!(Snapshot::check_inherent(&call, &ours));

		let mut other = headers(12, &[1, 2]);
		other.pools[0].ada += 1;
		let theirs = Snapshot::create_inherent(&data(&other)).unwrap();
		assert_eq!(Snapshot::check_inherent(&theirs, &ours), Err(InherentError::Mismatch));
	});
}

#[test]
fn an_unproposable_observation_is_neither_created_nor_required() {
	new_test_ext().execute_with(|| {
		set_registrations(Some(12), &[1, 2]);
		let wrong = data(&headers(12, &[1]));
		assert!(Snapshot::create_inherent(&wrong).is_none());
		assert_eq!(Snapshot::is_inherent_required(&wrong), Ok(None));
	});
}
