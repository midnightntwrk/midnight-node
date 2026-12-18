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

use crate as pallet_rewards;
use crate::{
	Authorship, BlockAuthorship, LedgerRejected, RewardChunk, RewardLedger, RewardParametersV1,
	RewardsSnapshot, SettlementGate, SplitTerms,
};
use frame_support::storage::unhashed;
use frame_support::{construct_runtime, derive_impl, parameter_types};
use midnight_primitives_snapshot::{DelegatorPayout, SnapshotLock, StakeCredential};
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};
use sp_runtime::BuildStorage;
use std::cell::RefCell;
use std::collections::BTreeMap;

construct_runtime! {
	pub enum Test {
		System: frame_system,
		Rewards: pallet_rewards,
	}
}

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = frame_system::mocking::MockBlock<Test>;
}

parameter_types! {
	pub const MaxSettlementStepsPerBlock: u32 = 4;
	pub const InitialRewardReserve: u128 = 1_000_000_000_000;
	// `pi = 1`, `B = 1/2`, `T = 0` and a thousand blocks a year: `R = 1/1,000`.
	pub InitialParameters: RewardParametersV1 = RewardParametersV1 {
		version: 1,
		activation_slot: 0,
		initial_expansion_n: 1,
		initial_expansion_d: 1,
		reserve_allocation_n: 1,
		reserve_allocation_d: 2,
		treasury_allocation_n: 0,
		treasury_allocation_d: 1,
		expected_blocks_per_year: 1_000,
		distribution_rate_n: 1,
		distribution_rate_d: 1_000,
		fixed_subsidy_n: 95,
		fixed_subsidy_d: 100,
		recipient_split_policy: [0; 32],
		recipient_policy_hash: [0; 32],
		max_updates_per_block: 4,
		publication_hash: [0; 32],
		governance_action_hash: [0; 32],
	};
}

/// The slot of the block being executed.
pub struct MockSlot;
impl frame_support::traits::Get<u64> for MockSlot {
	fn get() -> u64 {
		with_state(|s| s.slot)
	}
}

/// A pool of the mock snapshot.
#[derive(Clone)]
pub struct MockPool {
	pub terms: SplitTerms,
	/// Rows chunks, each ascending by credential.
	pub rows: Vec<Vec<(StakeCredential, u64)>>,
	/// Locks, ascending by UTXO.
	pub locks: Vec<SnapshotLock>,
}

#[derive(Default)]
pub struct State {
	/// The snapshot every epoch's committees were selected from.
	pub selection: Option<u32>,
	pub pools: BTreeMap<MainchainKeyHash, MockPool>,
	/// Delegators whose locks for the pool name one address.
	pub delegator_addresses: BTreeMap<(MainchainKeyHash, StakeCredential), [u8; 32]>,
	/// Credentials whose locks name one address across pools.
	pub owner_addresses: BTreeMap<StakeCredential, [u8; 32]>,
	/// The chunks the ledger applied.
	pub chunks: Vec<RewardChunk>,
	/// Whether the ledger refuses every chunk.
	pub ledger_fails: bool,
	/// Whether the snapshot's rows are still coming in.
	pub snapshot_incomplete: bool,
	/// The epochs reported settled, in order.
	pub settled_epochs: Vec<u32>,
	/// The author of the blocks being executed.
	pub author: Option<Authorship>,
	/// The slot of the block being executed.
	pub slot: u64,
	/// A halt condition still outstanding.
	pub outstanding_fault: Option<crate::HaltReason>,
}

// `L`, `S` and escrow live in storage, as the runtime's do, so a refused chunk rolls them back.
const RELEASED: &[u8] = b"mock:released";
const SETTLED: &[u8] = b"mock:settled";
const ESCROW: &[u8] = b"mock:escrow";

pub fn released() -> u128 {
	unhashed::get_or_default(RELEASED)
}
pub fn release(star: u128) {
	unhashed::put(RELEASED, &(released() + star));
}
pub fn settled() -> u128 {
	unhashed::get_or_default(SETTLED)
}
pub fn escrow() -> BTreeMap<StakeCredential, u128> {
	unhashed::get_or_default(ESCROW)
}
fn put_escrow(escrow: &BTreeMap<StakeCredential, u128>) {
	unhashed::put(ESCROW, escrow);
}

thread_local! {
	pub static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
	STATE.with(|s| f(&mut s.borrow_mut()))
}

pub struct MockSnapshot;
impl RewardsSnapshot for MockSnapshot {
	fn selection_snapshot(_epoch: McEpochNumber) -> Option<McEpochNumber> {
		with_state(|s| s.selection.map(McEpochNumber))
	}

	fn split_terms(_snapshot: McEpochNumber, pool: MainchainKeyHash) -> Option<SplitTerms> {
		with_state(|s| s.pools.get(&pool).map(|p| p.terms.clone()))
	}

	fn rows_chunk(
		_snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		chunk: u32,
	) -> Option<Vec<(StakeCredential, u64)>> {
		with_state(|s| s.pools.get(&pool)?.rows.get(chunk as usize).cloned())
	}

	fn delegator_payout(
		_snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		credential: StakeCredential,
	) -> DelegatorPayout {
		with_state(|s| {
			s.delegator_addresses
				.get(&(pool, credential))
				.map_or(DelegatorPayout::Escrow, |a| DelegatorPayout::Address(*a))
		})
	}

	fn locks_after(
		_snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		after: Option<UtxoId>,
		max: u32,
	) -> Vec<SnapshotLock> {
		with_state(|s| {
			let locks = s.pools.get(&pool).map(|p| p.locks.clone()).unwrap_or_default();
			let start = after.map_or(0, |a| {
				locks.iter().position(|l| l.utxo == a).map_or(locks.len(), |i| i + 1)
			});
			locks.into_iter().skip(start).take(max as usize).collect()
		})
	}

	fn credit_escrow(credential: StakeCredential, amount: u128) {
		let mut held = escrow();
		*held.entry(credential).or_default() += amount;
		put_escrow(&held);
	}

	fn escrows_after(after: Option<StakeCredential>, max: u32) -> Vec<StakeCredential> {
		escrow()
			.into_iter()
			.filter(|(c, held)| *held > 0 && after.is_none_or(|a| *c > a))
			.map(|(c, _)| c)
			.take(max as usize)
			.collect()
	}

	fn release_escrow(
		_snapshot: McEpochNumber,
		credential: StakeCredential,
	) -> Option<([u8; 32], u128)> {
		let address = with_state(|s| s.owner_addresses.get(&credential).copied())?;
		let mut held = escrow();
		let amount = held.remove(&credential).filter(|a| *a > 0)?;
		put_escrow(&held);
		Some((address, amount))
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_pool(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		terms: &SplitTerms,
		rows: Vec<(StakeCredential, u64)>,
		locks: Vec<SnapshotLock>,
		addresses: Vec<(StakeCredential, [u8; 32])>,
	) {
		let reward_stake = rows
			.iter()
			.map(|(_, lovelace)| crate::ada_stake(*lovelace, terms.ada_reward_weight))
			.chain(locks.iter().map(|l| crate::lock_stake(l.cnight, terms.cnight_reward_weight)))
			.sum();
		with_state(|s| {
			// Thread-local, so earlier benchmark runs' state is still here.
			*s = State::default();
			s.selection = Some(snapshot.0);
			s.pools.insert(
				pool,
				MockPool {
					terms: SplitTerms { reward_stake, ..terms.clone() },
					rows: rows.chunks(2_000).map(|c| c.to_vec()).collect(),
					locks,
				},
			);
			for (credential, address) in addresses {
				s.delegator_addresses.insert((pool, credential), address);
				s.owner_addresses.insert(credential, address);
			}
		});
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_escrow(
		snapshot: McEpochNumber,
		credential: StakeCredential,
		amount: u128,
		address: [u8; 32],
	) {
		let mut held = escrow();
		held.insert(credential, amount);
		put_escrow(&held);
		with_state(|s| {
			s.selection = Some(snapshot.0);
			s.owner_addresses.insert(credential, address);
		});
	}

	fn complete(_snapshot: McEpochNumber) -> bool {
		with_state(|s| !s.snapshot_incomplete)
	}

	fn settled(epoch: McEpochNumber) {
		with_state(|s| s.settled_epochs.push(epoch.0));
	}
}

pub struct MockGate;
impl SettlementGate for MockGate {
	fn unassigned_released() -> u128 {
		released() - settled()
	}

	fn note_settled(amount: u128) -> bool {
		if amount > Self::unassigned_released() {
			return false;
		}
		unhashed::put(SETTLED, &(settled() + amount));
		true
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_release(amount: u128) {
		release(amount);
	}
}

pub struct MockLedger;
impl RewardLedger for MockLedger {
	fn apply_reward_chunk(chunk: &RewardChunk) -> Result<(), LedgerRejected> {
		with_state(|s| {
			if s.ledger_fails {
				return Err(LedgerRejected);
			}
			s.chunks.push(chunk.clone());
			Ok(())
		})
	}
}

pub struct MockAuthor;
impl BlockAuthorship for MockAuthor {
	fn block_author() -> Option<Authorship> {
		with_state(|s| s.author)
	}
}

impl pallet_rewards::Config for Test {
	type Snapshot = MockSnapshot;
	type Gate = MockGate;
	type Ledger = MockLedger;
	type MaxSettlementStepsPerBlock = MaxSettlementStepsPerBlock;
	type BlockAuthor = MockAuthor;
	type InitialRewardReserve = InitialRewardReserve;
	type InitialParameters = InitialParameters;
	type CurrentSlot = MockSlot;
	type GovernanceOrigin = frame_system::EnsureRoot<u64>;
	type Faults = MockFaults;
}

/// An outstanding halt condition, as the bridge would hold one.
pub struct MockFaults;
impl crate::OutstandingFaults for MockFaults {
	fn outstanding() -> Option<crate::HaltReason> {
		with_state(|s| s.outstanding_fault)
	}
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	STATE.with(|s| *s.borrow_mut() = State::default());
	let storage = RuntimeGenesisConfig::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(storage);
	ext.execute_with(|| System::set_block_number(1));
	ext
}
