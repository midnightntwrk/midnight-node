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

use super::*;

const MIGRATIONS: &str = "testdata/snapshot";

fn pool(byte: u8) -> MainchainKeyHash {
	MainchainKeyHash([byte; 28])
}

mod margins {
	use super::*;

	#[test]
	fn decimals_become_reduced_fractions() {
		assert_eq!(parse_margin("0"), Ok((0, 1)));
		assert_eq!(parse_margin("1"), Ok((1, 1)));
		assert_eq!(parse_margin("0.1"), Ok((1, 10)));
		assert_eq!(parse_margin("0.25"), Ok((1, 4)));
		assert_eq!(parse_margin("0.01"), Ok((1, 100)));
		assert_eq!(parse_margin("2.5e-05"), Ok((1, 40_000)));
		assert_eq!(parse_margin("1e-10"), Ok((1, 10_000_000_000)));
	}

	#[test]
	fn anything_else_is_refused() {
		for text in ["", ".", "-0.1", "1.5", "NaN", "Infinity", "0.1x", "1e-30"] {
			assert!(parse_margin(text).is_err(), "{text:?}");
		}
	}
}

#[tokio::test]
async fn reads_stake_and_the_certificate_at_the_snapshot_point() {
	let (db, _container) = crate::test_db::test_db(MIGRATIONS).await;
	let source = CandidatesDataSourceImpl::new(db, None).await.unwrap();
	let pools = [pool(0xa0), pool(0xb0), pool(0xc0), pool(0xd0)];

	let headers = source
		.get_pool_stake_headers(McEpochNumber(10), &pools, &McBlockHash([0x09; 32]))
		.await
		.unwrap();

	assert_eq!(headers.snapshot, McEpochNumber(10));
	assert_eq!(
		headers.pools,
		vec![
			PoolStakeHeader {
				pool_id: pool(0xa0),
				ada: 300,
				delegator_count: 2,
				retired: false,
				margin: (1, 10),
				owners: vec![[0x01; 28], [0x02; 28]],
			},
			PoolStakeHeader {
				pool_id: pool(0xb0),
				ada: 50,
				delegator_count: 1,
				retired: true,
				margin: (1, 4),
				owners: vec![],
			},
			PoolStakeHeader {
				pool_id: pool(0xc0),
				ada: 0,
				delegator_count: 0,
				retired: false,
				margin: (1, 100),
				owners: vec![],
			},
			PoolStakeHeader {
				pool_id: pool(0xd0),
				ada: 0,
				delegator_count: 0,
				retired: true,
				margin: (0, 1),
				owners: vec![],
			},
		]
	);
}

#[tokio::test]
async fn a_block_db_sync_does_not_hold_is_an_error() {
	let (db, _container) = crate::test_db::test_db(MIGRATIONS).await;
	let source = CandidatesDataSourceImpl::new(db, None).await.unwrap();
	assert!(
		source
			.get_pool_stake_headers(McEpochNumber(10), &[pool(0xa0)], &McBlockHash([0x42; 32]))
			.await
			.is_err()
	);
}

#[tokio::test]
async fn no_pools_need_no_query() {
	let (db, _container) = crate::test_db::test_db(MIGRATIONS).await;
	let source = CandidatesDataSourceImpl::new(db, None).await.unwrap();
	let headers = source
		.get_pool_stake_headers(McEpochNumber(10), &[], &McBlockHash([0x09; 32]))
		.await
		.unwrap();
	assert!(headers.pools.is_empty());
}
