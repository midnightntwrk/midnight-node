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

//! `night-registration-signatures`: the signatures a pool's node of the NIGHT
//! registration set carries (MIP rule 21, Signature).
//!
//! It signs the messages `pallet-candidate-registrations` rebuilds to verify,
//! built from the same types, so the two cannot drift apart: `crch_signature`
//! over [`CrossChainKeyMessage`] and each session key's proof of possession
//! over its own [`SessionKeyMessage`].

use std::path::{Path, PathBuf};

use midnight_primitives_candidate_registrations::{
	CROSS_CHAIN_SIGNATURE_LEN, CrossChainKeyMessage, CrossChainPublicKeyBytes, KeyTypeIdBytes,
	SessionKeyMessage,
};
use sidechain_domain::MainchainKeyHash;
use sp_core::{
	H256, Pair, crypto::ByteArray, ecdsa, ed25519, proof_of_possession::ProofOfPossessionGenerator,
	sr25519,
};

/// Generates the signatures of a pool's registration in the NIGHT registration
/// set, printed as JSON.
///
/// Each key is read from a file holding its secret URI (a hex seed, a mnemonic
/// or a derivation), as the node's `--*-seed-file` options and its keystore
/// files hold it; a keystore file's JSON quotes are accepted.
#[derive(Debug, Clone, clap::Parser)]
pub struct NightRegistrationSignaturesCmd {
	/// Hash of the Midnight chain's genesis block, which names the network
	/// `crch_signature` registers on.
	#[arg(long, value_parser = parse_h256)]
	pub genesis_hash: H256,
	/// The pool's id: the hex blake2b-224 hash of its cold verification key.
	#[arg(long, value_parser = parse_pool_id)]
	pub pool_id: MainchainKeyHash,
	/// The cross-chain (crch) ECDSA key.
	#[arg(long)]
	pub cross_chain_seed_file: PathBuf,
	/// The AURA sr25519 key.
	#[arg(long)]
	pub aura_seed_file: PathBuf,
	/// The BABE sr25519 key.
	#[arg(long)]
	pub babe_seed_file: PathBuf,
	/// The GRANDPA ed25519 key.
	#[arg(long)]
	pub grandpa_seed_file: PathBuf,
	/// The BEEFY ECDSA key.
	#[arg(long)]
	pub beefy_seed_file: PathBuf,
}

/// One session key of the registration and its proof of possession.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SignedKey {
	/// The key's 4-byte id, hex.
	pub id: String,
	/// The public key, hex.
	pub public: String,
	/// The proof of possession over the key's [`SessionKeyMessage`], hex.
	pub proof: String,
}

/// What a registration's node carries, as `night-registration-signatures`
/// prints it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RegistrationSignatures {
	/// The node's `crch`: the compressed cross-chain key, hex.
	pub cross_chain_pub_key: String,
	/// The node's `crch_signature`: `r || s`, hex.
	pub cross_chain_signature: String,
	/// The node's `keys` and `signatures`, ascending by id.
	pub keys: Vec<SignedKey>,
}

/// A session key and its proof of possession over its own message in the node
/// of `cross_chain_pub_key`.
fn sign_key<P>(
	id: KeyTypeIdBytes,
	mut pair: P,
	cross_chain_pub_key: CrossChainPublicKeyBytes,
) -> SignedKey
where
	P: ProofOfPossessionGenerator,
	P::ProofOfPossession: ByteArray,
{
	let message = SessionKeyMessage::new(cross_chain_pub_key, id).to_signed_bytes();
	SignedKey {
		id: hex::encode(id),
		public: hex::encode(pair.public().to_raw_vec()),
		proof: hex::encode(pair.generate_proof_of_possession(&message).to_raw_vec()),
	}
}

impl NightRegistrationSignaturesCmd {
	/// Prints the signatures as JSON.
	#[allow(clippy::result_large_err)]
	pub fn run(&self) -> sc_cli::Result<()> {
		let signatures = self.signatures()?;
		println!(
			"{}",
			serde_json::to_string_pretty(&signatures)
				.map_err(|e| sc_cli::Error::Application(Box::new(e)))?
		);
		Ok(())
	}

	/// Signs the registration with the keys the seed files hold.
	#[allow(clippy::result_large_err)]
	pub fn signatures(&self) -> sc_cli::Result<RegistrationSignatures> {
		let cross_chain: ecdsa::Pair = read_pair(&self.cross_chain_seed_file, "cross-chain")?;
		let crch = CrossChainPublicKeyBytes(cross_chain.public().0);
		let keys = vec![
			sign_key::<sr25519::Pair>(*b"aura", read_pair(&self.aura_seed_file, "AURA")?, crch),
			sign_key::<sr25519::Pair>(*b"babe", read_pair(&self.babe_seed_file, "BABE")?, crch),
			sign_key::<ecdsa::Pair>(*b"beef", read_pair(&self.beefy_seed_file, "BEEFY")?, crch),
			sign_key::<ed25519::Pair>(
				*b"gran",
				read_pair(&self.grandpa_seed_file, "GRANDPA")?,
				crch,
			),
		];
		Ok(sign(self.genesis_hash, self.pool_id, &cross_chain, keys))
	}
}

fn sign(
	genesis_hash: H256,
	pool_id: MainchainKeyHash,
	cross_chain: &ecdsa::Pair,
	mut keys: Vec<SignedKey>,
) -> RegistrationSignatures {
	let cross_chain_pub_key = CrossChainPublicKeyBytes(cross_chain.public().0);
	let message = CrossChainKeyMessage {
		genesis_hash,
		pool_id,
		cross_chain_pub_key: cross_chain_pub_key.0.to_vec(),
	};
	// The datum carries `r || s`; the recovery id is dropped.
	let signature = cross_chain.sign(&message.to_signed_bytes());
	keys.sort_by(|a, b| a.id.cmp(&b.id));

	RegistrationSignatures {
		cross_chain_pub_key: hex::encode(cross_chain_pub_key.0),
		cross_chain_signature: hex::encode(&signature.0[..CROSS_CHAIN_SIGNATURE_LEN]),
		keys,
	}
}

/// Reads a key pair from a file holding its secret URI.
#[allow(clippy::result_large_err)]
fn read_pair<P: Pair>(path: &Path, what: &str) -> sc_cli::Result<P> {
	let contents = std::fs::read_to_string(path).map_err(|e| {
		sc_cli::Error::Input(format!("cannot read the {what} seed file {}: {e}", path.display()))
	})?;
	let suri = contents.trim().trim_matches('"');
	P::from_string(suri, None).map_err(|e| {
		sc_cli::Error::Input(format!("invalid {what} seed in {}: {e:?}", path.display()))
	})
}

fn parse_h256(s: &str) -> Result<H256, String> {
	let bytes = hex::decode(s.trim_start_matches("0x")).map_err(|e| e.to_string())?;
	<[u8; 32]>::try_from(bytes)
		.map(H256)
		.map_err(|bytes| format!("expected 32 bytes, got {}", bytes.len()))
}

fn parse_pool_id(s: &str) -> Result<MainchainKeyHash, String> {
	let bytes = hex::decode(s.trim_start_matches("0x")).map_err(|e| e.to_string())?;
	<[u8; 28]>::try_from(bytes)
		.map(MainchainKeyHash)
		.map_err(|bytes| format!("expected 28 bytes, got {}", bytes.len()))
}

#[cfg(test)]
mod tests {
	use super::*;
	use midnight_primitives_candidate_registrations::{
		CandidateKey, CrossChainSignatureBytes, RegistrationInvalidReason,
	};
	use pallet_candidate_registrations::validation::{
		verify_cross_chain_signature, verify_ecdsa, verify_ed25519, verify_sr25519,
	};

	const GENESIS_HASH: H256 = H256::repeat_byte(0x9e);
	const POOL_ID: MainchainKeyHash = MainchainKeyHash([7; 28]);

	fn signed() -> RegistrationSignatures {
		let cross_chain = ecdsa::Pair::from_string("//crch", None).unwrap();
		let crch = CrossChainPublicKeyBytes(cross_chain.public().0);
		let pair = |suri| sr25519::Pair::from_string(suri, None).unwrap();
		sign(
			GENESIS_HASH,
			POOL_ID,
			&cross_chain,
			vec![
				// Out of order: `sign` sorts them.
				sign_key(*b"gran", ed25519::Pair::from_string("//gran", None).unwrap(), crch),
				sign_key(*b"aura", pair("//aura"), crch),
				sign_key(*b"babe", pair("//babe"), crch),
				sign_key(*b"beef", cross_chain.clone(), crch),
			],
		)
	}

	fn crch(signed: &RegistrationSignatures) -> CrossChainPublicKeyBytes {
		CrossChainPublicKeyBytes(
			hex::decode(&signed.cross_chain_pub_key).unwrap().try_into().unwrap(),
		)
	}

	fn candidate_key(key: &SignedKey) -> CandidateKey {
		CandidateKey {
			id: hex::decode(&key.id).unwrap().try_into().unwrap(),
			bytes: hex::decode(&key.public).unwrap().try_into().unwrap(),
			proof: hex::decode(&key.proof).unwrap().try_into().unwrap(),
		}
	}

	fn cross_chain_signature(signed: &RegistrationSignatures) -> CrossChainSignatureBytes {
		CrossChainSignatureBytes(
			hex::decode(&signed.cross_chain_signature).unwrap().try_into().unwrap(),
		)
	}

	#[test]
	fn the_runtime_accepts_what_it_signs() {
		let signed = signed();
		let crch = crch(&signed);

		let ids: Vec<&str> = signed.keys.iter().map(|key| key.id.as_str()).collect();
		assert_eq!(ids, ["61757261", "62616265", "62656566", "6772616e"]);
		for key in &signed.keys {
			let key = candidate_key(key);
			let verified = match &key.id {
				b"aura" | b"babe" => verify_sr25519(&key, &crch).map(|_| ()),
				b"beef" => verify_ecdsa(&key, &crch).map(|_| ()),
				b"gran" => verify_ed25519(&key, &crch).map(|_| ()),
				_ => unreachable!(),
			};
			assert_eq!(verified, Ok(()), "{:?}", key.id);
		}

		let message = CrossChainKeyMessage {
			genesis_hash: GENESIS_HASH,
			pool_id: POOL_ID,
			cross_chain_pub_key: crch.0.to_vec(),
		};
		assert_eq!(
			verify_cross_chain_signature(
				&crch,
				&cross_chain_signature(&signed),
				&message.to_signed_bytes()
			),
			Ok(())
		);
	}

	#[test]
	fn the_cross_chain_signature_names_the_network() {
		let signed = signed();
		let crch = crch(&signed);
		let elsewhere = CrossChainKeyMessage {
			genesis_hash: H256::repeat_byte(0x01),
			pool_id: POOL_ID,
			cross_chain_pub_key: crch.0.to_vec(),
		};

		assert_eq!(
			verify_cross_chain_signature(
				&crch,
				&cross_chain_signature(&signed),
				&elsewhere.to_signed_bytes()
			),
			Err(RegistrationInvalidReason::InvalidCrossChainSignature)
		);
	}

	#[test]
	fn a_seed_file_may_hold_a_hex_seed_or_a_quoted_keystore_mnemonic() {
		let dir = tempfile::tempdir().unwrap();
		let hex_seed = dir.path().join("aura.seed");
		std::fs::write(&hex_seed, format!("0x{}\n", "11".repeat(32))).unwrap();
		let keystore = dir.path().join("keystore-entry");
		let phrase = "bottom drive obey lake curtain smoke basket hold race lonely fit walk";
		std::fs::write(&keystore, format!("\"{phrase}\"")).unwrap();

		let from_hex: sr25519::Pair = read_pair(&hex_seed, "AURA").unwrap();
		let from_keystore: sr25519::Pair = read_pair(&keystore, "AURA").unwrap();

		assert_eq!(from_hex.public(), sr25519::Pair::from_seed(&[0x11; 32]).public());
		assert_eq!(
			from_keystore.public(),
			sr25519::Pair::from_string(phrase, None).unwrap().public()
		);
	}
}
