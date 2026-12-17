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

//! Test runtime.

use crate as pallet_snapshot;
use crate::{SnapshotCandidates, SnapshotLocksSource};
use frame_support::{construct_runtime, derive_impl, parameter_types};
use midnight_primitives_snapshot::{
	CandidateTerms, SnapshotCandidate, SnapshotLock, StakeCredential, StakeWeights,
};
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};
use sp_runtime::BuildStorage;
use std::cell::RefCell;

construct_runtime! {
	pub enum Test {
		System: frame_system,
		Snapshot: pallet_snapshot,
	}
}

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = frame_system::mocking::MockBlock<Test>;
}

parameter_types! {
	pub const MaxPoolsPerSnapshot: u32 = 3;
	pub const MaxOwnersPerPool: u32 = 2;
	pub const MaxStakeRowsPerBlock: u32 = 3;
	pub const MaxLocksVisitedPerBlock: u32 = 2;
	pub const MaxPrunedPerBlock: u32 = 2;
}

thread_local! {
	/// The epoch registrations are complete through, and the candidates of every snapshot:
	/// each pool with whether it had an active node at the snapshot point.
	static REGISTRATIONS: RefCell<(Option<u32>, Vec<(MainchainKeyHash, bool)>)> =
		const { RefCell::new((None, Vec::new())) };
	/// Lock events read through this snapshot's snapshot point, and every pool's locks.
	static LOCKS: RefCell<(u32, Vec<(MainchainKeyHash, SnapshotLock)>)> =
		const { RefCell::new((0, Vec::new())) };
	/// The calls to `prune_spent`, and how many locks each call still finds.
	static PRUNED_LOCKS: RefCell<(Vec<(u32, u32)>, Vec<u32>)> =
		const { RefCell::new((Vec::new(), Vec::new())) };
	/// The calls to `prune_inactive`, and how many registrations each call still finds.
	static PRUNED_REGISTRATIONS: RefCell<(Vec<(u32, u32)>, Vec<u32>)> =
		const { RefCell::new((Vec::new(), Vec::new())) };
	/// The current stake weights, and the epoch Cardano is read through.
	static STAKE_WEIGHTS: RefCell<(StakeWeights, Option<u32>)> =
		const { RefCell::new((UNIT_WEIGHTS, None)) };
}

/// Every stake and reward weight 1.
pub const UNIT_WEIGHTS: StakeWeights =
	StakeWeights { ada: (1, 1), cnight: (1, 1), ada_reward: (1, 1), cnight_reward: (1, 1) };

/// Sets the current `cnight_weight`, as governance would.
pub fn set_cnight_weight(weight: (u64, u64)) {
	STAKE_WEIGHTS.with(|w| w.borrow_mut().0.cnight = weight);
}

/// Sets the current `ada_weight`, as governance would.
pub fn set_ada_weight(weight: (u64, u64)) {
	STAKE_WEIGHTS.with(|w| w.borrow_mut().0.ada = weight);
}

/// Sets the current `ada_reward_weight`, as governance would.
pub fn set_ada_reward_weight(weight: (u64, u64)) {
	STAKE_WEIGHTS.with(|w| w.borrow_mut().0.ada_reward = weight);
}

/// Sets the current `cnight_reward_weight`, as governance would.
pub fn set_cnight_reward_weight(weight: (u64, u64)) {
	STAKE_WEIGHTS.with(|w| w.borrow_mut().0.cnight_reward = weight);
}

/// Sets the epoch Cardano is read through, as registrations reading would.
pub fn set_read_through(epoch: u32) {
	STAKE_WEIGHTS.with(|w| w.borrow_mut().1 = Some(epoch));
}

pub struct MockStakeWeights;
impl frame_support::traits::Get<StakeWeights> for MockStakeWeights {
	fn get() -> StakeWeights {
		STAKE_WEIGHTS.with(|w| w.borrow().0)
	}
}

/// Registrations complete through snapshot `through`, each with `pools` as candidates, all
/// with an active node at the snapshot point.
pub fn set_registrations(through: Option<u32>, pools: &[u8]) {
	set_registrations_with(through, &pools.iter().map(|p| (*p, true)).collect::<Vec<_>>());
}

/// As [`set_registrations`], saying for each pool whether it had an active node at the
/// snapshot point.
pub fn set_registrations_with(through: Option<u32>, pools: &[(u8, bool)]) {
	REGISTRATIONS.with(|r| {
		*r.borrow_mut() =
			(through, pools.iter().map(|(p, a)| (MainchainKeyHash([*p; 28]), *a)).collect())
	});
}

/// Lock events read through the snapshot point of snapshot `through`; `locks` are
/// (pool, utxo byte, cNIGHT).
pub fn set_locks(through: u32, locks: &[(u8, u8, u128)]) {
	LOCKS.with(|l| {
		*l.borrow_mut() = (
			through,
			locks
				.iter()
				.map(|(pool, utxo, cnight)| {
					(
						MainchainKeyHash([*pool; 28]),
						SnapshotLock {
							utxo: UtxoId::new([*utxo; 32], 0),
							owner: StakeCredential::Key([*utxo; 28]),
							cnight: *cnight,
							reward_address: [*utxo; 32],
						},
					)
				})
				.collect(),
		)
	});
}

/// As [`set_locks`], each lock with its owner's and its reward address's byte:
/// (pool, utxo, cNIGHT, owner, reward address).
pub fn set_owned_locks(through: u32, locks: &[(u8, u8, u128, u8, u8)]) {
	LOCKS.with(|l| {
		*l.borrow_mut() = (
			through,
			locks
				.iter()
				.map(|(pool, utxo, cnight, owner, reward)| {
					(
						MainchainKeyHash([*pool; 28]),
						SnapshotLock {
							utxo: UtxoId::new([*utxo; 32], 0),
							owner: StakeCredential::Key([*owner; 28]),
							cnight: *cnight,
							reward_address: [*reward; 32],
						},
					)
				})
				.collect(),
		)
	});
}

/// Makes the next calls to `prune_spent` remove these many locks each, then none.
pub fn set_spent_locks_to_prune(per_call: &[u32]) {
	PRUNED_LOCKS.with(|p| p.borrow_mut().1 = per_call.to_vec());
}

/// The calls made to `prune_spent`: (settled snapshot, max).
pub fn prune_spent_calls() -> Vec<(u32, u32)> {
	PRUNED_LOCKS.with(|p| p.borrow().0.clone())
}

/// Makes the next calls to `prune_inactive` remove these many registrations each, then none.
pub fn set_inactive_registrations_to_prune(per_call: &[u32]) {
	PRUNED_REGISTRATIONS.with(|p| p.borrow_mut().1 = per_call.to_vec());
}

/// The calls made to `prune_inactive`: (settled snapshot, max).
pub fn prune_inactive_calls() -> Vec<(u32, u32)> {
	PRUNED_REGISTRATIONS.with(|p| p.borrow().0.clone())
}

/// The terms every mock candidate has.
pub fn terms(pool: &MainchainKeyHash) -> CandidateTerms {
	CandidateTerms { reward_address: [pool.0[0]; 32], fixed_cost: u128::from(pool.0[0]) }
}

pub struct MockCandidates;
impl SnapshotCandidates for MockCandidates {
	fn candidates(snapshot: McEpochNumber) -> Option<Vec<SnapshotCandidate>> {
		REGISTRATIONS.with(|r| {
			let (through, pools) = &*r.borrow();
			through.is_some_and(|t| snapshot.0 <= t).then(|| {
				pools
					.iter()
					.map(|(pool_id, active)| SnapshotCandidate {
						pool_id: *pool_id,
						terms: terms(pool_id),
						active_at_snapshot_point: *active,
					})
					.collect()
			})
		})
	}

	fn latest_complete() -> Option<McEpochNumber> {
		REGISTRATIONS.with(|r| r.borrow().0.map(McEpochNumber))
	}

	fn read_through() -> Option<McEpochNumber> {
		STAKE_WEIGHTS.with(|w| w.borrow().1.map(McEpochNumber))
	}

	fn prune_inactive(settled: McEpochNumber, max: u32) -> u32 {
		PRUNED_REGISTRATIONS.with(|p| {
			let mut p = p.borrow_mut();
			p.0.push((settled.0, max));
			if p.1.is_empty() { 0 } else { p.1.remove(0) }
		})
	}
}

/// How the mock orders UTXOs: `UtxoId` is not `Ord`.
fn order(utxo: &UtxoId) -> ([u8; 32], u16) {
	(utxo.tx_hash.0, utxo.index.0)
}

/// Pages of at most `max_visited` locks, as the NIGHT staking pallet serves them.
pub struct MockLocks;
impl SnapshotLocksSource for MockLocks {
	fn locks(
		snapshot: McEpochNumber,
		pool_id: MainchainKeyHash,
		after: Option<UtxoId>,
		max_visited: u32,
	) -> Option<(Vec<SnapshotLock>, Option<UtxoId>)> {
		LOCKS.with(|l| {
			let (through, locks) = &*l.borrow();
			if snapshot.0 > *through {
				return None;
			}
			let mut of_pool: Vec<SnapshotLock> = locks
				.iter()
				.filter(|(p, lock)| {
					*p == pool_id && after.is_none_or(|a| order(&lock.utxo) > order(&a))
				})
				.map(|(_, lock)| lock.clone())
				.collect();
			of_pool.sort_by_key(|lock| order(&lock.utxo));
			let rest = of_pool.split_off(of_pool.len().min(max_visited as usize));
			let next = (!rest.is_empty()).then(|| of_pool.last().map(|l| l.utxo)).flatten();
			Some((of_pool, next))
		})
	}

	fn prune_spent(settled: McEpochNumber, max: u32) -> u32 {
		PRUNED_LOCKS.with(|p| {
			let mut p = p.borrow_mut();
			p.0.push((settled.0, max));
			if p.1.is_empty() { 0 } else { p.1.remove(0) }
		})
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_locks(
		snapshot: McEpochNumber,
		pool_id: MainchainKeyHash,
		locks: Vec<SnapshotLock>,
		counted: bool,
	) {
		LOCKS.with(|l| {
			let (through, stored) = &mut *l.borrow_mut();
			*through = (*through).max(snapshot.0);
			// Thread-local, so earlier benchmark runs' locks are still here.
			stored.retain(|(pool, _)| *pool != pool_id);
			// The mock has no entries that are visited but not counted.
			if counted {
				stored.extend(locks.into_iter().map(|lock| (pool_id, lock)));
			}
		});
	}
}

impl pallet_snapshot::Config for Test {
	type Candidates = MockCandidates;
	type Locks = MockLocks;
	type MaxLocksVisitedPerBlock = MaxLocksVisitedPerBlock;
	type MaxPrunedPerBlock = MaxPrunedPerBlock;
	type StakeWeights = MockStakeWeights;
	type MaxPoolsPerSnapshot = MaxPoolsPerSnapshot;
	type MaxOwnersPerPool = MaxOwnersPerPool;
	type MaxStakeRowsPerBlock = MaxStakeRowsPerBlock;
	type WeightInfo = ();
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	set_registrations(None, &[]);
	set_locks(0, &[]);
	STAKE_WEIGHTS.with(|w| *w.borrow_mut() = (UNIT_WEIGHTS, None));
	PRUNED_LOCKS.with(|p| *p.borrow_mut() = (Vec::new(), Vec::new()));
	PRUNED_REGISTRATIONS.with(|p| *p.borrow_mut() = (Vec::new(), Vec::new()));
	let storage = RuntimeGenesisConfig::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(storage);
	ext.execute_with(|| System::set_block_number(1));
	ext
}
