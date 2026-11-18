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

//! The one message every signature and proof in a registration covers.

use alloc::vec::Vec;
use parity_scale_codec::Encode;
use sidechain_domain::MainchainKeyHash;

use crate::types::{KeyTypeIdBytes, RegistrationDatum};

/// The message the session keys' proofs of possession cover.
///
/// It binds each key to this node's pool and `crch` (rule 21, Signature), so a
/// proof from one node proves nothing for another. The pool's cold key does
/// not sign it: it signs the Cardano transaction, which the validator checks.
///
/// The message carries key *pairs*, not the `(key, proof)` triples of the
/// datum: `proof` is projected out. That is what keeps the construction
/// non-circular, because the message is fully determined before any proof
/// exists. Everything else in a triple is covered.
#[derive(Clone, Debug, PartialEq, Eq, Encode)]
pub struct RegistrationMessage {
	/// The pool's id: blake2b-224 of its cold verification key.
	pub pool_id: MainchainKeyHash,
	/// The registrant's compressed secp256k1 key.
	pub cross_chain_pub_key: Vec<u8>,
	/// The registered keys, ascending by id, with proofs dropped.
	pub keys: Vec<(KeyTypeIdBytes, Vec<u8>)>,
}

impl RegistrationMessage {
	/// Rebuilds the message a datum's signatures are supposed to cover.
	///
	/// `keys` is re-sorted here rather than taken as the datum ordered it, so a
	/// verifier never depends on the datum being well-formed. The canonical
	/// ordering check is a separate, earlier admission step: a datum that is
	/// out of order is rejected on its own merits, not by producing a message
	/// its signatures happen not to match.
	pub fn from_datum(datum: &RegistrationDatum) -> Self {
		let mut keys: Vec<(KeyTypeIdBytes, Vec<u8>)> =
			datum.keys.iter().map(|key| (key.id, key.bytes.to_vec())).collect();
		keys.sort_by_key(|(id, _)| *id);

		Self {
			pool_id: datum.pool_id,
			cross_chain_pub_key: datum.cross_chain_pub_key.0.to_vec(),
			keys,
		}
	}

	/// The bytes that are signed and proved over.
	pub fn to_signed_bytes(&self) -> Vec<u8> {
		self.encode()
	}

	/// Its projection without the keys, which `crch_signature` covers.
	pub fn cross_chain_key_message(&self) -> CrossChainKeyMessage {
		CrossChainKeyMessage {
			pool_id: self.pool_id,
			cross_chain_pub_key: self.cross_chain_pub_key.clone(),
		}
	}
}

/// The message `crch_signature` covers: [`RegistrationMessage`] without the
/// keys.
///
/// Rule 21, Signature, has `crch_signature` cover only fields the node never
/// changes, because an `Update` may change the keys but not `crch_signature`
/// (rule 10, Changes). A signature over the keys would stop verifying at the
/// first key rotation, and could never be renewed.
#[derive(Clone, Debug, PartialEq, Eq, Encode)]
pub struct CrossChainKeyMessage {
	/// The pool's id: blake2b-224 of its cold verification key.
	pub pool_id: MainchainKeyHash,
	/// The registrant's compressed secp256k1 key.
	pub cross_chain_pub_key: Vec<u8>,
}

impl CrossChainKeyMessage {
	/// The bytes `crch_signature` signs.
	pub fn to_signed_bytes(&self) -> Vec<u8> {
		self.encode()
	}
}
