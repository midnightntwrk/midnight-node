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

//! Runtime migrations
//!
//! Fixed, one-shot migrations usually live in a pallet's own `migrations` module and are wired
//! into `SingleBlockMigrations` or [`crate::Migrations`]. `authority_keys` below is the
//! exception: it is custom, runtime-specific logic for one combined translation that does not
//! belong in the generic pallet, and is only wired in for as long as that upgrade is relevant.

use frame_support::{
	migrations::{FailedMigrationHandler, FailedMigrationHandling, FreezeChainOnFailedMigration},
	traits::SafeMode as SafeModeTrait,
};

/// The migrations of the `decentralization` feature, nothing without it. An alias because
/// a migration tuple cannot hold a `#[cfg]` element.
#[cfg(feature = "decentralization")]
pub type DecentralizationMigrations = (
	pallet_system_parameters::migrations::InitializeCnightWeight<crate::Runtime>,
	pallet_system_parameters::migrations::InitializeAdaWeight<crate::Runtime>,
	pallet_system_parameters::migrations::InitializeAdaRewardWeight<crate::Runtime>,
	pallet_system_parameters::migrations::InitializeCnightRewardWeight<crate::Runtime>,
	pallet_rewards::migrations::InitializeRewardParameters<crate::Runtime>,
);
/// The migrations of the `decentralization` feature, nothing without it.
#[cfg(not(feature = "decentralization"))]
pub type DecentralizationMigrations = ();

/// On a failed multi-block migration: enter safe mode indefinitely and force-unstuck the
/// migration cursor, so the chain keeps producing blocks (with user calls filtered) and
/// governance can ship a fixed runtime and `force_exit` safe mode.
///
/// Upstream's `FreezeChainOnFailedMigration` (and `EnterSafeModeOnFailedMigration`, which
/// falls back to `KeepStuck` — see paritytech/polkadot-sdk#12921) leave the cursor `Stuck`:
/// `MultiBlockMigrator::ongoing()` stays true forever, Executive admits only inherents, and
/// `frame_system::can_set_code` rejects upgrades — a permanent liveness failure with no
/// on-chain recovery on a standalone chain. Hence this custom handler.
pub struct EnterSafeModeAndUnstuckOnFailedMigration;
impl FailedMigrationHandler for EnterSafeModeAndUnstuckOnFailedMigration {
	fn failed(migration: Option<u32>) -> FailedMigrationHandling {
		// `enter(MAX)` saturates `EnteredUntil` to `BlockNumber::MAX`: safe mode never
		// auto-exits, only governance's `force_exit` lifts it.
		let entered = if crate::SafeMode::is_entered() {
			<crate::SafeMode as SafeModeTrait>::extend(crate::BlockNumber::MAX)
		} else {
			<crate::SafeMode as SafeModeTrait>::enter(crate::BlockNumber::MAX)
		};
		if entered.is_err() {
			// Fail closed: freezing is still safer than running unfiltered on half-migrated state.
			return FreezeChainOnFailedMigration::failed(migration);
		}
		log::error!(
			"Multi-block migration {migration:?} failed; entered safe mode and unstuck the \
			 cursor. Governance must ship a fixed runtime and force_exit safe mode."
		);
		FailedMigrationHandling::ForceUnstuck
	}
}

pub mod bridge_reserve_validator {
	//! #1513 added `reserve_validator_address` to `MainChainScripts` without a migration, so the
	//! stored 3-field value no longer decodes, silently, as the item is `OptionQuery`. The new
	//! field is left empty for governance to set via `set_main_chain_scripts`.
	//!
	//! Raw bytes rather than `translate`, which would also accept a current value as a legacy
	//! prefix; `decode_all` tells the layouts apart. Not a `VersionedMigration`, as the bridge
	//! pallet declares no storage version.

	use frame_support::storage::unhashed;
	use frame_support::traits::OnRuntimeUpgrade;
	use frame_support::weights::Weight;
	use parity_scale_codec::{Decode, DecodeAll, Encode};
	use sidechain_domain::{AssetName, MainchainAddress, PolicyId};
	use sp_partner_chains_bridge::MainChainScripts;

	use crate::Runtime;

	type StoredScripts = pallet_partner_chains_bridge::MainChainScriptsConfiguration<Runtime>;

	#[derive(Decode)]
	struct LegacyMainChainScripts {
		token_policy_id: PolicyId,
		token_asset_name: AssetName,
		illiquid_circulation_supply_validator_address: MainchainAddress,
	}

	fn stored_bytes() -> Option<alloc::vec::Vec<u8>> {
		unhashed::get_raw(&StoredScripts::hashed_key())
	}

	fn is_current_layout(bytes: &[u8]) -> bool {
		MainChainScripts::decode_all(&mut &bytes[..]).is_ok()
	}

	pub struct MigrateMainChainScripts;

	impl OnRuntimeUpgrade for MigrateMainChainScripts {
		fn on_runtime_upgrade() -> Weight {
			let db_weight = <Runtime as frame_system::Config>::DbWeight::get();
			let Some(bytes) = stored_bytes().filter(|bytes| !is_current_layout(bytes)) else {
				return db_weight.reads(1);
			};
			let Ok(legacy) = LegacyMainChainScripts::decode_all(&mut &bytes[..]) else {
				log::error!(
					"Bridge::MainChainScriptsConfiguration has an unknown layout; left as is"
				);
				return db_weight.reads(1);
			};
			let migrated = MainChainScripts {
				token_policy_id: legacy.token_policy_id,
				token_asset_name: legacy.token_asset_name,
				illiquid_circulation_supply_validator_address: legacy
					.illiquid_circulation_supply_validator_address,
				reserve_validator_address: MainchainAddress::default(),
			};
			unhashed::put_raw(&StoredScripts::hashed_key(), &migrated.encode());
			log::info!(
				"🚚 Bridge::MainChainScriptsConfiguration migrated to the post-#1513 layout"
			);
			db_weight.reads_writes(1, 1)
		}

		#[cfg(feature = "try-runtime")]
		fn post_upgrade(_state: alloc::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
			frame_support::ensure!(
				stored_bytes().is_none_or(|bytes| is_current_layout(&bytes)),
				"Bridge::MainChainScriptsConfiguration does not decode as MainChainScripts"
			);
			Ok(())
		}
	}

	#[cfg(test)]
	mod tests {
		use super::*;
		use std::str::FromStr;

		/// What mainnet holds: policy id, `NIGHT`, illiquid supply validator address.
		const MAINNET_LEGACY_SCRIPTS: &str = concat!(
			"0691b2fecca1ac4f53cb6dfb00b7013e561d1f34403b957cbb5af1fa144e49474854e861646472317779637a66707866",
			"6e663568767033366d726e3635357965346b3263776c75766c657a36706878386a7834366b3673327474646171",
		);

		fn mainnet_legacy_bytes() -> Vec<u8> {
			sp_core::bytes::from_hex(MAINNET_LEGACY_SCRIPTS).unwrap()
		}

		fn migrate_from(bytes: Option<Vec<u8>>) -> Option<Vec<u8>> {
			sp_io::TestExternalities::default().execute_with(|| {
				if let Some(bytes) = bytes {
					unhashed::put_raw(&StoredScripts::hashed_key(), &bytes);
				}
				MigrateMainChainScripts::on_runtime_upgrade();
				stored_bytes()
			})
		}

		#[test]
		fn migrates_mainnet_value_with_an_empty_reserve_address() {
			assert!(!is_current_layout(&mainnet_legacy_bytes()));

			let migrated = migrate_from(Some(mainnet_legacy_bytes())).unwrap();
			let scripts = MainChainScripts::decode_all(&mut &migrated[..]).unwrap();

			assert_eq!(scripts.token_asset_name, AssetName(b"NIGHT".to_vec().try_into().unwrap()));
			assert_eq!(
				scripts.illiquid_circulation_supply_validator_address,
				MainchainAddress::from_str(
					"addr1wyczfpxfnf5hvp36mrn655ye4k2cwluvlez6phx8jx46k6s2ttdaq"
				)
				.unwrap()
			);
			assert_eq!(scripts.reserve_validator_address, MainchainAddress::default());
			assert_eq!(migrate_from(Some(migrated.clone())), Some(migrated));
		}

		#[test]
		fn leaves_a_current_value_alone() {
			let current = MainChainScripts {
				token_policy_id: PolicyId([7u8; 28]),
				token_asset_name: AssetName::empty(),
				illiquid_circulation_supply_validator_address: MainchainAddress::from_str("addr1a")
					.unwrap(),
				reserve_validator_address: MainchainAddress::from_str("addr1b").unwrap(),
			}
			.encode();
			assert_eq!(migrate_from(Some(current.clone())), Some(current));
		}

		#[test]
		fn leaves_an_unset_value_unset() {
			assert_eq!(migrate_from(None), None);
		}
	}
}

pub mod authority_keys {
	use crate::{CrossChainPublic, Runtime, opaque::SessionKeys};
	use alloc::vec::Vec;
	use authority_selection_inherents::CommitteeMember;
	use frame_support::{
		migrations::VersionedMigration, traits::UncheckedOnRuntimeUpgrade, weights::Weight,
	};
	use pallet_session_validator_management::{
		CurrentCommittee, NextCommittee,
		migrations::v2::{self, CommitteeInfoV2},
	};
	use parity_scale_codec::MaxEncodedLen;
	use sp_runtime::{impl_opaque_keys, traits::OpaqueKeys};
	use sp_session_validator_management::CommitteeMember as _;

	impl_opaque_keys! {
		#[derive(MaxEncodedLen, PartialOrd, Ord)]
		pub struct PreUpgradeSessionKeys {
			pub aura: crate::Aura,
			pub grandpa: crate::Grandpa,
		}
	}

	/// Fallback translation for a `pallet_session` entry whose validator is in none of the
	/// committees, so no cross-chain key is recoverable from its `AccountId`.
	///
	/// The BEEFY key is a placeholder: the AURA bytes behind the invalid SEC1 tag `0x00`, which
	/// keeps it distinct from any real key rather than colliding with one. The BABE key is copied
	/// from the AURA key.
	impl From<PreUpgradeSessionKeys> for SessionKeys {
		fn from(old: PreUpgradeSessionKeys) -> Self {
			let aura_raw = old.aura.clone().into_inner().0;
			let mut beefy_raw = [0u8; 33];
			beefy_raw[1..].copy_from_slice(&aura_raw);
			let beefy_from_aura = sp_core::ecdsa::Public::from_raw(beefy_raw).into();
			let babe_from_aura = old.aura.clone().into_inner().into();
			SessionKeys {
				aura: old.aura,
				babe: babe_from_aura,
				beefy: beefy_from_aura,
				grandpa: old.grandpa,
			}
		}
	}

	/// Builds the post-upgrade keys for a validator whose cross-chain key is known.
	///
	/// The committee registers each validator's cross-chain key as its beefy key
	/// (`beefy_pub_key == sidechain_pub_key`), and both are ECDSA, so the cross-chain key is the
	/// beefy key this validator actually holds a secret for.
	/// BABE key is copied from AURA key.
	fn upgrade_with_cross_chain(
		old: PreUpgradeSessionKeys,
		cross_chain: CrossChainPublic,
	) -> SessionKeys {
		let babe_from_aura = old.aura.clone().into_inner().into();
		SessionKeys {
			aura: old.aura,
			babe: babe_from_aura,
			beefy: sp_core::ecdsa::Public::from(cross_chain.into_inner()).into(),
			grandpa: old.grandpa,
		}
	}

	pub(crate) type PreUpgradeCommitteeMember =
		CommitteeMember<CrossChainPublic, PreUpgradeSessionKeys>;

	pub(crate) type PreUpgradeCommitteeInfo = CommitteeInfoV2<
		<Runtime as pallet_session_validator_management::Config>::ScEpochNumber,
		PreUpgradeCommitteeMember,
		<Runtime as pallet_session_validator_management::Config>::MaxValidators,
	>;

	/// The committee as this migration writes it: storage version 2, which
	/// `pallet_session_validator_management::migrations::v3` then upgrades.
	pub(crate) type V2CommitteeInfo = v2::CommitteeInfoV2Of<Runtime>;

	fn upgrade_committee_info(old: PreUpgradeCommitteeInfo) -> V2CommitteeInfo {
		CommitteeInfoV2 {
			epoch: old.epoch,
			committee: sp_runtime::BoundedVec::truncate_from(
				old.committee.into_iter().map(upgrade).collect(),
			),
		}
	}

	fn upgrade(
		pre_upgrade: PreUpgradeCommitteeMember,
	) -> <Runtime as pallet_session_validator_management::Config>::CommitteeMember {
		// A committee member carries its own cross-chain key, so no lookup is needed here.
		let cross_chain = pre_upgrade.authority_id();
		pre_upgrade.map_authority_keys(|old| upgrade_with_cross_chain(old, cross_chain.clone()))
	}

	/// Reads the still-legacy-shaped committees and indexes their members' cross-chain keys by the
	/// `pallet_session` validator id.
	///
	/// `pallet_session` keys validators by `AccountId`, which is `blake2_256` of the cross-chain
	/// key and therefore not invertible — so the mapping is rebuilt by hashing each committee
	/// member's `id` forward. The committees are the only on-chain source of these keys.
	fn cross_chain_keys_by_validator() -> Vec<(crate::AccountId, CrossChainPublic)> {
		cross_chain_keys_of(
			[
				frame_support::storage::unhashed::get::<PreUpgradeCommitteeInfo>(
					&CurrentCommittee::<Runtime>::hashed_key(),
				),
				frame_support::storage::unhashed::get::<PreUpgradeCommitteeInfo>(&NextCommittee::<
					Runtime,
				>::hashed_key(
				)),
			]
			.into_iter()
			.flatten(),
		)
	}

	/// Indexes the members' cross-chain keys of the given committees by `pallet_session` validator
	/// id. Shared by the migration and its try-runtime check so both translate the same way.
	fn cross_chain_keys_of(
		committees: impl IntoIterator<Item = PreUpgradeCommitteeInfo>,
	) -> Vec<(crate::AccountId, CrossChainPublic)> {
		let mut by_validator = Vec::new();
		for member in committees.into_iter().flat_map(|info| info.committee) {
			let cross_chain = member.authority_id();
			let validator = crate::AccountId::from(cross_chain.clone());
			if !by_validator.iter().any(|(known, _)| known == &validator) {
				by_validator.push((validator, cross_chain));
			}
		}
		by_validator
	}

	/// Translates one `pallet_session` entry: the cross-chain key becomes the beefy key when the
	/// validator is a known committee member, otherwise the placeholder from `From` applies.
	fn upgrade_session_keys(
		validator: &crate::AccountId,
		old_keys: PreUpgradeSessionKeys,
		cross_chain_keys: &[(crate::AccountId, CrossChainPublic)],
	) -> SessionKeys {
		match cross_chain_keys.iter().find(|(known, _)| known == validator) {
			Some((_, cross_chain)) => upgrade_with_cross_chain(old_keys, cross_chain.clone()),
			None => {
				log::warn!(
					target: "runtime::migration::add-beefy-session-keys",
					"No committee member matches session validator {validator:?}; \
					 its beefy key falls back to the aura placeholder. Such a validator \
					 is not a BEEFY authority, so the placeholder is never used to sign.",
				);
				old_keys.into()
			},
		}
	}

	/// The one-shot "introduce BABE and BEEFY" step of the runtime upgrade: translates the
	/// committees and session keys to the shape that includes the BABE and BEEFY keys, and
	/// activates `pallet-consensus-engine` by pre-seeding `pallet_babe::GenesisSlot`.
	///
	/// The activation lives here, gated by `pallet-session-validator-management`'s storage version
	/// (1 → 2), rather than in a versioned migration of `pallet-consensus-engine` itself: FRAME's
	/// `before_all_runtime_migrations` initializes a brand-new pallet's on-chain storage version to
	/// its in-code version before any migration runs, so a `VersionedMigration` keyed on the new
	/// pallet never fires. The committee pallet exists on every chain being upgraded, so its
	/// version transition is what identifies this upgrade exactly once.
	pub struct InnerMigrateV1ToV2AddBabeAndBeefySessionKeys;

	impl UncheckedOnRuntimeUpgrade for InnerMigrateV1ToV2AddBabeAndBeefySessionKeys {
		fn on_runtime_upgrade() -> Weight {
			log::info!("translating committee & session keys and initializing QueuedCommittee");
			let db = <Runtime as frame_system::Config>::DbWeight::get();
			let mut weight = db.reads_writes(3, 1);

			// Must happen before any `on_initialize` of this block: migration-aware authors already
			// attach the BABE pre-digest, and pallet-babe would otherwise self-initialize its genesis
			// epoch from it. Migrations run before all hooks, so this is early enough.
			pallet_consensus_engine::Pallet::<Runtime>::activate();
			weight = weight.saturating_add(db.writes(1));

			let cross_chain_keys = cross_chain_keys_by_validator();

			// `CurrentCommittee`/`NextCommittee` must be translated before anything reads them
			// typed as the post-BABE `CommitteeMember` — reading them with the new type first
			// would try to decode still-legacy bytes as the new shape and silently come back
			// empty (a `ValueQuery`/`OptionQuery` decode failure looks the same as "absent").
			let current_translated = v2::CurrentCommittee::<Runtime>::translate::<
				PreUpgradeCommitteeInfo,
				_,
			>(|old| old.map(upgrade_committee_info))
			.expect("Decoding of the pre-upgrade CurrentCommittee must succeed");
			if current_translated.is_some() {
				weight = weight.saturating_add(db.writes(1));
			}

			let next_translated = v2::NextCommittee::<Runtime>::translate::<
				PreUpgradeCommitteeInfo,
				_,
			>(|old| old.map(upgrade_committee_info))
			.expect("Decoding of the pre-upgrade NextCommittee must succeed");
			if next_translated.is_some() {
				weight = weight.saturating_add(db.writes(1));
			}

			// V1 chains never wrote `QueuedCommittee` (the v1 session integration applied
			// committees immediately, so `CurrentCommittee` was both the active and the queued
			// validator set). Seed it from the just-translated `CurrentCommittee` rather than
			// translating whatever old-shaped bytes might be there.
			v2::QueuedCommittee::<Runtime>::put(current_translated.unwrap_or_default());

			// `upgrade_keys` translates the entire `NextKeys` map (1 read + 1 write per entry) and
			// rewrites `KeyOwner` for every old/new key type per entry (pure writes). `QueuedKeys`
			// is a single `StorageValue`, translated once.
			//
			// Count `NextKeys` entries via `iter_keys` (no value decode) so the weight is correct
			// even when on-chain bytes still use the `PreUpgradeSessionKeys` shape.
			// `register_committee_keys` only adds keys for committee members and never removes
			// them when a validator rotates out, so the map may contain stale entries beyond the
			// current/next committee union.
			let validators = pallet_session::NextKeys::<Runtime>::iter_keys().count() as u64;
			pallet_session::Pallet::<Runtime>::upgrade_keys::<PreUpgradeSessionKeys, _>(
				|validator, old_keys| upgrade_session_keys(&validator, old_keys, &cross_chain_keys),
			);
			let old_key_types = PreUpgradeSessionKeys::key_ids().len() as u64;
			let new_key_types = SessionKeys::key_ids().len() as u64;
			weight = weight.saturating_add(db.reads_writes(
				// One read per entry to count, then one per entry again during `translate`, plus
				// `QueuedKeys`.
				2 * validators + 1,
				validators * (1 + old_key_types + new_key_types) + 1,
			));

			weight
		}

		#[cfg(feature = "try-runtime")]
		fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
			use parity_scale_codec::Encode;

			// `CurrentCommittee`/`NextCommittee` `.get()` decodes as the post-upgrade
			// `CommitteeMember` shape, but the on-chain bytes are still `LegacyCommitteeMember` —
			// so read them through `unhashed` with the old types. The same applies to
			// `pallet_session`'s `NextKeys`/`QueuedKeys`, which still hold `LegacySessionKeys`
			// bytes. `QueuedCommittee` does not exist at v1.
			let current: PreUpgradeCommitteeInfo = frame_support::storage::unhashed::get_or_default(
				&CurrentCommittee::<Runtime>::hashed_key(),
			);
			let next: Option<PreUpgradeCommitteeInfo> =
				frame_support::storage::unhashed::get(&NextCommittee::<Runtime>::hashed_key());

			let next_keys: Vec<(
				<Runtime as pallet_session::Config>::ValidatorId,
				PreUpgradeSessionKeys,
			)> = pallet_session::NextKeys::<Runtime>::iter_keys()
				.map(|validator| {
					let old_keys: PreUpgradeSessionKeys = frame_support::storage::unhashed::get(
						&pallet_session::NextKeys::<Runtime>::hashed_key_for(&validator),
					)
					.ok_or(sp_runtime::TryRuntimeError::Other(
						"session NextKeys entries must decode with the old keys type",
					))?;
					Ok((validator, old_keys))
				})
				.collect::<Result<_, sp_runtime::TryRuntimeError>>()?;

			// `QueuedKeys` is a `ValueQuery` storage: absent means empty.
			let queued_keys: Vec<(
				<Runtime as pallet_session::Config>::ValidatorId,
				PreUpgradeSessionKeys,
			)> = frame_support::storage::unhashed::get_or_default(&pallet_session::QueuedKeys::<
				Runtime,
			>::hashed_key());

			Ok((current, next, next_keys, queued_keys).encode())
		}

		#[cfg(feature = "try-runtime")]
		fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
			use frame_support::ensure;
			use parity_scale_codec::{Decode, Encode};

			type ValidatorIdToPreUpgradeSessionKeys =
				Vec<(<Runtime as pallet_session::Config>::ValidatorId, PreUpgradeSessionKeys)>;

			let (old_current, old_next, old_next_keys, old_queued_keys): (
				PreUpgradeCommitteeInfo,
				Option<PreUpgradeCommitteeInfo>,
				ValidatorIdToPreUpgradeSessionKeys,
				ValidatorIdToPreUpgradeSessionKeys,
			) = Decode::decode(&mut state.as_slice()).map_err(|_| {
				sp_runtime::TryRuntimeError::Other("Previously encoded state should be decodable")
			})?;

			// The migration gives committee validators their cross-chain key as beefy key and only
			// falls back to the placeholder for validators in neither committee; the expected keys
			// below must follow the same rule, derived from the same pre-upgrade committees.
			let cross_chain_keys =
				cross_chain_keys_of(core::iter::once(old_current.clone()).chain(old_next.clone()));

			let new_current =
				v2::CurrentCommittee::<Runtime>::get().ok_or("CurrentCommittee must be set")?;
			ensure!(old_current.epoch == new_current.epoch, "current epoch should be preserved");
			ensure!(
				upgrade_committee_info(old_current).encode() == new_current.encode(),
				"current committee membership should be preserved"
			);

			let new_queued =
				v2::QueuedCommittee::<Runtime>::get().ok_or("QueuedCommittee must be set")?;
			ensure!(
				new_queued.encode() == new_current.encode(),
				"queued committee should be seeded from current committee"
			);

			let new_next = v2::NextCommittee::<Runtime>::get();
			ensure!(
				old_next.is_some() == new_next.is_some(),
				"next committee presence should be preserved"
			);
			if let (Some(old_next), Some(new_next)) = (old_next, new_next) {
				ensure!(old_next.epoch == new_next.epoch, "next epoch should be preserved");
				ensure!(
					upgrade_committee_info(old_next).encode() == new_next.encode(),
					"next committee membership should be preserved"
				);
			}

			ensure!(
				pallet_session::NextKeys::<Runtime>::iter_keys().count() == old_next_keys.len(),
				"session NextKeys entry count should be preserved"
			);
			for (validator, old_keys) in old_next_keys {
				let expected_keys = upgrade_session_keys(&validator, old_keys, &cross_chain_keys);
				ensure!(
					pallet_session::NextKeys::<Runtime>::get(&validator)
						== Some(expected_keys.clone()),
					"session NextKeys should be upgraded in place"
				);
				// Covers every key type, BABE included; a key shared between validators leaves
				// `KeyOwner` pointing at only one of them.
				for key_type in SessionKeys::key_ids() {
					ensure!(
						pallet_session::KeyOwner::<Runtime>::get((
							*key_type,
							expected_keys.get_raw(*key_type).to_vec()
						)) == Some(validator.clone()),
						"KeyOwner should map each upgraded key back to its validator"
					);
				}
			}

			let expected_queued_keys: Vec<_> = old_queued_keys
				.into_iter()
				.map(|(v, keys)| {
					let upgraded = upgrade_session_keys(&v, keys, &cross_chain_keys);
					(v, upgraded)
				})
				.collect();
			ensure!(
				pallet_session::QueuedKeys::<Runtime>::get() == expected_queued_keys,
				"session QueuedKeys should be upgraded in place"
			);

			ensure!(
				frame_support::traits::StorageVersion::get::<
					pallet_session_validator_management::Pallet<Runtime>,
				>() == frame_support::traits::StorageVersion::new(2),
				"on-chain storage version should be 2"
			);

			ensure!(
				pallet_babe::GenesisSlot::<Runtime>::get()
					== pallet_consensus_engine::babe_genesis_slot_sentinel(),
				"pallet-babe GenesisSlot should hold the consensus-engine activation sentinel"
			);
			ensure!(
				pallet_consensus_engine::EngineState::<Runtime>::get()
					== pallet_consensus_engine::State::Aura,
				"consensus-engine should activate in state Aura"
			);

			Ok(())
		}
	}

	pub type MigrateV1ToV2AddBabeAndBeefySessionKeys = VersionedMigration<
		1,
		2,
		InnerMigrateV1ToV2AddBabeAndBeefySessionKeys,
		pallet_session_validator_management::Pallet<Runtime>,
		<Runtime as frame_system::Config>::DbWeight,
	>;
}

#[cfg(test)]
mod tests {
	use super::authority_keys::*;
	use crate::mock::{alice, bob, new_test_ext};
	use crate::{AccountId, Runtime, SessionCommitteeManagement};
	use authority_selection_inherents::CommitteeMember;
	use frame_support::BoundedVec;
	use frame_support::traits::{
		BeforeAllRuntimeMigrations, GetStorageVersion, OnRuntimeUpgrade, StorageVersion,
		UncheckedOnRuntimeUpgrade,
	};
	use pallet_consensus_engine::babe_genesis_slot_sentinel;
	use pallet_session_validator_management::{CurrentCommittee, QueuedCommittee};
	use sidechain_domain::ScEpochNumber;
	use sp_consensus_slots::Slot;
	use sp_core::Pair;
	use sp_session_validator_management::CommitteeMember as _;

	/// State of a chain about to take the upgrade: the committee pallet at storage version 1,
	/// `pallet-babe` and `pallet-consensus-engine` not present at all.
	fn pre_upgrade_ext() -> sp_io::TestExternalities {
		let mut ext = sp_io::TestExternalities::default();
		ext.execute_with(|| StorageVersion::new(1).put::<SessionCommitteeManagement>());
		ext
	}

	/// The activation must survive what FRAME does to a pallet that is new to the runtime: its
	/// on-chain storage version is initialized to the in-code one *before* migrations run, which
	/// is why a version-gated migration on `pallet-consensus-engine` itself could never fire.
	#[test]
	fn upgrade_from_v1_pre_seeds_the_babe_genesis_slot_sentinel() {
		pre_upgrade_ext().execute_with(|| {
			assert_eq!(pallet_babe::GenesisSlot::<Runtime>::get(), Slot::from(0));

			<crate::AllPalletsWithSystem as BeforeAllRuntimeMigrations>::before_all_runtime_migrations();
			assert_eq!(
				crate::ConsensusEngine::on_chain_storage_version(),
				crate::ConsensusEngine::in_code_storage_version(),
				"FRAME initializes the new pallet's version before any migration runs"
			);
			MigrateV1ToV2AddBabeAndBeefySessionKeys::on_runtime_upgrade();

			assert_eq!(pallet_babe::GenesisSlot::<Runtime>::get(), babe_genesis_slot_sentinel());
			assert_eq!(
				SessionCommitteeManagement::on_chain_storage_version(),
				StorageVersion::new(2)
			);
		});
	}

	fn pre_upgrade_member(keys: &crate::mock::TestKeys) -> PreUpgradeCommitteeMember {
		CommitteeMember::permissioned(
			keys.cross_chain.public(),
			PreUpgradeSessionKeys { aura: keys.aura.public(), grandpa: keys.grandpa.public() },
		)
	}

	#[test]
	fn migration_writes_the_cross_chain_key_as_the_beefy_key() {
		new_test_ext().execute_with(|| {
			let a = alice();
			let cross_chain = a.cross_chain.public();
			let validator = AccountId::from(cross_chain.clone());

			// Pre-upgrade state: committee and session keys.
			let legacy = PreUpgradeCommitteeInfo {
				epoch: ScEpochNumber(7),
				committee: BoundedVec::truncate_from(vec![pre_upgrade_member(&a)]),
			};
			frame_support::storage::unhashed::put(
				&CurrentCommittee::<Runtime>::hashed_key(),
				&legacy,
			);
			frame_support::storage::unhashed::put(
				&pallet_session::NextKeys::<Runtime>::hashed_key_for(&validator),
				&PreUpgradeSessionKeys { aura: a.aura.public(), grandpa: a.grandpa.public() },
			);

			InnerMigrateV1ToV2AddBabeAndBeefySessionKeys::on_runtime_upgrade();
			pallet_session_validator_management::migrations::v3::InnerMigrateV2ToV3::<Runtime>::on_runtime_upgrade();

			let want: sp_consensus_beefy::ecdsa_crypto::AuthorityId =
				sp_core::ecdsa::Public::from(cross_chain.clone().into_inner()).into();

			let member = &CurrentCommittee::<Runtime>::get().committee[0];
			assert_eq!(member.authority_keys().beefy, want, "committee member beefy key");
			assert_eq!(member.authority_keys().aura, a.aura.public(), "aura preserved");

			let session_keys = pallet_session::NextKeys::<Runtime>::get(&validator)
				.expect("session keys translated");
			assert_eq!(session_keys.beefy, want, "pallet_session beefy key");

			assert_eq!(
				QueuedCommittee::<Runtime>::get().committee,
				CurrentCommittee::<Runtime>::get().committee,
				"queued seeded from current"
			);
		});
	}

	/// A chain that already has the committee pallet at v2 (started from genesis with this
	/// runtime, or already upgraded) is left alone: the migration does not run, so whatever
	/// `GenesisSlot` pallet-babe holds stays.
	#[test]
	fn upgrade_is_a_no_op_once_the_committee_pallet_is_at_v2() {
		sp_io::TestExternalities::default().execute_with(|| {
			StorageVersion::new(2).put::<SessionCommitteeManagement>();
			pallet_babe::GenesisSlot::<Runtime>::put(Slot::from(1500));

			MigrateV1ToV2AddBabeAndBeefySessionKeys::on_runtime_upgrade();

			assert_eq!(pallet_babe::GenesisSlot::<Runtime>::get(), Slot::from(1500));
		});
	}

	#[test]
	fn unresolvable_session_validator_keeps_the_placeholder() {
		new_test_ext().execute_with(|| {
			let a = alice();
			let stale = bob();
			let stale_validator = AccountId::from(stale.cross_chain.public());

			// Committee contains only alice; bob is a stale `NextKeys` entry. The genesis in
			// `new_test_ext` seeds alice *and* bob, so the other two committee storages are
			// cleared — otherwise bob stays resolvable through them.
			frame_support::storage::unhashed::put(
				&CurrentCommittee::<Runtime>::hashed_key(),
				&PreUpgradeCommitteeInfo {
					epoch: ScEpochNumber(7),
					committee: BoundedVec::truncate_from(vec![pre_upgrade_member(&a)]),
				},
			);
			frame_support::storage::unhashed::kill(&QueuedCommittee::<Runtime>::hashed_key());
			frame_support::storage::unhashed::kill(
				&pallet_session_validator_management::NextCommittee::<Runtime>::hashed_key(),
			);
			frame_support::storage::unhashed::put(
				&pallet_session::NextKeys::<Runtime>::hashed_key_for(&stale_validator),
				&PreUpgradeSessionKeys {
					aura: stale.aura.public(),
					grandpa: stale.grandpa.public(),
				},
			);

			InnerMigrateV1ToV2AddBabeAndBeefySessionKeys::on_runtime_upgrade();

			let keys = pallet_session::NextKeys::<Runtime>::get(&stale_validator)
				.expect("stale entry still translated");
			let raw = keys.beefy.clone().into_inner().0;
			assert_eq!(raw[0], 0, "placeholder keeps the invalid SEC1 tag");
			assert_eq!(&raw[1..], &stale.aura.public().into_inner().0, "placeholder is aura bytes");
		});
	}

	/// The try-runtime checks must expect exactly what the migration writes: the cross-chain key
	/// as beefy key for committee validators, the placeholder only for validators in neither
	/// committee. A pre/post round trip over both kinds of entry pins that down.
	#[cfg(feature = "try-runtime")]
	#[test]
	fn try_runtime_checks_accept_the_migrated_state() {
		pre_upgrade_ext().execute_with(|| {
			let a = alice();
			let stale = bob();
			let a_validator = AccountId::from(a.cross_chain.public());
			let stale_validator = AccountId::from(stale.cross_chain.public());
			let a_keys =
				PreUpgradeSessionKeys { aura: a.aura.public(), grandpa: a.grandpa.public() };
			let stale_keys = PreUpgradeSessionKeys {
				aura: stale.aura.public(),
				grandpa: stale.grandpa.public(),
			};

			// Alice sits in the committee and is queued; bob is only a stale `NextKeys` entry.
			frame_support::storage::unhashed::put(
				&CurrentCommittee::<Runtime>::hashed_key(),
				&PreUpgradeCommitteeInfo {
					epoch: ScEpochNumber(7),
					committee: BoundedVec::truncate_from(vec![pre_upgrade_member(&a)]),
				},
			);
			frame_support::storage::unhashed::put(
				&pallet_session::NextKeys::<Runtime>::hashed_key_for(&a_validator),
				&a_keys,
			);
			frame_support::storage::unhashed::put(
				&pallet_session::NextKeys::<Runtime>::hashed_key_for(&stale_validator),
				&stale_keys,
			);
			frame_support::storage::unhashed::put(
				&pallet_session::QueuedKeys::<Runtime>::hashed_key(),
				&vec![(a_validator.clone(), a_keys)],
			);

			<crate::AllPalletsWithSystem as BeforeAllRuntimeMigrations>::before_all_runtime_migrations();
			let state = MigrateV1ToV2AddBabeAndBeefySessionKeys::pre_upgrade()
				.expect("pre_upgrade reads the legacy state");
			MigrateV1ToV2AddBabeAndBeefySessionKeys::on_runtime_upgrade();
			MigrateV1ToV2AddBabeAndBeefySessionKeys::post_upgrade(state)
				.expect("post_upgrade must accept what on_runtime_upgrade wrote");
		});
	}
}

pub mod beefy_genesis {
	//! One-shot reset of the BEEFY genesis block to `None`, which disables BEEFY.
	//!
	//! BEEFY has never produced a commitment on the live networks: the voter is stuck on the
	//! mandatory block of the genesis session (block 1), which can only be signed by the genesis
	//! authority set. Until this upgrade `beefy` was not a session key, so `pallet_beefy` never
	//! received session changes and `pallet_beefy::Authorities` stayed at the chain-spec set,
	//! whose keys were never in the validators' keystores. The gadget finalizes sessions strictly
	//! in order, so that block has to be signed before anything else can be.
	//!
	//! This upgrade also adds `beefy` to `SessionKeys` (see `authority_keys`), so from the next
	//! session rotation on, `pallet_beefy::Authorities` tracks the committee and every validator
	//! holds the key it is listed under. That does not unstick block 1 though: the session that
	//! starts at the old genesis still belongs to the chain-spec set.
	//!
	//! Clearing `pallet_beefy::GenesisBlock` makes `BeefyApi::beefy_genesis` return `None`. The
	//! client gadget treats that as "pallet not available": `wait_for_runtime_pallet` keeps
	//! waiting and the voter never starts. BEEFY stays disabled until governance re-enables it
	//! with `pallet_beefy::Pallet::set_new_genesis`, which places a fresh genesis in the future
	//! and lets the voters start a first session there with the validator set active at that
	//! block. Do that only after at least one session rotation has followed this upgrade, so the
	//! set active at the new genesis is the committee and not the chain-spec set.
	//!
	//! Note: a voter that is already running with persisted state only detects a `ConsensusReset`
	//! when the genesis changes to a *different* `Some` value; `None` is ignored by
	//! `handle_finality_notification`. Such a voter keeps its stuck state until the node restarts,
	//! after which it idles like a fresh one. No commitment can be produced either way.
	//!
	//! The migration is a no-op once the value is `None`. Remove it from [`crate::Migrations`]
	//! once the upgrade has landed on all live networks, and in any case before BEEFY is
	//! re-enabled with `set_new_genesis`, otherwise the next upgrade disables it again.
	use crate::Runtime;
	use frame_support::{pallet_prelude::*, traits::OnRuntimeUpgrade};

	#[cfg(feature = "try-runtime")]
	use alloc::vec::Vec;
	#[cfg(feature = "try-runtime")]
	use parity_scale_codec::Encode;

	pub struct ResetBeefyGenesis;

	impl OnRuntimeUpgrade for ResetBeefyGenesis {
		fn on_runtime_upgrade() -> Weight {
			let current = pallet_beefy::GenesisBlock::<Runtime>::get();
			if current.is_none() {
				log::info!("BEEFY genesis is already unset, leaving it untouched");
				return <Runtime as frame_system::Config>::DbWeight::get().reads(1);
			}

			pallet_beefy::GenesisBlock::<Runtime>::put(None::<crate::BlockNumber>);
			log::info!("BEEFY genesis reset from {current:?} to None, BEEFY is disabled");

			<Runtime as frame_system::Config>::DbWeight::get().reads_writes(1, 1)
		}

		#[cfg(feature = "try-runtime")]
		fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
			Ok(pallet_beefy::GenesisBlock::<Runtime>::get().encode())
		}

		#[cfg(feature = "try-runtime")]
		fn post_upgrade(_state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
			frame_support::ensure!(
				pallet_beefy::GenesisBlock::<Runtime>::get().is_none(),
				"BEEFY genesis must be None after the upgrade"
			);
			Ok(())
		}
	}

	#[cfg(test)]
	mod tests {
		use super::*;
		use crate::BlockNumber;

		fn db_weight() -> frame_support::weights::RuntimeDbWeight {
			<Runtime as frame_system::Config>::DbWeight::get()
		}

		#[test]
		fn resets_the_chain_spec_genesis_to_none() {
			sp_io::TestExternalities::default().execute_with(|| {
				pallet_beefy::GenesisBlock::<Runtime>::put(Some(1));

				let weight = ResetBeefyGenesis::on_runtime_upgrade();

				assert_eq!(pallet_beefy::GenesisBlock::<Runtime>::get(), None);
				assert_eq!(weight, db_weight().reads_writes(1, 1));
			});
		}

		#[test]
		fn resets_a_previously_moved_genesis_to_none() {
			sp_io::TestExternalities::default().execute_with(|| {
				pallet_beefy::GenesisBlock::<Runtime>::put(Some(1600));
				ResetBeefyGenesis::on_runtime_upgrade();
				assert_eq!(pallet_beefy::GenesisBlock::<Runtime>::get(), None);
			});
		}

		#[test]
		fn leaves_an_unset_genesis_untouched() {
			sp_io::TestExternalities::default().execute_with(|| {
				pallet_beefy::GenesisBlock::<Runtime>::put(None::<BlockNumber>);

				let weight = ResetBeefyGenesis::on_runtime_upgrade();

				assert_eq!(pallet_beefy::GenesisBlock::<Runtime>::get(), None);
				assert_eq!(weight, db_weight().reads(1));
			});
		}
	}
}

pub mod cap_d_parameter {
	//! Caps a stored D-Parameter whose total seat count exceeds `MaxCommitteeSize`.
	//!
	//! `update_d_parameter` enforces the limit, but a value set under the old limit of 10,000 can
	//! still be in storage. Registered seats are cut first: permissioned candidates need
	//! guaranteed seats for liveness (#1481).
	//!
	//! A no-op once the stored value is within the limit.
	use crate::{MaxCommitteeSize, Runtime, SystemParameters};
	use frame_support::{pallet_prelude::*, traits::OnRuntimeUpgrade};
	use pallet_system_parameters::DParameterStorage;

	#[cfg(feature = "try-runtime")]
	use alloc::vec::Vec;

	/// Returns `(num_permissioned, num_registered)` cut down to at most `max` seats in total,
	/// or `None` when it already fits.
	fn capped(num_permissioned: u16, num_registered: u16, max: u16) -> Option<(u16, u16)> {
		if u32::from(num_permissioned) + u32::from(num_registered) <= u32::from(max) {
			return None;
		}
		let num_permissioned = num_permissioned.min(max);
		Some((num_permissioned, max - num_permissioned))
	}

	pub struct CapDParameterToMaxCommitteeSize;

	impl OnRuntimeUpgrade for CapDParameterToMaxCommitteeSize {
		fn on_runtime_upgrade() -> Weight {
			let db_weight = <Runtime as frame_system::Config>::DbWeight::get();
			let max = u16::try_from(MaxCommitteeSize::get()).unwrap_or(u16::MAX);
			let (num_permissioned, num_registered) = DParameterStorage::<Runtime>::get();
			let Some(new) = capped(num_permissioned, num_registered, max) else {
				return db_weight.reads(1);
			};
			SystemParameters::put_d_parameter(new.0, new.1);
			log::warn!(
				"D-Parameter ({num_permissioned}, {num_registered}) exceeded MaxCommitteeSize \
				 {max}; capped to {new:?}"
			);
			db_weight.reads_writes(1, 1)
		}

		#[cfg(feature = "try-runtime")]
		fn post_upgrade(_state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
			let (num_permissioned, num_registered) = DParameterStorage::<Runtime>::get();
			frame_support::ensure!(
				u32::from(num_permissioned) + u32::from(num_registered) <= MaxCommitteeSize::get(),
				"D-Parameter must not exceed MaxCommitteeSize after the upgrade"
			);
			Ok(())
		}
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		fn db_weight() -> frame_support::weights::RuntimeDbWeight {
			<Runtime as frame_system::Config>::DbWeight::get()
		}

		fn migrate(stored: (u16, u16)) -> ((u16, u16), Weight) {
			sp_io::TestExternalities::default().execute_with(|| {
				DParameterStorage::<Runtime>::put(stored);
				let weight = CapDParameterToMaxCommitteeSize::on_runtime_upgrade();
				(DParameterStorage::<Runtime>::get(), weight)
			})
		}

		#[test]
		fn cuts_registered_seats_first() {
			assert_eq!(migrate((100, 7_000)), ((100, 400), db_weight().reads_writes(1, 1)));
		}

		#[test]
		fn emits_d_parameter_updated_only_when_capping() {
			sp_io::TestExternalities::default().execute_with(|| {
				// Events are not recorded at block 0.
				frame_system::Pallet::<Runtime>::set_block_number(1);
				DParameterStorage::<Runtime>::put((10, 0));
				CapDParameterToMaxCommitteeSize::on_runtime_upgrade();
				assert!(frame_system::Pallet::<Runtime>::events().is_empty());

				DParameterStorage::<Runtime>::put((100, 7_000));
				CapDParameterToMaxCommitteeSize::on_runtime_upgrade();
				frame_system::Pallet::<Runtime>::assert_last_event(
					pallet_system_parameters::Event::DParameterUpdated {
						num_permissioned_candidates: 100,
						num_registered_candidates: 400,
					}
					.into(),
				);
			});
		}

		#[test]
		fn caps_permissioned_seats_when_they_alone_exceed_the_limit() {
			assert_eq!(migrate((9_000, 1_000)).0, (500, 0));
			assert_eq!(migrate((501, 0)).0, (500, 0));
		}

		#[test]
		fn caps_registered_only_d_parameter() {
			assert_eq!(migrate((0, 8_000)).0, (0, 500));
		}

		#[test]
		fn leaves_d_parameter_within_the_limit_untouched() {
			assert_eq!(migrate((10, 0)), ((10, 0), db_weight().reads(1)));
			assert_eq!(migrate((250, 250)), ((250, 250), db_weight().reads(1)));
		}

		#[test]
		fn total_is_computed_without_u16_overflow() {
			assert_eq!(migrate((1, u16::MAX)).0, (1, 499));
		}
	}
}
