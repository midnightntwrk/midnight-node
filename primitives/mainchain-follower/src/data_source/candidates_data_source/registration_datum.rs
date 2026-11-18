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

//! Decoding the NIGHT registration set's on-chain data.
//!
//! The shapes are those of `lib/registration/types.ak` in
//! midnight-reserve-contracts. A node's datum:
//!
//! ```text
//! Constr 0 [ next_crch, next_pool ]                         -- Head
//! Constr 1 [ crch, next_crch ]                              -- Reserved
//! Constr 2 [ active: Bool, crch, next_crch, pool_id, next_pool, owner,
//!            crch_signature, keys: Map, signatures: Map,
//!            reward_address, fixed_cost, attributes: Map ]  -- Registration
//! ```
//!
//! and the redeemer of the validator's own withdrawal, which every transaction
//! at the set carries, `Constr n []` for the `n`-th [`RegistrationAction`].
//!
//! What the validator guarantees is decoded strictly, and a mismatch is an
//! error: it means this node and the contract disagree, and registration
//! processing stops until that is fixed. That covers the node's constructor,
//! `active` and a 28-byte `pool_id` on an active node.
//!
//! What the validator does *not* check — `keys`, `signatures`, and (but for
//! their lengths) `crch` and `crch_signature` — is the registrant's to get
//! right. A node whose such fields Midnight cannot read is decoded as
//! [`ActiveNode::registration`] `= None`, which registers the pool as invalid.
//! Stopping on it instead would let any one registrant stall registration
//! processing for everyone.
//!
//! The list links, `owner`, `reward_address`, `fixed_cost` and `attributes` are
//! Cardano's bookkeeping and are not read.

use cardano_serialization_lib::{PlutusData, PlutusList, PlutusMap};
use midnight_primitives_candidate_registrations::{
	CROSS_CHAIN_PUBLIC_KEY_LEN, CROSS_CHAIN_SIGNATURE_LEN, CandidateKey, CandidateKeys,
	CrossChainPublicKeyBytes, CrossChainSignatureBytes, KeyTypeIdBytes, MAX_KEY_LENGTH,
	MAX_KEY_PROOF_LENGTH, MAX_KEYS_PER_REGISTRATION, REWARD_ADDRESS_LEN, RegistrationDatum,
	RewardAddressBytes,
};
use sidechain_domain::MainchainKeyHash;

/// Fields of the `Registration` constructor.
const REGISTRATION_FIELDS: usize = 12;
/// Length of a pool id: blake2b-224 of the pool's cold key.
const POOL_ID_LEN: usize = 28;

/// The withdrawal redeemer: which of its transaction shapes the validator
/// checked the transaction against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationAction {
	/// Creates the Head and the Reserved nodes. No registration.
	Init,
	/// Registers a pool; output 0 is its node, then two anchors.
	CreateTwoAnchors,
	/// Registers a pool; output 0 is its node, then one anchor.
	CreateOneAnchor,
	/// Updates a pool's registration; output 0 is its node.
	Update,
	/// Deactivates a pool's registration; output 0 is its node, now inactive
	/// and stripped of everything but `crch`, then the pool anchor.
	Deactivate,
}

/// A node of the registration set, as far as Midnight reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
	/// The list heads.
	Head,
	/// A permissioned candidate's `crch`, reserved at initialization.
	Reserved,
	/// An active `Registration`.
	Active(Box<ActiveNode>),
	/// A deactivated `Registration`: only its `crch` is left.
	Inactive {
		/// The node's `crch`, as it appears on chain.
		crch: Vec<u8>,
	},
}

/// An active `Registration` node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveNode {
	/// The pool the node belongs to.
	pub pool_id: MainchainKeyHash,
	/// The node's `crch`, as it appears on chain.
	pub crch: Vec<u8>,
	/// What the runtime admits, or `None` when the registrant's fields are not
	/// in a shape Midnight reads.
	pub registration: Option<RegistrationDatum>,
}

/// Why on-chain data at the NIGHT registration set is not what the contract
/// guarantees.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegistrationDecodeError {
	/// The data is not a constructor.
	#[error("{what} is not a constructor")]
	NotAConstructor {
		/// What was being decoded.
		what: &'static str,
	},
	/// The constructor alternative is not one the type has.
	#[error("{what} has constructor alternative {found}")]
	UnknownConstructor {
		/// What was being decoded.
		what: &'static str,
		/// The alternative found.
		found: u64,
	},
	/// The constructor carries the wrong number of fields.
	#[error("{what} has {found} fields, expected {expected}")]
	WrongFieldCount {
		/// What was being decoded.
		what: &'static str,
		/// Fields the constructor must have.
		expected: usize,
		/// Fields it had.
		found: usize,
	},
	/// `active` is not a Plutus `Bool`.
	#[error("registration `active` is not a Bool")]
	NotABool,
	/// A field that has to be a byte string is something else.
	#[error("registration field `{field}` is not a byte string")]
	NotBytes {
		/// Name of the offending field.
		field: &'static str,
	},
	/// An active node's `pool_id` is not 28 bytes.
	#[error("registration pool_id is {found} bytes, expected {POOL_ID_LEN}")]
	WrongPoolIdLength {
		/// How long it was.
		found: usize,
	},
	/// An active node's `reward_address` is not 32 bytes.
	#[error("registration reward_address is {found} bytes, expected {REWARD_ADDRESS_LEN}")]
	WrongRewardAddressLength {
		/// How long it was.
		found: usize,
	},
	/// An active node's `fixed_cost` is not an integer.
	#[error("registration fixed_cost is not an integer")]
	FixedCostNotAnInteger,
	/// An active node's `fixed_cost` is negative.
	#[error("registration fixed_cost {0} is negative")]
	NegativeFixedCost(String),
}

/// Decodes the redeemer of the validator's withdrawal.
pub fn decode_action(data: &PlutusData) -> Result<RegistrationAction, RegistrationDecodeError> {
	let (alternative, fields) = constructor(data, "registration action")?;
	expect_fields("registration action", &fields, 0)?;
	Ok(match alternative {
		0 => RegistrationAction::Init,
		1 => RegistrationAction::CreateTwoAnchors,
		2 => RegistrationAction::CreateOneAnchor,
		3 => RegistrationAction::Update,
		4 => RegistrationAction::Deactivate,
		found => {
			return Err(RegistrationDecodeError::UnknownConstructor {
				what: "registration action",
				found,
			});
		},
	})
}

/// Decodes a node's datum.
pub fn decode_node(data: &PlutusData) -> Result<Node, RegistrationDecodeError> {
	let (alternative, fields) = constructor(data, "registration node")?;
	match alternative {
		0 => {
			expect_fields("Head node", &fields, 2)?;
			Ok(Node::Head)
		},
		1 => {
			expect_fields("Reserved node", &fields, 2)?;
			Ok(Node::Reserved)
		},
		2 => decode_registration(&fields),
		found => {
			Err(RegistrationDecodeError::UnknownConstructor { what: "registration node", found })
		},
	}
}

fn decode_registration(fields: &[PlutusData]) -> Result<Node, RegistrationDecodeError> {
	expect_fields("Registration node", fields, REGISTRATION_FIELDS)?;

	let crch = bytes(&fields[1], "crch")?;
	if !decode_bool(&fields[0])? {
		return Ok(Node::Inactive { crch });
	}

	let pool_id = bytes(&fields[3], "pool_id")?;
	let found = pool_id.len();
	let pool_id = MainchainKeyHash(
		pool_id
			.try_into()
			.map_err(|_| RegistrationDecodeError::WrongPoolIdLength { found })?,
	);

	let reward_address = bytes(&fields[9], "reward_address")?;
	let found = reward_address.len();
	let reward_address = RewardAddressBytes(
		reward_address
			.try_into()
			.map_err(|_| RegistrationDecodeError::WrongRewardAddressLength { found })?,
	);

	// The validator refuses a negative fixed cost, so one here is the
	// contract's to explain. It does not cap it: rule 9's 2^128 − 1 is the
	// MIP's, so one above it is the registrant's to get wrong.
	let fixed_cost = fields[10]
		.as_integer()
		.ok_or(RegistrationDecodeError::FixedCostNotAnInteger)?
		.to_str();
	if fixed_cost.starts_with('-') {
		return Err(RegistrationDecodeError::NegativeFixedCost(fixed_cost));
	}
	let fixed_cost = fixed_cost.parse::<u128>().ok();

	let registration =
		registrant_fields(&crch, &bytes(&fields[6], "crch_signature")?, &fields[7], &fields[8])
			.and_then(|(cross_chain_pub_key, cross_chain_signature, keys)| {
				Some(RegistrationDatum {
					pool_id,
					cross_chain_pub_key,
					cross_chain_signature,
					keys,
					reward_address,
					fixed_cost: fixed_cost?,
				})
			});

	Ok(Node::Active(Box::new(ActiveNode { pool_id, crch, registration })))
}

/// The fields the validator leaves to the registrant, or `None` when they are
/// not in a shape Midnight reads.
fn registrant_fields(
	crch: &[u8],
	crch_signature: &[u8],
	keys: &PlutusData,
	signatures: &PlutusData,
) -> Option<(CrossChainPublicKeyBytes, CrossChainSignatureBytes, CandidateKeys)> {
	let cross_chain_pub_key: [u8; CROSS_CHAIN_PUBLIC_KEY_LEN] = crch.try_into().ok()?;
	let cross_chain_signature: [u8; CROSS_CHAIN_SIGNATURE_LEN] = crch_signature.try_into().ok()?;

	Some((
		CrossChainPublicKeyBytes(cross_chain_pub_key),
		CrossChainSignatureBytes(cross_chain_signature),
		candidate_keys(&keys.as_map()?, &signatures.as_map()?)?,
	))
}

/// Joins `keys` and `signatures` by key type id, in the order of `keys`.
///
/// A key without a signature gets an empty proof, and a duplicated id in
/// `keys` yields one entry per value: both are the runtime's to refuse, with a
/// reason the operator can read back, rather than this decoder's.
///
/// A repeated id in `signatures` makes the node malformed (MIP rule 20,
/// Registration validity), whether or not `keys` names that id: a key with two
/// signatures has no one proof to carry.
fn candidate_keys(keys: &PlutusMap, signatures: &PlutusMap) -> Option<CandidateKeys> {
	let signature_ids = plutus_list(&signatures.keys());
	if signature_ids
		.iter()
		.any(|id| signatures.get(id).is_none_or(|values| values.len() != 1))
	{
		return None;
	}

	let mut candidate_keys = Vec::new();
	for id_data in plutus_list(&keys.keys()) {
		let id: KeyTypeIdBytes = id_data.as_bytes()?.try_into().ok()?;
		let proof = match signatures.get(&id_data) {
			Some(values) => values.get(0)?.as_bytes()?,
			None => Vec::new(),
		};
		let values = keys.get(&id_data)?;
		for index in 0..values.len() {
			candidate_keys.push(CandidateKey {
				id,
				bytes: bounded(values.get(index)?.as_bytes()?, MAX_KEY_LENGTH)?,
				proof: bounded(proof.clone(), MAX_KEY_PROOF_LENGTH)?,
			});
			if candidate_keys.len() > MAX_KEYS_PER_REGISTRATION as usize {
				return None;
			}
		}
	}
	candidate_keys.try_into().ok()
}

fn bounded<T: TryFrom<Vec<u8>>>(bytes: Vec<u8>, max: u32) -> Option<T> {
	if bytes.len() > max as usize {
		return None;
	}
	bytes.try_into().ok()
}

fn decode_bool(data: &PlutusData) -> Result<bool, RegistrationDecodeError> {
	let constr = data.as_constr_plutus_data().ok_or(RegistrationDecodeError::NotABool)?;
	if constr.data().len() != 0 {
		return Err(RegistrationDecodeError::NotABool);
	}
	match u64::from(constr.alternative()) {
		0 => Ok(false),
		1 => Ok(true),
		_ => Err(RegistrationDecodeError::NotABool),
	}
}

fn constructor(
	data: &PlutusData,
	what: &'static str,
) -> Result<(u64, Vec<PlutusData>), RegistrationDecodeError> {
	let constr = data
		.as_constr_plutus_data()
		.ok_or(RegistrationDecodeError::NotAConstructor { what })?;
	Ok((u64::from(constr.alternative()), plutus_list(&constr.data())))
}

fn expect_fields(
	what: &'static str,
	fields: &[PlutusData],
	expected: usize,
) -> Result<(), RegistrationDecodeError> {
	if fields.len() == expected {
		Ok(())
	} else {
		Err(RegistrationDecodeError::WrongFieldCount { what, expected, found: fields.len() })
	}
}

fn bytes(data: &PlutusData, field: &'static str) -> Result<Vec<u8>, RegistrationDecodeError> {
	data.as_bytes().ok_or(RegistrationDecodeError::NotBytes { field })
}

/// `PlutusList::get` panics out of range, so every list is read as a `Vec` first.
fn plutus_list(list: &PlutusList) -> Vec<PlutusData> {
	list.into_iter().cloned().collect()
}

/// Encoders for the shapes above, for tests across this data source. Decoding
/// is the only direction production needs; these state the wire format once.
#[cfg(test)]
pub(crate) mod encode {
	use super::*;
	use cardano_serialization_lib::{BigInt, BigNum, ConstrPlutusData, PlutusMapValues};

	pub(crate) fn constr(alternative: u64, fields: &[PlutusData]) -> PlutusData {
		let mut list = PlutusList::new();
		for field in fields {
			list.add(field);
		}
		PlutusData::new_constr_plutus_data(&ConstrPlutusData::new(
			&BigNum::from(alternative),
			&list,
		))
	}

	pub(crate) fn byte_string(bytes: &[u8]) -> PlutusData {
		PlutusData::new_bytes(bytes.to_vec())
	}

	pub(crate) fn map(entries: &[(&[u8], &[u8])]) -> PlutusData {
		let mut map = PlutusMap::new();
		for (key, value) in entries {
			let key = byte_string(key);
			let mut values = map.get(&key).unwrap_or_else(PlutusMapValues::new);
			values.add(&byte_string(value));
			map.insert(&key, &values);
		}
		PlutusData::new_map(&map)
	}

	pub(crate) fn action(action: RegistrationAction) -> PlutusData {
		constr(action as u64, &[])
	}

	/// The fields of a `Registration` node, so a test can replace one.
	pub(crate) fn registration_fields(datum: &RegistrationDatum) -> Vec<PlutusData> {
		let keys: Vec<(&[u8], &[u8])> =
			datum.keys.iter().map(|k| (&k.id[..], k.bytes.as_slice())).collect();
		let signatures: Vec<(&[u8], &[u8])> =
			datum.keys.iter().map(|k| (&k.id[..], k.proof.as_slice())).collect();
		vec![
			constr(1, &[]),
			byte_string(&datum.cross_chain_pub_key.0),
			byte_string(b""),
			byte_string(&datum.pool_id.0),
			byte_string(b""),
			constr(0, &[byte_string(&[0x0e; 28])]),
			byte_string(&datum.cross_chain_signature.0),
			map(&keys),
			map(&signatures),
			byte_string(&datum.reward_address.0),
			PlutusData::new_integer(&BigInt::from_str(&datum.fixed_cost.to_string()).unwrap()),
			map(&[]),
		]
	}

	/// An active `Registration` node carrying `datum`.
	pub(crate) fn active(datum: &RegistrationDatum) -> PlutusData {
		constr(2, &registration_fields(datum))
	}

	/// The node `Deactivate` leaves behind.
	pub(crate) fn inactive(crch: &[u8]) -> PlutusData {
		constr(
			2,
			&[
				constr(0, &[]),
				byte_string(crch),
				byte_string(b""),
				byte_string(b""),
				byte_string(b""),
				constr(0, &[byte_string(b"")]),
				byte_string(b""),
				map(&[]),
				map(&[]),
				byte_string(b""),
				PlutusData::new_integer(&BigInt::from_str("0").unwrap()),
				map(&[]),
			],
		)
	}

	pub(crate) fn head() -> PlutusData {
		constr(0, &[byte_string(b""), byte_string(b"")])
	}

	pub(crate) fn reserved(crch: &[u8]) -> PlutusData {
		constr(1, &[byte_string(crch), byte_string(b"")])
	}
}

#[cfg(test)]
mod tests {
	use super::encode::*;
	use super::*;

	fn key(id: KeyTypeIdBytes, byte: u8) -> CandidateKey {
		CandidateKey {
			id,
			bytes: vec![byte; 32].try_into().unwrap(),
			proof: vec![byte; 64].try_into().unwrap(),
		}
	}

	fn registration(keys: Vec<CandidateKey>) -> RegistrationDatum {
		RegistrationDatum {
			pool_id: MainchainKeyHash([1; 28]),
			cross_chain_pub_key: CrossChainPublicKeyBytes([3; CROSS_CHAIN_PUBLIC_KEY_LEN]),
			cross_chain_signature: CrossChainSignatureBytes([4; CROSS_CHAIN_SIGNATURE_LEN]),
			keys: keys.try_into().unwrap(),
			reward_address: RewardAddressBytes([0x0f; 32]),
			fixed_cost: 340_000_000,
		}
	}

	/// An active node for `registration(keys)` with one field replaced.
	fn with_field(index: usize, field: PlutusData) -> PlutusData {
		let mut fields = registration_fields(&registration(vec![key(*b"gran", 7)]));
		fields[index] = field;
		constr(2, &fields)
	}

	fn decoded_registration(data: &PlutusData) -> Option<RegistrationDatum> {
		match decode_node(data).unwrap() {
			Node::Active(node) => node.registration,
			other => panic!("not an active node: {other:?}"),
		}
	}

	#[test]
	fn decodes_an_active_registration() {
		let datum = registration(vec![key(*b"aura", 7), key(*b"gran", 8), key(*b"beef", 9)]);
		assert_eq!(
			decode_node(&active(&datum)),
			Ok(Node::Active(Box::new(ActiveNode {
				pool_id: datum.pool_id,
				crch: datum.cross_chain_pub_key.0.to_vec(),
				registration: Some(datum),
			})))
		);
	}

	#[test]
	fn decodes_the_node_deactivate_leaves() {
		assert_eq!(decode_node(&inactive(&[3; 33])), Ok(Node::Inactive { crch: vec![3; 33] }));
	}

	#[test]
	fn decodes_the_head_and_reserved_nodes() {
		assert_eq!(decode_node(&head()), Ok(Node::Head));
		assert_eq!(decode_node(&reserved(&[3; 33])), Ok(Node::Reserved));
	}

	#[test]
	fn decodes_every_action() {
		for action in [
			RegistrationAction::Init,
			RegistrationAction::CreateTwoAnchors,
			RegistrationAction::CreateOneAnchor,
			RegistrationAction::Update,
			RegistrationAction::Deactivate,
		] {
			assert_eq!(decode_action(&encode::action(action)), Ok(action));
		}
		assert_eq!(
			decode_action(&constr(5, &[])),
			Err(RegistrationDecodeError::UnknownConstructor {
				what: "registration action",
				found: 5
			})
		);
	}

	#[test]
	fn decodes_keys_the_runtime_will_refuse() {
		// Out of order, and a key without a signature. Both make the
		// registration invalid, which is the runtime's verdict to record
		// against the pool — decoding must not turn it into a stall.
		let mut fields = registration_fields(&registration(vec![]));
		fields[7] = map(&[(b"gran", &[1; 32]), (b"aura", &[2; 32])]);
		fields[8] = map(&[(b"gran", &[1; 64])]);

		let keys = decoded_registration(&constr(2, &fields)).unwrap().keys;
		assert_eq!(keys.iter().map(|k| k.id).collect::<Vec<_>>(), vec![*b"gran", *b"aura"]);
		assert!(keys[1].proof.is_empty());
	}

	#[test]
	fn unreadable_registrant_fields_make_a_registration_malformed_not_an_error() {
		// The validator checks none of these, so they are the registrant's to
		// get wrong, and getting them wrong must not stall anyone else.
		let malformed = [
			(1, byte_string(&[3; 32])),          // crch of the wrong length
			(6, byte_string(&[4; 65])),          // crch_signature of the wrong length
			(7, byte_string(b"not a map")),      // keys
			(8, constr(0, &[])),                 // signatures
			(7, map(&[(b"toolong", &[0; 32])])), // a key type id that is not 4 bytes
			(7, map(&[(b"gran", &[0; MAX_KEY_LENGTH as usize + 1])])),
		];
		for (index, field) in malformed {
			assert_eq!(decoded_registration(&with_field(index, field)), None, "field {index}");
		}
	}

	#[test]
	fn a_repeated_signature_id_is_malformed() {
		// MIP rule 20: `signatures` repeats no id — also one `keys` does not name.
		for signatures in [
			map(&[(b"gran", &[1; 64]), (b"gran", &[2; 64])]),
			map(&[(b"gran", &[1; 64]), (b"zzzz", &[2; 64]), (b"zzzz", &[3; 64])]),
		] {
			assert_eq!(decoded_registration(&with_field(8, signatures)), None);
		}
	}

	#[test]
	fn a_repeated_signature_id_survives_the_db_sync_json() {
		// db-sync stores the datum as JSON; its conversion back to Plutus data
		// must keep both entries for the check above to see them.
		let mut fields = registration_fields(&registration(vec![key(*b"gran", 7)]));
		fields[8] = map(&[(b"gran", &[7; 64]), (b"gran", &[8; 64])]);
		let json = cardano_serialization_lib::decode_plutus_datum_to_json_value(
			&constr(2, &fields),
			cardano_serialization_lib::PlutusDatumSchema::DetailedSchema,
		)
		.unwrap();
		let datum = cardano_serialization_lib::encode_json_value_to_plutus_datum(
			json,
			cardano_serialization_lib::PlutusDatumSchema::DetailedSchema,
		)
		.unwrap();

		assert_eq!(decoded_registration(&datum), None);
	}

	#[test]
	fn more_keys_than_the_bound_are_malformed() {
		let ids: Vec<[u8; 4]> = (0..=MAX_KEYS_PER_REGISTRATION).map(|i| i.to_be_bytes()).collect();
		let keys: Vec<(&[u8], &[u8])> = ids.iter().map(|id| (&id[..], &[0u8; 32][..])).collect();

		assert_eq!(decoded_registration(&with_field(7, map(&keys))), None);
	}

	fn integer(value: &str) -> PlutusData {
		PlutusData::new_integer(&cardano_serialization_lib::BigInt::from_str(value).unwrap())
	}

	#[test]
	fn decodes_the_pool_terms() {
		let mut datum = registration(vec![key(*b"gran", 7)]);
		datum.reward_address = RewardAddressBytes([0x2b; 32]);
		datum.fixed_cost = u128::MAX;
		assert_eq!(decoded_registration(&active(&datum)), Some(datum));
	}

	#[test]
	fn a_fixed_cost_above_u128_is_malformed() {
		// MIP rule 9 caps fixed_cost at 2^128 − 1, but the validator does not
		// check that cap, so a larger one is the registrant's to get wrong.
		let above = format!("{}0", u128::MAX); // ten times the cap
		assert_eq!(decoded_registration(&with_field(10, integer(&above))), None);
	}

	#[test]
	fn what_the_contract_guarantees_of_the_pool_terms_is_an_error() {
		// The validator checks the reward address's length and a non-negative
		// fixed cost (rule 9, Nodes).
		for (length, found) in [(31, 31), (33, 33)] {
			assert_eq!(
				decode_node(&with_field(9, byte_string(&vec![0; length]))),
				Err(RegistrationDecodeError::WrongRewardAddressLength { found })
			);
		}
		assert_eq!(
			decode_node(&with_field(10, integer("-1"))),
			Err(RegistrationDecodeError::NegativeFixedCost("-1".into()))
		);
		assert_eq!(
			decode_node(&with_field(10, byte_string(b"1"))),
			Err(RegistrationDecodeError::FixedCostNotAnInteger)
		);
	}

	#[test]
	fn what_the_contract_guarantees_is_an_error() {
		assert_eq!(
			decode_node(&byte_string(&[0; 32])),
			Err(RegistrationDecodeError::NotAConstructor { what: "registration node" })
		);
		assert_eq!(
			decode_node(&constr(3, &[])),
			Err(RegistrationDecodeError::UnknownConstructor {
				what: "registration node",
				found: 3
			})
		);
		assert_eq!(
			decode_node(&constr(2, &[byte_string(&[0; 32])])),
			Err(RegistrationDecodeError::WrongFieldCount {
				what: "Registration node",
				expected: REGISTRATION_FIELDS,
				found: 1
			})
		);
		assert_eq!(
			decode_node(&with_field(0, byte_string(&[1]))),
			Err(RegistrationDecodeError::NotABool)
		);
		assert_eq!(
			decode_node(&with_field(3, byte_string(&[1; 32]))),
			Err(RegistrationDecodeError::WrongPoolIdLength { found: 32 })
		);
	}
}
