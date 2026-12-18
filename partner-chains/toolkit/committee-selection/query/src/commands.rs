//! Implementations for CLI query commands for getting Ariadne params
use crate::SessionValidatorManagementQueryApi;
use sidechain_domain::McEpochNumber;

/// Returns Ariadne parameters in JSON format that are effective for the given epoch
/// Arguments:
///  - query: query api implementing [SessionValidatorManagementQueryApi] trait
///  - mc_epoch_number: mainchain epoch for which to get Ariadne parameters
pub async fn cli_get_ariadne_parameters(
	query: impl SessionValidatorManagementQueryApi,
	mc_epoch_number: McEpochNumber,
) -> Result<String, String> {
	let ariadne_parameters = query
		.get_ariadne_parameters(mc_epoch_number)
		.await
		.map_err(|err| err.to_string())?;
	let json = serde_json::to_value(ariadne_parameters).map_err(|err| err.to_string())?;
	serde_json::to_string_pretty(&json).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		QueryResult,
		types::{AriadneParameters, DParameter, GetCommitteeResponse, PermissionedCandidateData},
	};
	use async_trait::async_trait;
	use hex_literal::hex;
	use serde_json::Value;
	use sidechain_domain::{SidechainPublicKey, byte_string::ByteString};

	struct MockSessionValidatorManagementQuery {
		pub ariadne_parameters: Option<AriadneParameters>,
	}

	#[async_trait]
	impl SessionValidatorManagementQueryApi for MockSessionValidatorManagementQuery {
		fn get_epoch_committee(&self, _: u64) -> QueryResult<GetCommitteeResponse> {
			unimplemented!()
		}

		async fn get_ariadne_parameters(
			&self,
			epoch_number: McEpochNumber,
		) -> QueryResult<AriadneParameters> {
			if epoch_number.0 == 303 {
				Ok(self.ariadne_parameters.clone().unwrap())
			} else {
				Err("unexpected epoch number".into())
			}
		}
	}

	#[tokio::test]
	async fn ariadne_parameters_returns_correct_json_string() {
		let d_parameter =
			DParameter { num_permissioned_candidates: 1, num_registered_candidates: 2 };
		let permissioned_candidates = vec![PermissionedCandidateData {
			sidechain_public_key: SidechainPublicKey(
				hex!("0389411795514af1627765eceffcbd002719f031604fadd7d188e2dc585b4e1afb").to_vec(),
			),
			keys: vec![
				(
					"aura".to_string(),
					ByteString::from_hex_unsafe(
						"90b5ab205c6974c9ea841be688864633dc9ca8a357843eeacf2314649965fe22",
					),
				),
				(
					"gran".to_string(),
					ByteString::from_hex_unsafe(
						"439660b36c6c03afafca027b910b4fecf99801834c62a5e6006f27d978de234f",
					),
				),
			]
			.into_iter()
			.collect(),
			is_valid: true,
			invalid_reasons: None,
		}];
		let ariadne_parameters = AriadneParameters {
			d_parameter,
			permissioned_candidates: Some(permissioned_candidates),
			candidate_registrations: Default::default(),
		};

		let query =
			MockSessionValidatorManagementQuery { ariadne_parameters: Some(ariadne_parameters) };

		let cmd_output = cli_get_ariadne_parameters(query, McEpochNumber(303)).await.unwrap();

		assert_eq!(
			serde_json::from_str::<Value>(&cmd_output).unwrap(),
			serde_json::json!({
				"dParameter": {
					"numPermissionedCandidates": 1,
					"numRegisteredCandidates": 2
				},
				"candidateRegistrations": {},
				"permissionedCandidates":[
					{
						"sidechainPublicKey": "0x0389411795514af1627765eceffcbd002719f031604fadd7d188e2dc585b4e1afb",
						"keys": {"aura":"0x90b5ab205c6974c9ea841be688864633dc9ca8a357843eeacf2314649965fe22", "gran": "0x439660b36c6c03afafca027b910b4fecf99801834c62a5e6006f27d978de234f"},
						"isValid": true
					}
				]
			})
		);
	}
}
