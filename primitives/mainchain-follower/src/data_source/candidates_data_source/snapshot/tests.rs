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
use midnight_primitives_snapshot::PoolStatus;

const MIGRATIONS: &str = "testdata/snapshot";

fn pool(byte: u8) -> MainchainKeyHash {
	MainchainKeyHash([byte; 28])
}

mod margins {
	use super::*;

	#[test]
	fn doubles_become_the_fraction_of_their_shortest_decimal() {
		assert_eq!(margin_fraction(0.0), Ok((0, 1)));
		assert_eq!(margin_fraction(-0.0), Ok((0, 1)));
		assert_eq!(margin_fraction(1.0), Ok((1, 1)));
		assert_eq!(margin_fraction(0.1), Ok((1, 10)));
		assert_eq!(margin_fraction(0.25), Ok((1, 4)));
		assert_eq!(margin_fraction(0.035), Ok((7, 200)));
		assert_eq!(margin_fraction(2.5e-5), Ok((1, 40_000)));
		assert_eq!(margin_fraction(1e-10), Ok((1, 10_000_000_000)));
		// A margin declared as 1/3 reaches db-sync as its nearest double.
		assert_eq!(margin_fraction(1.0 / 3.0), Ok((3_333_333_333_333_333, 10_000_000_000_000_000)));
	}

	#[test]
	fn anything_else_is_refused() {
		for margin in [f64::NAN, f64::INFINITY, -0.1, 1.5, 1e-30, f64::MIN_POSITIVE] {
			assert!(margin_fraction(margin).is_err(), "{margin}");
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
				ada: 307,
				delegator_count: 3,
				status: PoolStatus::Registered,
				margin: (1, 10),
			},
			PoolStakeHeader {
				pool_id: pool(0xb0),
				ada: 50,
				delegator_count: 1,
				status: PoolStatus::PoolRetiredOnCardano,
				margin: (1, 4),
			},
			// Its two owners have no stake in it: one row of 0 each.
			PoolStakeHeader {
				pool_id: pool(0xc0),
				ada: 0,
				delegator_count: 2,
				status: PoolStatus::Registered,
				margin: (1, 100),
			},
			PoolStakeHeader {
				pool_id: pool(0xd0),
				ada: 0,
				delegator_count: 0,
				status: PoolStatus::PoolRetiredOnCardano,
				margin: (0, 1),
			},
		]
	);
}

#[tokio::test]
async fn the_margin_does_not_depend_on_the_connections_float_text() {
	let (db, _container) = crate::test_db::test_db(MIGRATIONS).await;
	// An operator's connection string or PGOPTIONS can set this; at -14 a float8's text has
	// one significant digit.
	let options = db.connect_options().as_ref().clone().extra_float_digits(-14);
	db.close().await;
	let db = sqlx::PgPool::connect_with(options).await.unwrap();
	let text: String =
		sqlx::query_scalar("SELECT CAST(margin AS TEXT) FROM pool_update WHERE id = 3")
			.fetch_one(&db)
			.await
			.unwrap();
	assert_ne!(text, "0.25");

	let source = CandidatesDataSourceImpl::new(db, None).await.unwrap();
	let headers = source
		.get_pool_stake_headers(
			McEpochNumber(10),
			&[pool(0xa0), pool(0xb0)],
			&McBlockHash([0x09; 32]),
		)
		.await
		.unwrap();
	let margins: Vec<_> = headers.pools.iter().map(|pool| pool.margin).collect();
	assert_eq!(margins, vec![(1, 10), (1, 4)]);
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

mod stake_rows {
	use super::*;

	fn request(pools: &[u8], after: Option<StakeCredential>, max_rows: u32) -> StakeRowsRequest {
		StakeRowsRequest {
			snapshot: McEpochNumber(10),
			pools: pools.iter().map(|p| pool(*p)).collect(),
			after,
			max_rows,
		}
	}

	fn row(pool_byte: u8, credential: StakeCredential, lovelace: u64) -> StakeRow {
		StakeRow { pool_id: pool(pool_byte), credential, lovelace, is_owner: false }
	}

	fn owner_row(pool_byte: u8, key: u8, lovelace: u64) -> StakeRow {
		StakeRow { is_owner: true, ..row(pool_byte, StakeCredential::Key([key; 28]), lovelace) }
	}

	async fn rows(request: &StakeRowsRequest) -> Vec<StakeRow> {
		let (db, _container) = crate::test_db::test_db(MIGRATIONS).await;
		let source = CandidatesDataSourceImpl::new(db, None).await.unwrap();
		source.get_stake_rows(request, &McBlockHash([0x09; 32])).await.unwrap()
	}

	#[tokio::test]
	async fn reads_the_distribution_by_pool_then_keys_before_scripts() {
		assert_eq!(
			rows(&request(&[0xa0, 0xb0], None, 10)).await,
			vec![
				owner_row(0xa0, 0x01, 200),
				owner_row(0xa0, 0x02, 100),
				row(0xa0, StakeCredential::Script([0x00; 28]), 7),
				row(0xb0, StakeCredential::Key([0x03; 28]), 50),
			]
		);
	}

	#[tokio::test]
	async fn pages_follow_the_cursor_into_the_next_pool() {
		assert_eq!(
			rows(&request(&[0xa0, 0xb0], None, 2)).await,
			vec![owner_row(0xa0, 0x01, 200), owner_row(0xa0, 0x02, 100)]
		);
		assert_eq!(
			rows(&request(&[0xa0, 0xb0], Some(StakeCredential::Key([0x02; 28])), 2)).await,
			vec![
				row(0xa0, StakeCredential::Script([0x00; 28]), 7),
				row(0xb0, StakeCredential::Key([0x03; 28]), 50),
			]
		);
	}

	#[tokio::test]
	async fn only_the_requested_pools_are_read() {
		assert_eq!(
			rows(&request(&[0xb0], None, 10)).await,
			vec![row(0xb0, StakeCredential::Key([0x03; 28]), 50)]
		);
	}

	#[tokio::test]
	async fn owners_without_an_entry_for_the_pool_get_a_row_of_0() {
		// Key 03 delegates to pool B, key 05 nowhere; pool B's row of key 03 is no owner row.
		assert_eq!(
			rows(&request(&[0xb0, 0xc0], None, 10)).await,
			vec![
				row(0xb0, StakeCredential::Key([0x03; 28]), 50),
				owner_row(0xc0, 0x03, 0),
				owner_row(0xc0, 0x05, 0),
			]
		);
		assert_eq!(
			rows(&request(&[0xc0], Some(StakeCredential::Key([0x03; 28])), 10)).await,
			vec![owner_row(0xc0, 0x05, 0)]
		);
	}
}
