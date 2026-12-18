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

//! What `pallet-rewards` needs from this runtime: the block's author, the stake snapshot, the
//! settlement gate of `pallet-c2m-bridge`, and the ledger's reward operations.

use alloc::vec::Vec;
use midnight_primitives_snapshot::{DelegatorPayout, LockAddresses, SnapshotLock, StakeCredential};
use pallet_rewards::{LedgerRejected, RewardChunk, SplitTerms};
use pallet_snapshot::{
	DelegatorAddresses, Escrow, LocksComplete, PoolStakes, SnapshotLocks, StakeRows,
	StakeRowsChunks, StakeRowsComplete,
};
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};

use crate::Runtime;

/// The author of the block being executed, from the consensus engine's pre-runtime digest and
/// the committee producing it.
///
/// Read in `pallet-rewards`' `on_initialize`, before the session rotates the committee and the
/// AURA or BABE authorities in this block: the author was chosen from the same authorities,
/// those of the parent state.
pub struct CommitteeBlockAuthor;

impl pallet_rewards::BlockAuthorship for CommitteeBlockAuthor {
	fn block_author() -> Option<pallet_rewards::Authorship> {
		use frame_support::traits::FindAuthor;
		use midnight_primitives_consensus_engine::ActiveEngine;
		use sp_session_validator_management::CommitteeMember as _;

		let digest = frame_system::Pallet::<Runtime>::digest();
		let index = <crate::ConsensusEngine as FindAuthor<u32>>::find_author(
			digest.logs.iter().filter_map(|item| item.as_pre_runtime()),
		)? as usize;
		let committee = crate::SessionCommitteeManagement::current_committee_storage();
		let mc_epoch = committee.mc_epoch?;
		// The member holding the key that signed: an index into the authorities, not into the
		// committee, which would need the two to list seats in the same order.
		let member = match crate::ConsensusEngine::active_engine() {
			ActiveEngine::Aura => {
				let key = pallet_aura::Authorities::<Runtime>::get().get(index)?.clone();
				committee.committee.iter().find(|m| m.authority_keys().aura == key)
			},
			ActiveEngine::Babe => {
				let key = pallet_babe::Authorities::<Runtime>::get().get(index)?.0.clone();
				committee.committee.iter().find(|m| m.authority_keys().babe == key)
			},
		};
		let Some(member) = member else {
			log::error!(
				target: "rewards",
				"The author of block {:?}, authority {index}, is in no seat of the current committee.",
				frame_system::Pallet::<Runtime>::block_number(),
			);
			return None;
		};
		let pool = match member {
			crate::CommitteeMember::Registered { pool_id, .. } => Some(*pool_id),
			crate::CommitteeMember::Permissioned { .. } => None,
		};
		Some(pallet_rewards::Authorship { mc_epoch, pool })
	}
}

/// The stake snapshot `pallet-snapshot` holds.
pub struct SnapshotForRewards;

impl pallet_rewards::RewardsSnapshot for SnapshotForRewards {
	fn selection_snapshot(epoch: McEpochNumber) -> Option<McEpochNumber> {
		crate::Snapshot::selection_snapshot(epoch)
	}

	fn split_terms(snapshot: McEpochNumber, pool: MainchainKeyHash) -> Option<SplitTerms> {
		if !LocksComplete::<Runtime>::get(snapshot) || !StakeRowsComplete::<Runtime>::get(snapshot)
		{
			return None;
		}
		let stake =
			PoolStakes::<Runtime>::get(snapshot, pool).filter(|s| s.status.is_registered())?;
		let weights = crate::Snapshot::stake_weights(snapshot)?;
		Some(SplitTerms {
			reward_address: stake.terms.reward_address,
			fixed_cost: stake.terms.fixed_cost,
			margin: stake.margin,
			owners: stake.owners.into_inner(),
			reward_stake: crate::Snapshot::reward_stake(snapshot, pool),
			ada_reward_weight: weights.ada_reward,
			cnight_reward_weight: weights.cnight_reward,
		})
	}

	fn rows_chunk(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		chunk: u32,
	) -> Option<Vec<(StakeCredential, u64)>> {
		(chunk < StakeRowsChunks::<Runtime>::get(snapshot, pool).unwrap_or(0)).then(|| {
			StakeRows::<Runtime>::get((snapshot, pool, chunk))
				.unwrap_or_default()
				.into_inner()
		})
	}

	fn delegator_payout(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		credential: StakeCredential,
	) -> DelegatorPayout {
		match DelegatorAddresses::<Runtime>::get((snapshot, pool, credential)) {
			Some(LockAddresses::Single(address)) => DelegatorPayout::Address(address),
			Some(LockAddresses::Conflict) | None => DelegatorPayout::Escrow,
		}
	}

	fn locks_after(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		after: Option<UtxoId>,
		max: u32,
	) -> Vec<SnapshotLock> {
		let take = max as usize;
		match after {
			None => SnapshotLocks::<Runtime>::iter_prefix_values((snapshot, pool))
				.take(take)
				.collect(),
			Some(utxo) => SnapshotLocks::<Runtime>::iter_prefix_from(
				(snapshot, pool),
				SnapshotLocks::<Runtime>::hashed_key_for((snapshot, pool, utxo)),
			)
			.map(|(_, lock)| lock)
			.take(take)
			.collect(),
		}
	}

	fn credit_escrow(credential: StakeCredential, amount: u128) {
		crate::Snapshot::credit_escrow(credential, amount)
	}

	fn escrows_after(after: Option<StakeCredential>, max: u32) -> Vec<StakeCredential> {
		let take = max as usize;
		match after {
			None => Escrow::<Runtime>::iter_keys().take(take).collect(),
			Some(credential) => {
				Escrow::<Runtime>::iter_keys_from(Escrow::<Runtime>::hashed_key_for(credential))
					.take(take)
					.collect()
			},
		}
	}

	fn release_escrow(
		snapshot: McEpochNumber,
		credential: StakeCredential,
	) -> Option<([u8; 32], u128)> {
		crate::Snapshot::release_escrow(snapshot, credential)
	}

	fn complete(snapshot: McEpochNumber) -> bool {
		LocksComplete::<Runtime>::get(snapshot) && StakeRowsComplete::<Runtime>::get(snapshot)
	}

	fn settled(epoch: McEpochNumber) {
		crate::Snapshot::prune_through(epoch)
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
		crate::Snapshot::set_up_benchmark_pool(
			snapshot,
			pool,
			midnight_primitives_snapshot::CandidateTerms {
				reward_address: terms.reward_address,
				fixed_cost: terms.fixed_cost,
			},
			terms.margin,
			terms.owners.clone(),
			rows,
			locks,
			addresses,
			midnight_primitives_snapshot::StakeWeights {
				ada: (1, 1),
				cnight: (1, 1),
				ada_reward: terms.ada_reward_weight,
				cnight_reward: terms.cnight_reward_weight,
			},
		);
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_escrow(
		snapshot: McEpochNumber,
		credential: StakeCredential,
		amount: u128,
		address: [u8; 32],
	) {
		crate::Snapshot::set_up_benchmark_escrow(snapshot, credential, amount, address);
	}
}

/// The Reserve releases the bridge left unmirrored: a halt is not resumed while one waits.
pub struct UnmirroredReleases;

impl pallet_rewards::OutstandingFaults for UnmirroredReleases {
	fn outstanding() -> Option<pallet_rewards::HaltReason> {
		crate::C2MBridge::oldest_unmirrored().map(|release| release.fault)
	}
}

/// Released NIGHT available to settle, as `pallet-c2m-bridge` counts it.
pub struct BridgeSettlementGate;

impl pallet_rewards::SettlementGate for BridgeSettlementGate {
	fn unassigned_released() -> u128 {
		crate::C2MBridge::unassigned_released()
	}

	fn note_settled(amount: u128) -> bool {
		crate::C2MBridge::note_settled(amount).is_ok()
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_release(amount: u128) {
		pallet_c2m_bridge::CumulativeReleased::<Runtime>::mutate(|released| {
			*released = released.saturating_add(amount)
		});
	}
}

/// The ledger's block-rewards operations, through `pallet-midnight-system`'s rewards executor
/// (the `apply_rewards_system_transaction` host function, which allows nothing else): a chunk's
/// credits as one `DistributeNight` of kind `Reward`, which moves them from `block_reward_pool`
/// into each address's unclaimed rewards, and its treasury amount as `PayBlockRewardsToTreasury`.
///
/// Both run inside the chunk's storage transaction, which also holds the ledger's state root, so
/// a refusal of either undoes both.
pub struct LedgerRewardLedger;

impl pallet_rewards::RewardLedger for LedgerRewardLedger {
	fn apply_reward_chunk(chunk: &RewardChunk) -> Result<(), LedgerRejected> {
		use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;
		use midnight_primitives::MidnightSystemTransactionRewardsExecutor;

		let execute = |what: &str, tx: Result<Vec<u8>, _>| -> Result<(), LedgerRejected> {
			let tx = tx.map_err(|e| {
				log::error!(target: "rewards", "Could not build {what}: {e:?}");
				LedgerRejected
			})?;
			crate::MidnightSystem::execute_system_transaction(tx).map(|_| ()).map_err(|e| {
				log::warn!(target: "rewards", "The ledger refused {what}: {e:?}");
				LedgerRejected
			})
		};
		if !chunk.credits.is_empty() {
			let outputs = chunk
				.credits
				.iter()
				.enumerate()
				.map(|(i, (address, amount))| (*amount, *address, credit_nonce(chunk, i as u32)))
				.collect();
			execute(
				"the reward credits",
				LedgerApi::construct_distribute_night_reward_system_tx(outputs),
			)?;
		}
		if chunk.treasury > 0 {
			execute(
				"the treasury payment",
				LedgerApi::construct_pay_block_rewards_to_treasury_system_tx(chunk.treasury),
			)?;
		}
		Ok(())
	}
}

/// A credit's nonce, its replay protection in the ledger: unique per Cardano epoch, chunk and
/// position in the chunk, and the same when a refused chunk is applied again.
fn credit_nonce(chunk: &RewardChunk, position: u32) -> [u8; 32] {
	use parity_scale_codec::Encode;
	let mut data = b"midnight:block-reward-credit:".to_vec();
	(chunk.epoch, chunk.index, position).encode_to(&mut data);
	<frame_support::Blake2_256 as frame_support::StorageHasher>::hash(&data)
}

/// Settles block rewards at the end of the block, before pallet-midnight's post-block update.
pub struct SettleRewards;
impl pallet_midnight::BeforePostBlockUpdate for SettleRewards {
	fn before_post_block_update() {
		crate::Rewards::settle_block();
	}
}
