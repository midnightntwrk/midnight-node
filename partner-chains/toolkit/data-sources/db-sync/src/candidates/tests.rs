use crate::candidates::CandidatesDataSourceImpl;
use crate::db_model::{TxInConfiguration, index_exists_unsafe};
use crate::metrics::mock::test_metrics;
use authority_selection_inherents::AuthoritySelectionDataSource;
use hex_literal::hex;
use sidechain_domain::*;
use sqlx::PgPool;
use tokio_test::assert_err;

const D_PARAM_POLICY: [u8; 28] = hex!("500000000000000000000000000000000000434845434b504f494e69");
const PERMISSIONED_CANDIDATES_POLICY: [u8; 28] =
	hex!("500000000000000000000000000000000000434845434b504f494e19");

macro_rules! with_migration_versions {
	($(async fn $name:ident as ($name_v1:ident, $name_v2:ident) ($pool:ident: PgPool, $tx_in_cfg:ident: TxInConfiguration) $body:block )*) => {

		$(
			async fn $name($pool: PgPool, $tx_in_cfg: TxInConfiguration) $body

			#[sqlx::test(migrations = "./testdata/migrations-tx-in-enabled")]
			async fn $name_v1($pool: PgPool) {
				$name($pool, TxInConfiguration::Enabled).await
			}

			#[sqlx::test(migrations = "./testdata/migrations-tx-in-consumed")]
			async fn $name_v2($pool: PgPool) {
				$name($pool, TxInConfiguration::Consumed).await
			}
		)*
    };
}

with_migration_versions! {
	async fn test_get_epoch_nonce as (test_get_epoch_nonce_v1, test_get_epoch_nonce_v2) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
		let source = make_source(pool);
		let epoch_189_nonce = EpochNonce(
			hex!("ABEED7FB0067F14D6F6436C7F7DEDB27CE3CEB4D2D18FF249D43B22D86FAE3F1").to_vec(),
		);
		let result = source.get_epoch_nonce(McEpochNumber(191)).await.unwrap();
		assert_eq!(result, Some(epoch_189_nonce));
	}

	async fn test_get_ariadne_parameters_returns_err_if_there_were_no_set_transactions as (
		test_get_ariadne_parameters_returns_err_if_there_were_no_set_transactions_v1,
		test_get_ariadne_parameters_returns_err_if_there_were_no_set_transactions_v2
	) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
		let source = make_source(pool);
		// The first permissioned candidates tx was submitted at epoch 190
		let result = source
			.get_ariadne_parameters(
				McEpochNumber(3),
				d_parameter_policy(),
				permissioned_candidates_policy(),
			)
			.await;
		assert_err!(result);
	}

	async fn test_get_ariadne_parameters_returns_the_latest_value_for_the_future_epochs as (
		test_get_ariadne_parameters_returns_the_latest_value_for_the_future_epochs_v1,
		test_get_ariadne_parameters_returns_the_latest_value_for_the_future_epochs_v2
	) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
		let source = make_source(pool);
		// The last tx was submitted at epoch 192
		let result = source
			.get_ariadne_parameters(
				McEpochNumber(200),
				d_parameter_policy(),
				permissioned_candidates_policy(),
			)
			.await
			.unwrap();
		assert_eq!(
			result.d_parameter,
			DParameter { num_permissioned_candidates: 1, num_registered_candidates: 3 }
		)
	}

	async fn test_get_ariadne_parameters_returns_the_latest_candidates_if_there_were_multiple_in_the_same_epoch as (
		test_get_ariadne_parameters_returns_the_latest_candidates_if_there_were_multiple_in_the_same_epoch_v1,
		test_get_ariadne_parameters_returns_the_latest_candidates_if_there_were_multiple_in_the_same_epoch_v2
	) (
		pool: PgPool,
		_tx_in_cfg: TxInConfiguration
	) {
		let source = make_source(pool);
		// There were 2 transactions in epoch 190, one at block "1", second at block "2"
		// see 6_insert_transactions.sql
		let result = source
			.get_ariadne_parameters(
				McEpochNumber(192),
				d_parameter_policy(),
				permissioned_candidates_policy(),
			)
			.await
			.unwrap();
		assert_eq!(result.permissioned_candidates, Some(latest_permissioned_candidates()));
		assert_eq!(
			result.d_parameter,
			DParameter { num_permissioned_candidates: 1, num_registered_candidates: 3 }
		)
	}

	async fn test_get_ariadne_parameters_returns_none_when_permissioned_list_not_set as (
		test_get_ariadne_parameters_returns_none_when_permissioned_list_not_set_v1,
		test_get_ariadne_parameters_returns_none_when_permissioned_list_not_set_v2
	) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
		let source = make_source(pool);
		let result = source
			.get_ariadne_parameters(
				McEpochNumber(191),
				d_parameter_policy(),
				permissioned_candidates_policy(),
			)
			.await
			.unwrap();
		assert_eq!(
			result.d_parameter,
			DParameter { num_permissioned_candidates: 1, num_registered_candidates: 2 }
		);
		assert_eq!(result.permissioned_candidates, None)
	}

	async fn test_get_ariadne_parameters_returns_the_latest_params_for_the_future_epochs as (
		test_get_ariadne_parameters_returns_the_latest_params_for_the_future_epochs_v1,
		test_get_ariadne_parameters_returns_the_latest_params_for_the_future_epochs_v2
	) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
		let source = make_source(pool);
		// The last tx was submitted at epoch 192
		let result = source
			.get_ariadne_parameters(
				McEpochNumber(2000),
				d_parameter_policy(),
				permissioned_candidates_policy(),
			)
			.await
			.unwrap();
		assert_eq!(result.permissioned_candidates, Some(latest_permissioned_candidates()))
	}

	async fn test_make_source_creates_index as (
		test_make_source_creates_index_v1,
		test_make_source_creates_index_v2
	) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
		assert!(!index_exists_unsafe(&pool, "idx_ma_tx_out_ident").await);
		assert!(!index_exists_unsafe(&pool, "idx_tx_out_address").await);
		CandidatesDataSourceImpl::new(pool.clone(), None).await.unwrap();
		assert!(index_exists_unsafe(&pool, "idx_ma_tx_out_ident").await);
		assert!(index_exists_unsafe(&pool, "idx_tx_out_address").await);
	}
}

mod candidate_caching {
	use super::super::*;
	use crate::candidates::cached::CandidateDataSourceCached;
	use crate::candidates::tests::*;

	with_migration_versions! {
		async fn ariadne_parameters_caching_test as (
			ariadne_parameters_caching_test_v1,
			ariadne_parameters_caching_test_v2
		) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
			let security_parameter = 2;
			let cache_size = 100;
			let service = CandidateDataSourceCached::new(
				make_source(pool.clone()),
				cache_size,
				security_parameter,
			);
			// With security parameter 2, block 3 (from epoch 191) is the latest stable block, so epoch 190 is the latest stable epoch.
			// get_ariadne_parameters(192) uses data from the last block of epoch 190 (block 2), so result should be cached.
			let epoch_192_ariadne_parameters = service
				.get_ariadne_parameters(
					McEpochNumber(192),
					d_parameter_policy(),
					permissioned_candidates_policy(),
				)
				.await
				.unwrap();
			// get_ariadne_parameters(193) uses data from the last block of epoch 191 (block 3), so result should not be cached.
			let epoch_193_ariadne_parameters = service
				.get_ariadne_parameters(
					McEpochNumber(193),
					d_parameter_policy(),
					permissioned_candidates_policy(),
				)
				.await
				.unwrap();
			assert_eq!(
				epoch_193_ariadne_parameters.d_parameter,
				DParameter { num_permissioned_candidates: 1, num_registered_candidates: 3 }
			);
			// Remove all registrations to prove that one request was cached and the other not
			sqlx::raw_sql("DELETE FROM tx WHERE block_id >= 0")
				.execute(&pool)
				.await
				.unwrap();
			let epoch_192_ariadne_parameters_after_tx_removal = service
				.get_ariadne_parameters(
					McEpochNumber(192),
					d_parameter_policy(),
					permissioned_candidates_policy(),
				)
				.await
				.unwrap();
			assert_eq!(epoch_192_ariadne_parameters, epoch_192_ariadne_parameters_after_tx_removal);
			let epoch_193_ariadne_parameters_after_txs_removal = service
				.get_ariadne_parameters(
					McEpochNumber(193),
					d_parameter_policy(),
					permissioned_candidates_policy(),
				)
				.await;
			// Proves epoch 193 candidates were not cached
			assert!(epoch_193_ariadne_parameters_after_txs_removal.is_err());
		}

		async fn ariadne_parameters_caching_key_test as (
			ariadne_parameters_caching_key_test_v1,
			ariadne_parameters_caching_key_test_v2
		) (pool: PgPool, _tx_in_cfg: TxInConfiguration) {
			let service = CandidateDataSourceCached::new(
				make_source(pool.clone()),
				10,
				2,
			);
			// With security parameter 2, block 3 (from epoch 191) is the latest stable block, so epoch 190 is the latest stable epoch.
			// get_ariadne_parameters(192) uses data from the last block of epoch 190 (block 2), so result should be cached.
			let epoch_192_ariadne_parameters_result = service
				.get_ariadne_parameters(
					McEpochNumber(192),
					d_parameter_policy(),
					permissioned_candidates_policy(),
				)
				.await;
			let epoch_192_ariadne_parameters_for_different_policy_result = service
				.get_ariadne_parameters(
					McEpochNumber(192),
					PolicyId(hex!("aabb00000000000000000000000000000000434845434b504f494e69")),
					permissioned_candidates_policy(),
				)
				.await;
			assert!(epoch_192_ariadne_parameters_result.is_ok());
			assert!(epoch_192_ariadne_parameters_for_different_policy_result.is_err());
		}
	}
}

fn make_source(pool: PgPool) -> CandidatesDataSourceImpl {
	CandidatesDataSourceImpl { pool, metrics_opt: Some(test_metrics()) }
}

fn d_parameter_policy() -> PolicyId {
	PolicyId(D_PARAM_POLICY)
}

fn permissioned_candidates_policy() -> PolicyId {
	PolicyId(PERMISSIONED_CANDIDATES_POLICY)
}

fn latest_permissioned_candidates() -> Vec<PermissionedCandidateData> {
	vec![
		PermissionedCandidateData {
			sidechain_public_key: SidechainPublicKey(
				hex!("cb6df9de1efca7a3998a8ead4e02159d5fa99c3e0d4fd6432667390bb4726854").to_vec(),
			),
			keys: CandidateKeys(vec![
				AuraPublicKey(
					hex!("bf20afa1c1a72af3341fa7a447e3f9eada9f3d054a7408fb9e49ad4d6e6559ec")
						.to_vec(),
				)
				.into(),
				GrandpaPublicKey(
					hex!("9042a40b0b1baa9adcead024432a923eac706be5e1a89d7f2f2d58bfa8f3c26d")
						.to_vec(),
				)
				.into(),
			]),
		},
		PermissionedCandidateData {
			sidechain_public_key: SidechainPublicKey(
				hex!("79c3b7fc0b7697b9414cb87adcb37317d1cab32818ae18c0e97ad76395d1fdcf").to_vec(),
			),
			keys: CandidateKeys(vec![
				AuraPublicKey(
					hex!("56d1da82e56e4cb35b13de25f69a3e9db917f3e13d6f786321f4b0a9dc153b19")
						.to_vec(),
				)
				.into(),
				GrandpaPublicKey(
					hex!("7392f3ea668aa2be7997d82c07bcfbec3ee4a9a4e01e3216d92b8f0d0a086c32")
						.to_vec(),
				)
				.into(),
			]),
		},
	]
}
