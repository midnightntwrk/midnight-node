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

#![allow(clippy::unwrap_in_result)] // test helpers: a failed conversion is a broken test

use frame_support::inherent::{InherentData, ProvideInherent};
use frame_support::traits::Hooks;
use frame_support::{assert_noop, assert_ok, pallet_prelude::DispatchResultWithPostInfo};
use midnight_primitives_candidate_registrations::{
	CandidateKey, CandidateKeys, CardanoTxPosition, CrchHash, CrossChainAccount,
	CrossChainKeyMessage, CrossChainPublicKeyBytes, CrossChainSignatureBytes, INHERENT_IDENTIFIER,
	InherentError, KeyBytes, ObservedRegistration, REGISTRATION_EPOCH_OFFSET, RegistrationDatum,
	RegistrationEvent, RegistrationEventKind, RegistrationInvalidReason, RegistrationNode,
	RegistrationRecord, RegistrationState, RegistrationsObservation, RewardAddressBytes,
	SessionKeyAuthority, SessionKeyMessage,
};
use sidechain_domain::{MainchainKeyHash, McEpochNumber, StakePoolPublicKey, UtxoId};
use sp_core::{
	Pair,
	crypto::{
		ByteArray,
		key_types::{AURA, BABE, BEEFY, GRANDPA},
	},
	ecdsa, ed25519,
	proof_of_possession::ProofOfPossessionGenerator,
	sr25519,
};
use sp_runtime::BuildStorage;
use sp_runtime::traits::OpaqueKeys;

use crate::config::CandidateRegistrationsGenesis;
use crate::mock::*;
use crate::pallet::{Config, Error, Event, NextCardanoPosition, RegistrationCount, Registrations};
use crate::{RegistrationBatch, pallet};

/// Registration events one block may carry, as the mock runtime configures it.
fn limit() -> u32 {
	<Test as Config>::MaxRegistrationEventsPerBlock::get()
}

/// One operator's full key set, as the off-chain registration tool would hold it.
struct Operator {
	spo_cold: ed25519::Pair,
	cross_chain: ecdsa::Pair,
	aura: sr25519::Pair,
	babe: sr25519::Pair,
	grandpa: ed25519::Pair,
	beefy: ecdsa::Pair,
}

impl Operator {
	fn from_seed(seed: u8) -> Self {
		let derive = |tag: u8| {
			let mut bytes = [seed; 32];
			bytes[31] = tag;
			bytes
		};
		Self {
			spo_cold: ed25519::Pair::from_seed(&derive(0)),
			cross_chain: ecdsa::Pair::from_seed(&derive(1)),
			aura: sr25519::Pair::from_seed(&derive(2)),
			babe: sr25519::Pair::from_seed(&derive(3)),
			grandpa: ed25519::Pair::from_seed(&derive(4)),
			beefy: ecdsa::Pair::from_seed(&derive(5)),
		}
	}

	fn pool_id(&self) -> MainchainKeyHash {
		StakePoolPublicKey(self.spo_cold.public().0).hash()
	}

	/// A reward address of the operator's own, so tests can tell pools apart.
	fn reward_address(&self) -> RewardAddressBytes {
		RewardAddressBytes(self.cross_chain.public().0[1..].try_into().unwrap())
	}

	fn crch_hash(&self) -> CrchHash {
		CrchHash::of(&self.cross_chain.public().0)
	}

	fn account_id(&self) -> AccountId {
		TruncatingAccount::account_id(&CrossChainPublicKeyBytes(self.cross_chain.public().0))
	}

	/// A registration signed end to end, exactly as the off-chain tool builds
	/// one: `crch_signature` over the pool and the network, and each key's
	/// proof over this node's session key message.
	fn register(&self) -> RegistrationDatum {
		self.register_with_keys(self.candidate_keys())
	}

	fn candidate_keys(&self) -> Vec<(KeyMaterial, [u8; 4])> {
		vec![
			(KeyMaterial::Sr25519(self.aura.clone()), AURA.0),
			(KeyMaterial::Sr25519(self.babe.clone()), BABE.0),
			(KeyMaterial::Ecdsa(self.beefy.clone()), BEEFY.0),
			(KeyMaterial::Ed25519(self.grandpa), GRANDPA.0),
		]
	}

	fn register_with_keys(&self, keys: Vec<(KeyMaterial, [u8; 4])>) -> RegistrationDatum {
		self.register_on(GENESIS_HASH, keys)
	}

	/// A registration whose `crch_signature` names the network of `genesis_hash`.
	fn register_on(
		&self,
		genesis_hash: sp_core::H256,
		keys: Vec<(KeyMaterial, [u8; 4])>,
	) -> RegistrationDatum {
		let cross_chain_pub_key = CrossChainPublicKeyBytes(self.cross_chain.public().0);
		let proven: Vec<CandidateKey> = keys
			.iter()
			.map(|(material, id)| CandidateKey {
				id: *id,
				bytes: material.public_bytes().try_into().unwrap(),
				proof: material
					.proof_of_possession(
						&SessionKeyMessage::new(cross_chain_pub_key).to_signed_bytes(),
					)
					.try_into()
					.unwrap(),
			})
			.collect();

		let mut datum = RegistrationDatum {
			pool_id: self.pool_id(),
			cross_chain_pub_key,
			cross_chain_signature: CrossChainSignatureBytes([0u8; 64]),
			keys: CandidateKeys::try_from(proven).unwrap(),
			reward_address: self.reward_address(),
			fixed_cost: 340_000_000,
			attributes: Default::default(),
		};

		// `crch_signature` as `r || s`: the recovery id is dropped.
		let message = CrossChainKeyMessage::from_datum(&datum, genesis_hash).to_signed_bytes();
		let signature = self.cross_chain.sign(&message).0;
		datum.cross_chain_signature = CrossChainSignatureBytes(signature[..64].try_into().unwrap());

		datum
	}
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)] // Test keys; the enum is never stored.
enum KeyMaterial {
	Sr25519(sr25519::Pair),
	Ed25519(ed25519::Pair),
	Ecdsa(ecdsa::Pair),
	// For invalid keys tests
	Raw(Vec<u8>),
}

impl KeyMaterial {
	fn public_bytes(&self) -> Vec<u8> {
		match self {
			Self::Sr25519(pair) => pair.public().to_raw_vec(),
			Self::Ed25519(pair) => pair.public().to_raw_vec(),
			Self::Ecdsa(pair) => pair.public().to_raw_vec(),
			Self::Raw(bytes) => bytes.clone(),
		}
	}

	fn proof_of_possession(&self, message: &[u8]) -> Vec<u8> {
		match self {
			Self::Sr25519(pair) => pair.clone().generate_proof_of_possession(message).to_raw_vec(),
			Self::Ed25519(pair) => pair.clone().generate_proof_of_possession(message).to_raw_vec(),
			Self::Ecdsa(pair) => pair.clone().generate_proof_of_possession(message).to_raw_vec(),
			// No secret to prove with. Right length for sr25519/ed25519, so the
			// key check is what fails rather than this.
			Self::Raw(_) => vec![0u8; 64],
		}
	}
}

/// A `Deactivate` of the operator's registration: the node it leaves carries
/// only the registration's crch.
fn inactive_deposit_of(operator: &Operator) -> RegistrationEvent {
	RegistrationEvent::Deactivated { crch_hash: operator.crch_hash() }
}

/// What a test hands to [`observed`]: a datum stands for its active node.
trait IntoEvent {
	fn into_event(self) -> RegistrationEvent;
}

impl IntoEvent for RegistrationEvent {
	fn into_event(self) -> RegistrationEvent {
		self
	}
}

impl IntoEvent for RegistrationDatum {
	fn into_event(self) -> RegistrationEvent {
		RegistrationEvent::Registered(RegistrationNode::Readable(self))
	}
}

/// The epoch read through once the cursor is at `next`: the epoch of the block
/// before it, numbered like its block as in [`observed`].
fn read_through(next: CardanoTxPosition) -> Option<McEpochNumber> {
	next.block_no.checked_sub(1).map(McEpochNumber)
}

/// An event at `position`, in a Cardano epoch numbered like its block, so later
/// blocks are always later epochs.
fn observed(event: impl IntoEvent, position: CardanoTxPosition) -> ObservedRegistration {
	observed_in(event, position, McEpochNumber(position.block_no))
}

fn observed_in(
	event: impl IntoEvent,
	position: CardanoTxPosition,
	mc_epoch: McEpochNumber,
) -> ObservedRegistration {
	ObservedRegistration {
		position,
		mc_epoch,
		utxo: UtxoId::new([position.block_no as u8; 32], position.tx_index_in_block as u16),
		event: event.into_event(),
	}
}

/// The state a pool currently holds.
fn record_of(pool_id: MainchainKeyHash) -> Option<RegistrationRecord<MockSessionKeys>> {
	Registrations::<Test>::get(pool_id).map(|history| history.current.record)
}

fn apply(events: Vec<ObservedRegistration>) -> DispatchResultWithPostInfo {
	let next = events
		.last()
		.map(|event| event.position.next())
		.unwrap_or_else(NextCardanoPosition::<Test>::get);
	apply_with_cursor(events, next)
}

fn apply_with_cursor(
	events: Vec<ObservedRegistration>,
	next: CardanoTxPosition,
) -> DispatchResultWithPostInfo {
	start_block();
	submit(events, next)
}

/// Submits a batch without pretending a new block started, so a rejection can
/// be checked against untouched storage.
///
/// Every batch in the suite goes through here, so this is where the cached
/// length is held to the map it caches.
fn submit(
	events: Vec<ObservedRegistration>,
	next: CardanoTxPosition,
) -> DispatchResultWithPostInfo {
	let result = pallet::Pallet::<Test>::apply_registrations(
		frame_system::RawOrigin::None.into(),
		RegistrationBatch::<Test>::try_from(events).expect("batch is within the per-block limit"),
		next,
		read_through(next),
	);
	assert_count_matches_the_map();
	result
}

/// `RegistrationCount` is a cached `Registrations::iter().count()`, and the
/// only thing keeping it honest is that every write goes through `register`,
/// `inactivate` or `remove_inactive`. A new write path — a migration, a
/// governance setter — is where it would drift, so the check lives where every test
/// passes through rather than in a test of its own.
///
/// Drift high halts observation on a map that is not full; drift low lets the
/// map grow past the bound it is supposed to have.
fn assert_count_matches_the_map() {
	assert_eq!(
		RegistrationCount::<Test>::get() as usize,
		Registrations::<Test>::iter().count(),
		"RegistrationCount drifted from the map"
	);
}

/// Rolls a real block between batches.
///
/// The pallet's own hooks do the work rather than the harness reaching into
/// storage: `on_finalize` is what clears the once-per-block flag, so a test
/// that killed the flag itself would pass with the hook deleted. Events are
/// reset with the block, so an `assert_has_event` can only be satisfied by
/// the batch under test.
fn start_block() {
	CandidateRegistrations::on_finalize(System::block_number());
	System::set_block_number(System::block_number() + 1);
	System::reset_events();
	CandidateRegistrations::on_initialize(System::block_number());
}

/// The account the pallet's session key index names for a key.
fn owner_of(id: [u8; 4], bytes: &[u8]) -> Option<AccountId> {
	pallet::SessionKeyOwners::<Test>::get((id, KeyBytes::truncate_from(bytes.to_vec())))
}

fn state_of(pool_id: MainchainKeyHash) -> RegistrationState {
	record_of(pool_id).expect("no record for pool").state()
}

#[test]
fn genesis_seeds_the_observation_parameters() {
	new_test_ext().execute_with(|| {
		assert_eq!(
			pallet::ValidatorAddress::<Test>::get().to_vec(),
			genesis_config().validator_address.into_bytes()
		);
		assert_eq!(RegistrationCount::<Test>::get(), 0);
	});
}

fn build_genesis(validator_address: &str) -> sp_runtime::Storage {
	let mut storage = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();
	pallet::GenesisConfig::<Test> {
		config: CandidateRegistrationsGenesis {
			validator_address: validator_address.into(),
			..genesis_config()
		},
		_marker: Default::default(),
	}
	.assimilate_storage(&mut storage)
	.unwrap();
	storage
}

#[test]
fn an_empty_validator_address_leaves_observation_unconfigured() {
	sp_io::TestExternalities::from(build_genesis("")).execute_with(|| {
		assert!(pallet::ValidatorAddress::<Test>::get().is_empty());
	});
}

#[test]
#[should_panic(expected = "candidateRegistrations.config.validatorAddress is invalid")]
fn a_validator_address_the_policy_id_cannot_be_derived_from_fails_genesis() {
	// An enterprise address, but its payment credential is a key hash.
	build_genesis("addr_test1vrxumnwdehxumnwdehxumnwdehxumnwdehxumnwdehxumng5y82j7");
}

#[test]
fn a_fully_proven_registration_is_admitted() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(1);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(10, 1));

		// The keys are recorded under the account the cross-chain key derives:
		// the account the committee hand-off will set them for.
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), Some(operator.account_id()));

		let candidates = pallet::Pallet::<Test>::active_candidates();
		assert_eq!(candidates.len(), 1);
		assert_eq!(candidates[0].0, operator.pool_id());
		assert_eq!(candidates[0].1, CrossChainPublicKeyBytes(operator.cross_chain.public().0));
	});
}

/// Rule 20 forbids only a repeated id; keys in any order are the same registration.
#[test]
fn keys_in_any_order_are_admitted() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(2);
		let mut datum = operator.register();
		let mut keys = datum.keys.to_vec();
		keys.reverse();
		datum.keys = CandidateKeys::try_from(keys).unwrap();

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
	});
}

#[test]
fn a_repeated_key_type_is_rejected_wherever_it_is() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(4);
		let mut datum = operator.register();
		let mut keys = datum.keys.to_vec();
		let first = keys[0].clone();
		keys.push(first);
		datum.keys = CandidateKeys::try_from(keys).unwrap();

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::DuplicateKeyId)
		);
	});
}

#[test]
fn a_duplicated_key_type_is_rejected() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(3);
		let mut datum = operator.register();
		let mut keys = datum.keys.to_vec();
		let first = keys[0].clone();
		keys.insert(1, first);
		datum.keys = CandidateKeys::try_from(keys).unwrap();

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::DuplicateKeyId)
		);
	});
}

#[test]
fn a_missing_required_key_proof_is_named() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(4);
		let keys: Vec<_> =
			operator.candidate_keys().into_iter().filter(|(_, id)| *id != BEEFY.0).collect();

		assert_ok!(apply(vec![observed(
			operator.register_with_keys(keys),
			CardanoTxPosition::new(10, 0)
		)]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::MissingKeyProof(BEEFY.0))
		);
	});
}

#[test]
fn a_key_type_the_runtime_does_not_define_is_ignored() {
	// MIP rule 13: a name Midnight does not define is ignored, so a
	// registration can already carry a key a later runtime will require.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(5);
		let mut keys = operator.candidate_keys();
		// `zzzz` sorts last, so the list stays canonical. Its proof is not
		// checked: the runtime has no verifier for a type it does not define.
		keys.push((KeyMaterial::Raw(vec![0x5a; 40]), *b"zzzz"));

		assert_ok!(apply(vec![observed(
			operator.register_with_keys(keys),
			CardanoTxPosition::new(10, 0)
		)]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		// Only the keys the runtime defines were bound.
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), Some(operator.account_id()));
		assert_eq!(owner_of(*b"zzzz", &[0x5a; 40]), None);
	});
}

#[test]
fn a_proof_that_does_not_cover_the_key_is_rejected() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(6);
		let mut datum = operator.register();
		let mut keys = datum.keys.to_vec();
		keys[0].proof = vec![0xaa; 64].try_into().unwrap();
		datum.keys = CandidateKeys::try_from(keys).unwrap();

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::InvalidKeyProof(AURA.0))
		);
	});
}

#[test]
fn a_proof_lifted_from_another_registration_is_rejected() {
	// Each key's message names the node's crch, so a proof is only good
	// in the node that carries it.
	new_test_ext().execute_with(|| {
		let victim = Operator::from_seed(7);
		let thief = Operator::from_seed(8);

		let stolen = victim.register().keys.to_vec();
		let mut datum = thief.register();
		datum.keys = CandidateKeys::try_from(stolen).unwrap();

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(thief.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::InvalidKeyProof(AURA.0))
		);
	});
}

#[test]
fn a_bad_cross_chain_signature_is_rejected() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(9);
		let mut datum = operator.register();
		datum.cross_chain_signature = CrossChainSignatureBytes([0u8; 64]);

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::InvalidCrossChainSignature)
		);
	});
}

#[test]
fn reusing_another_pools_session_key_invalidates_the_registration() {
	new_test_ext().execute_with(|| {
		let incumbent = Operator::from_seed(10);
		let mut squatter = Operator::from_seed(11);
		squatter.grandpa = incumbent.grandpa;

		assert_ok!(apply(vec![observed(incumbent.register(), CardanoTxPosition::new(10, 0))]));
		assert_ok!(apply(vec![observed(squatter.register(), CardanoTxPosition::new(10, 1))]));

		assert_eq!(state_of(incumbent.pool_id()), RegistrationState::Active);
		assert_eq!(
			state_of(squatter.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::SessionKeyReuse)
		);

		// The incumbent keeps the contested key, and none of the squatter's
		// keys was recorded.
		let grandpa = incumbent.grandpa.public().to_raw_vec();
		assert_eq!(owner_of(GRANDPA.0, &grandpa), Some(incumbent.account_id()));
		let squatter_aura = squatter.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &squatter_aura), None);
	});
}

#[test]
fn a_pool_may_re_register_after_going_inactive() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(12);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(12, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
	});
}

#[test]
fn an_invalid_registration_supersedes_an_inactive_one() {
	// The newest attributed registration wins, and the state machine lets an
	// Inactive record go either way — so a bad re-registration replaces a
	// record that once worked.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(13);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);

		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));

		let mut broken = operator.register();
		broken.cross_chain_signature = CrossChainSignatureBytes([0u8; 64]);
		assert_ok!(apply(vec![observed(broken, CardanoTxPosition::new(12, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::InvalidCrossChainSignature)
		);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
	});
}

#[test]
fn an_inactivation_keeps_the_record_and_marks_it_inactive() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(14);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		let inactive = observed(inactive_deposit_of(&operator), CardanoTxPosition::new(11, 0));
		assert_ok!(apply(vec![inactive.clone()]));

		// The record stays, the state moves.
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
		assert!(!pallet::Pallet::<Test>::is_active_candidate(&operator.pool_id()));
		System::assert_has_event(
			Event::<Test>::Inactivated { pool_id: operator.pool_id(), utxo: inactive.utxo }.into(),
		);
	});
}

#[test]
fn an_inactive_registration_can_be_reactivated() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(16);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(12, 0))]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
	});
}

#[test]
fn an_inactivation_leaves_an_inactive_record() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(210);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		// A deactivation carries nothing but the pool it names.
		let inactivate = observed(inactive_deposit_of(&operator), CardanoTxPosition::new(11, 0));
		assert_ok!(apply(vec![inactivate.clone()]));

		assert_eq!(
			record_of(operator.pool_id()).unwrap(),
			RegistrationRecord::Inactive {
				crch_hash: operator.crch_hash(),
				observed_at: CardanoTxPosition::new(11, 0),
				utxo: inactivate.utxo,
			}
		);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
	});
}

#[test]
fn an_inactive_deposit_for_an_unknown_pool_is_ignored() {
	// Observation can be configured to start after a registration was
	// deposited, so its inactivation may be the first the pallet hears of
	// that pool. Nothing to inactivate, nothing broken, carry on.
	new_test_ext().execute_with(|| {
		let stranger = Operator::from_seed(15);
		let inactive = observed(inactive_deposit_of(&stranger), CardanoTxPosition::new(10, 0));

		let follower = Operator::from_seed(18);
		let follower_event = observed(follower.register(), CardanoTxPosition::new(10, 1));

		assert_ok!(apply(vec![inactive.clone(), follower_event]));

		assert!(record_of(stranger.pool_id()).is_none());
		assert_eq!(state_of(follower.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(10, 2));
	});
}

#[test]
fn a_halt_keeps_everything_applied_before_it() {
	new_test_ext().execute_with(|| {
		let good = Operator::from_seed(19);
		let stale = Operator::from_seed(21);

		// Inactivate `stale`, so a second inactive deposit for it halts.
		assert_ok!(apply(vec![observed(stale.register(), CardanoTxPosition::new(9, 0))]));
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&stale),
			CardanoTxPosition::new(9, 1)
		)]));

		assert_ok!(apply(vec![
			observed(good.register(), CardanoTxPosition::new(10, 0)),
			observed(inactive_deposit_of(&stale), CardanoTxPosition::new(10, 1)),
		]));

		assert_eq!(state_of(good.pool_id()), RegistrationState::Active);
		// The cursor sits past the applied deposit and on the offending one.
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(10, 1));
	});
}

#[test]
fn a_second_active_registration_replaces_the_first() {
	// An Update of an active node is admitted as any other registration:
	// fresh verdict, fresh record, same pool id.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(22);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		let second = observed(operator.register(), CardanoTxPosition::new(11, 0));
		assert_ok!(apply(vec![second.clone()]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(record_of(operator.pool_id()).unwrap().utxo(), second.utxo);
		// Replacing is not registering: the pool is still one entry.
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(11, 1));
	});
}

#[test]
fn an_invalid_registration_supersedes_an_active_one() {
	// The newest attributed registration wins even when it is the worse one.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(25);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);

		// An Update may change the keys' proofs, not `crch_signature`.
		let mut broken = operator.register();
		broken.keys[0].proof = vec![0u8; 64].try_into().unwrap();
		assert_ok!(apply(vec![observed(broken, CardanoTxPosition::new(11, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::InvalidKeyProof(AURA.0))
		);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
	});
}

#[test]
fn a_pool_may_repair_an_invalid_registration_in_place() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(23);
		let mut broken = operator.register();
		broken.keys[0].proof = vec![0u8; 64].try_into().unwrap();
		assert_ok!(apply(vec![observed(broken, CardanoTxPosition::new(10, 0))]));
		assert!(matches!(state_of(operator.pool_id()), RegistrationState::Invalid(_)));

		// The invalid node is still active on Cardano, so the repair is an
		// Update of it.
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(11, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
	});
}

#[test]
fn a_second_inactive_deposit_halts_processing() {
	// An Inactive output cannot be spent, so the transaction that would
	// deposit a second inactive datum cannot be built.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(24);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));

		let again = observed(inactive_deposit_of(&operator), CardanoTxPosition::new(12, 0));
		assert_ok!(apply(vec![again.clone()]));

		System::assert_has_event(
			Event::<Test>::IllegalStateTransition {
				pool_id: operator.pool_id(),
				utxo: again.utxo,
				from: Some(RegistrationState::Inactive),
				event: RegistrationEventKind::Deactivate,
			}
			.into(),
		);
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);
	});
}

#[test]
fn a_full_map_halts_on_a_newcomer_but_still_accepts_replacements() {
	new_test_ext().execute_with(|| {
		// `MaxRegistrations` is 3 in the mock.
		for seed in 20..23u8 {
			let operator = Operator::from_seed(seed);
			assert_ok!(apply(vec![observed(
				operator.register(),
				CardanoTxPosition::new(10, seed as u32)
			)]));
		}
		assert_eq!(RegistrationCount::<Test>::get(), 3);

		// An incumbent re-registering is not a newcomer, so the bound does not
		// lock it out of rotating its keys.
		let incumbent = Operator::from_seed(20);
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&incumbent),
			CardanoTxPosition::new(11, 0)
		)]));
		assert_ok!(apply(vec![observed(incumbent.register(), CardanoTxPosition::new(11, 1))]));
		assert_eq!(state_of(incumbent.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 3);

		// A newcomer means the bound was wrong about Cardano's pool count.
		let newcomer = Operator::from_seed(30);
		let newcomer_event = observed(newcomer.register(), CardanoTxPosition::new(12, 0));
		assert_ok!(apply(vec![newcomer_event.clone()]));

		assert!(record_of(newcomer.pool_id()).is_none());
		System::assert_has_event(
			Event::<Test>::RegistrationRejectedMapFull {
				pool_id: newcomer.pool_id(),
				utxo: newcomer_event.utxo,
			}
			.into(),
		);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(12, 0));
	});
}

#[test]
fn the_cursor_never_moves_backwards() {
	new_test_ext().execute_with(|| {
		assert_ok!(apply_with_cursor(vec![], CardanoTxPosition::new(50, 0)));

		start_block();
		assert_noop!(
			submit(vec![], CardanoTxPosition::new(49, 9)),
			Error::<Test>::CursorRegression
		);
	});
}

#[test]
fn a_batch_above_the_limit_is_not_a_call_that_can_be_built() {
	new_test_ext().execute_with(|| {
		let events: Vec<_> = (0..=limit() as u8)
			.map(|seed| {
				observed(
					Operator::from_seed(40 + seed).register(),
					CardanoTxPosition::new(10, seed as u32),
				)
			})
			.collect();

		assert_eq!(events.len() as u32, limit() + 1);
		assert!(RegistrationBatch::<Test>::try_from(events).is_err());
	});
}

#[test]
fn only_one_inherent_runs_per_block() {
	new_test_ext().execute_with(|| {
		assert_ok!(pallet::Pallet::<Test>::apply_registrations(
			frame_system::RawOrigin::None.into(),
			RegistrationBatch::<Test>::default(),
			CardanoTxPosition::new(10, 0),
			None,
		));
		assert_noop!(
			pallet::Pallet::<Test>::apply_registrations(
				frame_system::RawOrigin::None.into(),
				RegistrationBatch::<Test>::default(),
				CardanoTxPosition::new(10, 1),
				None,
			),
			Error::<Test>::InherentAlreadyExecuted
		);
	});
}

#[test]
fn validate_registration_answers_without_changing_anything() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(50);
		let datum = operator.register();

		assert_eq!(pallet::Pallet::<Test>::validate_registration(&datum), None);

		// Nothing was stored, and no key was recorded.
		assert!(record_of(operator.pool_id()).is_none());
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), None);

		let mut broken = datum.clone();
		broken.cross_chain_signature = CrossChainSignatureBytes([0u8; 64]);
		assert_eq!(
			pallet::Pallet::<Test>::validate_registration(&broken),
			Some(RegistrationInvalidReason::InvalidCrossChainSignature)
		);
	});
}

#[test]
fn rotating_the_cross_chain_key_requires_rotating_every_session_key() {
	// A session key belongs for good to the account that registered it. A
	// pool that rotates its cross-chain key moves to a new account, so keeping
	// a session key collides with itself.
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(90);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		let first_account = operator.account_id();
		// A new crch takes a Deactivate of the node, then a new Create.
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(10, 1)
		)]));

		// Everything rotates except grandpa.
		operator.cross_chain = ecdsa::Pair::from_seed(&[91u8; 32]);
		operator.aura = sr25519::Pair::from_seed(&[92u8; 32]);
		operator.babe = sr25519::Pair::from_seed(&[93u8; 32]);
		operator.beefy = ecdsa::Pair::from_seed(&[94u8; 32]);
		assert_ne!(operator.account_id(), first_account);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(11, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::SessionKeyReuse)
		);
		// The key is still the first account's, and the rejected registration
		// recorded nothing.
		let grandpa = operator.grandpa.public().to_raw_vec();
		assert_eq!(owner_of(GRANDPA.0, &grandpa), Some(first_account));
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), None);
	});
}

#[test]
fn rotating_the_cross_chain_key_with_every_session_key_succeeds() {
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(95);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(10, 1)
		)]));

		operator.cross_chain = ecdsa::Pair::from_seed(&[96u8; 32]);
		operator.aura = sr25519::Pair::from_seed(&[97u8; 32]);
		operator.babe = sr25519::Pair::from_seed(&[98u8; 32]);
		operator.grandpa = ed25519::Pair::from_seed(&[99u8; 32]);
		operator.beefy = ecdsa::Pair::from_seed(&[100u8; 32]);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(11, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), Some(operator.account_id()));
	});
}

#[test]
fn a_session_key_is_never_released_from_the_account_that_registered_it() {
	// A session key that has been registered once is spent, for its own pool and for everyone else,
	// unless cross-chain key is the same.
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(101);
		let spent_grandpa = operator.grandpa;
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		let first_account = operator.account_id();

		// The pool inactivates and re-registers under a new cross-chain key
		// with wholly fresh session keys, which is the supported path.
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));
		operator.cross_chain = ecdsa::Pair::from_seed(&[102u8; 32]);
		operator.aura = sr25519::Pair::from_seed(&[103u8; 32]);
		operator.babe = sr25519::Pair::from_seed(&[104u8; 32]);
		operator.grandpa = ed25519::Pair::from_seed(&[105u8; 32]);
		operator.beefy = ecdsa::Pair::from_seed(&[106u8; 32]);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(12, 0))]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);

		// The stood-down key is still owned by the account that registered it,
		// so another pool cannot pick it up.
		let mut newcomer = Operator::from_seed(107);
		newcomer.grandpa = spent_grandpa;
		assert_ok!(apply(vec![observed(newcomer.register(), CardanoTxPosition::new(13, 0))]));

		assert_eq!(
			state_of(newcomer.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::SessionKeyReuse)
		);
		let grandpa = spent_grandpa.public().to_raw_vec();
		assert_eq!(owner_of(GRANDPA.0, &grandpa), Some(first_account));
	});
}

#[test]
fn the_once_per_block_flag_does_not_survive_the_block_boundary() {
	// Without this, the chain would accept one registration inherent ever and
	// then refuse every later one, stalling observation for good while block
	// production carried on.
	new_test_ext().execute_with(|| {
		assert_ok!(submit(vec![], CardanoTxPosition::new(10, 0)));
		assert!(pallet::InherentExecutedThisBlock::<Test>::get());

		start_block();
		assert!(!pallet::InherentExecutedThisBlock::<Test>::get());

		// And the next block really can run one.
		assert_ok!(submit(vec![], CardanoTxPosition::new(10, 1)));
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(10, 1));
	});
}

/// A datum with nothing proven in it.
///
/// The inherent plumbing never looks inside a datum, so the oversized-batch
/// tests do not pay for 65 fully signed registrations.
fn unverified_datum(seed: u8) -> RegistrationDatum {
	RegistrationDatum {
		pool_id: MainchainKeyHash([seed; 28]),
		cross_chain_pub_key: CrossChainPublicKeyBytes([seed; 33]),
		cross_chain_signature: CrossChainSignatureBytes([0u8; 64]),
		keys: CandidateKeys::default(),
		reward_address: RewardAddressBytes([seed; 32]),
		fixed_cost: 0,
		attributes: Default::default(),
	}
}

fn observation(events: Vec<ObservedRegistration>) -> RegistrationsObservation {
	let next_position = events.last().map(|event| event.position.next()).unwrap_or_default();
	observation_with_cursor(events, next_position)
}

fn observation_with_cursor(
	events: Vec<ObservedRegistration>,
	next_position: CardanoTxPosition,
) -> RegistrationsObservation {
	RegistrationsObservation {
		registrations: events,
		next_position,
		read_through_epoch: read_through(next_position),
	}
}

/// Whether the inherent functions will have anything to do with this
/// observation. They have to agree, so one answer covers all three.
fn is_proposable(observation: &RegistrationsObservation) -> bool {
	let data = inherent_data(observation);
	let proposed = pallet::Pallet::<Test>::create_inherent(&data).is_some();
	assert_eq!(
		pallet::Pallet::<Test>::is_inherent_required(&data).unwrap().is_some(),
		proposed,
		"proposed and required disagreed"
	);
	proposed
}

fn inherent_data(observation: &RegistrationsObservation) -> InherentData {
	let mut data = InherentData::new();
	data.put_data(INHERENT_IDENTIFIER, observation).unwrap();
	data
}

/// An observation of `count` deposits, one per Cardano block.
fn observation_of(count: u8) -> RegistrationsObservation {
	observation(
		(0..count)
			.map(|i| observed(unverified_datum(i), CardanoTxPosition::new(10 + i as u32, 0)))
			.collect(),
	)
}

#[test]
fn an_inherent_carries_exactly_what_was_observed() {
	new_test_ext().execute_with(|| {
		let observed_batch = observation_of(3);

		let call = pallet::Pallet::<Test>::create_inherent(&inherent_data(&observed_batch))
			.expect("an observation should be proposed");

		assert!(pallet::Pallet::<Test>::is_inherent(&call));
		match call {
			pallet::Call::apply_registrations {
				registrations,
				next_position,
				read_through_epoch,
			} => {
				assert_eq!(registrations.to_vec(), observed_batch.registrations);
				assert_eq!(next_position, observed_batch.next_position);
				assert_eq!(read_through_epoch, observed_batch.read_through_epoch);
			},
			_ => panic!("create_inherent produced the wrong call"),
		}
	});
}

#[test]
fn check_inherent_accepts_the_batch_that_was_observed() {
	new_test_ext().execute_with(|| {
		let observed_batch = observation_of(3);
		let data = inherent_data(&observed_batch);
		let call = pallet::Pallet::<Test>::create_inherent(&data).expect("proposed");

		assert_eq!(pallet::Pallet::<Test>::check_inherent(&call, &data), Ok(()));
		assert!(pallet::Pallet::<Test>::is_inherent(&call));
	});
}

#[test]
fn check_inherent_rejects_a_batch_that_is_not_what_was_observed() {
	// The importer's own observation is the only thing standing between the
	// proposer and the registration set, and `InherentError` is fatal.
	new_test_ext().execute_with(|| {
		let observed_batch = observation_of(3);
		let call = pallet::Pallet::<Test>::create_inherent(&inherent_data(&observed_batch))
			.expect("proposed");

		// One byte different inside a datum.
		let mut tampered = observed_batch.clone();
		let RegistrationEvent::Registered(RegistrationNode::Readable(datum)) =
			&mut tampered.registrations[1].event
		else {
			panic!("a registration")
		};
		datum.cross_chain_pub_key = CrossChainPublicKeyBytes([0xff; 33]);
		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &inherent_data(&tampered)),
			Err(InherentError::Mismatch)
		);

		// A deposit dropped from the middle.
		let mut shortened = observed_batch.clone();
		shortened.registrations.remove(1);
		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &inherent_data(&shortened)),
			Err(InherentError::Mismatch)
		);

		// The same deposits, reordered. Not `Mismatch` but `Unexpected`: a
		// batch out of Cardano order is one this node would not propose at
		// all, so it does not get as far as being compared.
		let mut reordered = observed_batch.clone();
		reordered.registrations.reverse();
		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &inherent_data(&reordered)),
			Err(InherentError::Unexpected)
		);

		// The cursor moved past deposits nobody observed.
		let mut moved = observed_batch.clone();
		moved.next_position = CardanoTxPosition::new(99, 0);
		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &inherent_data(&moved)),
			Err(InherentError::Mismatch)
		);
	});
}

#[test]
fn check_inherent_rejects_a_call_this_node_observed_nothing_for() {
	new_test_ext().execute_with(|| {
		let call = pallet::Pallet::<Test>::create_inherent(&inherent_data(&observation_of(1)))
			.expect("proposed");

		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &InherentData::new()),
			Err(InherentError::Unexpected)
		);
	});
}

#[test]
fn an_inherent_is_required_exactly_when_one_is_proposed() {
	new_test_ext().execute_with(|| {
		// Nothing observed: nothing proposed, nothing required.
		let empty = InherentData::new();
		assert!(pallet::Pallet::<Test>::create_inherent(&empty).is_none());
		assert_eq!(pallet::Pallet::<Test>::is_inherent_required(&empty), Ok(None));

		// An observation carrying no deposits still moves the cursor, so it is
		// proposed and required like any other.
		let idle = inherent_data(&observation(vec![]));
		assert!(pallet::Pallet::<Test>::create_inherent(&idle).is_some());
		assert_eq!(
			pallet::Pallet::<Test>::is_inherent_required(&idle),
			Ok(Some(InherentError::Missing))
		);

		let batch = inherent_data(&observation_of(3));
		assert!(pallet::Pallet::<Test>::create_inherent(&batch).is_some());
		assert_eq!(
			pallet::Pallet::<Test>::is_inherent_required(&batch),
			Ok(Some(InherentError::Missing))
		);
	});
}

#[test]
fn an_observation_the_node_did_not_bound_is_refused_whole() {
	// Bounding the query by the published limit is the node's side of the
	// contract. A node that broke it is a node that does not support its
	// runtime, so the runtime refuses the observation rather than trimming it
	// to fit — it cannot trust the rest of what such a node reports either.
	new_test_ext().execute_with(|| {
		let data = inherent_data(&observation_of(limit() as u8 + 1));

		assert!(pallet::Pallet::<Test>::create_inherent(&data).is_none());

		// And not required, or the author that just dropped it could not build
		// a block at all.
		assert_eq!(pallet::Pallet::<Test>::is_inherent_required(&data), Ok(None));

		// And not accepted from a node that did propose it.
		let call =
			pallet::Pallet::<Test>::create_inherent(&inherent_data(&observation_of(limit() as u8)))
				.expect("the limit itself is proposable");
		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &data),
			Err(InherentError::Unexpected)
		);
	});
}

#[test]
fn max_registration_events_per_block_is_where_an_observation_stops_being_proposable() {
	new_test_ext().execute_with(|| {
		assert!(
			pallet::Pallet::<Test>::create_inherent(&inherent_data(&observation_of(limit() as u8)))
				.is_some()
		);
		assert!(
			pallet::Pallet::<Test>::create_inherent(&inherent_data(&observation_of(
				limit() as u8 + 1
			)))
			.is_none()
		);
	});
}

#[test]
fn an_unbounded_observation_never_reaches_the_mandatory_call() {
	// A failing `Mandatory` dispatch stops the author producing a block, so an
	// over-sized observation has to be stopped before it becomes a call. Two
	// things stop it, and this pins both: `create_inherent` refuses it, and
	// the batch it would have to be carried in cannot hold it anyway.
	new_test_ext().execute_with(|| {
		let limit = limit();
		let data = inherent_data(&observation_of(limit as u8 + 1));

		assert!(pallet::Pallet::<Test>::create_inherent(&data).is_none());

		let events: Vec<_> = (0..=limit as u8)
			.map(|i| observed(unverified_datum(i), CardanoTxPosition::new(10 + i as u32, 0)))
			.collect();
		assert!(RegistrationBatch::<Test>::try_from(events).is_err());
	});
}

#[test]
fn a_batch_must_start_at_the_cursor_and_ascend_from_there() {
	new_test_ext().execute_with(|| {
		NextCardanoPosition::<Test>::set(CardanoTxPosition::new(20, 0));
		let at = |block, index| observed(unverified_datum(0), CardanoTxPosition::new(block, index));

		// Starts at the cursor, ascends: fine.
		assert!(is_proposable(&observation(vec![at(20, 0), at(20, 1), at(21, 0)])));
		// Starts after the cursor: also fine, nothing registered in between.
		assert!(is_proposable(&observation(vec![at(25, 0)])));

		// Starts before the cursor — already applied.
		assert!(!is_proposable(&observation_with_cursor(
			vec![at(19, 9)],
			CardanoTxPosition::new(26, 0)
		)));
		// Out of order within the batch.
		assert!(!is_proposable(&observation(vec![at(21, 0), at(20, 0)])));
		// The same transaction twice.
		assert!(!is_proposable(&observation(vec![at(20, 0), at(20, 0)])));
		// Dijkstra sub-transactions share a position: fine in hash order, not out of it.
		let sub_tx = |n: u8| ObservedRegistration {
			utxo: UtxoId::new([n; 32], 0),
			..observed(unverified_datum(0), CardanoTxPosition::new(20, 0))
		};
		assert!(is_proposable(&observation(vec![sub_tx(1), sub_tx(2), at(21, 0)])));
		assert!(!is_proposable(&observation(vec![sub_tx(2), sub_tx(1)])));
		// Ascending, but one deposit sits before the cursor.
		assert!(!is_proposable(&observation(vec![at(19, 0), at(21, 0)])));
	});
}

#[test]
fn a_cursor_must_clear_the_batch_it_comes_with() {
	new_test_ext().execute_with(|| {
		NextCardanoPosition::<Test>::set(CardanoTxPosition::new(20, 0));
		let at = |block, index| observed(unverified_datum(0), CardanoTxPosition::new(block, index));

		// Exactly past the last deposit.
		assert!(is_proposable(&observation_with_cursor(
			vec![at(20, 0)],
			CardanoTxPosition::new(20, 1)
		)));
		// Further on: the node scanned past transactions that carried no
		// registration, which is the normal case.
		assert!(is_proposable(&observation_with_cursor(
			vec![at(20, 0)],
			CardanoTxPosition::new(99, 0)
		)));
		// Not past its own last deposit: that deposit would be re-presented.
		assert!(!is_proposable(&observation_with_cursor(
			vec![at(20, 0)],
			CardanoTxPosition::new(20, 0)
		)));

		// An empty batch may hold the cursor still or move it on, but not back.
		assert!(is_proposable(&observation_with_cursor(vec![], CardanoTxPosition::new(20, 0))));
		assert!(is_proposable(&observation_with_cursor(vec![], CardanoTxPosition::new(40, 0))));
		assert!(!is_proposable(&observation_with_cursor(vec![], CardanoTxPosition::new(19, 0))));
	});
}

#[test]
fn replaying_an_applied_deposit_cannot_reactivate_a_pool_that_stood_down() {
	// A replayed Active deposit would overwrite an Inactive record and make
	// the pool a candidate again. The guard is at the inherent boundary: the
	// observation never becomes a call.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(120);
		let first = observed(operator.register(), CardanoTxPosition::new(10, 0));
		assert_ok!(apply(vec![first.clone()]));
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);

		// The applied deposit, re-sent with a cursor that moves forward.
		assert!(!is_proposable(&observation_with_cursor(
			vec![first],
			CardanoTxPosition::new(12, 0)
		)));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
	});
}

#[test]
fn replaying_a_superseded_deposit_cannot_rewind_a_key_rotation() {
	// Newest-wins is positional within a batch. Without the cursor check a
	// replayed deposit is "newest" again, and the record goes back to the keys
	// the pool rotated away from.
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(130);
		let first = observed(operator.register(), CardanoTxPosition::new(10, 0));
		assert_ok!(apply(vec![first.clone()]));

		operator.aura = sr25519::Pair::from_seed(&[131u8; 32]);
		operator.babe = sr25519::Pair::from_seed(&[132u8; 32]);
		operator.grandpa = ed25519::Pair::from_seed(&[133u8; 32]);
		operator.beefy = ecdsa::Pair::from_seed(&[134u8; 32]);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(11, 0))]));

		let rotated = record_of(operator.pool_id()).unwrap();
		assert_eq!(rotated.observed_at(), CardanoTxPosition::new(11, 0));

		assert!(!is_proposable(&observation_with_cursor(
			vec![first],
			CardanoTxPosition::new(12, 0)
		)));

		let after = record_of(operator.pool_id()).unwrap();
		assert_eq!(after.observed_at(), CardanoTxPosition::new(11, 0));
		assert_eq!(after, rotated);
	});
}

/// The session key slots, in the order a canonical datum carries them.
const KEY_SLOTS: [(usize, [u8; 4]); 4] = [(0, AURA.0), (1, BABE.0), (2, BEEFY.0), (3, GRANDPA.0)];

#[test]
fn a_key_of_the_wrong_length_for_its_slot_is_an_invalid_proof() {
	for (slot, id) in KEY_SLOTS {
		for len in [0usize, 1, 31, 32, 33, 64] {
			new_test_ext().execute_with(|| {
				let operator = Operator::from_seed(140 + slot as u8);
				let mut keys = operator.candidate_keys();
				keys[slot] = (KeyMaterial::Raw(vec![0xcd; len]), id);

				assert_ok!(apply(vec![observed(
					operator.register_with_keys(keys),
					CardanoTxPosition::new(10, 0)
				)]));

				assert_eq!(
					state_of(operator.pool_id()),
					RegistrationState::Invalid(RegistrationInvalidReason::InvalidKeyProof(id)),
					"slot {slot}, key length {len}"
				);
			});
		}
	}
}

#[test]
fn a_proof_of_the_wrong_length_for_its_slot_is_an_invalid_proof() {
	// Each key has its own proof, so one can be swapped in after signing
	// without disturbing anything else — which is also why the failure is
	// attributable to exactly one slot.
	for (slot, id) in KEY_SLOTS {
		for len in [0usize, 1, 63, 64, 65, 96] {
			new_test_ext().execute_with(|| {
				let operator = Operator::from_seed(160 + slot as u8);
				let mut datum = operator.register();
				let mut keys = datum.keys.to_vec();
				keys[slot].proof = vec![0xcd; len].try_into().unwrap();
				datum.keys = CandidateKeys::try_from(keys).unwrap();

				assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

				assert_eq!(
					state_of(operator.pool_id()),
					RegistrationState::Invalid(RegistrationInvalidReason::InvalidKeyProof(id)),
					"slot {slot}, proof length {len}"
				);
			});
		}
	}
}

#[test]
fn an_empty_key_list_is_a_missing_proof_not_a_crash() {
	// The far end of the same boundary: `CandidateKeys` admits an empty list,
	// and nothing about a datum obliges it to carry keys at all.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(180);
		let datum = operator.register_with_keys(vec![]);

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::MissingKeyProof(AURA.0))
		);
	});
}

#[test]
fn an_admitted_registration_keeps_the_keys_it_verified() {
	// The record carries the assembled `SessionKeys`, not just the datum bytes
	// they came from. Rebuilding them later would be a second assembly that
	// could disagree with what admission verified.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(190);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		let RegistrationRecord::Active { session_keys: stored, .. } =
			record_of(operator.pool_id()).unwrap()
		else {
			panic!("an admitted registration is Active and carries its keys");
		};

		// Every slot of the stored keys is the one the session index already
		// holds for this account, so a hand-off binding these is a no-op.
		for id in MockSessionKeys::key_ids() {
			assert_eq!(
				owner_of(id.0, stored.get_raw(*id)),
				Some(operator.account_id()),
				"key type {id:?}"
			);
		}

		// And they are what selection is handed.
		let candidates = pallet::Pallet::<Test>::active_candidates();
		assert_eq!(candidates.len(), 1);
		assert_eq!(candidates[0].2, stored);
	});
}

#[test]
fn a_registration_signed_for_another_network_is_invalid() {
	// Rule 21: `crch_signature` names the network, so a registration copied
	// from another Midnight network, keys and all, does not verify here.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(192);
		let elsewhere =
			operator.register_on(sp_core::H256::repeat_byte(0x01), operator.candidate_keys());
		assert_ok!(apply(vec![observed(elsewhere, CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::InvalidCrossChainSignature)
		);
	});
}

#[test]
fn the_network_is_named_by_the_genesis_hash() {
	new_test_ext().execute_with(|| {
		assert_eq!(pallet::Pallet::<Test>::genesis_hash(), GENESIS_HASH);
	});
}

#[test]
fn a_refused_registration_carries_no_session_keys() {
	// `Some` exactly when the verdict is Active: there is no half-assembled
	// key set for a registration that never got past verification.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(191);
		let mut broken = operator.register();
		broken.cross_chain_signature = CrossChainSignatureBytes([0u8; 64]);
		assert_ok!(apply(vec![observed(broken, CardanoTxPosition::new(10, 0))]));

		let RegistrationRecord::Invalid { reason, .. } = record_of(operator.pool_id()).unwrap()
		else {
			panic!("a refused registration is Invalid");
		};
		assert_eq!(reason, RegistrationInvalidReason::InvalidCrossChainSignature);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
	});
}

#[test]
fn a_pool_that_stood_down_still_collides_with_its_own_old_keys() {
	// Inactivating releases nothing: the index keeps the keys under the
	// account the registration derived. A pool that comes back under a new cross-chain key
	// while keeping one of them collides with itself.
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(200);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(11, 0)
		)]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);

		// Back with a new cross-chain key, but grandpa was not rotated.
		operator.cross_chain = ecdsa::Pair::from_seed(&[201u8; 32]);
		operator.aura = sr25519::Pair::from_seed(&[202u8; 32]);
		operator.babe = sr25519::Pair::from_seed(&[203u8; 32]);
		operator.beefy = ecdsa::Pair::from_seed(&[204u8; 32]);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(12, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::SessionKeyReuse)
		);
	});
}

#[test]
fn a_malformed_registration_supersedes_and_is_recorded_invalid() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(220);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		// The validator does not check the session keys, so an update with keys
		// Midnight cannot read is the operator's newest registration — and an
		// invalid one, not a reason to stop observing.
		let malformed = RegistrationEvent::Registered(RegistrationNode::Malformed {
			reason: RegistrationInvalidReason::MalformedDatum,
			pool_id: operator.pool_id(),
			crch_hash: operator.crch_hash(),
			terms: None,
		});
		assert_ok!(apply(vec![observed(malformed, CardanoTxPosition::new(11, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::MalformedDatum)
		);
		assert_eq!(RegistrationCount::<Test>::get(), 1);
		assert!(pallet::Pallet::<Test>::active_candidates().is_empty());
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(11, 1));
	});
}

#[test]
fn a_fixed_cost_above_the_cap_is_an_invalid_registration() {
	new_test_ext().execute_with(|| {
		let at_cap = Operator::from_seed(222);
		let mut datum = at_cap.register();
		datum.fixed_cost = midnight_primitives_candidate_registrations::MAX_FIXED_COST;
		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));
		assert_eq!(state_of(at_cap.pool_id()), RegistrationState::Active);

		let above = Operator::from_seed(223);
		let mut datum = above.register();
		datum.fixed_cost = midnight_primitives_candidate_registrations::MAX_FIXED_COST + 1;
		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(11, 0))]));
		assert_eq!(
			state_of(above.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::FixedCostTooHigh)
		);
	});
}

#[test]
fn a_malformed_registration_keeps_the_reason_the_node_gave() {
	new_test_ext().execute_with(|| {
		for (seed, reason) in [
			(224, RegistrationInvalidReason::FixedCostNegative),
			(225, RegistrationInvalidReason::FixedCostTooHigh),
			(226, RegistrationInvalidReason::InvalidRewardAddress),
		] {
			let operator = Operator::from_seed(seed);
			let malformed = RegistrationEvent::Registered(RegistrationNode::Malformed {
				reason,
				pool_id: operator.pool_id(),
				crch_hash: operator.crch_hash(),
				terms: None,
			});
			let position = CardanoTxPosition::new(seed.into(), 0);
			assert_ok!(apply(vec![observed(malformed, position)]));
			assert_eq!(state_of(operator.pool_id()), RegistrationState::Invalid(reason));
		}
	});
}

#[test]
fn a_malformed_registration_is_deactivated_by_its_crch() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(221);
		let malformed = RegistrationEvent::Registered(RegistrationNode::Malformed {
			reason: RegistrationInvalidReason::MalformedDatum,
			pool_id: operator.pool_id(),
			crch_hash: operator.crch_hash(),
			terms: None,
		});
		assert_ok!(apply(vec![
			observed(malformed, CardanoTxPosition::new(10, 0)),
			observed(inactive_deposit_of(&operator), CardanoTxPosition::new(11, 0)),
		]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);
	});
}

#[test]
fn a_crch_the_pool_registered_away_from_no_longer_resolves() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(222);
		// The same pool, registering again under a new cross-chain key.
		let mut rotated = Operator::from_seed(223);
		rotated.spo_cold = operator.spo_cold;

		assert_ok!(apply(vec![
			observed(operator.register(), CardanoTxPosition::new(10, 0)),
			observed(inactive_deposit_of(&operator), CardanoTxPosition::new(11, 0)),
			observed(rotated.register(), CardanoTxPosition::new(12, 0)),
		]));
		assert_eq!(pallet::PoolOfCrch::<Test>::get(operator.crch_hash()), None);
		assert_eq!(pallet::PoolOfCrch::<Test>::get(rotated.crch_hash()), Some(operator.pool_id()));

		// A deactivation naming the old crch is of nothing this chain tracks.
		assert_ok!(apply(vec![observed(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(13, 0)
		)]));
		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(13, 1));
	});
}

#[test]
fn rotating_session_keys_keeps_the_original_crch_signature_valid() {
	// Rule 21: `crch_signature` covers only what an Update cannot change, so
	// the signature made at the Create still verifies after the keys rotate —
	// and an Update cannot change it (rule 10).
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(240);
		let created = operator.register();
		assert_ok!(apply(vec![observed(created.clone(), CardanoTxPosition::new(10, 0))]));

		operator.aura = sr25519::Pair::from_seed(&[241u8; 32]);
		operator.grandpa = ed25519::Pair::from_seed(&[242u8; 32]);
		let mut rotated = operator.register();
		rotated.cross_chain_signature = created.cross_chain_signature;
		assert_ok!(apply(vec![observed(rotated, CardanoTxPosition::new(11, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), Some(operator.account_id()));
	});
}

#[test]
fn replacing_one_key_leaves_the_other_keys_proofs_valid() {
	// Rule 21: each key has its own signature, so an Update that replaces one
	// key replaces only that key's proof; the others are the Create's.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(243);
		let created = operator.register();
		assert_ok!(apply(vec![observed(created.clone(), CardanoTxPosition::new(10, 0))]));

		let new_aura = sr25519::Pair::from_seed(&[244u8; 32]);
		let mut keys = created.keys.to_vec();
		assert_eq!(keys[0].id, AURA.0);
		keys[0].bytes = new_aura.public().to_raw_vec().try_into().unwrap();
		keys[0].proof = KeyMaterial::Sr25519(new_aura.clone())
			.proof_of_possession(
				&SessionKeyMessage::new(created.cross_chain_pub_key).to_signed_bytes(),
			)
			.try_into()
			.unwrap();
		let mut updated = created.clone();
		updated.keys = CandidateKeys::try_from(keys).unwrap();
		assert_ok!(apply(vec![observed(updated, CardanoTxPosition::new(11, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		let aura = new_aura.public().to_raw_vec();
		assert_eq!(owner_of(AURA.0, &aura), Some(operator.account_id()));
	});
}

#[test]
fn a_key_in_two_slots_proves_possession_once_for_both() {
	// The key's id is not in its message, so one sr25519 key placed in two
	// slots carries the same proof in both.
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(245);
		operator.babe = operator.aura.clone();
		let mut datum = operator.register();
		let mut keys = datum.keys.to_vec();
		assert_eq!((keys[0].id, keys[1].id), (AURA.0, BABE.0));
		keys[1].proof = keys[0].proof.clone();
		datum.keys = CandidateKeys::try_from(keys).unwrap();

		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
	});
}

#[test]
fn an_admitted_registration_stores_the_pool_terms() {
	// MIP rule 23: the snapshot carries each operator's reward address and
	// fixed cost, so the record keeps them.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(250);
		let mut datum = operator.register();
		datum.fixed_cost = 12_345;
		assert_ok!(apply(vec![observed(datum, CardanoTxPosition::new(10, 0))]));

		let Some(RegistrationRecord::Active { terms, .. }) = record_of(operator.pool_id()) else {
			panic!("not active")
		};
		assert_eq!(terms.reward_address, operator.reward_address());
		assert_eq!(terms.fixed_cost, 12_345);
	});
}

#[test]
fn admission_never_writes_pallet_session() {
	// The committee hand-off is the only writer of session keys.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(251);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		let aura = operator.aura.public().to_raw_vec();
		assert_eq!(
			<MockSessionKeyAuthority as SessionKeyAuthority<AccountId>>::key_owner(AURA.0, &aura),
			None
		);
	});
}

#[test]
fn a_key_pallet_session_holds_for_another_account_is_refused() {
	// A permissioned candidate's key, set by an earlier hand-off: the next
	// hand-off would refuse it for this pool, so admission refuses it now.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(252);
		let grandpa = operator.grandpa.public().to_raw_vec();
		MockSessionKeyAuthority::hand_off(4242, GRANDPA.0, &grandpa);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		assert_eq!(
			state_of(operator.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::SessionKeyReuse)
		);
		assert_eq!(owner_of(GRANDPA.0, &grandpa), None);
	});
}

#[test]
fn a_key_pallet_session_holds_for_the_same_account_is_admitted() {
	// The pool's own keys, already set by a hand-off it was in.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(253);
		let grandpa = operator.grandpa.public().to_raw_vec();
		MockSessionKeyAuthority::hand_off(operator.account_id(), GRANDPA.0, &grandpa);

		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
	});
}

#[test]
fn a_key_rotated_away_from_stays_with_its_account() {
	// An Update that rotates a key does not release the old one: no other
	// pool can take it, whatever happens in `pallet_session`.
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(254);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));
		let old_aura = operator.aura.clone();
		operator.aura = sr25519::Pair::from_seed(&[255u8; 32]);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(11, 0))]));

		let mut other = Operator::from_seed(9);
		other.aura = old_aura.clone();
		assert_ok!(apply(vec![observed(other.register(), CardanoTxPosition::new(12, 0))]));

		assert_eq!(
			state_of(other.pool_id()),
			RegistrationState::Invalid(RegistrationInvalidReason::SessionKeyReuse)
		);
		assert_eq!(owner_of(AURA.0, &old_aura.public().to_raw_vec()), Some(operator.account_id()));
	});
}

#[test]
fn the_newest_node_state_replaces_the_registration_whatever_produced_it() {
	// Only the datum is read (MIP rule 12), so a new active node for a pool is
	// its registration from now on — a Create and an Update alike.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(110);
		assert_ok!(apply(vec![observed(operator.register(), CardanoTxPosition::new(10, 0))]));

		// The same pool under a new crch, with new session keys.
		let mut moved = Operator::from_seed(111);
		moved.spo_cold = operator.spo_cold;
		assert_ok!(apply(vec![observed(moved.register(), CardanoTxPosition::new(11, 0))]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
		assert_eq!(record_of(operator.pool_id()).unwrap().crch_hash(), moved.crch_hash());
		assert_eq!(pallet::PoolOfCrch::<Test>::get(operator.crch_hash()), None);
		assert_eq!(pallet::PoolOfCrch::<Test>::get(moved.crch_hash()), Some(operator.pool_id()));
		assert_eq!(RegistrationCount::<Test>::get(), 1);
	});
}

/// Pools selection for Cardano epoch `for_epoch` takes, with their session keys.
fn candidates_for(for_epoch: u32) -> Vec<(MainchainKeyHash, MockSessionKeys)> {
	pallet::Pallet::<Test>::active_candidates_for(McEpochNumber(for_epoch))
		.expect("the snapshot is complete")
		.into_iter()
		.map(|(pool_id, _, keys, _)| (pool_id, keys))
		.collect()
}

/// The fixed cost snapshot `for_epoch` gives each pool.
fn fixed_costs_for(for_epoch: u32) -> Vec<u128> {
	pallet::Pallet::<Test>::active_candidates_for(McEpochNumber(for_epoch))
		.expect("the snapshot is complete")
		.into_iter()
		.map(|(_, _, _, terms)| terms.fixed_cost)
		.collect()
}

#[test]
fn selection_takes_registrations_as_they_stood_one_epoch_before() {
	// MIP rule 16: snapshot E reads registrations at the start of E - 1.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(251);
		assert_ok!(apply(vec![observed_in(
			operator.register(),
			CardanoTxPosition::new(100, 0),
			McEpochNumber(10)
		)]));

		assert!(candidates_for(11).is_empty(), "registered after the start of epoch 10");
		assert_eq!(candidates_for(12).len(), 1);
		assert_eq!(candidates_for(12)[0].0, operator.pool_id());
	});
}

#[test]
fn a_deactivation_reaches_selection_from_its_own_snapshot_on() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(252);
		assert_ok!(apply(vec![observed_in(
			operator.register(),
			CardanoTxPosition::new(100, 0),
			McEpochNumber(10)
		)]));
		assert_ok!(apply(vec![observed_in(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(120, 0),
			McEpochNumber(12)
		)]));

		assert_eq!(state_of(operator.pool_id()), RegistrationState::Inactive);
		assert_eq!(candidates_for(12).len(), 1, "the start of epoch 11 predates it");
		assert_eq!(candidates_for(13).len(), 1, "so does the start of epoch 12");
		assert!(candidates_for(14).is_empty());
	});
}

#[test]
fn rotated_keys_reach_selection_from_their_own_snapshot_on() {
	new_test_ext().execute_with(|| {
		let mut operator = Operator::from_seed(253);
		assert_ok!(apply(vec![observed_in(
			operator.register(),
			CardanoTxPosition::new(100, 0),
			McEpochNumber(10)
		)]));
		let original = candidates_for(12)[0].1.clone();

		operator.aura = sr25519::Pair::from_seed(&[254u8; 32]);
		assert_ok!(apply(vec![observed_in(
			operator.register(),
			CardanoTxPosition::new(120, 0),
			McEpochNumber(12)
		)]));

		assert_eq!(candidates_for(13)[0].1, original);
		assert_eq!(candidates_for(14)[0].1.aura, operator.aura.public());
		assert_eq!(pallet::Pallet::<Test>::active_candidates()[0].2.aura, operator.aura.public());
	});
}

#[test]
fn a_snapshot_takes_the_fixed_cost_from_its_snapshot_point() {
	// MIP rule 18: keys come from the registration point, the start of E - 1; the fixed
	// cost from the snapshot point, the start of E - 3, or the node's Create before it.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(254);
		let mut created = operator.register();
		created.fixed_cost = 1;
		assert_ok!(apply(vec![observed_in(
			created,
			CardanoTxPosition::new(100, 0),
			McEpochNumber(10)
		)]));
		let mut updated = operator.register();
		updated.fixed_cost = 2;
		assert_ok!(apply(vec![observed_in(
			updated,
			CardanoTxPosition::new(120, 0),
			McEpochNumber(12)
		)]));

		assert_eq!(fixed_costs_for(12), vec![1], "no node at the start of 9: its Create's");
		assert_eq!(fixed_costs_for(14), vec![1], "keys are the update's, the cost is not yet");
		assert_eq!(fixed_costs_for(15), vec![1]);
		assert_eq!(fixed_costs_for(16), vec![2], "the update stands at the start of 13");
	});
}

/// Applies `events` in a new block, reporting Cardano read through `read_through`.
fn submit_reading_through(
	events: Vec<ObservedRegistration>,
	next: CardanoTxPosition,
	read_through: u32,
) -> DispatchResultWithPostInfo {
	start_block();
	pallet::Pallet::<Test>::apply_registrations(
		frame_system::RawOrigin::None.into(),
		RegistrationBatch::<Test>::try_from(events).unwrap(),
		next,
		Some(McEpochNumber(read_through)),
	)
}

#[test]
fn a_snapshot_is_served_only_once_cardano_is_read_through_its_start() {
	// Snapshot E's registrations are the state at the start of E - REGISTRATION_EPOCH_OFFSET:
	// complete once a block of that epoch has been read in full (MIP rule 17).
	let snapshot_of = |epoch: u32| epoch + REGISTRATION_EPOCH_OFFSET;
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(249);
		assert_ok!(submit_reading_through(
			vec![observed_in(
				operator.register(),
				CardanoTxPosition::new(100, 0),
				McEpochNumber(10)
			)],
			CardanoTxPosition::new(101, 0),
			10,
		));

		assert_eq!(
			pallet::Pallet::<Test>::active_candidates_for(McEpochNumber(snapshot_of(10))),
			Some(vec![]),
			"complete, and the pool registered only after it"
		);
		assert_eq!(
			pallet::Pallet::<Test>::active_candidates_for(McEpochNumber(snapshot_of(11))),
			None,
			"epoch 10 may still hold events"
		);

		assert_ok!(submit_reading_through(vec![], CardanoTxPosition::new(130, 0), 11));

		assert_eq!(candidates_for(snapshot_of(11)).len(), 1);
		System::assert_has_event(
			pallet::Event::<Test>::ReadThrough { mc_epoch: McEpochNumber(11) }.into(),
		);
	});
}

#[test]
fn a_halt_does_not_advance_the_epoch_read_through() {
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(15);
		assert_ok!(submit_reading_through(
			vec![
				observed_in(operator.register(), CardanoTxPosition::new(100, 0), McEpochNumber(10)),
				observed_in(
					inactive_deposit_of(&operator),
					CardanoTxPosition::new(101, 0),
					McEpochNumber(10)
				),
			],
			CardanoTxPosition::new(102, 0),
			10,
		));

		// A second deactivation halts, short of the cursor the batch reported.
		assert_ok!(submit_reading_through(
			vec![observed_in(
				inactive_deposit_of(&operator),
				CardanoTxPosition::new(110, 0),
				McEpochNumber(11)
			)],
			CardanoTxPosition::new(200, 0),
			12,
		));

		assert_eq!(NextCardanoPosition::<Test>::get(), CardanoTxPosition::new(110, 0));
		assert_eq!(pallet::ReadThroughEpoch::<Test>::get(), Some(McEpochNumber(10)));
	});
}

#[test]
fn an_observation_reading_through_an_earlier_epoch_is_refused() {
	new_test_ext().execute_with(|| {
		assert_ok!(submit_reading_through(vec![], CardanoTxPosition::new(100, 0), 12));

		let behind = RegistrationsObservation {
			registrations: vec![],
			next_position: CardanoTxPosition::new(101, 0),
			read_through_epoch: Some(McEpochNumber(11)),
		};
		assert!(!is_proposable(&behind));
		let none = RegistrationsObservation { read_through_epoch: None, ..behind };
		assert!(!is_proposable(&none));
	});
}

#[test]
fn check_inherent_rejects_a_misreported_epoch_read_through() {
	new_test_ext().execute_with(|| {
		let observed_batch = observation_of(2);
		let mut call = pallet::Pallet::<Test>::create_inherent(&inherent_data(&observed_batch))
			.expect("an observation should be proposed");
		let pallet::Call::apply_registrations { read_through_epoch, .. } = &mut call else {
			panic!("create_inherent produced the wrong call");
		};
		*read_through_epoch = read_through_epoch.map(|epoch| McEpochNumber(epoch.0 + 1));

		assert_eq!(
			pallet::Pallet::<Test>::check_inherent(&call, &inherent_data(&observed_batch)),
			Err(InherentError::Mismatch)
		);
	});
}

#[test]
fn a_pool_has_an_active_node_at_the_snapshot_point_from_registration_to_deactivation() {
	// MIP rule 14: locks count for snapshot E only if the pool's node was active at the
	// start of E - 3. An invalid state is still an active node on Cardano.
	new_test_ext().execute_with(|| {
		let operator = Operator::from_seed(241);
		let active_at = |snapshot| {
			pallet::Pallet::<Test>::active_node_at_snapshot_point(
				&operator.pool_id(),
				McEpochNumber(snapshot),
			)
		};
		assert_ok!(apply(vec![observed_in(
			operator.register(),
			CardanoTxPosition::new(100, 0),
			McEpochNumber(10)
		)]));
		assert_ok!(apply(vec![observed_in(
			inactive_deposit_of(&operator),
			CardanoTxPosition::new(120, 0),
			McEpochNumber(12)
		)]));

		assert!(!active_at(13), "registered after the start of 10");
		assert!(active_at(14));
		assert!(active_at(15), "deactivated after the start of 12");
		assert!(!active_at(16));
	});
}

mod pruning_inactive {
	use super::*;
	use crate::pallet::{InactiveSince, PoolOfCrch};

	fn prune(settled: u32, max: u32) -> u32 {
		pallet::Pallet::<Test>::prune_inactive(McEpochNumber(settled), max)
	}

	/// Registers `operator` in epoch 10 and deactivates it in epoch `deactivated`.
	fn register_then_deactivate(operator: &Operator, block: u32, deactivated: u32) {
		assert_ok!(apply(vec![observed_in(
			operator.register(),
			CardanoTxPosition::new(block, 0),
			McEpochNumber(10)
		)]));
		assert_ok!(apply(vec![observed_in(
			inactive_deposit_of(operator),
			CardanoTxPosition::new(block + 1, 0),
			McEpochNumber(deactivated)
		)]));
	}

	#[test]
	fn an_inactive_record_goes_once_no_kept_snapshot_reads_it() {
		new_test_ext().execute_with(|| {
			let operator = Operator::from_seed(26);
			register_then_deactivate(&operator, 100, 12);

			// Snapshot 15 still reads the start of epoch 12, before the deactivation.
			assert_eq!(prune(14, 10), 0);
			assert!(record_of(operator.pool_id()).is_some());

			assert_eq!(prune(15, 10), 1);
			assert_eq!(record_of(operator.pool_id()), None);
			assert_eq!(PoolOfCrch::<Test>::get(operator.crch_hash()), None);
			assert_eq!(RegistrationCount::<Test>::get(), 0);
			assert_eq!(InactiveSince::<Test>::iter().count(), 0);
		});
	}

	#[test]
	fn a_pool_that_registered_again_is_kept() {
		new_test_ext().execute_with(|| {
			let operator = Operator::from_seed(27);
			register_then_deactivate(&operator, 100, 12);
			assert_ok!(apply(vec![observed_in(
				operator.register(),
				CardanoTxPosition::new(102, 0),
				McEpochNumber(13)
			)]));

			assert_eq!(prune(20, 10), 0);
			assert_eq!(state_of(operator.pool_id()), RegistrationState::Active);
			assert_eq!(PoolOfCrch::<Test>::get(operator.crch_hash()), Some(operator.pool_id()));
			assert_eq!(RegistrationCount::<Test>::get(), 1);
		});
	}

	#[test]
	fn pruning_resumes_where_the_last_call_stopped() {
		new_test_ext().execute_with(|| {
			let operators: Vec<_> = (28..31).map(Operator::from_seed).collect();
			for (i, operator) in operators.iter().enumerate() {
				register_then_deactivate(operator, 100 + 2 * i as u32, 12);
			}

			assert_eq!(prune(15, 2), 2);
			assert_eq!(prune(15, 2), 1);
			assert_eq!(prune(15, 2), 0);
			assert!(operators.iter().all(|o| record_of(o.pool_id()).is_none()));
			assert_eq!(RegistrationCount::<Test>::get(), 0);
		});
	}

	#[test]
	fn a_deactivation_of_a_pruned_crch_is_ignored() {
		new_test_ext().execute_with(|| {
			let operator = Operator::from_seed(31);
			register_then_deactivate(&operator, 100, 12);
			assert_eq!(prune(15, 10), 1);

			assert_ok!(apply(vec![observed_in(
				inactive_deposit_of(&operator),
				CardanoTxPosition::new(110, 0),
				McEpochNumber(16)
			)]));
			assert_eq!(record_of(operator.pool_id()), None);
		});
	}
}
