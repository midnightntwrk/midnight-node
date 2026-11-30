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
	DelegatorAddresses, Escrow, LocksComplete, PoolLockStake, PoolStakes, SnapshotLocks, StakeRows,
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
		Some(SplitTerms {
			reward_address: stake.terms.reward_address,
			fixed_cost: stake.terms.fixed_cost,
			margin: stake.margin,
			owners: stake.owners.into_inner(),
			virtual_stake: u128::from(stake.ada)
				.saturating_add(PoolLockStake::<Runtime>::get(snapshot, pool)),
			cnight_weight: crate::Snapshot::cnight_weight(snapshot)?,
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
}

/// Stands in for the ledger's reward operations: a no-op that applies nothing, so settlement
/// records who is owed what without moving any NIGHT.
// TODO: replace with the ledger's reward-chunk entry point (rewards MIP, Open Question 3),
// which does not exist yet, applied atomically with the treasury amount. The treasury part
// could be paid today: `PayBlockRewardsToTreasury` is available and moves STAR from
// `block_reward_pool` to the treasury.
pub struct NoopRewardLedger;

impl pallet_rewards::RewardLedger for NoopRewardLedger {
	fn apply_reward_chunk(chunk: &RewardChunk) -> Result<(), LedgerRejected> {
		log::debug!(
			target: "rewards",
			"Not applied (no ledger operation yet): chunk {} of Cardano epoch {}, {} credits of {} \
			 STAR and {} STAR to the treasury",
			chunk.index,
			chunk.epoch.0,
			chunk.credits.len(),
			chunk.credits.iter().map(|(_, amount)| amount).sum::<u128>(),
			chunk.treasury,
		);
		Ok(())
	}
}
