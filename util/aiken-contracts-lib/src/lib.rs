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

//! Datum and redeemer builders for the Aiken governance contracts
//! (council_forever, tech_auth_forever, federated_ops_forever).

use ogmios_client::query_ledger_state::PlutusCostModels;

/// A member of a governance contract (council, tech_auth).
/// Maps a Cardano key hash to an SR25519 sidechain key.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GovernanceMember {
	/// The Cardano payment key hash (28 bytes, 56 hex chars)
	pub cardano_hash: String,
	/// The SR25519 sidechain public key (32 bytes, 64 hex chars)
	pub sr25519_key: String,
}

/// A candidate for the federated operators contract.
/// Maps an ECDSA cross-chain key to SR25519 AURA and ED25519 GRANDPA keys.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FederatedOpsCandidate {
	/// The ECDSA cross-chain public key (33 bytes compressed, 66 hex chars)
	pub ecdsa_key: String,
	/// The SR25519 AURA public key (32 bytes, 64 hex chars)
	pub aura_key: String,
	/// The ED25519 GRANDPA public key (32 bytes, 64 hex chars)
	pub grandpa_key: String,
}

/// Builds the VersionedMultisig datum for council/tech_auth contracts.
///
/// Format: `[[total_signers, {signer_key => sr25519_key}], logic_round]`
/// where signer_key is `#"8200581c" + cardano_hash`.
pub fn build_versioned_multisig_datum(members: &[GovernanceMember]) -> serde_json::Value {
	let total_signers = members.len() as u64;

	let multisig_data = serde_json::json!({
		"list": [
			{"int": total_signers},
			{"map": members.iter().map(|m| {
				// The signer key must be in "created signer" format: #"8200581c" + cardano_hash
				let signer_key = format!("8200581c{}", m.cardano_hash);
				serde_json::json!({
					"k": {"bytes": signer_key},
					"v": {"bytes": m.sr25519_key}
				})
			}).collect::<Vec<_>>()}
		]
	});

	// VersionedMultisig is a list: [Multisig, logic_round]
	serde_json::json!({
		"list": [
			multisig_data,
			{"int": 0}  // logic_round starts at 0
		]
	})
}

/// Builds the redeemer for initial governance contract deployment.
///
/// Format: `{cardano_hash => sr25519_key}`
pub fn build_governance_redeemer(members: &[GovernanceMember]) -> serde_json::Value {
	serde_json::json!({
		"map": members.iter().map(|m| {
			serde_json::json!({
				"k": {"bytes": m.cardano_hash},
				"v": {"bytes": m.sr25519_key}
			})
		}).collect::<Vec<_>>()
	})
}

/// Builds the FederatedOps datum for federated_ops_forever contract.
///
/// Format: `[data, appendix, logic_round]`
/// - data: empty list (constructor 0 with no fields)
/// - appendix: list of `[partner_chains_key, keys]` where:
///   - partner_chains_key: ECDSA cross-chain key
///   - keys: list of `[id, bytes]` pairs (e.g., `[aura_id, aura_key]`)
/// - logic_round: 1 (required for partner-chains SDK compatibility - maps to version=1 parsing)
pub fn build_federated_ops_datum(candidates: &[FederatedOpsCandidate]) -> serde_json::Value {
	let aura_id = "61757261"; // "aura" in hex
	let gran_id = "6772616e"; // "gran" in hex

	let appendix: Vec<serde_json::Value> = candidates
		.iter()
		.map(|c| {
			// Each PermissionedCandidateDatumV1 is [partner_chains_key, keys]
			// keys is a list of [key_id, key_bytes] pairs
			serde_json::json!({
				"list": [
					{"bytes": c.ecdsa_key},
					{"list": [
						{"list": [
							{"bytes": aura_id},
							{"bytes": c.aura_key}
						]},
						{"list": [
							{"bytes": gran_id},
							{"bytes": c.grandpa_key}
						]}
					]}
				]
			})
		})
		.collect();

	serde_json::json!({
		"list": [
			{"list": []},           // data: empty
			{"list": appendix},     // appendix: list of candidates
			{"int": 1}              // logic_round: 1 (SDK parses as version=1 for V1 appendix format)
		]
	})
}

/// Builds the redeemer for initial FederatedOps contract deployment.
///
/// Format: empty list for initialization.
pub fn build_federated_ops_redeemer(_candidates: &[FederatedOpsCandidate]) -> serde_json::Value {
	// Empty list redeemer for initialization
	serde_json::json!({"list": []})
}

/// Converts Ogmios PlutusCostModels to the whisky format (Vec<Vec<i64>>).
///
/// The output is a vector of three cost model vectors: [V1, V2, V3].
pub fn convert_cost_models(cost_models: &PlutusCostModels) -> Vec<Vec<i64>> {
	vec![
		cost_models.plutus_v1.iter().map(|&v| v as i64).collect(),
		cost_models.plutus_v2.iter().map(|&v| v as i64).collect(),
		cost_models.plutus_v3.iter().map(|&v| v as i64).collect(),
	]
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_build_versioned_multisig_datum() {
		let members = vec![
			GovernanceMember {
				cardano_hash: "e8c300330fe315531ca89d4a2e7d0c80211bc70b473b1ed4979dff2a"
					.to_string(),
				sr25519_key: "d43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d"
					.to_string(),
			},
			GovernanceMember {
				cardano_hash: "e8c300330fe315531ca89d4a2e7d0c80211bc70b473b1ed4979dff2b"
					.to_string(),
				sr25519_key: "e659a7a1628cdd93febc04a4e0646ea20e9f5f0ce097d9a05290d4a9e054df4e"
					.to_string(),
			},
		];

		let datum = build_versioned_multisig_datum(&members);

		// Verify structure
		let list = datum.get("list").expect("should have list");
		assert!(list.is_array());
		let outer = list.as_array().unwrap();
		assert_eq!(outer.len(), 2); // [multisig_data, logic_round]

		// Check logic_round is 0
		let logic_round = outer[1].get("int").expect("should have int");
		assert_eq!(logic_round.as_u64(), Some(0));
	}

	#[test]
	fn test_build_federated_ops_datum() {
		let candidates = vec![FederatedOpsCandidate {
			ecdsa_key: "020a1091341fe5664bfa1782d5e04779689068c916b04cb365ec3153755684d9a1"
				.to_string(),
			aura_key: "d43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d"
				.to_string(),
			grandpa_key: "88dc3417d5058ec4b4503e0c12ea1a0a89be200fe98922423d4334014fa6b0ee"
				.to_string(),
		}];

		let datum = build_federated_ops_datum(&candidates);

		// Verify structure: [data, appendix, logic_round]
		let list = datum.get("list").expect("should have list");
		assert!(list.is_array());
		let outer = list.as_array().unwrap();
		assert_eq!(outer.len(), 3); // [data, appendix, logic_round]

		// Check logic_round is 1 (required for SDK V1 parsing)
		let logic_round = outer[2].get("int").expect("should have int");
		assert_eq!(logic_round.as_u64(), Some(1));
	}
}
