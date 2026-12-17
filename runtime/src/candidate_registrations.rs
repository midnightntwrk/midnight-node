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

//! What `pallet-candidate-registrations` needs from this runtime.
//!
//! The session key half lives here rather than in the pallet because this is
//! the only place that knows what [`SessionKeys`] is made of. Verifying a
//! proof of possession and filling a `SessionKeys` field are the same
//! expression, so a registration that survives verification always assembles,
//! and adding a key type to `SessionKeys` without handling it here is a
//! missing-field compile error.

use midnight_primitives_candidate_registrations::{
	CandidateKeys, CrossChainAccount, CrossChainPublicKeyBytes, KeyTypeIdBytes,
	RegistrationInvalidReason, SessionKeyAuthority,
};
use pallet_candidate_registrations::validation::{
	find_key, verify_ecdsa, verify_ed25519, verify_sr25519,
};
use sp_core::{
	crypto::{
		KeyTypeId,
		key_types::{AURA, BABE, BEEFY, GRANDPA},
	},
	ecdsa,
};

use crate::{AccountId, CrossChainPublic, Runtime, opaque::SessionKeys};

/// Derives a registered candidate's account from their cross-chain key.
///
/// Goes through `CrossChainPublic`'s own conversion rather than repeating it,
/// because that conversion is the one the committee hand-off applies:
/// `committee_account_ids` maps each member with `authority_id().into()`. The
/// pallet's session key index names accounts by this derivation, and checks
/// them against the accounts the hand-off set keys for; a derivation that
/// drifted from the hand-off's would compare accounts that never match.
pub struct CrossChainAccountId;

impl CrossChainAccount<AccountId> for CrossChainAccountId {
	fn account_id(cross_chain_pub_key: &CrossChainPublicKeyBytes) -> AccountId {
		CrossChainPublic::from(ecdsa::Public::from_raw(cross_chain_pub_key.0)).into()
	}
}

/// Verifies a registration's session keys.
pub struct RuntimeSessionKeyAuthority;

impl SessionKeyAuthority<AccountId> for RuntimeSessionKeyAuthority {
	type Keys = SessionKeys;

	fn verify_and_assemble(
		keys: &CandidateKeys,
		cross_chain_pub_key: &CrossChainPublicKeyBytes,
	) -> Result<Self::Keys, RegistrationInvalidReason> {
		// One expression per field: the proof that is checked is the key that
		// is stored. Adding a field to `SessionKeys` fails to compile here.
		Ok(SessionKeys {
			aura: verify_sr25519(find_key(keys, AURA)?, cross_chain_pub_key)?.into(),
			grandpa: verify_ed25519(find_key(keys, GRANDPA)?, cross_chain_pub_key)?.into(),
			babe: verify_sr25519(find_key(keys, BABE)?, cross_chain_pub_key)?.into(),
			beefy: verify_ecdsa(find_key(keys, BEEFY)?, cross_chain_pub_key)?.into(),
		})
	}

	fn key_owner(id: KeyTypeIdBytes, bytes: &[u8]) -> Option<AccountId> {
		// `ValidatorId` is `AccountId` here (see `pallet_session::Config`), so
		// the owner the session pallet indexes is the account directly.
		pallet_session::Pallet::<Runtime>::key_owner(KeyTypeId(id), bytes)
	}
}

/// The registered candidates of each snapshot, for `pallet_snapshot`: the pools active and
/// valid at its registration point (MIP rule 18).
pub struct RegisteredSnapshotCandidates;

impl pallet_snapshot::SnapshotCandidates for RegisteredSnapshotCandidates {
	fn candidates(
		snapshot: sidechain_domain::McEpochNumber,
	) -> Option<alloc::vec::Vec<midnight_primitives_snapshot::SnapshotCandidate>> {
		Some(
			crate::CandidateRegistrations::active_candidates_for(snapshot)?
				.into_iter()
				.map(|(pool_id, _, _, terms)| midnight_primitives_snapshot::SnapshotCandidate {
					pool_id,
					terms: midnight_primitives_snapshot::CandidateTerms {
						reward_address: terms.reward_address.0,
						fixed_cost: terms.fixed_cost,
					},
					active_at_snapshot_point:
						crate::CandidateRegistrations::active_node_at_snapshot_point(
							&pool_id, snapshot,
						),
				})
				.collect(),
		)
	}

	fn read_through() -> Option<sidechain_domain::McEpochNumber> {
		pallet_candidate_registrations::ReadThroughEpoch::<crate::Runtime>::get()
	}

	fn prune_inactive(settled: sidechain_domain::McEpochNumber, max: u32) -> u32 {
		crate::CandidateRegistrations::prune_inactive(settled, max)
	}

	fn latest_complete() -> Option<sidechain_domain::McEpochNumber> {
		pallet_candidate_registrations::ReadThroughEpoch::<crate::Runtime>::get().map(|read| {
			sidechain_domain::McEpochNumber(
				read.0 + midnight_primitives_candidate_registrations::REGISTRATION_EPOCH_OFFSET,
			)
		})
	}
}

/// The current stake and reward weights, for `pallet_snapshot`.
pub struct SystemParametersStakeWeights;

impl frame_support::traits::Get<midnight_primitives_snapshot::StakeWeights>
	for SystemParametersStakeWeights
{
	fn get() -> midnight_primitives_snapshot::StakeWeights {
		midnight_primitives_snapshot::StakeWeights {
			ada: crate::SystemParameters::get_ada_weight(),
			cnight: crate::SystemParameters::get_cnight_weight(),
			ada_reward: crate::SystemParameters::get_ada_reward_weight(),
			cnight_reward: crate::SystemParameters::get_cnight_reward_weight(),
		}
	}
}

/// The locks of each pool as of a snapshot point, for `pallet_snapshot`.
pub struct NightStakingSnapshotLocks;

impl pallet_snapshot::SnapshotLocksSource for NightStakingSnapshotLocks {
	fn locks(
		snapshot: sidechain_domain::McEpochNumber,
		pool_id: sidechain_domain::MainchainKeyHash,
		after: Option<sidechain_domain::UtxoId>,
		max_visited: u32,
	) -> Option<(
		alloc::vec::Vec<midnight_primitives_snapshot::SnapshotLock>,
		Option<sidechain_domain::UtxoId>,
	)> {
		use midnight_primitives_night_staking::LockOwner;
		use midnight_primitives_snapshot::{SnapshotLock, StakeCredential};
		let page = crate::NightStaking::locks_of_pool(snapshot, pool_id, after, max_visited)?;
		let locks = page
			.locks
			.into_iter()
			.map(|(utxo, terms)| SnapshotLock {
				utxo,
				owner: match terms.owner {
					LockOwner::Key(hash) => StakeCredential::Key(hash),
					LockOwner::Script(hash) => StakeCredential::Script(hash),
				},
				cnight: terms.cnight,
				reward_address: terms.reward_address.0,
			})
			.collect();
		Some((locks, page.next))
	}

	fn prune_spent(settled: sidechain_domain::McEpochNumber, max: u32) -> u32 {
		crate::NightStaking::prune_spent(settled, max)
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_locks(
		snapshot: sidechain_domain::McEpochNumber,
		pool_id: sidechain_domain::MainchainKeyHash,
		locks: alloc::vec::Vec<midnight_primitives_snapshot::SnapshotLock>,
		counted: bool,
	) {
		use midnight_primitives_night_staking::{
			LockEntry, LockOwner, LockTerms, SNAPSHOT_EPOCH_OFFSET,
		};
		use midnight_primitives_snapshot::StakeCredential;
		let point = snapshot.0.saturating_sub(SNAPSHOT_EPOCH_OFFSET);
		// Created before the snapshot point to count, at it not to.
		let created_in =
			sidechain_domain::McEpochNumber(if counted { point.saturating_sub(1) } else { point });
		for lock in locks {
			pallet_night_staking::Locks::<Runtime>::insert(
				pool_id,
				lock.utxo,
				LockEntry {
					terms: LockTerms {
						owner: match lock.owner {
							StakeCredential::Key(hash) => LockOwner::Key(hash),
							StakeCredential::Script(hash) => LockOwner::Script(hash),
						},
						cnight: lock.cnight,
						reward_address:
							midnight_primitives_candidate_registrations::RewardAddressBytes(
								lock.reward_address,
							),
					},
					created_in,
					spent_in: None,
				},
			);
		}
		pallet_night_staking::ReadThroughEpoch::<Runtime>::put(sidechain_domain::McEpochNumber(
			point,
		));
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use sp_core::{Pair, crypto::AccountId32};
	use sp_io::hashing::blake2_256;

	/// Session keys prove possession over the same transformation of the
	/// cross-chain key the candidate's account is derived with.
	#[test]
	fn the_session_key_message_is_the_candidate_account() {
		for seed in 1u8..9 {
			let crch = CrossChainPublicKeyBytes(ecdsa::Pair::from_seed(&[seed; 32]).public().0);

			let account = CrossChainAccountId::account_id(&crch);

			assert_eq!(
				midnight_primitives_candidate_registrations::SessionKeyMessage::new(crch)
					.to_signed_bytes(),
				<AccountId as AsRef<[u8]>>::as_ref(&account).to_vec(),
				"seed {seed}"
			);
		}
	}

	/// The derivation is consensus-visible: changing it moves every candidate
	/// that has already registered to a different account, while their session
	/// keys stay bound to the old one. Pinned against the formula rather than
	/// against a second call to the code under test.
	#[test]
	fn a_candidate_account_is_blake2_256_of_the_compressed_cross_chain_key() {
		for seed in 1u8..9 {
			let raw = ecdsa::Pair::from_seed(&[seed; 32]).public().0;

			let derived = CrossChainAccountId::account_id(&CrossChainPublicKeyBytes(raw));

			assert_eq!(derived, AccountId32::new(blake2_256(&raw)), "seed {seed}");
		}
	}

	/// The hand-off maps committee members with `authority_id().into()`
	/// (`committee_account_ids`). A candidate must land on that same account,
	/// or the pallet's key index and the keys the hand-off sets name different
	/// accounts for the same candidate.
	#[test]
	fn a_candidate_account_is_the_account_the_committee_is_applied_under() {
		for seed in 1u8..9 {
			let raw = ecdsa::Pair::from_seed(&[seed; 32]).public().0;

			let at_registration = CrossChainAccountId::account_id(&CrossChainPublicKeyBytes(raw));
			let at_hand_off: AccountId =
				CrossChainPublic::from(ecdsa::Public::from_raw(raw)).into();

			assert_eq!(at_registration, at_hand_off, "seed {seed}");
		}
	}
}
