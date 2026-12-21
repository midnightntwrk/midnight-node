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

//! Benchmarks of `pallet-rewards`' settlement.
//!
//! Each benchmark is one block's settlement pass of `n` steps over one pool, in one phase: the
//! split, paying delegators to an address or into escrow, paying staking locks, or releasing
//! escrow. `note_chunk_applied` is the bookkeeping once the ledger has applied a chunk of `n`
//! credits; the ledger's own work, a host function, is not measured here.

use super::*;
use frame_benchmarking::v2::*;

const EPOCH: McEpochNumber = McEpochNumber(5);
const POOL: MainchainKeyHash = MainchainKeyHash([7; 28]);
const PRODUCER_TOTAL: u128 = 1_000_000_000_000;

fn credential(i: u32) -> StakeCredential {
	let mut hash = [0u8; 28];
	hash[..4].copy_from_slice(&i.to_be_bytes());
	StakeCredential::Key(hash)
}

fn address(i: u32) -> [u8; 32] {
	let mut address = [0u8; 32];
	address[..4].copy_from_slice(&i.to_be_bytes());
	address[31] = 1;
	address
}

/// Who the pool's payees are.
#[derive(Clone, Copy, PartialEq)]
enum Payees {
	/// Delegators whose address locks name an address.
	DelegatorsWithAddress,
	/// Delegators with no address: their shares go into escrow.
	DelegatorsInEscrow,
	/// Staking locks.
	StakingLocks,
}

/// Closes `EPOCH` with one pool, `POOL`, whose `n` payees are all `payees`; settles `n` steps a
/// block; releases enough NIGHT for everything. Returns the pool's terms.
fn epoch_closed<T: Config>(n: u32, payees: Payees) -> SplitTerms {
	let mut parameters = T::InitialParameters::get();
	parameters.version = 1;
	parameters.activation_slot = 0;
	parameters.max_updates_per_block = n;
	RewardParameters::<T>::insert(1, parameters);
	LatestParametersVersion::<T>::put(1);
	ClosedEpochs::<T>::insert(QueueHead::<T>::get(), EPOCH);
	QueueTail::<T>::put(QueueHead::<T>::get().saturating_add(1));
	PoolRewards::<T>::insert(EPOCH, POOL, PRODUCER_TOTAL);
	T::Gate::set_up_benchmark_release(u128::MAX / 4);

	let terms = SplitTerms {
		reward_address: address(u32::MAX),
		fixed_cost: 0,
		margin: (1, 10),
		reward_stake: 0,
		ada_reward_weight: (2, 3),
		cnight_reward_weight: (1, 7),
	};
	let delegators = matches!(payees, Payees::DelegatorsWithAddress | Payees::DelegatorsInEscrow);
	let rows = if delegators {
		(0..n)
			.map(|i| PoolRow {
				credential: credential(i),
				lovelace: 16_600_000_000,
				is_owner: false,
			})
			.collect()
	} else {
		Vec::new()
	};
	let addresses = if payees == Payees::DelegatorsWithAddress {
		(0..n).map(|i| (credential(i), address(i))).collect()
	} else {
		Vec::new()
	};
	let locks = if payees == Payees::StakingLocks {
		(0..n)
			.map(|i| SnapshotLock {
				utxo: UtxoId::new(address(i), 0),
				owner: credential(i),
				cnight: 1_000_000_000_000,
				reward_address: address(i),
			})
			.collect()
	} else {
		Vec::new()
	};
	T::Snapshot::set_up_benchmark_pool(EPOCH, POOL, &terms, rows, locks, addresses);
	terms
}

/// Puts settlement at `phase` of `EPOCH`.
fn settling<T: Config>(phase: Phase) {
	SettlementCursor::<T>::put(Cursor { epoch: EPOCH, snapshot: Some(EPOCH), phase });
}

/// Stores `POOL`'s split, as the split phase leaves it, so that its payees can be paid.
fn split_stored<T: Config>() {
	let (operator_cut, shared) = operator_cut(PRODUCER_TOTAL, 0, (1, 10));
	PoolSplits::<T>::insert(
		EPOCH,
		POOL,
		PoolSplit {
			producer_total: PRODUCER_TOTAL,
			fixed_cost: 0,
			margin: (1, 10),
			operator_cut,
			shared,
			stake: u128::from(u64::MAX),
			pledge: 0,
			delegators: 0,
			locks: 0,
			remainder: 0,
			operator: operator_cut,
		},
	);
}

/// Where paying `POOL`'s payees after its operator starts.
fn paying_payees() -> Phase {
	Phase::Pools { pool: POOL, payees: Some(PayeePos::START) }
}

#[benchmarks]
mod benchmarks {
	use super::*;

	/// The split summing `n` delegators' shares.
	#[benchmark]
	fn split_delegators(n: Linear<1, { T::MaxSettlementStepsPerBlock::get() }>) {
		epoch_closed::<T>(n, Payees::DelegatorsWithAddress);
		settling::<T>(Phase::Split {
			pool: POOL,
			payees: PayeePos::START,
			progress: Default::default(),
		});

		let steps;
		#[block]
		{
			steps = Pallet::<T>::settle_pass().0;
		}

		assert_eq!(steps, n, "every step of the budget taken");
	}

	/// Paying `n` delegators, each to the address its address locks name.
	#[benchmark]
	fn pay_delegators_to_address(n: Linear<1, { T::MaxSettlementStepsPerBlock::get() }>) {
		epoch_closed::<T>(n, Payees::DelegatorsWithAddress);
		split_stored::<T>();
		settling::<T>(paying_payees());

		let steps;
		#[block]
		{
			steps = Pallet::<T>::settle_pass().0;
		}

		assert_eq!(steps, n, "every step of the budget taken");
	}

	/// Paying `n` delegators without an address, each into escrow.
	#[benchmark]
	fn pay_delegators_into_escrow(n: Linear<1, { T::MaxSettlementStepsPerBlock::get() }>) {
		epoch_closed::<T>(n, Payees::DelegatorsInEscrow);
		split_stored::<T>();
		settling::<T>(paying_payees());

		let steps;
		#[block]
		{
			steps = Pallet::<T>::settle_pass().0;
		}

		assert_eq!(steps, n, "every step of the budget taken");
	}

	/// Paying `n` staking locks.
	#[benchmark]
	fn pay_staking_locks(n: Linear<1, { T::MaxSettlementStepsPerBlock::get() }>) {
		epoch_closed::<T>(n, Payees::StakingLocks);
		split_stored::<T>();
		settling::<T>(paying_payees());

		let steps;
		#[block]
		{
			steps = Pallet::<T>::settle_pass().0;
		}

		assert_eq!(steps, n, "every step of the budget taken");
	}

	/// Releasing `n` credentials' escrow, each to the address its address locks name.
	#[benchmark]
	fn release_escrows(n: Linear<1, { T::MaxSettlementStepsPerBlock::get() }>) {
		epoch_closed::<T>(n, Payees::StakingLocks);
		for i in 0..n {
			T::Snapshot::set_up_benchmark_escrow(EPOCH, credential(i), 1_000_000, address(i));
		}
		settling::<T>(Phase::Escrow { after: None });

		let steps;
		#[block]
		{
			steps = Pallet::<T>::settle_pass().0;
		}

		assert_eq!(steps, n, "every step of the budget taken");
	}

	/// The bookkeeping once the ledger has applied a chunk of `n` credits, each to another
	/// address.
	#[benchmark]
	fn note_chunk_applied(n: Linear<1, { T::MaxSettlementStepsPerBlock::get() }>) {
		let chunk = RewardChunk {
			epoch: EPOCH,
			index: 0,
			credits: (0..n).map(|i| (address(i), 1_000_000)).collect(),
			treasury: 1_000_000,
		};

		#[block]
		{
			Pallet::<T>::note_chunk_applied(&chunk);
		}

		assert_eq!(ChunkCount::<T>::get(EPOCH), 1);
	}

	impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
