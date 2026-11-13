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

//! Decoding the datum of an output at the candidates validator address.
//!
//! The wire format is:
//!
//! ```text
//! Constr 0 [ Bytes 32                    -- cold_pub_key
//!          , Bytes 64                    -- pool_signature
//!          , Bytes 33                    -- cross_chain_pub_key
//!          , Bytes 65                    -- cross_chain_signature
//!          , Int                         -- is_active: 0 is inactive
//!          , List [ Constr 0 [ Bytes 4, Bytes, Bytes ] ]  -- (id, key, proof)
//!          ]
//! ```
//!
//! `is_active` is an integer rather than a Plutus `Bool`, and only zero means
//! inactive. Nothing else about the field can be wrong, so a value nobody
//! anticipated cannot halt registration processing — it registers a pool,
//! which is the reading an operator who set the field intended.
//!
//! Decoding is where the untrusted side of the boundary ends, so it is total:
//! every shape that is not the one above comes back as an error, and nothing
//! here can panic. A datum that was minted a Registration Token and still does
//! not decode means the minting policy let through something this node does not
//! understand, which halts registration processing (the cursor stops) until a
//! node that understands it ships. That is why decoding must not be lossy or
//! lenient either: it checks lengths, not just shapes.
//!
//! Keys are *not* check is whether they are canonically
//! ordered, or whether the signatures verify. Those decide a registration's
//! *validity*, which is the runtime's call and is recorded against the pool;
//! refusing to decode them here would stall every later registration behind one
//! operator's bad key list.

use cardano_serialization_lib::{PlutusData, PlutusList};
use midnight_primitives_candidate_registrations::{
	CROSS_CHAIN_PUBLIC_KEY_LEN, CROSS_CHAIN_SIGNATURE_LEN, CandidateKey, CandidateKeys,
	CrossChainPublicKeyBytes, CrossChainSignatureBytes, MAX_KEY_LENGTH, MAX_KEY_PROOF_LENGTH,
	MAX_KEYS_PER_REGISTRATION, POOL_SIGNATURE_LEN, PoolSignatureBytes, RegistrationDatum,
	RegistrationStatus,
};
use sidechain_domain::StakePoolPublicKey;

/// Number of fields a registration datum's constructor carries.
const DATUM_FIELDS: usize = 6;
/// Number of fields one `(id, key, proof)` triple carries.
const KEY_FIELDS: usize = 3;
/// Length of a `KeyTypeId`, e.g. `*b"gran"`.
const KEY_TYPE_ID_LEN: usize = 4;

/// Why an output at the candidates validator address is not a registration this
/// node understands.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegistrationDatumDecodeError {
	/// The datum is not a constructor at all.
	#[error("registration datum is not a constructor")]
	NotAConstructor,
	/// The datum is a constructor, but not the registration one.
	#[error("registration datum has constructor alternative {0}, expected 0")]
	WrongConstructor(u64),
	/// The registration constructor carries the wrong number of fields.
	#[error("registration datum has {found} fields, expected {DATUM_FIELDS}")]
	WrongFieldCount {
		/// How many fields the datum actually carried.
		found: usize,
	},
	/// The `is_active` field is not an integer.
	#[error("registration is_active field is not an integer")]
	StatusNotAnInteger,
	/// A field that has to be a byte string is something else.
	#[error("registration field `{field}` is not a byte string")]
	NotBytes {
		/// Name of the offending field.
		field: &'static str,
	},
	/// A byte string field is the wrong length.
	#[error("registration field `{field}` is {found} bytes, expected {expected}")]
	WrongLength {
		/// Name of the offending field.
		field: &'static str,
		/// How long the field has to be.
		expected: usize,
		/// How long it was.
		found: usize,
	},
	/// A byte string field is longer than the decoder admits.
	#[error("registration field `{field}` is {found} bytes, at most {max} admitted")]
	TooLong {
		/// Name of the offending field.
		field: &'static str,
		/// Longest value admitted.
		max: usize,
		/// How long it was.
		found: usize,
	},
	/// The keys field is not a list.
	#[error("registration keys field is not a list")]
	KeysNotAList,
	/// The keys list is longer than the decoder admits.
	#[error("registration carries {found} keys, at most {MAX_KEYS_PER_REGISTRATION} admitted")]
	TooManyKeys {
		/// How many keys the datum carried.
		found: usize,
	},
	/// An entry of the keys list is not an `(id, key, proof)` triple.
	#[error("registration key {index} is not a constructor with {KEY_FIELDS} fields")]
	BadKeyEntry {
		/// Position of the offending entry in the keys list.
		index: usize,
	},
}

/// Decodes the datum of an output at the candidates validator address.
pub fn decode_registration_datum(
	datum: &PlutusData,
) -> Result<RegistrationDatum, RegistrationDatumDecodeError> {
	use RegistrationDatumDecodeError::*;

	let constr = datum.as_constr_plutus_data().ok_or(NotAConstructor)?;
	let alternative = u64::from(constr.alternative());
	if alternative != 0 {
		return Err(WrongConstructor(alternative));
	}

	let fields = to_vec(&constr.data());
	if fields.len() != DATUM_FIELDS {
		return Err(WrongFieldCount { found: fields.len() });
	}

	Ok(RegistrationDatum {
		cold_pub_key: StakePoolPublicKey(fixed_bytes(&fields[0], "cold_pub_key")?),
		pool_signature: PoolSignatureBytes(fixed_bytes::<POOL_SIGNATURE_LEN>(
			&fields[1],
			"pool_signature",
		)?),
		cross_chain_pub_key: CrossChainPublicKeyBytes(fixed_bytes::<CROSS_CHAIN_PUBLIC_KEY_LEN>(
			&fields[2],
			"cross_chain_pub_key",
		)?),
		cross_chain_signature: CrossChainSignatureBytes(fixed_bytes::<CROSS_CHAIN_SIGNATURE_LEN>(
			&fields[3],
			"cross_chain_signature",
		)?),
		status: decode_status(&fields[4])?,
		keys: decode_keys(&fields[5])?,
	})
}

/// `PlutusList::get` panics out of range, so every list is read as a `Vec` first.
fn to_vec(list: &PlutusList) -> Vec<PlutusData> {
	list.into_iter().cloned().collect()
}

fn decode_status(field: &PlutusData) -> Result<RegistrationStatus, RegistrationDatumDecodeError> {
	let is_active = field.as_integer().ok_or(RegistrationDatumDecodeError::StatusNotAnInteger)?;
	Ok(if is_active.is_zero() { RegistrationStatus::Inactive } else { RegistrationStatus::Active })
}

fn fixed_bytes<const N: usize>(
	field: &PlutusData,
	name: &'static str,
) -> Result<[u8; N], RegistrationDatumDecodeError> {
	let bytes = field.as_bytes().ok_or(RegistrationDatumDecodeError::NotBytes { field: name })?;
	let found = bytes.len();
	<[u8; N]>::try_from(bytes).map_err(|_| RegistrationDatumDecodeError::WrongLength {
		field: name,
		expected: N,
		found,
	})
}

fn bounded_bytes<T: TryFrom<Vec<u8>>>(
	field: &PlutusData,
	name: &'static str,
	max: usize,
) -> Result<T, RegistrationDatumDecodeError> {
	let bytes = field.as_bytes().ok_or(RegistrationDatumDecodeError::NotBytes { field: name })?;
	let found = bytes.len();
	T::try_from(bytes).map_err(|_| RegistrationDatumDecodeError::TooLong {
		field: name,
		max,
		found,
	})
}

fn decode_keys(field: &PlutusData) -> Result<CandidateKeys, RegistrationDatumDecodeError> {
	let entries = to_vec(&field.as_list().ok_or(RegistrationDatumDecodeError::KeysNotAList)?);
	let found = entries.len();
	if found > MAX_KEYS_PER_REGISTRATION as usize {
		return Err(RegistrationDatumDecodeError::TooManyKeys { found });
	}

	let keys = entries
		.iter()
		.enumerate()
		.map(|(index, entry)| decode_key(entry, index))
		.collect::<Result<Vec<_>, _>>()?;

	// The length was checked above, so the bound cannot be exceeded here.
	CandidateKeys::try_from(keys).map_err(|_| RegistrationDatumDecodeError::TooManyKeys { found })
}

fn decode_key(
	entry: &PlutusData,
	index: usize,
) -> Result<CandidateKey, RegistrationDatumDecodeError> {
	let bad_entry = || RegistrationDatumDecodeError::BadKeyEntry { index };
	let constr = entry.as_constr_plutus_data().ok_or_else(bad_entry)?;
	if u64::from(constr.alternative()) != 0 {
		return Err(bad_entry());
	}
	let fields = to_vec(&constr.data());
	if fields.len() != KEY_FIELDS {
		return Err(bad_entry());
	}

	Ok(CandidateKey {
		id: fixed_bytes::<KEY_TYPE_ID_LEN>(&fields[0], "key id")?,
		bytes: bounded_bytes(&fields[1], "key bytes", MAX_KEY_LENGTH as usize)?,
		proof: bounded_bytes(&fields[2], "key proof", MAX_KEY_PROOF_LENGTH as usize)?,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use cardano_serialization_lib::{BigInt, BigNum, ConstrPlutusData};
	use midnight_primitives_candidate_registrations::KeyTypeIdBytes;

	/// Builds the datum a well-formed registration deposit carries. Decoding is
	/// the only direction this crate needs, so the encoder exists to state the
	/// wire format once, for tests to decode back.
	fn encode(datum: &RegistrationDatum) -> PlutusData {
		let mut keys = PlutusList::new();
		for key in datum.keys.iter() {
			keys.add(&constr(
				0,
				&[
					PlutusData::new_bytes(key.id.to_vec()),
					PlutusData::new_bytes(key.bytes.to_vec()),
					PlutusData::new_bytes(key.proof.to_vec()),
				],
			));
		}

		let is_active = match datum.status {
			RegistrationStatus::Active => 1,
			RegistrationStatus::Inactive => 0,
		};

		constr(
			0,
			&[
				PlutusData::new_bytes(datum.cold_pub_key.0.to_vec()),
				PlutusData::new_bytes(datum.pool_signature.0.to_vec()),
				PlutusData::new_bytes(datum.cross_chain_pub_key.0.to_vec()),
				PlutusData::new_bytes(datum.cross_chain_signature.0.to_vec()),
				integer(is_active),
				PlutusData::new_list(&keys),
			],
		)
	}

	fn integer(value: u64) -> PlutusData {
		PlutusData::new_integer(&BigInt::from_str(&value.to_string()).unwrap())
	}

	fn constr(alternative: u64, fields: &[PlutusData]) -> PlutusData {
		let mut list = PlutusList::new();
		for field in fields {
			list.add(field);
		}
		PlutusData::new_constr_plutus_data(&ConstrPlutusData::new(
			&BigNum::from(alternative),
			&list,
		))
	}

	fn key(id: KeyTypeIdBytes, byte: u8) -> CandidateKey {
		CandidateKey {
			id,
			bytes: vec![byte; 32].try_into().unwrap(),
			proof: vec![byte; 64].try_into().unwrap(),
		}
	}

	fn registration(status: RegistrationStatus, keys: Vec<CandidateKey>) -> RegistrationDatum {
		RegistrationDatum {
			cold_pub_key: StakePoolPublicKey([1; 32]),
			pool_signature: PoolSignatureBytes([2; POOL_SIGNATURE_LEN]),
			cross_chain_pub_key: CrossChainPublicKeyBytes([3; CROSS_CHAIN_PUBLIC_KEY_LEN]),
			cross_chain_signature: CrossChainSignatureBytes([4; CROSS_CHAIN_SIGNATURE_LEN]),
			status,
			keys: keys.try_into().unwrap(),
		}
	}

	/// Replaces one field of an otherwise well-formed registration datum.
	fn with_field(index: usize, field: PlutusData) -> PlutusData {
		let encoded = encode(&registration(RegistrationStatus::Active, vec![key(*b"gran", 7)]));
		let mut fields = to_vec(&encoded.as_constr_plutus_data().unwrap().data());
		fields[index] = field;
		constr(0, &fields)
	}

	#[test]
	fn decodes_an_active_registration() {
		let datum = registration(
			RegistrationStatus::Active,
			vec![key(*b"aura", 7), key(*b"gran", 8), key(*b"beef", 9)],
		);
		assert_eq!(decode_registration_datum(&encode(&datum)), Ok(datum));
	}

	#[test]
	fn decodes_an_inactive_registration() {
		// An inactivation need not resemble the registration it replaces, down
		// to carrying no keys at all.
		let datum = registration(RegistrationStatus::Inactive, vec![]);
		assert_eq!(decode_registration_datum(&encode(&datum)), Ok(datum));
	}

	#[test]
	fn decodes_keys_the_runtime_will_refuse() {
		// Out of order, and a duplicate id. Both make the registration invalid,
		// which is the runtime's verdict to record against the pool — decoding
		// must not turn it into a stall that holds up every later deposit.
		let datum = registration(
			RegistrationStatus::Active,
			vec![key(*b"gran", 1), key(*b"aura", 2), key(*b"aura", 3)],
		);
		assert_eq!(decode_registration_datum(&encode(&datum)), Ok(datum));
	}

	#[test]
	fn rejects_a_datum_that_is_not_a_constructor() {
		assert_eq!(
			decode_registration_datum(&PlutusData::new_bytes(vec![0; 32])),
			Err(RegistrationDatumDecodeError::NotAConstructor)
		);
	}

	#[test]
	fn rejects_another_constructor() {
		assert_eq!(
			decode_registration_datum(&constr(1, &[])),
			Err(RegistrationDatumDecodeError::WrongConstructor(1))
		);
	}

	#[test]
	fn rejects_a_truncated_datum() {
		assert_eq!(
			decode_registration_datum(&constr(0, &[PlutusData::new_bytes(vec![0; 32])])),
			Err(RegistrationDatumDecodeError::WrongFieldCount { found: 1 })
		);
	}

	#[test]
	fn only_zero_is_inactive() {
		// The field cannot carry a value that halts processing: anything that
		// is not zero registers the pool, which is what an operator who set
		// the field meant by it.
		for (is_active, expected) in [
			(0, RegistrationStatus::Inactive),
			(1, RegistrationStatus::Active),
			(7, RegistrationStatus::Active),
		] {
			let decoded = decode_registration_datum(&with_field(4, integer(is_active))).unwrap();
			assert_eq!(decoded.status, expected, "is_active = {is_active}");
		}
	}

	#[test]
	fn rejects_a_status_that_is_not_an_integer() {
		assert_eq!(
			decode_registration_datum(&with_field(4, PlutusData::new_bytes(vec![1]))),
			Err(RegistrationDatumDecodeError::StatusNotAnInteger)
		);
	}

	#[test]
	fn rejects_a_field_that_is_not_bytes() {
		assert_eq!(
			decode_registration_datum(&with_field(0, constr(0, &[]))),
			Err(RegistrationDatumDecodeError::NotBytes { field: "cold_pub_key" })
		);
	}

	#[test]
	fn rejects_keys_that_are_not_a_list() {
		assert_eq!(
			decode_registration_datum(&with_field(5, PlutusData::new_bytes(vec![0; 4]))),
			Err(RegistrationDatumDecodeError::KeysNotAList)
		);
	}

	#[test]
	fn rejects_a_fixed_width_field_of_the_wrong_length() {
		// Every fixed-width field is checked, not just shaped: a key one byte
		// short is a different key, and signatures are verified against what
		// was posted.
		for (index, field, expected) in [
			(0, "cold_pub_key", 32),
			(1, "pool_signature", POOL_SIGNATURE_LEN),
			(2, "cross_chain_pub_key", CROSS_CHAIN_PUBLIC_KEY_LEN),
			(3, "cross_chain_signature", CROSS_CHAIN_SIGNATURE_LEN),
		] {
			let short = PlutusData::new_bytes(vec![0; expected - 1]);
			assert_eq!(
				decode_registration_datum(&with_field(index, short)),
				Err(RegistrationDatumDecodeError::WrongLength {
					field,
					expected,
					found: expected - 1
				})
			);
		}
	}

	#[test]
	fn rejects_a_key_longer_than_the_bound() {
		let oversized = constr(
			0,
			&[
				PlutusData::new_bytes(b"gran".to_vec()),
				PlutusData::new_bytes(vec![0; MAX_KEY_LENGTH as usize + 1]),
				PlutusData::new_bytes(vec![0; 64]),
			],
		);
		let mut keys = PlutusList::new();
		keys.add(&oversized);

		assert_eq!(
			decode_registration_datum(&with_field(5, PlutusData::new_list(&keys))),
			Err(RegistrationDatumDecodeError::TooLong {
				field: "key bytes",
				max: MAX_KEY_LENGTH as usize,
				found: MAX_KEY_LENGTH as usize + 1,
			})
		);
	}

	#[test]
	fn rejects_more_keys_than_the_bound() {
		let found = MAX_KEYS_PER_REGISTRATION as usize + 1;
		let mut keys = PlutusList::new();
		for _ in 0..found {
			keys.add(&constr(
				0,
				&[
					PlutusData::new_bytes(b"gran".to_vec()),
					PlutusData::new_bytes(vec![0; 32]),
					PlutusData::new_bytes(vec![0; 64]),
				],
			));
		}

		assert_eq!(
			decode_registration_datum(&with_field(5, PlutusData::new_list(&keys))),
			Err(RegistrationDatumDecodeError::TooManyKeys { found })
		);
	}

	#[test]
	fn rejects_a_key_that_is_not_a_triple() {
		let mut keys = PlutusList::new();
		keys.add(&PlutusData::new_bytes(vec![0; 32]));
		keys.add(&constr(0, &[PlutusData::new_bytes(b"gran".to_vec())]));

		assert_eq!(
			decode_registration_datum(&with_field(5, PlutusData::new_list(&keys))),
			Err(RegistrationDatumDecodeError::BadKeyEntry { index: 0 })
		);
	}
}
