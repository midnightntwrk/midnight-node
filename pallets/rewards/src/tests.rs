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
use crate::*;
use frame_support::traits::Hooks;
use midnight_primitives_snapshot::{SnapshotLock, StakeCredential};
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};

const A: MainchainKeyHash = MainchainKeyHash([1; 28]);
const B: MainchainKeyHash = MainchainKeyHash([2; 28]);
const C: MainchainKeyHash = MainchainKeyHash([3; 28]);
const OWNER: StakeCredential = StakeCredential::Key([10; 28]);
const D1: StakeCredential = StakeCredential::Key([11; 28]);
const D2: StakeCredential = StakeCredential::Key([12; 28]);
const A_ADDRESS: [u8; 32] = [0xa0; 32];
const B_ADDRESS: [u8; 32] = [0xb0; 32];
const D1_ADDRESS: [u8; 32] = [0xd1; 32];
const D2_ADDRESS: [u8; 32] = [0xd2; 32];
const LOCK_ADDRESS: [u8; 32] = [0xcc; 32];
const LOCK: UtxoId = UtxoId::new([0x77; 32], 0);

const P_A: u128 = 1_000_001;
const P_B: u128 = 500;
const TREASURY: u128 = 7;

fn e(n: u32) -> McEpochNumber {
	McEpochNumber(n)
}

/// Pool A: fixed cost 100,000 STAR and margin 1/10; its owner's row of 200 lovelace is the
/// pledge, delegator D1 (300) names an address, D2 (100) does not, and one lock of 400 STAR
/// of cNIGHT at weight 1: a virtual stake of 1,000. Pool B: a fixed cost above its reward.
fn snapshot() {
	with_state(|s| {
		s.selection = Some(4);
		s.pools.insert(
			A,
			MockPool {
				terms: SplitTerms {
					reward_address: A_ADDRESS,
					fixed_cost: 100_000,
					margin: (1, 10),
					owners: vec![[10; 28]],
					virtual_stake: 1_000,
					cnight_weight: (1, 1),
				},
				rows: vec![vec![(OWNER, 200), (D1, 300)], vec![(D2, 100)]],
				locks: vec![SnapshotLock {
					utxo: LOCK,
					owner: D1,
					cnight: 400,
					reward_address: LOCK_ADDRESS,
				}],
			},
		);
		s.pools.insert(
			B,
			MockPool {
				terms: SplitTerms {
					reward_address: B_ADDRESS,
					fixed_cost: 1_000,
					margin: (0, 1),
					owners: vec![],
					virtual_stake: 0,
					cnight_weight: (1, 1),
				},
				rows: vec![],
				locks: vec![],
			},
		);
		s.delegator_addresses.insert((A, D1), D1_ADDRESS);
		s.owner_addresses.insert(D2, D2_ADDRESS);
	});
}

/// Epoch 5's rewards, closed by a reward of epoch 6.
fn rewards_of_epoch_5() {
	Rewards::note_block_reward(e(5), Some(A), P_A - 1, TREASURY);
	Rewards::note_block_reward(e(5), Some(A), 1, 0);
	Rewards::note_block_reward(e(5), Some(B), P_B, 0);
	Rewards::note_block_reward(e(6), Some(A), 1, 0);
}

fn block() -> u32 {
	let n = System::block_number() + 1;
	System::set_block_number(n);
	Rewards::on_initialize(n);
	Rewards::settle_block();
	Rewards::settle_steps_taken()
}

fn run_until_settled() -> u32 {
	for blocks in 1..=50 {
		block();
		if Rewards::closed_epochs().is_empty() {
			return blocks;
		}
	}
	panic!("not settled in 50 blocks");
}

fn paid() -> Vec<(SettlementEntry, Destination, u128)> {
	System::events()
		.into_iter()
		.filter_map(|r| match r.event {
			RuntimeEvent::Rewards(Event::RewardSettled { entry, to, amount, .. }) => {
				Some((entry, to, amount))
			},
			_ => None,
		})
		.collect()
}

fn pool(operator_id: MainchainKeyHash, payee: RewardPayee) -> SettlementEntry {
	SettlementEntry::Pool { operator_id, payee }
}

impl Pallet<Test> {
	/// Settles once and reports how many steps it took.
	fn settle_steps_taken() -> u32 {
		Self::settle()
	}
}

#[test]
fn the_operator_takes_the_fixed_cost_then_the_margin() {
	assert_eq!(operator_cut(1_000_001, 100_000, (1, 10)), (190_000, 810_001));
	assert_eq!(
		operator_cut(500, 1_000, (1, 10)),
		(500, 0),
		"the whole reward under the fixed cost"
	);
	assert_eq!(operator_cut(1_000, 0, (0, 1)), (0, 1_000));
	assert_eq!(operator_cut(1_000, 0, (1, 0)), (1_000, 0), "a zero denominator takes it all");
	assert_eq!(share(810_001, 200, 1_000), 162_000);
	assert_eq!(share(5, 1, 0), 0);
	assert_eq!(lock_stake(400, (1, 1_000)), 0);
	assert_eq!(lock_stake(4_000, (1, 1_000)), 4);
}

#[test]
fn an_epoch_is_split_then_settled_in_the_mips_order() {
	new_test_ext().execute_with(|| {
		snapshot();
		release(u128::MAX / 2);
		rewards_of_epoch_5();
		run_until_settled();

		// shared = 810,001: the pledge's share 162,000, D1 243,000, D2 81,000, the lock
		// 324,000, and the floors leave 1 to the operator.
		assert_eq!(
			PoolSplits::<Test>::get(e(5), A),
			Some(PoolSplit {
				producer_total: P_A,
				fixed_cost: 100_000,
				margin: (1, 10),
				operator_cut: 190_000,
				shared: 810_001,
				stake: 1_000,
				pledge: 200,
				delegators: 243_000 + 81_000,
				locks: 324_000,
				remainder: 1,
				operator: 190_000 + 162_000 + 1,
			})
		);
		assert_eq!(PoolSplits::<Test>::get(e(5), B).map(|s| s.operator), Some(P_B));

		assert_eq!(
			paid(),
			vec![
				(SettlementEntry::Treasury, Destination::Treasury, TREASURY),
				(pool(A, RewardPayee::Operator), Destination::Address(A_ADDRESS), 352_001),
				(
					pool(A, RewardPayee::Delegator { stake_credential: D1 }),
					Destination::Address(D1_ADDRESS),
					243_000
				),
				(
					pool(A, RewardPayee::Delegator { stake_credential: D2 }),
					Destination::Escrow(D2),
					81_000
				),
				(
					pool(A, RewardPayee::Lock { utxo: LOCK }),
					Destination::Address(LOCK_ADDRESS),
					324_000
				),
				(pool(B, RewardPayee::Operator), Destination::Address(B_ADDRESS), P_B),
				(
					SettlementEntry::EscrowRelease { stake_credential: D2 },
					Destination::Address(D2_ADDRESS),
					81_000
				),
			]
		);
		// Every STAR of the epoch is settled once; the escrow release moves no more.
		assert_eq!(settled(), P_A + P_B + TREASURY);
		assert!(escrow().is_empty());
		// The ledger got the treasury and every address credit, in settlement order, chunk by
		// chunk, each identified by its index in the epoch.
		let chunks = with_state(|s| s.chunks.clone());
		assert_eq!(
			chunks.iter().map(|c| (c.epoch, c.index)).collect::<Vec<_>>(),
			(0..chunks.len() as u32).map(|i| (e(5), i)).collect::<Vec<_>>()
		);
		assert_eq!(chunks.iter().map(|c| c.treasury).sum::<u128>(), TREASURY);
		assert_eq!(
			chunks.iter().flat_map(|c| c.credits.clone()).collect::<Vec<_>>(),
			vec![
				(A_ADDRESS, 352_001),
				(D1_ADDRESS, 243_000),
				(LOCK_ADDRESS, 324_000),
				(B_ADDRESS, P_B),
				(D2_ADDRESS, 81_000)
			]
		);
		assert_eq!(ChunkCount::<Test>::get(e(5)), chunks.len() as u32);
		System::assert_has_event(Event::<Test>::EpochSettled { epoch: e(5) }.into());
		assert_eq!(SettlementCursor::<Test>::get(), None);
	});
}

#[test]
fn an_entry_waits_until_released_night_covers_it() {
	new_test_ext().execute_with(|| {
		snapshot();
		// The treasury's 7, and not the operator's 352,001.
		release(300_000);
		rewards_of_epoch_5();
		for _ in 0..5 {
			block();
		}
		assert_eq!(paid(), vec![(SettlementEntry::Treasury, Destination::Treasury, TREASURY)]);
		assert_eq!(
			SettlementCursor::<Test>::get().map(|c| c.phase),
			Some(Phase::Pools { pool: A, payees: None })
		);

		release(P_A + P_B);
		run_until_settled();
		assert_eq!(paid().len(), 7);
		assert_eq!(settled(), P_A + P_B + TREASURY);
	});
}

#[test]
fn a_block_takes_at_most_its_budget_of_steps() {
	new_test_ext().execute_with(|| {
		snapshot();
		release(u128::MAX / 2);
		rewards_of_epoch_5();
		let mut steps = Vec::new();
		while !Rewards::closed_epochs().is_empty() {
			steps.push(block());
			assert!(steps.len() < 50);
		}
		assert!(steps.iter().all(|s| *s <= MaxSettlementStepsPerBlock::get()));
		assert!(steps.len() > 1, "more work than one block's budget");
		assert_eq!(paid().len(), 7);
	});
}

#[test]
fn a_pool_outside_the_snapshot_is_not_split_and_its_reward_stays_unsettled() {
	new_test_ext().execute_with(|| {
		snapshot();
		release(u128::MAX / 2);
		Rewards::note_block_reward(e(5), Some(C), 900, 0);
		rewards_of_epoch_5();
		run_until_settled();

		System::assert_has_event(
			Event::<Test>::PoolNotSplit { epoch: e(5), pool: C, producer_total: 900 }.into(),
		);
		assert_eq!(PoolSplits::<Test>::get(e(5), C), None);
		assert!(paid().iter().all(|(entry, ..)| *entry != pool(C, RewardPayee::Operator)));
		assert_eq!(settled(), P_A + P_B + TREASURY);
	});
}

#[test]
fn a_chunk_the_ledger_refuses_is_rolled_back_and_paid_once_later() {
	new_test_ext().execute_with(|| {
		snapshot();
		release(u128::MAX / 2);
		with_state(|s| s.ledger_fails = true);
		rewards_of_epoch_5();
		// The split moves nothing and goes on; the first chunk with a payment is refused, and
		// everything its block changed is undone.
		for _ in 0..5 {
			block();
		}
		assert!(paid().is_empty());
		assert_eq!(settled(), 0);
		assert!(escrow().is_empty());
		assert_eq!(ChunkCount::<Test>::get(e(5)), 0);
		// The work of a refused block is undone with its payments, so settlement has not got
		// past the treasury.
		assert!(matches!(
			SettlementCursor::<Test>::get().map(|c| c.phase),
			Some(Phase::Split { .. } | Phase::Treasury)
		));

		with_state(|s| s.ledger_fails = false);
		run_until_settled();
		assert_eq!(paid().len(), 7);
		assert_eq!(settled(), P_A + P_B + TREASURY);
	});
}

#[test]
fn without_a_snapshot_only_the_treasury_is_settled() {
	new_test_ext().execute_with(|| {
		release(u128::MAX / 2);
		rewards_of_epoch_5();
		run_until_settled();
		assert_eq!(paid(), vec![(SettlementEntry::Treasury, Destination::Treasury, TREASURY)]);
		assert_eq!(PoolSplits::<Test>::iter().count(), 0);
	});
}

#[test]
fn a_reward_for_a_closed_epoch_is_ignored() {
	new_test_ext().execute_with(|| {
		rewards_of_epoch_5();
		Rewards::note_block_reward(e(5), Some(B), 1_000, 0);
		assert_eq!(PoolRewards::<Test>::get(e(5), B), P_B);
		assert_eq!(Rewards::closed_epochs(), vec![e(5)]);
		assert_eq!(OpenEpoch::<Test>::get(), Some(e(6)));
	});
}

#[test]
fn a_settled_epoch_is_reported_so_its_snapshots_can_go() {
	new_test_ext().execute_with(|| {
		snapshot();
		release(u128::MAX / 2);
		rewards_of_epoch_5();
		run_until_settled();
		assert_eq!(with_state(|s| s.settled_epochs.clone()), vec![5]);
	});
}

#[test]
fn epochs_waiting_for_released_night_queue_up_without_limit_and_all_settle() {
	new_test_ext().execute_with(|| {
		snapshot();
		// Nothing released: every epoch's settlement waits, and 40 of them close meanwhile.
		for epoch in 5..45 {
			Rewards::note_block_reward(e(epoch), Some(A), 10, 1);
		}
		Rewards::note_block_reward(e(45), Some(A), 10, 1);
		for _ in 0..10 {
			block();
		}
		assert_eq!(Rewards::closed_epochs(), (5..45).map(e).collect::<Vec<_>>());
		assert_eq!(settled(), 0);

		release(u128::MAX / 2);
		for _ in 0..500 {
			if Rewards::closed_epochs().is_empty() {
				break;
			}
			block();
		}
		assert!(Rewards::closed_epochs().is_empty());
		assert_eq!(settled(), 40 * 11);
		assert_eq!(with_state(|s| s.settled_epochs.clone()), (5..45).collect::<Vec<_>>());
	});
}

#[test]
fn the_split_waits_for_a_snapshot_whose_rows_are_still_coming_in() {
	new_test_ext().execute_with(|| {
		snapshot();
		release(u128::MAX / 2);
		with_state(|s| s.snapshot_incomplete = true);
		rewards_of_epoch_5();
		for _ in 0..5 {
			block();
		}
		assert!(paid().is_empty());
		assert!(
			System::events()
				.iter()
				.all(|r| !matches!(r.event, RuntimeEvent::Rewards(Event::PoolNotSplit { .. })))
		);

		with_state(|s| s.snapshot_incomplete = false);
		run_until_settled();
		assert_eq!(paid().len(), 7);
	});
}

mod block_rewards {
	use super::*;

	fn authored_by(epoch: u32, pool: Option<MainchainKeyHash>) {
		with_state(|s| s.author = Some(Authorship { mc_epoch: e(epoch), pool }));
	}

	fn records() -> Vec<(u32, Option<MainchainKeyHash>, u128, u128, u128)> {
		System::events()
			.into_iter()
			.filter_map(|r| match r.event {
				RuntimeEvent::Rewards(Event::BlockRewardRecorded {
					cardano_epoch,
					operator_id,
					base_draw,
					producer_reward,
					treasury_reward,
				}) => Some((
					cardano_epoch.0,
					operator_id,
					base_draw,
					producer_reward,
					treasury_reward,
				)),
				_ => None,
			})
			.collect()
	}

	#[test]
	fn a_registered_author_s_block_draws_from_the_outstanding_reserve() {
		new_test_ext().execute_with(|| {
			authored_by(5, Some(A));
			block();
			block();
			// N_b = floor(B_s / 1000): 1,000,000,000 of 10^12, then 999,000,000 of what is left;
			// the pool gets 95% and the treasury the rest.
			assert_eq!(
				records(),
				vec![
					(5, Some(A), 1_000_000_000, 950_000_000, 50_000_000),
					(5, Some(A), 999_000_000, 949_050_000, 49_950_000),
				]
			);
			let state = Rewards::rewards_state();
			assert_eq!(state.cumulative_base_draw, 1_999_000_000);
			assert_eq!(state.reserve_outstanding + state.cumulative_base_draw, 1_000_000_000_000);
			assert_eq!(PoolRewards::<Test>::get(e(5), A), 950_000_000 + 949_050_000);
			assert_eq!(TreasuryRewards::<Test>::get(e(5)), 50_000_000 + 49_950_000);
		});
	}

	#[test]
	fn a_permissioned_author_s_block_draws_nothing_but_still_closes_epochs() {
		new_test_ext().execute_with(|| {
			authored_by(5, Some(A));
			block();
			authored_by(6, None);
			block();
			assert_eq!(records()[1], (6, None, 0, 0, 0));
			assert_eq!(Rewards::rewards_state().cumulative_base_draw, 1_000_000_000);
			assert_eq!(Rewards::closed_epochs().first(), Some(&e(5)), "epoch 6's block closed 5");
		});
	}

	#[test]
	fn a_block_without_a_known_author_records_nothing() {
		new_test_ext().execute_with(|| {
			block();
			assert!(records().is_empty());
			assert_eq!(Rewards::rewards_state().cumulative_base_draw, 0);
		});
	}

	#[test]
	fn settlement_records_what_each_address_was_credited() {
		new_test_ext().execute_with(|| {
			snapshot();
			release(u128::MAX / 2);
			rewards_of_epoch_5();
			run_until_settled();
			let credited: std::collections::BTreeMap<_, _> =
				Rewards::credited_rewards().into_iter().collect();
			assert_eq!(credited.get(&A_ADDRESS), Some(&352_001));
			assert_eq!(credited.get(&D2_ADDRESS), Some(&81_000), "its escrow, released");
			assert_eq!(Rewards::rewards_state().treasury_paid, TREASURY);
			let epoch = Rewards::epoch_rewards(e(5));
			assert_eq!(epoch.treasury, TREASURY);
			assert_eq!(epoch.pools.len(), 2);
			assert!(epoch.pools.iter().all(|(_, _, split)| split.is_some()));
		});
	}
}
