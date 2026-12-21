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

//! Benchmarks of `pallet-snapshot`.
//!
//! A Phase 2 page writes per pool it touches, not per row: a chunk of rows, the pool's two
//! ADA sums and, once the pool's rows are all in, its chunk count. `set_stake_rows` therefore
//! has two components, the rows `n` and the pools `p` they belong to.
//!
//! A lock pass page writes per lock: its copy and, for an address lock, the owner's address
//! per pool and across pools. The `lock_pass_*` benchmarks measure one page of each kind of
//! entry, all of one pool, every owner distinct so that every address write is a new key.

use super::*;
use alloc::vec::Vec;
use frame_benchmarking::v2::*;
use frame_support::BoundedVec;
use frame_system::RawOrigin;
use midnight_primitives_snapshot::{
	CandidateTerms, PoolStatus, SnapshotLock, StakeCredential, StakeRow, StakeWeights,
};
use sidechain_domain::UtxoId;

const SNAPSHOT: McEpochNumber = McEpochNumber(12);

fn pool_id(i: u32) -> MainchainKeyHash {
	let mut hash = [0u8; 28];
	hash[..4].copy_from_slice(&i.to_be_bytes());
	MainchainKeyHash(hash)
}

/// Stores the headers of a snapshot whose `p` pools have `n` delegators between them, as
/// evenly as they divide, with its rows due and its lock pass done, and returns the page of
/// all `n` rows. Applying the page completes every pool and the snapshot's rows, which also
/// marks the snapshot ready: the most a page does.
fn snapshot_due<T: Config>(n: u32, p: u32) -> StakeRowsBatch<T> {
	// Fractional weights, so each row's terms are computed as they are on a real chain.
	SnapshotStakeWeights::<T>::insert(
		SNAPSHOT,
		StakeWeights { ada: (1, 3), cnight: (1, 1_000), ada_reward: (2, 3), cnight_reward: (1, 7) },
	);
	let lovelace = 16_600_000_000;
	let pools: Vec<MainchainKeyHash> = (0..p).map(pool_id).collect();
	let mut rows = Vec::with_capacity(n as usize);
	for (i, pool) in pools.iter().enumerate() {
		let delegators = n / p + u32::from((i as u32) < n % p);
		PoolStakes::<T>::insert(
			SNAPSHOT,
			pool,
			PoolStake {
				ada: lovelace * u64::from(delegators),
				delegator_count: delegators,
				status: PoolStatus::Registered,
				margin: (1, 10),
				terms: CandidateTerms { reward_address: [0; 32], fixed_cost: 0 },
			},
		);
		rows.extend((0..delegators).map(|j| {
			let mut credential = [0u8; 28];
			credential[..4].copy_from_slice(&j.to_be_bytes());
			StakeRow {
				pool_id: *pool,
				credential: StakeCredential::Key(credential),
				lovelace,
				is_owner: false,
			}
		}));
	}
	PoolStakeCount::<T>::insert(SNAPSHOT, p);
	RowsPools::<T>::insert(SNAPSHOT, BoundedVec::truncate_from(pools));
	CurrentRows::<T>::put(RowsCursor {
		snapshot: SNAPSHOT,
		pool_index: 0,
		after: None,
		rows: 0,
		lovelace: 0,
		chunks: 0,
	});
	LocksComplete::<T>::insert(SNAPSHOT, true);
	StakeRowsBatch::<T>::truncate_from(rows)
}

/// What the entries of a lock pass page are.
#[derive(Clone, Copy, PartialEq)]
enum LockKind {
	/// Locks with cNIGHT, counted.
	Staking,
	/// Locks without cNIGHT, counted.
	Address,
	/// Entries the source visits but does not count.
	Skipped,
}

/// Stores a snapshot with one candidate whose `n` lock entries, of kind `kind`, are all the
/// lock pass has left to walk, so that one step walks them and completes the pass.
fn locks_due<T: Config>(n: u32, kind: LockKind) {
	SnapshotStakeWeights::<T>::insert(
		SNAPSHOT,
		StakeWeights { ada: (1, 3), cnight: (1, 1_000), ada_reward: (2, 3), cnight_reward: (1, 7) },
	);
	let pool = pool_id(0);
	let locks = (0..n)
		.map(|i| {
			let mut bytes = [0u8; 32];
			bytes[..4].copy_from_slice(&i.to_be_bytes());
			let mut owner = [0u8; 28];
			owner[..4].copy_from_slice(&i.to_be_bytes());
			SnapshotLock {
				utxo: UtxoId::new(bytes, 0),
				owner: StakeCredential::Key(owner),
				cnight: if kind == LockKind::Staking { 1_000_000_000_000 } else { 0 },
				reward_address: bytes,
			}
		})
		.collect();
	T::Locks::set_up_benchmark_locks(SNAPSHOT, pool, locks, kind != LockKind::Skipped);
	LockPools::<T>::insert(SNAPSHOT, BoundedVec::truncate_from(alloc::vec![pool]));
	CurrentLocks::<T>::put(LockCursor { snapshot: SNAPSHOT, pool_index: 0, after: None });
}

#[benchmarks]
mod benchmarks {
	use super::*;

	/// One Phase 2 page of `n` rows over `p` pools; `p` above `n` counts as `n`, since every
	/// pool on a page has at least one row there.
	#[benchmark]
	fn set_stake_rows(
		n: Linear<1, { T::MaxStakeRowsPerBlock::get() }>,
		p: Linear<1, { T::MaxStakeRowsPerBlock::get().min(T::MaxPoolsPerSnapshot::get()) }>,
	) {
		let p = p.min(n);
		let page = snapshot_due::<T>(n, p);

		#[extrinsic_call]
		apply_snapshot(RawOrigin::None, None, Some((SNAPSHOT, page)));

		assert!(StakeRowsComplete::<T>::get(SNAPSHOT));
		assert_eq!(StakeRowsChunks::<T>::iter_prefix(SNAPSHOT).count() as u32, p);
		assert!(Pallet::<T>::is_ready(SNAPSHOT));
	}

	/// One lock pass page of `n` staking locks.
	#[benchmark]
	fn lock_pass_staking_locks(n: Linear<1, { T::MaxLocksVisitedPerBlock::get() }>) {
		locks_due::<T>(n, LockKind::Staking);

		#[block]
		{
			Pallet::<T>::lock_pass_step();
		}

		assert!(LocksComplete::<T>::get(SNAPSHOT));
		assert_eq!(SnapshotLocks::<T>::iter_prefix((SNAPSHOT,)).count() as u32, n);
	}

	/// One lock pass page of `n` address locks, each of another owner.
	#[benchmark]
	fn lock_pass_address_locks(n: Linear<1, { T::MaxLocksVisitedPerBlock::get() }>) {
		locks_due::<T>(n, LockKind::Address);

		#[block]
		{
			Pallet::<T>::lock_pass_step();
		}

		assert!(LocksComplete::<T>::get(SNAPSHOT));
		assert_eq!(OwnerAddresses::<T>::iter_prefix(SNAPSHOT).count() as u32, n);
	}

	/// One lock pass page of `n` entries the snapshot does not count.
	#[benchmark]
	fn lock_pass_skipped_entries(n: Linear<1, { T::MaxLocksVisitedPerBlock::get() }>) {
		locks_due::<T>(n, LockKind::Skipped);

		#[block]
		{
			Pallet::<T>::lock_pass_step();
		}

		assert!(LocksComplete::<T>::get(SNAPSHOT));
		assert_eq!(SnapshotLocks::<T>::iter_prefix((SNAPSHOT,)).count(), 0);
	}

	impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
