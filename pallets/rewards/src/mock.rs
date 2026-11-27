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
use crate::{LedgerRejected, RewardLedger, RewardsSnapshot, SettlementGate, SplitTerms};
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
	pub escrow: BTreeMap<StakeCredential, u128>,
	/// `L` and `S`.
	pub released: u128,
	pub settled: u128,
	/// Credited reward addresses, in order, and the treasury's total.
	pub credits: Vec<([u8; 32], u128)>,
	pub treasury: u128,
	/// Whether the ledger refuses every operation.
	pub ledger_fails: bool,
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
		with_state(|s| *s.escrow.entry(credential).or_default() += amount);
	}

	fn escrows_after(after: Option<StakeCredential>, max: u32) -> Vec<StakeCredential> {
		with_state(|s| {
			s.escrow
				.iter()
				.filter(|(c, held)| **held > 0 && after.is_none_or(|a| **c > a))
				.map(|(c, _)| *c)
				.take(max as usize)
				.collect()
		})
	}

	fn release_escrow(
		_snapshot: McEpochNumber,
		credential: StakeCredential,
	) -> Option<([u8; 32], u128)> {
		with_state(|s| {
			let address = *s.owner_addresses.get(&credential)?;
			let amount = s.escrow.remove(&credential).filter(|a| *a > 0)?;
			Some((address, amount))
		})
	}
}

pub struct MockGate;
impl SettlementGate for MockGate {
	fn unassigned_released() -> u128 {
		with_state(|s| s.released - s.settled)
	}

	fn note_settled(amount: u128) -> bool {
		with_state(|s| {
			if amount > s.released - s.settled {
				return false;
			}
			s.settled += amount;
			true
		})
	}
}

pub struct MockLedger;
impl RewardLedger for MockLedger {
	fn credit_reward(address: [u8; 32], amount: u128) -> Result<(), LedgerRejected> {
		with_state(|s| {
			if s.ledger_fails {
				return Err(LedgerRejected);
			}
			s.credits.push((address, amount));
			Ok(())
		})
	}

	fn pay_treasury(amount: u128) -> Result<(), LedgerRejected> {
		with_state(|s| {
			if s.ledger_fails {
				return Err(LedgerRejected);
			}
			s.treasury += amount;
			Ok(())
		})
	}
}

impl pallet_rewards::Config for Test {
	type Snapshot = MockSnapshot;
	type Gate = MockGate;
	type Ledger = MockLedger;
	type MaxSettlementStepsPerBlock = MaxSettlementStepsPerBlock;
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	STATE.with(|s| *s.borrow_mut() = State::default());
	let storage = RuntimeGenesisConfig::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(storage);
	ext.execute_with(|| System::set_block_number(1));
	ext
}
