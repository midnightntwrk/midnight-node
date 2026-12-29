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

use midnight_primitives_candidate_registrations::{
	CardanoTxPosition, CrchHash, CrossChainPublicKeyBytes, MAX_PREVIOUS_REGISTRATIONS,
	ObservedRegistration, PoolTerms, REGISTRATION_EPOCH_OFFSET, RegistrationEntry,
	RegistrationEvent, RegistrationHistory, RegistrationInvalidReason, RegistrationNode,
	RegistrationRecord, RewardAddressBytes, SNAPSHOT_EPOCH_OFFSET, snapshot_complete,
};
use sidechain_domain::{McEpochNumber, UtxoId};

/// A state told apart by `tag`, left by an event of Cardano epoch `epoch`.
fn entry(epoch: u32, tag: u32) -> RegistrationEntry<()> {
	RegistrationEntry {
		mc_epoch: McEpochNumber(epoch),
		record: RegistrationRecord::Inactive {
			crch_hash: CrchHash([0; 32]),
			observed_at: CardanoTxPosition::new(tag, 0),
			utxo: UtxoId::default(),
		},
	}
}

fn tag(record: Option<&RegistrationRecord<()>>) -> Option<u32> {
	record.map(|record| record.observed_at().block_no)
}

fn epochs(history: &RegistrationHistory<()>) -> Vec<u32> {
	core::iter::once(&history.current)
		.chain(history.previous.iter())
		.map(|entry| entry.mc_epoch.0)
		.collect()
}

#[test]
fn a_later_state_of_the_same_epoch_replaces_the_current_one() {
	let mut history = RegistrationHistory::new(entry(10, 1));
	history.record(entry(10, 2));

	assert_eq!(tag(Some(history.current())), Some(2));
	assert!(history.previous.is_empty());
}

#[test]
fn the_state_at_the_start_of_an_epoch_is_the_last_one_of_an_earlier_epoch() {
	let mut history = RegistrationHistory::new(entry(10, 1));
	history.record(entry(11, 2));
	history.record(entry(11, 3));
	history.record(entry(13, 4));

	assert_eq!(tag(history.at_start_of(McEpochNumber(10))), None);
	assert_eq!(tag(history.at_start_of(McEpochNumber(11))), Some(1));
	assert_eq!(tag(history.at_start_of(McEpochNumber(12))), Some(3));
	assert_eq!(tag(history.at_start_of(McEpochNumber(13))), Some(3));
	assert_eq!(tag(history.at_start_of(McEpochNumber(14))), Some(4));
}

#[test]
fn states_no_snapshot_can_read_are_dropped() {
	let mut history = RegistrationHistory::new(entry(10, 1));
	history.record(entry(11, 2));
	history.record(entry(20, 3));

	// The oldest snapshot still read is the start of epoch 17: epoch 11's state is the
	// one standing then, and epoch 10's is no longer needed.
	assert_eq!(epochs(&history), vec![20, 11]);
	assert_eq!(tag(history.at_start_of(McEpochNumber(20 - SNAPSHOT_EPOCH_OFFSET))), Some(2));
}

#[test]
fn a_pool_changing_every_epoch_keeps_every_snapshot_still_read() {
	let mut history = RegistrationHistory::new(entry(1, 1));
	for epoch in 2..=12 {
		history.record(entry(epoch, epoch));
	}

	assert_eq!(history.previous.len() as u32, MAX_PREVIOUS_REGISTRATIONS);
	assert_eq!(epochs(&history), vec![12, 11, 10, 9, 8]);
	for snapshot in (12 - SNAPSHOT_EPOCH_OFFSET)..=13 {
		assert_eq!(tag(history.at_start_of(McEpochNumber(snapshot))), Some(snapshot - 1));
	}
}

#[test]
fn a_snapshot_is_complete_once_a_block_of_its_epoch_is_read_in_full() {
	let for_epoch = McEpochNumber(20);
	let start = 20 - REGISTRATION_EPOCH_OFFSET;

	assert!(!snapshot_complete(for_epoch, None));
	assert!(!snapshot_complete(for_epoch, Some(McEpochNumber(start - 1))));
	assert!(snapshot_complete(for_epoch, Some(McEpochNumber(start))));
	assert!(snapshot_complete(for_epoch, Some(McEpochNumber(start + 5))));
}

fn terms(tag: u8) -> PoolTerms {
	PoolTerms { reward_address: RewardAddressBytes([tag; 32]), fixed_cost: tag.into() }
}

/// An invalid state of the node with `crch` `crch`, carrying `terms(tag)`. The invalid
/// path needs no datum, and `created_with` is computed the same way for a valid state.
fn invalid(crch: u8, tag: u8, previous: Option<&RegistrationRecord<()>>) -> RegistrationRecord<()> {
	let crch_hash = CrchHash([crch; 32]);
	let observed = ObservedRegistration {
		position: CardanoTxPosition::new(tag.into(), 0),
		mc_epoch: McEpochNumber(0),
		utxo: UtxoId::default(),
		event: RegistrationEvent::Deactivated { crch_hash },
	};
	let reason = RegistrationInvalidReason::MalformedDatum;
	RegistrationRecord::admitted(&observed, crch_hash, Some(terms(tag)), Err(reason), previous)
}

/// An active state carrying `terms(tag)`, of a node created with `terms(created)`.
fn active(tag: u8, created: u8) -> RegistrationRecord<()> {
	RegistrationRecord::Active {
		cross_chain_pub_key: CrossChainPublicKeyBytes([0; 33]),
		session_keys: (),
		terms: terms(tag),
		created_with: terms(created),
		observed_at: CardanoTxPosition::new(tag.into(), 0),
		utxo: UtxoId::default(),
	}
}

fn at(epoch: u32, record: RegistrationRecord<()>) -> RegistrationEntry<()> {
	RegistrationEntry { mc_epoch: McEpochNumber(epoch), record }
}

const FOR_EPOCH: McEpochNumber = McEpochNumber(20);
const SNAPSHOT_POINT: u32 = 20 - SNAPSHOT_EPOCH_OFFSET;
const REGISTRATION_POINT: u32 = 20 - REGISTRATION_EPOCH_OFFSET;

#[test]
fn an_update_keeps_the_terms_of_its_create_and_a_new_node_takes_its_own() {
	let created = invalid(1, 1, None);
	let updated = invalid(1, 2, Some(&created));
	let replaced = invalid(2, 3, Some(&updated));

	assert_eq!(updated.terms(), Some(terms(2)));
	assert_eq!(updated.created_with(), Some(terms(1)));
	assert_eq!(replaced.created_with(), Some(terms(3)));
}

#[test]
fn a_malformed_node_keeps_readable_terms() {
	let node = RegistrationNode::Malformed {
		reason: RegistrationInvalidReason::MalformedDatum,
		pool_id: Default::default(),
		crch_hash: CrchHash([0; 32]),
		terms: Some(terms(7)),
	};
	assert_eq!(node.terms(), Some(terms(7)));
}

#[test]
fn keys_come_from_the_registration_point_and_terms_from_the_snapshot_point() {
	let mut history = RegistrationHistory::new(at(SNAPSHOT_POINT - 1, active(1, 1)));
	history.record(at(REGISTRATION_POINT - 1, active(2, 1)));
	history.record(at(REGISTRATION_POINT, active(3, 1)));

	assert_eq!(tag(history.registration_for(FOR_EPOCH)), Some(2));
	assert_eq!(history.terms_for(FOR_EPOCH), Some(terms(1)));
}

#[test]
fn a_pool_with_no_node_at_the_snapshot_point_takes_the_terms_of_its_create() {
	let history = RegistrationHistory::new(at(SNAPSHOT_POINT, active(2, 1)));

	assert_eq!(history.terms_for(FOR_EPOCH), Some(terms(1)));
}

#[test]
fn an_invalid_node_at_the_snapshot_point_still_gives_its_terms() {
	let first = invalid(1, 1, None);
	let mut history = RegistrationHistory::new(at(SNAPSHOT_POINT - 1, first));
	history.record(at(REGISTRATION_POINT - 1, active(2, 1)));

	assert_eq!(history.terms_for(FOR_EPOCH), Some(terms(1)));
}

#[test]
fn a_pool_not_active_at_the_registration_point_has_no_terms() {
	let mut history = RegistrationHistory::new(at(SNAPSHOT_POINT - 1, active(1, 1)));
	history.record(at(REGISTRATION_POINT - 1, invalid(1, 2, None)));

	assert_eq!(history.terms_for(FOR_EPOCH), None);
}
