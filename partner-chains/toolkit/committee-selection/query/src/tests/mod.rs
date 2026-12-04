mod conversion;
mod mock;
mod query_mock;
mod runtime_api_mock;

use super::SessionValidatorManagementQuery;
use super::types::{CommitteeMember, GetCommitteeResponse};
use super::*;
use crate::tests::query_mock::TestApi;
use authority_selection_inherents::mock::MockAuthoritySelectionDataSource;
use mock::*;
use sidechain_domain::*;
#[allow(deprecated)]
use sp_sidechain::SidechainStatus;
use std::sync::Arc;

#[tokio::test]
async fn get_epoch_committee() {
	let client = Arc::new(TestApi {});
	let candidate_data_source = MockAuthoritySelectionDataSource::default();
	let rpc = SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source));
	let response = rpc.get_epoch_committee(777).unwrap();

	let expected_initial_committee: Vec<_> = runtime_api_mock::committee_for_epoch(777);

	assert_eq!(
		response,
		GetCommitteeResponse {
			sidechain_epoch: 777,
			committee: expected_initial_committee
				.into_iter()
				.map(|key| CommitteeMember::new(key.authority_id().as_ref()))
				.collect()
		}
	)
}

#[tokio::test]
async fn get_epoch_committee_should_not_work_when_committee_is_in_the_future() {
	let client = Arc::new(TestApi {});
	let candidate_data_source = MockAuthoritySelectionDataSource::default();
	let rpc = SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source));
	let error = rpc.get_epoch_committee(conversion::BEST_EPOCH + 2).unwrap_err();
	assert_eq!(error, format!("Committee is unknown for epoch {}", conversion::BEST_EPOCH + 2));
}

#[tokio::test]
async fn get_epoch_committee_should_not_work_for_epoch_lesser_than_first_epoch() {
	let client = Arc::new(TestApi {});
	let candidate_data_source = MockAuthoritySelectionDataSource::default();
	let rpc = SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source));
	let error = rpc.get_epoch_committee(conversion::EPOCH_OF_BLOCK_1 - 1).unwrap_err();
	assert_eq!(error, "Epoch 16 is earlier than the Initial Epoch!");
	assert!(rpc.get_epoch_committee(conversion::EPOCH_OF_BLOCK_1).is_ok());
}

#[tokio::test]
async fn get_epoch_committee_should_return_initial_committee_for_genesis_and_first_epoch() {
	let client = Arc::new(TestApi {});
	let candidate_data_source = MockAuthoritySelectionDataSource::default();
	let rpc = SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source));

	let expected_initial_committee: Vec<_> =
		runtime_api_mock::committee_for_epoch(conversion::GENESIS_EPOCH);
	let expected_initial_committee: Vec<CommitteeMember> = expected_initial_committee
		.into_iter()
		.map(|key| CommitteeMember::new(key.authority_id().as_ref()))
		.collect();

	let GetCommitteeResponse {
		sidechain_epoch: actual_epoch_number,
		committee: actual_initial_committee,
	} = rpc.get_epoch_committee(conversion::GENESIS_EPOCH).unwrap();
	assert_eq!(actual_epoch_number, conversion::GENESIS_EPOCH);
	assert_eq!(actual_initial_committee, expected_initial_committee);

	let GetCommitteeResponse { sidechain_epoch: next_committee_epoch, committee: next_committee } =
		rpc.get_epoch_committee(conversion::EPOCH_OF_BLOCK_1).unwrap();
	assert_eq!(next_committee, expected_initial_committee);
	assert_eq!(next_committee_epoch, conversion::EPOCH_OF_BLOCK_1);
}

#[tokio::test]
async fn get_epoch_committee_should_work_correctly_for_next_epoch() {
	let client = Arc::new(TestApi {});
	let candidate_data_source = MockAuthoritySelectionDataSource::default();
	let rpc = SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source));
	let epoch = conversion::BEST_EPOCH + 1;
	let response = rpc.get_epoch_committee(epoch).unwrap();

	let expected_committee: Vec<_> = runtime_api_mock::committee_for_epoch(epoch)
		.into_iter()
		.map(|key| CommitteeMember::new(key.authority_id().as_ref()))
		.collect();

	assert_eq!(
		response,
		GetCommitteeResponse { sidechain_epoch: epoch, committee: expected_committee }
	)
}

mod ariadne_parameters_tests {
	use super::*;
	use crate::types::PermissionedCandidateData;
	use authority_selection_inherents::PermissionedCandidateDataError;

	fn valid_permissioned_candidate() -> sidechain_domain::PermissionedCandidateData {
		sidechain_domain::PermissionedCandidateData {
			sidechain_public_key: SidechainPublicKey(vec![1; 33]),
			keys: CandidateKeys(vec![CandidateKey { id: *b"sr25", bytes: vec![1u8; 32] }]),
		}
	}

	#[tokio::test]
	async fn return_correct_ariadne_parameters() {
		let permissioned_candidates = vec![valid_permissioned_candidate()];
		let candidate_data_source_mock = MockAuthoritySelectionDataSource::default()
			.with_permissioned_candidates(vec![None, Some(permissioned_candidates.clone())]);

		let expected = AriadneParameters {
			d_parameter: types::DParameter {
				num_permissioned_candidates: 3,
				num_registered_candidates: 2,
			},
			permissioned_candidates: Some(
				permissioned_candidates
					.into_iter()
					.map(|data| PermissionedCandidateData::new(data, None))
					.collect(),
			),
			candidate_registrations: Default::default(),
		};

		let client = Arc::new(TestApi {});
		let api =
			SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source_mock));

		let ariadne_parameters = api.get_ariadne_parameters(McEpochNumber(1)).await.unwrap();
		assert_eq!(ariadne_parameters, expected);
		for permissioned_candidate in ariadne_parameters.permissioned_candidates.unwrap() {
			assert!(permissioned_candidate.is_valid);
			assert!(permissioned_candidate.invalid_reasons.is_none());
		}

		let params_from_unsupported_epoch = api.get_ariadne_parameters(McEpochNumber(0)).await;

		assert!(params_from_unsupported_epoch.is_ok());
	}

	#[tokio::test]
	async fn validate_permissioned_candidate_data_should_return_error_if_invalid() {
		let invalid_permissioned_candidates = vec![
			sidechain_domain::PermissionedCandidateData {
				sidechain_public_key: SidechainPublicKey(vec![1; 32]),
				..valid_permissioned_candidate()
			},
			sidechain_domain::PermissionedCandidateData {
				keys: CandidateKeys(vec![CandidateKey { id: *b"test", bytes: vec![7u8; 0] }]),
				..valid_permissioned_candidate()
			},
		];

		let candidate_data_source_mock = MockAuthoritySelectionDataSource::default()
			.with_permissioned_candidates(vec![
				None,
				Some(invalid_permissioned_candidates.clone()),
			]);
		let client = Arc::new(TestApi {});
		let api =
			SessionValidatorManagementQuery::new(client, Arc::new(candidate_data_source_mock));
		let ariadne_parameters = api.get_ariadne_parameters(McEpochNumber(1)).await.unwrap();

		for permissioned_candidate in ariadne_parameters.permissioned_candidates.clone().unwrap() {
			assert!(!permissioned_candidate.is_valid);
		}
		match &ariadne_parameters.permissioned_candidates.unwrap()[..] {
			[first, second] => {
				assert_eq!(
					first.invalid_reasons,
					Some(PermissionedCandidateDataError::InvalidSidechainPubKey)
				);
				assert_eq!(
					second.invalid_reasons,
					Some(PermissionedCandidateDataError::InvalidAccountKeys)
				);
			},
			_ => panic!("Expected 2 permissioned candidates"),
		}
	}
}
