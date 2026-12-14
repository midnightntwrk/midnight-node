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
use frame_support::{
	assert_noop, assert_ok,
	inherent::InherentData,
	pallet_prelude::*,
	sp_runtime::traits::{BlakeTwo256, Dispatchable, Hash},
	traits::{Hooks, OnRuntimeUpgrade},
};
use frame_system::RawOrigin;
use midnight_node_ledger::latest::types::BlockContext;
use midnight_node_ledger_helpers::{
	CNightGeneratesDustActionType, CNightGeneratesDustEvent, DustPublicKey, DustSecretKey,
	SystemTransaction, deserialize, deserialize_untagged,
	fork::raw_block_data::SerializedTxBatches, serialize_untagged,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_cnight_observation::{
	CARDANO_ASSET_NAME_MAX_LENGTH, CARDANO_BECH32_ADDRESS_MAX_LENGTH, CNIGHT_POLICY_ID_LENGTH,
	CNightAddresses, CardanoCursor, CardanoPosition, CardanoRewardAddressBytes,
	DATA_ORDERED_UTXOS_SPEC_VERSION, DustPublicKeyBytes, INHERENT_IDENTIFIER, InherentError,
	MidnightObservationTokenMovement, ObservationBatch, TimestampUnixMillis,
};
use midnight_primitives_mainchain_follower::{
	CreateData, DeregistrationData, ObservedUtxo, ObservedUtxoData, ObservedUtxoHeader,
	RegistrationData, SpendData, UtxoIndexInTx,
};
use pallet_cnight_observation::*;
use pallet_cnight_observation_mock::mock::{
	self, CNightObservation, RuntimeCall, RuntimeEvent, System, Test, new_test_ext,
};
use rand::prelude::*;
use sidechain_domain::{McBlockHash, McTxHash, UtxoId};
use test_log::test;

fn batch(utxos: Vec<ObservedUtxo>) -> ObservationBatch {
	ObservationBatch::new(utxos, DATA_ORDERED_UTXOS_SPEC_VERSION)
}

fn create_inherent(
	utxos: Vec<ObservedUtxo>,
	next_cardano_position: CardanoPosition,
) -> InherentData {
	let mut inherent_data = InherentData::new();
	inherent_data
		.put_data(
			INHERENT_IDENTIFIER,
			&MidnightObservationTokenMovement { utxos: batch(utxos), next_cardano_position },
		)
		.expect("inherent data insertion should not fail");
	inherent_data
}

fn tx_hash(block_number: u32, tx_index_in_block: u32) -> McTxHash {
	let mut seed = [0u8; 32];
	seed[0..4].copy_from_slice(&block_number.to_be_bytes());
	seed[4..8].copy_from_slice(&tx_index_in_block.to_be_bytes());
	let mut rng = rand::rngs::StdRng::from_seed(seed);
	McTxHash(rng.r#gen())
}

fn block_hash(block_number: u32) -> McBlockHash {
	let mut seed = [0u8; 32];
	seed[0..4].copy_from_slice(&block_number.to_be_bytes());
	let mut rng = rand::rngs::StdRng::from_seed(seed);
	McBlockHash(rng.r#gen())
}

fn test_position(block_number: u32, tx_index_in_block: u32) -> CardanoPosition {
	CardanoPosition {
		block_hash: block_hash(block_number),
		block_number,
		block_timestamp: TimestampUnixMillis(block_number as i64 * 20 * 1000),
		tx_index_in_block,
	}
}

fn test_header(
	block_number: u32,
	tx_index_in_block: u32,
	utxo_index: u16,
	utxo_tx_hash: Option<McTxHash>,
) -> ObservedUtxoHeader {
	ObservedUtxoHeader {
		tx_position: test_position(block_number, tx_index_in_block),
		tx_hash: tx_hash(block_number, tx_index_in_block),
		utxo_tx_hash: utxo_tx_hash.unwrap_or_else(|| tx_hash(block_number, tx_index_in_block)),
		utxo_index: UtxoIndexInTx(utxo_index),
	}
}

fn testbytes<const S: usize>(input: &[u8], pad: Option<usize>) -> [u8; S] {
	let mut input_vec = input.to_vec();
	if let Some(pad) = pad {
		input_vec.resize(pad, 0);
	}
	input_vec.try_into().unwrap()
}

// Onchain dust address
fn dust_public_key() -> DustPublicKeyBytes {
	let mut rng = rand::rngs::StdRng::from_entropy();
	let dust_secret_key = DustSecretKey::sample(&mut rng);
	let dust_public_key = DustPublicKey::from(dust_secret_key);
	DustPublicKeyBytes(serialize_untagged(&dust_public_key).unwrap().try_into().unwrap())
}

// Onchain cardano address
fn cardano_reward_address(input: &[u8]) -> CardanoRewardAddressBytes {
	CardanoRewardAddressBytes(testbytes(input, Some(29)))
}

fn test_wallet_pairing() -> (CardanoRewardAddressBytes, DustPublicKeyBytes) {
	(cardano_reward_address(b"cardano1"), dust_public_key())
}

fn extract_events(midnight_system_tx: &[u8]) -> Vec<CNightGeneratesDustEvent> {
	let midnight_system_tx: SystemTransaction =
		deserialize(midnight_system_tx).expect("failed to deserialize midnight system tx");
	let SystemTransaction::CNightGeneratesDustUpdate { events } = midnight_system_tx else {
		panic!("midnight system tx != CNightGeneratesDustUpdate");
	};
	events
}

fn init_ledger_state() {
	let block_context = get_block_context(UndeployedNetwork.genesis_block());
	let path_buf = tempfile::tempdir().unwrap().keep();
	let state_key = midnight_node_ledger::latest::storage::init_storage_paritydb_separate(
		&path_buf,
		UndeployedNetwork.genesis_state(),
		1024 * 1024,
	);

	mock::Midnight::initialize_state(UndeployedNetwork.id(), &state_key);
	mock::System::set_block_number(1);
	mock::Timestamp::set_timestamp(block_context.tblock * 1000);
}

pub fn get_block_context(genesis_block: &[u8]) -> BlockContext {
	let genesis_block: SerializedTxBatches =
		serde_json::from_slice(genesis_block).expect("failed to deseriailzed genesis block");
	let first_tx = genesis_block.batches.iter().flatten().next().unwrap();
	first_tx.context.clone().into()
}

fn any_event<F: Fn(&RuntimeEvent) -> bool>(f: F) -> bool {
	System::events().iter().any(|r| f(&r.event))
}

fn advance_block_and_reset_events() {
	CNightObservation::on_finalize(System::block_number());
	System::set_block_number(System::block_number() + 1);
	frame_system::Pallet::<Test>::reset_events();
	CNightObservation::on_initialize(System::block_number());
}

#[test]
fn asset_create_should_emit_valid_event_if_registered() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let utxos = vec![
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
			ObservedUtxo {
				header: test_header(2, 0, 0, None),
				data: ObservedUtxoData::AssetCreate(CreateData {
					value: 100,
					owner: cardano_reward_address,
					utxo_tx_hash: tx_hash(1, 3),
					utxo_tx_index: 0,
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		// Confirm the expected SystemTxCreateUtxo event was emitted
		let found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			println!("found event: {record:?}");
			if let mock::RuntimeEvent::MidnightSystem(
				pallet_midnight_system::Event::SystemTransactionApplied(e),
			) = &record.event
			{
				println!("system tx detected: {e:?}");
				println!("looking for owner: {:?}", dust_public_key);
				let dust_public_key_deser: DustPublicKey =
					deserialize_untagged(&mut &dust_public_key.0[..]).unwrap();
				let events = extract_events(&e.serialized_system_transaction);
				for event in events.iter() {
					if event.action == CNightGeneratesDustActionType::Create
						&& dust_public_key_deser == event.owner
					{
						return true;
					}
				}
			}
			false
		});

		assert!(found, "Could not find SystemTx event with correct owner");
	});
}

#[test]
fn asset_destroy_should_emit_valid_event_if_registered() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let utxos = vec![
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
			ObservedUtxo {
				header: test_header(2, 0, 0, None),
				data: ObservedUtxoData::AssetCreate(CreateData {
					value: 100,
					owner: cardano_reward_address,
					utxo_tx_hash: tx_hash(2, 0),
					utxo_tx_index: 0,
				}),
			},
			ObservedUtxo {
				header: test_header(2, 1, 0, None),
				data: ObservedUtxoData::AssetSpend(SpendData {
					value: 100,
					owner: cardano_reward_address,
					utxo_tx_hash: tx_hash(2, 0),
					utxo_tx_index: 0,
					spending_tx_hash: tx_hash(2, 1),
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		// Confirm the expected SystemTxCreateUtxo event was emitted
		let found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			println!("found event: {record:?}");
			if let mock::RuntimeEvent::MidnightSystem(
				pallet_midnight_system::Event::SystemTransactionApplied(e),
			) = &record.event
			{
				println!("system tx detected: {e:?}");
				println!("looking for owner: {:?}", dust_public_key);
				let dust_public_key_deser: DustPublicKey =
					deserialize_untagged(&mut &dust_public_key.0[..]).unwrap();
				let events = extract_events(&e.serialized_system_transaction);
				for event in events.iter() {
					if event.action == CNightGeneratesDustActionType::Destroy
						&& event.owner == dust_public_key_deser
					{
						return true;
					}
				}
			}
			false
		});

		assert!(found, "Could not find SystemTx event with correct owner");
	});
}

#[test]
fn process_tokens_should_not_emit_valid_utxo_event_if_not_registered() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, _dust_addr) = test_wallet_pairing();

		let utxos = vec![ObservedUtxo {
			header: test_header(2, 0, 0, None),
			data: ObservedUtxoData::AssetCreate(CreateData {
				value: 100,
				owner: cardano_reward_address,
				utxo_tx_hash: tx_hash(1, 3),
				utxo_tx_index: 0,
			}),
		}];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		let found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			println!("event: {record:?}");
			matches!(
				record.event,
				mock::RuntimeEvent::MidnightSystem(
					pallet_midnight_system::Event::SystemTransactionApplied(_)
				)
			)
		});

		assert!(!found, "Found a SystemTx event");
	});
}

#[test]
fn process_tokens_inherent_should_update_storage_correctly() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let utxos = vec![
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
			ObservedUtxo {
				header: test_header(2, 0, 0, None),
				data: ObservedUtxoData::AssetCreate(CreateData {
					value: 100,
					owner: cardano_reward_address,
					utxo_tx_hash: tx_hash(1, 3),
					utxo_tx_index: 0,
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		let stored: Vec<DustPublicKeyBytes> =
			Mapping::<Test>::iter_prefix_values(cardano_reward_address).collect();

		assert_eq!(stored, vec![dust_public_key]);

		let last_processed_position = NextCardanoCursor::<Test>::get().position;
		assert_eq!(
			test_position(3, 0),
			last_processed_position,
			"Last processed block not updated correctly"
		);
	});
}

#[test]
fn removing_duplicate_registration_results_in_valid_registration() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let utxos = vec![ObservedUtxo {
			header: test_header(1, 2, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		advance_block_and_reset_events();

		let reg_header = test_header(4, 2, 0, None);

		let utxos = vec![ObservedUtxo {
			header: reg_header.clone(),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];

		let inherent_data = create_inherent(utxos, test_position(5, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		let registration_found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			if let mock::RuntimeEvent::CNightObservation(crate::Event::Registration(reg)) =
				&record.event
			{
				let expected = Registration::new(cardano_reward_address, dust_public_key.clone());
				*reg == expected
			} else {
				false
			}
		});
		// Registration is not emitted when a duplicate is received
		assert!(!registration_found);

		advance_block_and_reset_events();

		let dereg_header = test_header(5, 0, 0, Some(tx_hash(4, 2)));

		let utxos = vec![
			ObservedUtxo {
				header: dereg_header,
				data: ObservedUtxoData::Deregistration(DeregistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
			ObservedUtxo {
				header: test_header(5, 1, 0, None),
				data: ObservedUtxoData::AssetCreate(CreateData {
					value: 100,
					owner: cardano_reward_address,
					utxo_tx_hash: tx_hash(1, 3),
					utxo_tx_index: 0,
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(5, 3));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		let registration_found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			if let mock::RuntimeEvent::CNightObservation(crate::Event::Registration(reg)) =
				&record.event
			{
				let expected = Registration::new(cardano_reward_address, dust_public_key.clone());
				*reg == expected
			} else {
				false
			}
		});
		assert!(registration_found);

		// Confirm the expected SystemTxCreateUtxo event was emitted
		let found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			println!("found event: {record:?}");
			if let mock::RuntimeEvent::MidnightSystem(
				pallet_midnight_system::Event::SystemTransactionApplied(e),
			) = &record.event
			{
				println!("system tx detected: {e:?}");
				println!("looking for owner: {:?}", dust_public_key);
				let dust_public_key_deser: DustPublicKey =
					deserialize_untagged(&mut &dust_public_key.0[..]).unwrap();
				let events = extract_events(&e.serialized_system_transaction);
				for event in events.iter() {
					if event.owner == dust_public_key_deser {
						return true;
					}
				}
			}
			false
		});

		assert!(found, "Could not find SystemTx event with correct owner");
	});
}

// TODO: come back and enable
#[ignore]
#[test]
fn two_registrations_in_same_block_emit_no_registered_event() {
	new_test_ext().execute_with(|| {
		// Arrange
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		System::set_block_number(1);

		let utxos = vec![
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
			// Duplicate!
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(5, 3));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		CNightObservation::on_initialize(1);
		CNightObservation::on_finalize(1);

		let saw_registered = any_event(|e| {
			matches!(e, RuntimeEvent::CNightObservation(crate::Event::Registration { .. }))
		});
		assert!(
			!saw_registered,
			"expected NO `Registered` event when two registrations land in the same block"
		);

		let mapping_added_events_count = frame_system::Pallet::<Test>::events()
			.iter()
			.filter(|r| {
				matches!(
					r.event,
					RuntimeEvent::CNightObservation(crate::Event::MappingAdded { .. })
				)
			})
			.count();

		assert_eq!(mapping_added_events_count, 2, "expected exactly two MappingAdded events");
	});
}

#[test]
fn emits_registration_and_mapping_added_on_first_valid_registration() {
	new_test_ext().execute_with(|| {
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();
		let reg_header = test_header(10, 0, 0, None);

		let utxos = vec![ObservedUtxo {
			header: reg_header.clone(),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];

		let inherent_data = create_inherent(utxos, test_position(10, 1));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		// Assert: Registration + MappingAdded both emitted with correct payloads
		let mut saw_registration = false;
		let mut saw_mapping_added = false;

		for record in frame_system::Pallet::<Test>::events() {
			if let mock::RuntimeEvent::CNightObservation(crate::Event::Registration(reg)) =
				&record.event
			{
				let expected = Registration::new(cardano_reward_address, dust_public_key.clone());
				assert_eq!(reg, &expected);
				saw_registration = true;
			}

			if let mock::RuntimeEvent::CNightObservation(crate::Event::MappingAdded(m)) =
				&record.event
			{
				let expected = MappingEntry {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
					utxo_id: UtxoId::new(reg_header.utxo_tx_hash.0, reg_header.utxo_index.0),
				};

				assert_eq!(m, &expected);
				saw_mapping_added = true;
			}
		}

		assert!(saw_registration, "Registration event not found");
		assert!(saw_mapping_added, "MappingAdded event not found");
	});
}

#[test]
fn emits_deregistration_and_mapping_removed_on_last_mapping_removed() {
	new_test_ext().execute_with(|| {
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let reg_header = test_header(20, 0, 0, None);
		let utxos = vec![ObservedUtxo {
			header: reg_header.clone(),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];
		let inherent_data = create_inherent(utxos, test_position(20, 1));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		advance_block_and_reset_events();

		// make the removal UTXO reference the registration UTXO so the MappingEntry matches
		let dereg_header = test_header(21, 0, 0, Some(reg_header.utxo_tx_hash));

		let utxos = vec![ObservedUtxo {
			header: dereg_header.clone(),
			data: ObservedUtxoData::Deregistration(DeregistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];
		let inherent_data = create_inherent(utxos, test_position(21, 1));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		let mut saw_deregistration = false;
		let mut saw_mapping_removed = false;

		for record in frame_system::Pallet::<Test>::events() {
			if let mock::RuntimeEvent::CNightObservation(crate::Event::Deregistration(d)) =
				&record.event
			{
				let expected = Deregistration::new(cardano_reward_address, dust_public_key.clone());
				assert_eq!(d, &expected);
				saw_deregistration = true;
			}

			if let mock::RuntimeEvent::CNightObservation(crate::Event::MappingRemoved(m)) =
				&record.event
			{
				let expected = MappingEntry {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
					utxo_id: UtxoId::new(reg_header.utxo_tx_hash.0, reg_header.utxo_index.0),
				};

				assert_eq!(m, &expected);
				saw_mapping_removed = true;
			}
		}

		assert!(saw_deregistration, "Deregistration event not found");
		assert!(saw_mapping_removed, "MappingRemoved event not found");
	});
}

// #[test]
// fn no_registered_event_when_still_invalid_after_removal() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardano_still_invalid");
// 		let dust1 = dust_public_key(b"dust1");
// 		let dust2 = dust_public_key(b"dust2");
// 		let dust3 = dust_public_key(b"dust3");
// 		let latest_block = 7000;

// 		let cmst_header = default_cmst_header(latest_block);

// 		// Register 3 dust addresses (invalid - too many)
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![
// 				(cardano_addr.clone().into_inner(), dust1.clone().into_inner()),
// 				(cardano_addr.clone().into_inner(), dust2.clone().into_inner()),
// 				(cardano_addr.clone().into_inner(), dust3.clone().into_inner()),
// 			],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header.clone(),
// 		));

// 		// Advance block to isolate next action
// 		System::set_block_number(System::block_number() + 1);
// 		frame_system::Pallet::<Test>::reset_events();

// 		let events_first = frame_system::Pallet::<Test>::events();
// 		assert_eq!(events_first.len(), 0, "Expected no events after invalid registration");

// 		// Remove 1 dust address: 3 → 2 (still invalid)
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![],
// 			vec![(cardano_addr.clone().into_inner(), dust2.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			cmst_header,
// 		));

// 		let events = frame_system::Pallet::<Test>::events();

// 		// Should NOT emit Registered event since 2 registrations still exceeds limit
// 		let re_registered_found = events.iter().any(|record| {
// 			matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(crate::Event::Registered(e))
// 					if e.0 == cardano_addr
// 			)
// 		});

// 		assert!(
// 			!re_registered_found,
// 			"Should NOT emit Registered event when still invalid after removal"
// 		);
// 	});
// }

//
// #[test]
// fn specific_registration_is_removed_correctly() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardanoX");
// 		let dust_public_keyes: BoundedVec<
// 			BoundedVec<u8, ConstU32<32>>,
// 			MaxRegistrationsPerCardanoAddress,
// 		> = bounded_vec![
// 			dust_public_key(b"dust0"),
// 			dust_public_key(b"dust1"),
// 			dust_public_key(b"dust2"),
// 			dust_public_key(b"dust3"),
// 			dust_public_key(b"dust4")
// 		];
// 		let latest_block = 12345;
//
// 		// Insert all five as initial registrations manually
// 		Registrations::<Test>::insert(cardano_addr.clone(), dust_public_keyes.clone());
//
// 		// Create a mock CMST header
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		// Remove dust2
// 		let to_remove = (cardano_addr.clone().into_inner(), dust_public_key(b"dust2").into_inner());
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![],          // new registrations
// 			vec![to_remove], // removals
// 			vec![],          // utxos
// 			vec![],          // system txs
// 			cmst_header
// 		));
//
// 		let updated = CNightObservation::get_registrations_for(cardano_addr.clone());
//
// 		// Assert it no longer includes dust2
// 		assert!(!updated.contains(&dust_public_key(b"dust2")), "dust2 should be removed");
//
// 		// Assert it still includes the others
// 		assert!(updated.contains(&dust_public_key(b"dust0")));
// 		assert!(updated.contains(&dust_public_key(b"dust1")));
// 		assert!(updated.contains(&dust_public_key(b"dust3")));
// 		assert!(updated.contains(&dust_public_key(b"dust4")));
//
// 		// Assert correct length (should now be 4)
// 		assert_eq!(updated.len(), 4);
// 	});
// }
//
// #[test]
// fn is_registered_should_return_true_for_registered_wallet() {
// 	new_test_ext().execute_with(|| {
// 		let addr = BoundedVec::try_from(b"cardano3".to_vec()).unwrap();
// 		let storage_values_before: BoundedVec<
// 			BoundedVec<u8, ConstU32<32>>,
// 			MaxRegistrationsPerCardanoAddress,
// 		> = bounded_vec![dust_public_key(b"dustA")];
// 		let storage_values_after: BoundedVec<
// 			BoundedVec<u8, ConstU32<32>>,
// 			MaxRegistrationsPerCardanoAddress,
// 		> = bounded_vec![dust_public_key(b"dustA"), dust_public_key(b"dustB")];
//
// 		Registrations::<Test>::insert(addr.clone(), storage_values_before);
// 		assert!(CNightObservation::is_registered(&addr));
// 		// Registrations are unique by cardano wallet address. This is considered invalid
// 		Registrations::<Test>::insert(addr.clone(), storage_values_after);
// 		assert!(!CNightObservation::is_registered(&addr));
// 	});
// }
//
// #[test]
// fn oldest_registration_should_be_evicted_when_capacity_reached() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardano_eviction");
// 		let latest_block = 9999;
//
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		// Initial registration
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(cardano_addr.clone().into_inner(), dust_public_key(b"dust-0").into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header.clone()
// 		));
//
// 		let updated = CNightObservation::get_registrations_for(cardano_addr.clone());
// 		assert!(updated.contains(&dust_public_key(b"dust-0")));
//
// 		let new_dust = dust_public_key(b"dust-1");
//
// 		// Fill to capacity with duplicates of the new dust address (causing evictions)
// 		for _ in 0..MaxRegistrationsPerCardanoAddress::get() {
// 			assert_ok!(Pallet::<Test>::process_tokens(
// 				frame_system::RawOrigin::None.into(),
// 				vec![(cardano_addr.clone().into_inner(), new_dust.clone().into_inner())],
// 				vec![],
// 				vec![],
// 				vec![],
// 				cmst_header.clone()
// 			));
// 		}
//
// 		let updated = CNightObservation::get_registrations_for(cardano_addr.clone());
//
// 		// Expect dust-0 to be evicted
// 		assert!(!updated.contains(&dust_public_key(b"dust-0")), "dust-0 should have been evicted");
//
// 		// Expect dust-1 to be retained
// 		assert!(updated.contains(&dust_public_key(b"dust-1")), "dust-1 should still be present");
//
// 		// Ensure we're at max capacity
// 		assert_eq!(updated.len(), MaxRegistrationsPerCardanoAddress::get() as usize);
// 	});
// }
//
// #[test]
// fn registered_event_emitted_only_once_per_cardano_reward_address() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardano_once");
// 		let dust1 = dust_public_key(b"dust1");
// 		let dust2 = dust_public_key(b"dust2");
// 		let dust3 = dust_public_key(b"dust3");
// 		let latest_block = 7777;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		// Add the first (valid) registration
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(cardano_addr.clone().into_inner(), dust1.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header.clone()
// 		));
//
// 		// Add more dust addresses to same Cardano address (now invalid as per `is_registered`)
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(cardano_addr.clone().into_inner(), dust2.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header.clone()
// 		));
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(cardano_addr.clone().into_inner(), dust3.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
//
// 		// Count number of Registered events emitted for this cardano address
// 		let registered_event_count = events
// 			.iter()
// 			.filter(|record| {
// 				matches!(
// 					&record.event,
// 					mock::RuntimeEvent::CNightObservation(crate::Event::Registered(e))
// 					if e.0 == cardano_addr
// 				)
// 			})
// 			.count();
//
// 		assert_eq!(
// 			registered_event_count, 1,
// 			"Registered event should only be emitted once for a valid Cardano address"
// 		);
// 	});
// }
//
// #[test]
// fn removed_old_event_emitted_when_eviction_occurs() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardano_removed_old");
// 		let latest_block = 1234;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		for i in 0..MaxRegistrationsPerCardanoAddress::get() {
// 			let dust = dust_public_key(&[i]);
// 			assert_ok!(Pallet::<Test>::process_tokens(
// 				frame_system::RawOrigin::None.into(),
// 				vec![(cardano_addr.clone().into_inner(), dust.clone().into_inner())],
// 				vec![],
// 				vec![],
// 				vec![],
// 				cmst_header.clone()
// 			));
// 		}
//
// 		System::set_block_number(System::block_number() + 1);
// 		frame_system::Pallet::<Test>::reset_events();
//
// 		let new_dust = dust_public_key(b"newer");
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(cardano_addr.clone().into_inner(), new_dust.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
// 		let found = events.iter().any(|record| {
// 			matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(
// 					crate::Event::RemovedOld((addr, _))
// 				) if addr == &cardano_addr
// 			)
// 		});
//
// 		assert!(found, "Expected RemovedOld event not found");
// 	});
// }
//
// #[test]
// fn attempted_remove_nonexistent_emits_event() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardano_nonexistent_removal");
// 		let dust_present = dust_public_key(b"present");
// 		let dust_missing = dust_public_key(b"missing");
// 		let latest_block = 2222;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		let dust_public_key: BoundedVec<
// 			BoundedVec<u8, ConstU32<32>>,
// 			MaxRegistrationsPerCardanoAddress,
// 		> = bounded_vec![dust_present];
//
// 		Registrations::<Test>::insert(cardano_addr.clone(), dust_public_key);
//
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![],
// 			vec![(cardano_addr.clone().into_inner(), dust_missing.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
// 		let found = events.iter().any(|record| {
// 			matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(
// 					crate::Event::AttemptedRemoveNonexistantElement
// 				)
// 			)
// 		});
//
// 		assert!(found, "Expected AttemptedRemoveNonexistantElement event not found");
// 	});
// }
//
// #[test]
// fn invalid_cardano_and_dust_public_key_should_emit_respective_events() {
// 	new_test_ext().execute_with(|| {
// 		let latest_block = 4444;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		// First: test invalid Cardano address (Dust is valid)
// 		let too_long_cardano = vec![0u8; MaxCardanoAddrLen::get() as usize + 1];
// 		let valid_dust = vec![1u8; 32];
//
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(too_long_cardano.clone(), valid_dust.clone())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header.clone()
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
// 		assert!(
// 			events.iter().any(|record| matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(crate::Event::InvalidCardanoAddress)
// 			)),
// 			"Expected InvalidCardanoAddress event"
// 		);
//
// 		frame_system::Pallet::<Test>::reset_events();
//
// 		// Then: test invalid Dust address (Cardano is valid)
// 		let valid_cardano = vec![1u8; MaxCardanoAddrLen::get() as usize];
// 		let too_long_dust = vec![9u8; 33];
//
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(valid_cardano.clone(), too_long_dust.clone())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
// 		assert!(
// 			events.iter().any(|record| matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(crate::Event::InvalidDustAddress)
// 			)),
// 			"Expected InvalidDustAddress event"
// 		);
// 	});
// }
//
// #[test]
// fn added_event_emitted_for_each_dust_mapping_created() {
// 	new_test_ext().execute_with(|| {
// 		let latest_block = 3000;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		let registrations = vec![
// 			(cardano_reward_address(b"cardanoA"), dust_public_key(b"dustA")),
// 			(cardano_reward_address(b"cardanoB"), dust_public_key(b"dustB")),
// 			(cardano_reward_address(b"cardanoC"), dust_public_key(b"dustC")),
// 		];
//
// 		let new_registrations: Vec<(Vec<u8>, Vec<u8>)> = registrations
// 			.iter()
// 			.map(|(c, d)| (c.clone().into_inner(), d.clone().into_inner()))
// 			.collect();
//
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			new_registrations,
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header.clone()
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
//
// 		for (cardano, _) in &registrations {
// 			let found = events.iter().any(|record| {
// 				matches!(
// 					&record.event,
// 					mock::RuntimeEvent::CNightObservation(crate::Event::Added((addr, _)))
// 					if addr == cardano
// 				)
// 			});
// 			assert!(found, "Expected Added event for {:?}", cardano);
// 		}
//
// 		// Clear events and advance block
// 		System::set_block_number(System::block_number() + 1);
// 		frame_system::Pallet::<Test>::reset_events();
//
// 		// Add one more registration
// 		let extra_cardano = cardano_reward_address(b"cardanoD");
// 		let extra_dust = dust_public_key(b"dustD");
//
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(extra_cardano.clone().into_inner(), extra_dust.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		let events_after = frame_system::Pallet::<Test>::events();
// 		let added_found = events_after.iter().any(|record| {
// 			matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(crate::Event::Added((addr, _)))
// 				if addr == &extra_cardano
// 			)
// 		});
//
// 		assert!(added_found, "Expected Added event for {:?}", extra_cardano);
// 	});
// }
// #[test]
// fn removed_event_emitted_for_each_dust_mapping_removal() {
// 	new_test_ext().execute_with(|| {
// 		let latest_block = 3141;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		let cardano_addr = cardano_reward_address(b"cardano_to_remove");
// 		let dust1 = dust_public_key(b"remove1");
// 		let dust2 = dust_public_key(b"remove2");
// 		let dust3 = dust_public_key(b"remove3");
// 		let dust4 = dust_public_key(b"remove4"); // Used later
//
// 		let prefill: BoundedVec<BoundedVec<u8, ConstU32<32>>, MaxRegistrationsPerCardanoAddress> =
// 			bounded_vec![dust1.clone(), dust2.clone(), dust3.clone(), dust4.clone()];
// 		Registrations::<Test>::insert(cardano_addr.clone(), prefill);
//
// 		// Remove dust1 and dust2
// 		let removals = vec![
// 			(cardano_addr.clone().into_inner(), dust1.clone().into_inner()),
// 			(cardano_addr.clone().into_inner(), dust2.clone().into_inner()),
// 		];
//
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![],
// 			removals.clone(),
// 			vec![],
// 			vec![],
// 			cmst_header.clone()
// 		));
//
// 		let events = frame_system::Pallet::<Test>::events();
// 		for (cardano, _) in &removals {
// 			let cardano_bounded: BoundedCardanoAddress<Test> =
// 				BoundedVec::try_from(cardano.clone()).unwrap();
// 			let found = events.iter().any(|record| {
// 				matches!(
// 					&record.event,
// 					mock::RuntimeEvent::CNightObservation(crate::Event::Removed((addr, _)))
// 					if addr == &cardano_bounded
// 				)
// 			});
// 			assert!(found, "Expected Removed event for {:?}", cardano_bounded);
// 		}
//
// 		// Advance block and clear events
// 		System::set_block_number(System::block_number() + 1);
// 		frame_system::Pallet::<Test>::reset_events();
//
// 		// Remove dust3
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![],
// 			vec![(cardano_addr.clone().into_inner(), dust3.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		let events_after = frame_system::Pallet::<Test>::events();
// 		let removed_found = events_after.iter().any(|record| {
// 			matches!(
// 				&record.event,
// 				mock::RuntimeEvent::CNightObservation(crate::Event::Removed((addr, _)))
// 				if addr == &cardano_addr
// 			)
// 		});
//
// 		assert!(removed_found, "Expected Removed event for {:?}", cardano_addr);
// 	});
// }
//
// #[test]
// fn decode_len_should_differ_between_empty_vec_and_removed_key() {
// 	new_test_ext().execute_with(|| {
// 		let cardano_addr = cardano_reward_address(b"cardano_decode_test");
// 		let dust_addr = dust_public_key(b"dustA");
// 		let latest_block = 6000;
// 		let cmst_header = default_cmst_header(latest_block);
//
// 		// Add a registration
// 		assert_ok!(Pallet::<Test>::process_tokens(
// 			frame_system::RawOrigin::None.into(),
// 			vec![(cardano_addr.clone().into_inner(), dust_addr.clone().into_inner())],
// 			vec![],
// 			vec![],
// 			vec![],
// 			cmst_header
// 		));
//
// 		// Manually reduce the registration to an empty vec
// 		Registrations::<Test>::insert(
// 			cardano_addr.clone(),
// 			BoundedVec::<_, MaxRegistrationsPerCardanoAddress>::default(),
// 		);
//
// 		// Ensure decode_len sees a zero-length vec (still occupies storage)
// 		let len = Registrations::<Test>::decode_len(cardano_addr.clone());
// 		assert_eq!(len, Some(0), "Empty vec still encoded in storage");
//
// 		// Now actually remove the key
// 		Registrations::<Test>::remove(cardano_addr.clone());
//
// 		// decode_len should now return None (key no longer present)
// 		let len_after_removal = Registrations::<Test>::decode_len(cardano_addr.clone());
// 		assert_eq!(len_after_removal, None, "Key removed entirely from storage");
// 	});
// }

#[test]
fn duplicate_inherent_protection_works() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let utxos = vec![ObservedUtxo {
			header: test_header(1, 2, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];

		// First call succeeds
		let inherent_data = create_inherent(utxos.clone(), test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		// Second call in same block fails
		let call2 = Call::process_tokens {
			utxos: batch(utxos.clone()),
			next_cardano_position: test_position(3, 0),
		};
		assert_noop!(
			RuntimeCall::CNightObservation(call2).dispatch(RawOrigin::None.into()),
			Error::<Test>::InherentAlreadyExecuted
		);

		advance_block_and_reset_events();

		// Third call in new block succeeds
		let utxos2 = vec![ObservedUtxo {
			header: test_header(4, 0, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key,
			}),
		}];
		let inherent_data2 = create_inherent(utxos2, test_position(5, 0));
		let call3 = CNightObservation::create_inherent(&inherent_data2).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call3).dispatch(RawOrigin::None.into()));
	});
}

#[test]
fn handle_create_does_not_write_utxo_owners_on_event_construction_failure() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let cardano_addr = cardano_reward_address(b"cardano1");
		let invalid_dust_key = DustPublicKeyBytes(BoundedVec::try_from(vec![0xFF; 32]).unwrap());

		let create_utxo_tx_hash = tx_hash(1, 3);
		let create_utxo_tx_index: u16 = 0;

		let utxos = vec![
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address: cardano_addr,
					dust_public_key: invalid_dust_key,
				}),
			},
			ObservedUtxo {
				header: test_header(2, 0, 0, None),
				data: ObservedUtxoData::AssetCreate(CreateData {
					value: 100,
					owner: cardano_addr,
					utxo_tx_hash: create_utxo_tx_hash,
					utxo_tx_index: create_utxo_tx_index,
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		// Verify registration succeeded — proves handle_create reached event construction,
		// not the early "No valid dust registration" bail-out
		assert!(
			CNightObservation::is_registered(&cardano_addr),
			"Registration must succeed so handle_create reaches event construction"
		);

		let nonce = BlakeTwo256::hash(
			&[
				b"asset_create".as_slice(),
				&create_utxo_tx_hash.0[..],
				&create_utxo_tx_index.to_be_bytes()[..],
			]
			.concat(),
		);

		assert!(
			UtxoOwners::<Test>::get(nonce).is_none(),
			"UtxoOwners should not contain an entry when event construction fails"
		);

		let system_tx_found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			matches!(
				record.event,
				mock::RuntimeEvent::MidnightSystem(
					pallet_midnight_system::Event::SystemTransactionApplied(_)
				)
			)
		});
		assert!(!system_tx_found, "No SystemTransactionApplied event should be emitted");
	});
}

#[test]
fn asset_spend_without_create_should_not_emit_destroy_event() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		let utxos = vec![
			ObservedUtxo {
				header: test_header(1, 2, 0, None),
				data: ObservedUtxoData::Registration(RegistrationData {
					cardano_reward_address,
					dust_public_key: dust_public_key.clone(),
				}),
			},
			ObservedUtxo {
				header: test_header(2, 1, 0, None),
				data: ObservedUtxoData::AssetSpend(SpendData {
					value: 100,
					owner: cardano_reward_address,
					utxo_tx_hash: tx_hash(99, 99),
					utxo_tx_index: 0,
					spending_tx_hash: tx_hash(2, 1),
				}),
			},
		];

		let inherent_data = create_inherent(utxos, test_position(3, 0));
		let call = CNightObservation::create_inherent(&inherent_data)
			.expect("Expected to create inherent call");
		let call = RuntimeCall::CNightObservation(call);
		assert_ok!(call.dispatch(frame_system::RawOrigin::None.into()));

		let destroy_found = frame_system::Pallet::<Test>::events().iter().any(|record| {
			if let mock::RuntimeEvent::MidnightSystem(
				pallet_midnight_system::Event::SystemTransactionApplied(e),
			) = &record.event
			{
				let events = extract_events(&e.serialized_system_transaction);
				events.iter().any(|ev| ev.action == CNightGeneratesDustActionType::Destroy)
			} else {
				false
			}
		});

		assert!(
			!destroy_found,
			"No Destroy event should be emitted for a UTXO that was never created"
		);
	});
}

/// Dispatches `process_tokens` with empty UTXOs to set `NextCardanoCursor`,
/// then advances the block so a subsequent dispatch can test the guards.
fn establish_position(block_number: u32, tx_index_in_block: u32) {
	let inherent = create_inherent(vec![], test_position(block_number, tx_index_in_block));
	let call = CNightObservation::create_inherent(&inherent).unwrap();
	assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
	advance_block_and_reset_events();
}

#[test]
fn position_regression_lower_block_number_is_rejected() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		establish_position(10, 5);

		let call = Call::process_tokens {
			utxos: ObservationBatch::default(),
			next_cardano_position: test_position(5, 0),
		};
		assert_noop!(
			RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()),
			Error::<Test>::CardanoPositionRegression
		);
	});
}

#[test]
fn position_equal_position_is_accepted() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		establish_position(10, 5);

		let inherent = create_inherent(vec![], test_position(10, 5));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
	});
}

#[test]
fn position_regression_same_block_lower_tx_index_is_rejected() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		establish_position(10, 5);

		let call = Call::process_tokens {
			utxos: ObservationBatch::default(),
			next_cardano_position: test_position(10, 4),
		};
		assert_noop!(
			RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()),
			Error::<Test>::CardanoPositionRegression
		);
	});
}

#[test]
fn position_same_block_higher_tx_index_is_accepted() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		establish_position(10, 5);

		let inherent = create_inherent(vec![], test_position(10, 6));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
	});
}

#[test]
fn position_large_jump_is_accepted() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		establish_position(10, 5);

		let inherent = create_inherent(vec![], test_position(10_000, 0));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
	});
}

#[test]
fn position_normal_sequential_advancement_is_accepted() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		establish_position(10, 5);

		let inherent = create_inherent(vec![], test_position(11, 0));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
	});
}

#[test]
fn position_advancement_from_default_zero_is_accepted() {
	new_test_ext().execute_with(|| {
		init_ledger_state();

		let inherent = create_inherent(vec![], test_position(1, 0));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
	});
}

#[test]
fn position_guard_works_with_utxos_present() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		// First dispatch: register a wallet and establish position
		let utxos = vec![ObservedUtxo {
			header: test_header(10, 0, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];
		let inherent = create_inherent(utxos, test_position(10, 5));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		advance_block_and_reset_events();

		// Regression with UTXOs present is still rejected
		let utxos = vec![ObservedUtxo {
			header: test_header(5, 0, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key,
			}),
		}];
		let call = Call::process_tokens {
			utxos: batch(utxos),
			next_cardano_position: test_position(5, 0),
		};
		assert_noop!(
			RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()),
			Error::<Test>::CardanoPositionRegression
		);
	});
}

/// While any MBM of this pallet's storage is still draining, `process_tokens`
/// must short-circuit: mid v0 -> v1 it would read only v1 and silently corrupt
/// registration state for any reward address whose v0 row hasn't been moved yet
/// (e.g. a deregistration would no-op here and then re-appear as live once the
/// migration completes); mid v1 -> v2 it would race the dust generation replay.
///
/// This test forces `on_chain_storage_version` back to 0, then to 1, to simulate
/// blocks where either MBM is mid-flight, and asserts that an inherent carrying
/// real UTXOs:
/// - leaves `NextCardanoCursor` unchanged,
/// - writes nothing to `Mapping`,
/// - emits no pallet events.
/// After flipping the version to 2 (both migrations complete), the same call
/// processes normally and updates state.
#[test]
fn process_tokens_skips_during_mbm_then_resumes() {
	new_test_ext().execute_with(|| {
		init_ledger_state();

		// Simulate mid-MBM: storage version still at 0.
		StorageVersion::new(0).put::<CNightObservation>();

		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();
		let utxos = vec![ObservedUtxo {
			header: test_header(10, 0, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address,
				dust_public_key: dust_public_key.clone(),
			}),
		}];

		let position_before = NextCardanoCursor::<Test>::get().position;

		let inherent = create_inherent(utxos.clone(), test_position(10, 1));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		assert_eq!(
			NextCardanoCursor::<Test>::get().position,
			position_before,
			"NextCardanoCursor must not advance during MBM",
		);
		assert_eq!(
			Mapping::<Test>::iter_prefix_values(cardano_reward_address).count(),
			0,
			"no Mapping rows must be written during MBM",
		);
		assert!(
			any_event(|e| matches!(
				e,
				RuntimeEvent::CNightObservation(crate::Event::ObservationsSkippedForMigration),
			)),
			"the skip must be visible on-chain, not just in the node log",
		);
		assert!(
			!any_event(|e| matches!(
				e,
				RuntimeEvent::CNightObservation(
					crate::Event::Registration(_)
						| crate::Event::Deregistration(_)
						| crate::Event::MappingAdded(_)
						| crate::Event::MappingRemoved(_)
						| crate::Event::SystemTransactionApplied(_)
				) | RuntimeEvent::MidnightSystem(_),
			)),
			"no observation-derived events must be emitted during MBM",
		);

		// Duplicate-inherent guard still holds during MBM: the gate runs after the
		// `InherentExecutedThisBlock` check, so a second dispatch in the same block
		// is rejected as before.
		let dup = Call::process_tokens {
			utxos: batch(utxos.clone()),
			next_cardano_position: test_position(10, 1),
		};
		assert_noop!(
			RuntimeCall::CNightObservation(dup).dispatch(RawOrigin::None.into()),
			Error::<Test>::InherentAlreadyExecuted,
		);

		advance_block_and_reset_events();

		// Same at version 1, where the v1 -> v2 dust generation replay is the
		// migration in flight.
		StorageVersion::new(1).put::<CNightObservation>();

		let inherent = create_inherent(utxos.clone(), test_position(10, 1));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		assert_eq!(
			NextCardanoCursor::<Test>::get().position,
			position_before,
			"NextCardanoCursor must not advance during the v1 -> v2 MBM",
		);
		assert_eq!(
			Mapping::<Test>::iter_prefix_values(cardano_reward_address).count(),
			0,
			"no Mapping rows must be written during the v1 -> v2 MBM",
		);

		advance_block_and_reset_events();

		// Migrations complete: storage version flips to 2; the next inherent
		// processes the same UTXOs normally.
		StorageVersion::new(2).put::<CNightObservation>();

		let inherent = create_inherent(utxos, test_position(10, 1));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		assert_eq!(NextCardanoCursor::<Test>::get().position, test_position(10, 1));
		assert_eq!(
			Mapping::<Test>::iter_prefix_values(cardano_reward_address).collect::<Vec<_>>(),
			vec![dust_public_key],
		);
	});
}

#[test]
fn position_guards_hold_across_multiple_advances() {
	new_test_ext().execute_with(|| {
		init_ledger_state();

		// Advance through 4 sequential positions
		establish_position(10, 0);

		let inherent = create_inherent(vec![], test_position(20, 0));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		advance_block_and_reset_events();

		let inherent = create_inherent(vec![], test_position(30, 0));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		advance_block_and_reset_events();

		let inherent = create_inherent(vec![], test_position(40, 0));
		let call = CNightObservation::create_inherent(&inherent).unwrap();
		assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));

		advance_block_and_reset_events();

		// After 4 advances, regression to any prior position is rejected
		let call = Call::process_tokens {
			utxos: ObservationBatch::default(),
			next_cardano_position: test_position(30, 0),
		};
		assert_noop!(
			RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()),
			Error::<Test>::CardanoPositionRegression
		);
	});
}

fn create_malformed_inherent() -> InherentData {
	let mut inherent_data = InherentData::new();
	inherent_data
		.put_data(INHERENT_IDENTIFIER, &vec![0xFF_u8, 0xFE, 0xFD])
		.expect("inherent data insertion should not fail");
	inherent_data
}

#[test]
fn create_inherent_with_malformed_data_returns_none() {
	new_test_ext().execute_with(|| {
		let malformed = create_malformed_inherent();
		let result = CNightObservation::create_inherent(&malformed);
		assert!(result.is_none(), "create_inherent should return None on malformed data");
	});
}

#[test]
fn check_inherent_with_malformed_data_returns_error() {
	new_test_ext().execute_with(|| {
		let malformed = create_malformed_inherent();
		let call = Call::process_tokens {
			utxos: ObservationBatch::default(),
			next_cardano_position: test_position(1, 0),
		};
		let result = CNightObservation::check_inherent(&call, &malformed);
		assert_eq!(result, Err(InherentError::DecodeFailed));
	});
}

#[test]
fn is_inherent_required_with_malformed_data_returns_error() {
	new_test_ext().execute_with(|| {
		let malformed = create_malformed_inherent();
		let result = CNightObservation::is_inherent_required(&malformed);
		assert_eq!(result, Err(InherentError::DecodeFailed));
	});
}

// The bech32 check runs before the length check, so an over-length value is reported as
// invalid too and the length panic is unreachable for chain-spec input.
#[test]
fn build_panics_with_field_path_when_mapping_validator_address_invalid() {
	for address in
		["nonsense".to_string(), "a".repeat(CARDANO_BECH32_ADDRESS_MAX_LENGTH as usize + 1)]
	{
		let genesis = pallet_cnight_observation::GenesisConfig::<Test> {
			config: pallet_cnight_observation::config::CNightGenesis {
				addresses: CNightAddresses {
					mapping_validator_address: address,
					auth_token_asset_name: String::new(),
					cnight_policy_id: [0u8; 28],
					cnight_asset_name: String::new(),
				},
				..Default::default()
			},
			_marker: Default::default(),
		};

		let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
			sp_io::TestExternalities::default().execute_with(|| {
				genesis.build();
			});
		}))
		.expect_err("genesis build must panic on an invalid mapping_validator_address");

		let msg = payload
			.downcast_ref::<String>()
			.cloned()
			.or_else(|| payload.downcast_ref::<&'static str>().map(|s| s.to_string()))
			.expect("panic payload should be String or &'static str");

		assert!(
			msg.contains("cNightObservation.config.addresses.mapping_validator_address is invalid"),
			"panic must name the chain-spec field path; got: {msg}"
		);
	}
}

#[test]
fn set_mapping_validator_contract_address_works() {
	new_test_ext().execute_with(|| {
		let address = b"addr_test1wpztklvv6scgyzne56ky0va0x5dmje56lf39eshxdha68rclu8fje".to_vec();
		assert_ok!(CNightObservation::set_mapping_validator_contract_address(
			RawOrigin::Root.into(),
			address.clone(),
		));
		assert_eq!(MainChainMappingValidatorAddress::<Test>::get().to_vec(), address);
	});
}

// Mapping validator addresses stored on mainnet block #3281949 and preview block #1565068.
#[test]
fn set_mapping_validator_contract_address_accepts_live_network_values() {
	new_test_ext().execute_with(|| {
		for address in [
			b"addr1w9e7ft4rrdd4rkdseguxr9hudfxyytm5ckh2qy0yhz7lfeg9lvhq7".to_vec(),
			b"addr_test1wplxjzranravtp574s2wz00md7vz9rzpucu252je68u9a8qzjheng".to_vec(),
		] {
			assert_ok!(CNightObservation::set_mapping_validator_contract_address(
				RawOrigin::Root.into(),
				address.clone(),
			));
			assert_eq!(MainChainMappingValidatorAddress::<Test>::get().to_vec(), address);
		}
	});
}

#[test]
fn set_mapping_validator_contract_address_rejects_invalid_address() {
	new_test_ext().execute_with(|| {
		for address in [
			vec![0xff],
			b"x".to_vec(),
			// Enterprise address with a key payment credential
			b"addr_test1vqqqzqsrqszsvpcgpy9qkrqdpc83qygjzv2p29shrqv35xcftcpvd".to_vec(),
		] {
			assert_noop!(
				CNightObservation::set_mapping_validator_contract_address(
					RawOrigin::Root.into(),
					address,
				),
				Error::<Test>::InvalidMappingValidatorAddress
			);
		}
	});
}

type BoundedAssetName = BoundedVec<u8, ConstU32<CARDANO_ASSET_NAME_MAX_LENGTH>>;

fn bounded_asset_name(bytes: &[u8]) -> BoundedAssetName {
	BoundedAssetName::try_from(bytes.to_vec()).expect("asset name fits the bound")
}

// Oversized policy ids and asset names are unrepresentable in the call
// arguments (`[u8; CNIGHT_POLICY_ID_LENGTH]` and a `BoundedVec`), so they are
// rejected at decode time and need no dispatch-level tests.

#[test]
fn set_cnight_identifier_works() {
	new_test_ext().execute_with(|| {
		let policy_id = [0xAB; CNIGHT_POLICY_ID_LENGTH as usize];
		let asset_name = bounded_asset_name(b"staging-cnight");

		assert_ok!(CNightObservation::set_cnight_identifier(
			RawOrigin::Root.into(),
			policy_id,
			asset_name.clone(),
		));

		let (got_pid, got_name) = pallet_cnight_observation::CNightIdentifier::<Test>::get();
		assert_eq!(got_pid.to_vec(), policy_id.to_vec());
		assert_eq!(got_name, asset_name);
	});
}

#[test]
fn set_cnight_identifier_requires_root() {
	new_test_ext().execute_with(|| {
		let policy_id = [0u8; CNIGHT_POLICY_ID_LENGTH as usize];
		let asset_name = bounded_asset_name(b"x");

		assert_noop!(
			CNightObservation::set_cnight_identifier(
				RawOrigin::Signed(1).into(),
				policy_id,
				asset_name.clone(),
			),
			sp_runtime::DispatchError::BadOrigin,
		);
		assert_noop!(
			CNightObservation::set_cnight_identifier(RawOrigin::None.into(), policy_id, asset_name,),
			sp_runtime::DispatchError::BadOrigin,
		);
	});
}

#[test]
fn set_cnight_identifier_rejects_non_ascii_asset_name() {
	new_test_ext().execute_with(|| {
		// Genesis validates asset names as ASCII-only strings and block authors
		// convert them to `String` when building the inherent, so non-ASCII (and
		// in particular non-UTF-8) bytes must be rejected.
		let valid_policy_id = [0u8; CNIGHT_POLICY_ID_LENGTH as usize];
		let non_utf8_asset_name = bounded_asset_name(&[0xFF, 0xFE]);
		assert_noop!(
			CNightObservation::set_cnight_identifier(
				RawOrigin::Root.into(),
				valid_policy_id,
				non_utf8_asset_name,
			),
			pallet_cnight_observation::Error::<Test>::NonAsciiAssetName,
		);
	});
}

#[test]
fn set_auth_token_asset_name_works() {
	new_test_ext().execute_with(|| {
		let asset_name = bounded_asset_name(b"staging-auth-token");

		assert_ok!(CNightObservation::set_auth_token_asset_name(
			RawOrigin::Root.into(),
			asset_name.clone(),
		));

		assert_eq!(
			pallet_cnight_observation::MainChainAuthTokenAssetName::<Test>::get(),
			asset_name,
		);
	});
}

#[test]
fn set_auth_token_asset_name_requires_root() {
	new_test_ext().execute_with(|| {
		let asset_name = bounded_asset_name(b"x");

		assert_noop!(
			CNightObservation::set_auth_token_asset_name(
				RawOrigin::Signed(1).into(),
				asset_name.clone(),
			),
			sp_runtime::DispatchError::BadOrigin,
		);
		assert_noop!(
			CNightObservation::set_auth_token_asset_name(RawOrigin::None.into(), asset_name),
			sp_runtime::DispatchError::BadOrigin,
		);
	});
}

#[test]
fn set_auth_token_asset_name_rejects_non_ascii_input() {
	new_test_ext().execute_with(|| {
		// Genesis validates this field as an ASCII-only string and block authors
		// convert it to `String` when building the inherent, so non-ASCII (and in
		// particular non-UTF-8) bytes must be rejected.
		let non_utf8 = bounded_asset_name(&[0xFF, 0xFE]);
		assert_noop!(
			CNightObservation::set_auth_token_asset_name(RawOrigin::Root.into(), non_utf8),
			pallet_cnight_observation::Error::<Test>::NonAsciiAssetName,
		);
	});
}

fn dispatch_observations(utxos: Vec<ObservedUtxo>, position: CardanoPosition) {
	let inherent_data = create_inherent(utxos, position);
	let call = CNightObservation::create_inherent(&inherent_data)
		.expect("Expected to create inherent call");
	assert_ok!(RuntimeCall::CNightObservation(call).dispatch(RawOrigin::None.into()));
}

#[test]
fn deregistering_out_of_range_key_restores_valid_registration() {
	new_test_ext().execute_with(|| {
		let (cardano_reward_address, valid_key) = test_wallet_pairing();
		let invalid_key = DustPublicKeyBytes(BoundedVec::try_from(vec![0xFF; 32]).unwrap());

		dispatch_observations(
			vec![
				ObservedUtxo {
					header: test_header(1, 0, 0, None),
					data: ObservedUtxoData::Registration(RegistrationData {
						cardano_reward_address,
						dust_public_key: valid_key.clone(),
					}),
				},
				ObservedUtxo {
					header: test_header(1, 1, 0, None),
					data: ObservedUtxoData::Registration(RegistrationData {
						cardano_reward_address,
						dust_public_key: invalid_key.clone(),
					}),
				},
			],
			test_position(2, 0),
		);
		assert!(!CNightObservation::is_registered(&cardano_reward_address));

		advance_block_and_reset_events();

		let invalid_utxo_tx = tx_hash(1, 1);
		dispatch_observations(
			vec![ObservedUtxo {
				header: test_header(3, 0, 0, Some(invalid_utxo_tx)),
				data: ObservedUtxoData::Deregistration(DeregistrationData {
					cardano_reward_address,
					dust_public_key: invalid_key,
				}),
			}],
			test_position(4, 0),
		);

		assert!(!Mapping::<Test>::contains_key(
			cardano_reward_address,
			UtxoId::new(invalid_utxo_tx.0, 0)
		));
		assert_eq!(
			CNightObservation::get_registration(&cardano_reward_address),
			Some(valid_key.clone())
		);
		let expected = RuntimeEvent::CNightObservation(crate::Event::Registration(
			Registration::new(cardano_reward_address, valid_key),
		));
		assert!(System::events().iter().any(|r| r.event == expected));
	});
}

#[test]
fn third_registration_emits_no_registration_status_change() {
	new_test_ext().execute_with(|| {
		let (cardano_reward_address, dust_public_key) = test_wallet_pairing();

		dispatch_observations(
			(0..3)
				.map(|tx| ObservedUtxo {
					header: test_header(1, tx, 0, None),
					data: ObservedUtxoData::Registration(RegistrationData {
						cardano_reward_address,
						dust_public_key: dust_public_key.clone(),
					}),
				})
				.collect(),
			test_position(2, 0),
		);

		let count = |f: fn(&crate::Event<Test>) -> bool| {
			System::events()
				.iter()
				.filter(|r| matches!(&r.event, RuntimeEvent::CNightObservation(e) if f(e)))
				.count()
		};
		assert_eq!(count(|e| matches!(e, crate::Event::Registration(_))), 1);
		assert_eq!(count(|e| matches!(e, crate::Event::Deregistration(_))), 1);
		assert_eq!(count(|e| matches!(e, crate::Event::MappingAdded(_))), 3);
		assert!(!CNightObservation::is_registered(&cardano_reward_address));
	});
}

// -------- Cost model and the block-limit fallback --------

fn max_block_ref_time() -> u64 {
	let block_weights: frame_system::limits::BlockWeights =
		<Test as frame_system::Config>::BlockWeights::get();
	block_weights.max_block.ref_time()
}

/// One registration followed by `n` creates for the registered owner, each in
/// its own Cardano transaction so every create carries a distinct nonce.
fn registered_creates(n: u32) -> (Vec<ObservedUtxo>, CardanoRewardAddressBytes) {
	let (owner, dust_public_key) = test_wallet_pairing();
	let mut utxos = vec![ObservedUtxo {
		header: test_header(1, 0, 0, None),
		data: ObservedUtxoData::Registration(RegistrationData {
			cardano_reward_address: owner,
			dust_public_key,
		}),
	}];
	utxos.extend((0..n).map(|i| ObservedUtxo {
		header: test_header(2, i, 0, None),
		data: ObservedUtxoData::AssetCreate(CreateData {
			value: 100,
			owner,
			utxo_tx_hash: tx_hash(2, i),
			utxo_tx_index: 0,
		}),
	}));
	(utxos, owner)
}

fn applied_dust_event_count() -> usize {
	System::events()
		.iter()
		.filter_map(|record| match &record.event {
			RuntimeEvent::MidnightSystem(
				pallet_midnight_system::Event::SystemTransactionApplied(applied),
			) => Some(extract_events(&applied.serialized_system_transaction).len()),
			_ => None,
		})
		.sum()
}

fn observations_deferred() -> bool {
	any_event(|e| matches!(e, RuntimeEvent::CNightObservation(Event::ObservationsDeferred)))
}

#[test]
fn observation_cost_model_prices_singleton_cnight_generates_dust_updates() {
	new_test_ext().execute_with(|| {
		init_ledger_state();

		let model = CNightObservation::observation_cost_model()
			.expect("the zero dust key must be a valid owner for pricing");
		println!("cost model: {model:?}");

		let full_gas = max_block_ref_time();
		assert_eq!(model.full_gas, full_gas);
		assert_eq!(model.budget_gas, full_gas / 2, "default budget is 50 % of the block");
		let full_bytes =
			*<<Test as frame_system::Config>::BlockLength as frame_support::traits::Get<
				frame_system::limits::BlockLength,
			>>::get()
			.max
			.get(DispatchClass::Mandatory);
		assert_eq!(model.budget_bytes, full_bytes / 2);
		assert!(model.create_gas > 0 && model.destroy_gas > 0);
		assert!(model.create_gas >= model.destroy_gas);
		assert!(model.utxo_gas > 0, "every UTXO costs its pallet weight");
		let (mut utxos, owner) = registered_creates(2);
		utxos.push(ObservedUtxo {
			header: test_header(3, 0, 0, None),
			data: ObservedUtxoData::AssetSpend(SpendData {
				value: 100,
				owner,
				utxo_tx_hash: tx_hash(2, 0),
				utxo_tx_index: 0,
				spending_tx_hash: tx_hash(3, 0),
			}),
		});
		let weight =
			|utxos: &[ObservedUtxo]| CNightObservation::process_tokens_weight(utxos).ref_time();
		assert_eq!(
			weight(&utxos) - weight(&[]),
			4 * model.utxo_gas + 2 * model.create_gas + model.destroy_gas,
			"process_tokens weight prices each UTXO by kind"
		);

		ObservationBudgetPercent::<Test>::put(100);
		assert_eq!(CNightObservation::observation_cost_model().unwrap().budget_gas, full_gas);
	});
}

/// The linear estimate is tight against the ledger: the most creates the model
/// says fit a whole block apply, and one more is refused. The refusal must not
/// fail the inherent: the batch rolls back whole and the cursor stays put.
#[test]
fn batch_over_the_block_limit_is_deferred_not_fatal() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let model = CNightObservation::observation_cost_model().unwrap();
		let fits = (model.full_gas / model.create_gas) as u32;
		let cursor_before = NextCardanoCursor::<Test>::get().position;

		let (utxos, owner) = registered_creates(fits + 1);
		dispatch_observations(utxos, test_position(3, 0));

		assert!(observations_deferred());
		assert_eq!(applied_dust_event_count(), 0);
		assert_eq!(NextCardanoCursor::<Test>::get().position, cursor_before);
		assert!(
			!CNightObservation::is_registered(&owner),
			"the registration in the deferred batch must roll back with it"
		);
	});
}

#[test]
fn batch_at_the_block_limit_applies() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let model = CNightObservation::observation_cost_model().unwrap();
		let fits = (model.full_gas / model.create_gas) as u32;

		let (utxos, owner) = registered_creates(fits);
		dispatch_observations(utxos, test_position(3, 0));

		assert!(!observations_deferred());
		assert_eq!(applied_dust_event_count(), fits as usize);
		assert_eq!(NextCardanoCursor::<Test>::get().position, test_position(3, 0));
		assert!(CNightObservation::is_registered(&owner));
	});
}

/// A spend whose Destroy event cannot be built must not consume the owner and
/// move the cursor on: the ledger would never hear of the spend. The batch
/// rolls back whole instead.
#[test]
fn spend_whose_dust_event_cannot_be_built_is_deferred_not_dropped() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (hash, index) = (tx_hash(2, 0), 0u16);
		let nonce = BlakeTwo256::hash(
			&[b"asset_create".as_slice(), &hash.0[..], &index.to_be_bytes()[..]].concat(),
		);
		// `handle_create` stores only keys that built an event, so plant one that does not.
		let undecodable = DustPublicKeyBytes(BoundedVec::try_from(vec![0xFF; 32]).unwrap());
		UtxoOwners::<Test>::insert(nonce, undecodable.clone());
		let cursor_before = NextCardanoCursor::<Test>::get().position;

		let spend = ObservedUtxo {
			header: test_header(3, 0, 0, None),
			data: ObservedUtxoData::AssetSpend(SpendData {
				value: 100,
				owner: cardano_reward_address(b"cardano1"),
				utxo_tx_hash: hash,
				utxo_tx_index: index,
				spending_tx_hash: tx_hash(3, 0),
			}),
		};
		dispatch_observations(vec![spend], test_position(4, 0));

		assert!(observations_deferred());
		assert_eq!(UtxoOwners::<Test>::get(nonce), Some(undecodable));
		assert_eq!(NextCardanoCursor::<Test>::get().position, cursor_before);
	});
}

/// Creates for `owner` at outputs `indices` of the one Cardano transaction at (2, 0).
fn creates_in_one_tx(
	owner: CardanoRewardAddressBytes,
	indices: core::ops::Range<u16>,
) -> Vec<ObservedUtxo> {
	indices
		.map(|index| ObservedUtxo {
			header: test_header(2, 0, index, None),
			data: ObservedUtxoData::AssetCreate(CreateData {
				value: 100,
				owner,
				utxo_tx_hash: tx_hash(2, 0),
				utxo_tx_index: index,
			}),
		})
		.collect()
}

fn cmst_utxo_offsets() -> Vec<u32> {
	System::events()
		.iter()
		.filter_map(|record| match &record.event {
			RuntimeEvent::CNightObservation(Event::SystemTransactionApplied(applied)) => {
				Some(applied.header.utxo_offset)
			},
			_ => None,
		})
		.collect()
}

#[test]
fn utxo_offset_tracks_a_batch_ending_inside_a_transaction() {
	new_test_ext().execute_with(|| {
		init_ledger_state();
		let (owner, dust_public_key) = test_wallet_pairing();
		let registration = ObservedUtxo {
			header: test_header(1, 0, 0, None),
			data: ObservedUtxoData::Registration(RegistrationData {
				cardano_reward_address: owner,
				dust_public_key,
			}),
		};

		let first = [vec![registration], creates_in_one_tx(owner, 0..3)].concat();
		dispatch_observations(first, test_position(2, 0));
		assert_eq!(NextCardanoCursor::<Test>::get().utxo_offset, 3);
		assert_eq!(cmst_utxo_offsets(), vec![3]);

		advance_block_and_reset_events();
		dispatch_observations(creates_in_one_tx(owner, 3..5), test_position(2, 0));
		assert_eq!(
			NextCardanoCursor::<Test>::get().utxo_offset,
			5,
			"offsets accumulate in one transaction"
		);
		assert_eq!(cmst_utxo_offsets(), vec![5]);

		advance_block_and_reset_events();
		let model = CNightObservation::observation_cost_model().unwrap();
		let over = (model.full_gas / model.create_gas) as u16 + 1;
		dispatch_observations(creates_in_one_tx(owner, 5..5 + over), test_position(2, 0));
		assert!(observations_deferred());
		assert_eq!(
			NextCardanoCursor::<Test>::get().utxo_offset,
			5,
			"a deferred batch leaves the offset"
		);

		advance_block_and_reset_events();
		dispatch_observations(creates_in_one_tx(owner, 5..6), test_position(3, 0));
		assert_eq!(NextCardanoCursor::<Test>::get().position, test_position(3, 0));
		assert_eq!(
			NextCardanoCursor::<Test>::get().utxo_offset,
			0,
			"past the transaction it resets"
		);
		assert_eq!(cmst_utxo_offsets(), vec![0]);
	});
}

#[test]
fn next_cardano_position_migrates_into_the_cursor() {
	new_test_ext().execute_with(|| {
		use migrations::cursor::{MigrateToNextCardanoCursor, NextCardanoPosition};
		NextCardanoCursor::<Test>::kill();
		NextCardanoPosition::<Test>::put(test_position(7, 2));

		MigrateToNextCardanoCursor::<Test>::on_runtime_upgrade();
		assert!(!NextCardanoPosition::<Test>::exists());
		assert_eq!(
			NextCardanoCursor::<Test>::get(),
			CardanoCursor { position: test_position(7, 2), utxo_offset: 0 }
		);

		let cursor = CardanoCursor { position: test_position(8, 0), utxo_offset: 3 };
		NextCardanoCursor::<Test>::put(cursor.clone());
		MigrateToNextCardanoCursor::<Test>::on_runtime_upgrade();
		assert_eq!(NextCardanoCursor::<Test>::get(), cursor, "a second run leaves the cursor");
	});
}
