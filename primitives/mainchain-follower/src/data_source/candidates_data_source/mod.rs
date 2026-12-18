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

//! Db-Sync data source used by Partner Chain committee selection
use crate::data_source::metrics::{MidnightDataSourceMetrics, start_sub_query_timer};
use crate::db::MultiAssetCache;
use authority_selection_inherents::*;
use db_sync_sqlx::{Asset, EpochNumber};
use partner_chains_plutus_data::permissioned_candidates::PermissionedCandidateDatums;
use sidechain_domain::*;
use sqlx::PgPool;
use std::error::Error;

pub mod cached;
mod db_model;

/// Db-Sync data source serving data for Partner Chain committee selection
pub struct CandidatesDataSourceImpl {
	/// Postgres connection pool
	pool: PgPool,
	/// Prometheus metrics client
	metrics_opt: Option<MidnightDataSourceMetrics>,
	/// Cache for resolving multi_asset.id from (policy, name) pairs
	multi_asset_cache: MultiAssetCache,
}

observed_async_trait!(
impl AuthoritySelectionDataSource for CandidatesDataSourceImpl {
	async fn get_ariadne_parameters(
			&self,
			epoch: McEpochNumber,
			_d_parameter_policy: PolicyId,
			permissioned_candidate_policy: PolicyId
	) -> Result<AriadneParameters, Box<dyn std::error::Error + Send + Sync>> {
		let epoch = EpochNumber::from(self.get_epoch_of_data_storage(epoch)?);
		let permissioned_candidate_asset = Asset::new(permissioned_candidate_policy);

		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "candidates_get_token_utxo_for_epoch");
		let ident = self.multi_asset_cache.resolve_ident(
			&permissioned_candidate_asset.policy_id.0,
			&permissioned_candidate_asset.asset_name.0,
		).await?;
		let candidates_output_opt = match ident {
			Some(id) => db_model::get_token_utxo_for_epoch(&self.pool, id, epoch).await?,
			None => None,
		};
		drop(_sq_timer);

		// DParameter is now read from pallet_system_parameters storage, not from mainchain.
		// This hardcoded value is unused - the actual d_parameter comes from the runtime.
		let d_parameter = DParameter { num_permissioned_candidates: 0, num_registered_candidates: 0 };

		let permissioned_candidates = match candidates_output_opt {
			None => None,
			Some(candidates_output) => {
				let candidates_datum = candidates_output.datum.ok_or(
					db_model::DataSourceError::ExpectedDataNotFound("Permissioned Candidates List Datum".to_string()),
				)?;
				Some(PermissionedCandidateDatums::try_from(candidates_datum.0)?.into())
			},
		};

		Ok(AriadneParameters { d_parameter, permissioned_candidates })
	}

	async fn get_epoch_nonce(&self, epoch: McEpochNumber) -> Result<Option<EpochNonce>, Box<dyn std::error::Error + Send + Sync>> {
		let epoch = self.get_epoch_of_data_storage(epoch)?;
		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "candidates_get_epoch_nonce");
		let nonce = db_model::get_epoch_nonce(&self.pool, EpochNumber(epoch.0)).await?;
		drop(_sq_timer);
		Ok(nonce.map(|n| EpochNonce(n.0)))
	}

	async fn data_epoch(&self, for_epoch: McEpochNumber) -> Result<McEpochNumber, Box<dyn std::error::Error + Send + Sync>> {
		self.get_epoch_of_data_storage(for_epoch)
	}
});

impl CandidatesDataSourceImpl {
	/// Creates new instance of the data source
	pub async fn new(
		pool: PgPool,
		metrics_opt: Option<MidnightDataSourceMetrics>,
	) -> Result<CandidatesDataSourceImpl, Box<dyn std::error::Error + Send + Sync>> {
		db_model::create_idx_ma_tx_out_ident(&pool).await?;
		db_model::create_idx_tx_out_address(&pool).await?;
		db_model::create_idx_ma_tx_out_id_ident(&pool).await?;
		let multi_asset_cache = MultiAssetCache::new(pool.clone());
		Ok(Self { pool: pool.clone(), metrics_opt, multi_asset_cache })
	}

	/// Creates a new caching instance of the data source
	pub fn cached(
		self,
		candidates_for_epoch_cache_size: usize,
	) -> std::result::Result<cached::CandidateDataSourceCached, Box<dyn Error + Send + Sync>> {
		cached::CandidateDataSourceCached::new_from_env(self, candidates_for_epoch_cache_size)
	}

	fn get_epoch_of_data_storage(
		&self,
		epoch_of_data_usage: McEpochNumber,
	) -> Result<McEpochNumber, Box<dyn std::error::Error + Send + Sync>> {
		offset_data_epoch(&epoch_of_data_usage).map_err(|offset| {
			db_model::DataSourceError::BadRequest(format!(
				"Minimum supported epoch of data usage is {offset}, but {} was provided",
				epoch_of_data_usage.0
			))
			.into()
		})
	}
}

/// Logs each method invocation and each returned result.
/// Has to be made at the level of trait, because otherwise #[async_trait] is expanded first.
/// '&self' matching yields "__self" identifier not found error, so "&$self:tt" is required.
/// Works only if return type is Result.
/// Records Prometheus call count and timing histogram when metrics are available.
macro_rules! observed_async_trait {
	(impl $(<$($type_param:tt),+>)? $trait_name:ident $(<$($type_arg:ident),+>)? for $target_type:ty
		$(where $($where_type:ident : $where_bound:tt ,)+)?

		{
		$(type $type_name:ident = $type:ty;)*
		$(async fn $method:ident(&$self:tt $(,$param_name:ident: $param_type:ty)* $(,)?) -> $res:ty $body:block)*
	})=> {
		#[async_trait::async_trait]
		impl $(<$($type_param),+>)? $trait_name $(<$($type_arg),+>)? for $target_type
		$(where $($where_type : $where_bound ,)+)?

		{
		$(type $type_name = $type;)*
		$(
			async fn $method(&$self $(,$param_name: $param_type)*,) -> $res {
				let method_name = stringify!($method);
				let _ = &$self.metrics_opt;
				let params: Vec<String> = vec![$(format!("{:?}", $param_name.clone()),)*];
				log::debug!("{} called with parameters: {:?}", method_name, params);
				let result = $body;
				match &result {
					Ok(value) => {
						log::debug!("{} returns {:?}", method_name, value);
					},
					Err(error) => {
						log::error!("{} failed with {:?}", method_name, error);
					},
				};
				result
			}
		)*
		}
	};
}

pub(crate) use observed_async_trait;

/// Returns the epoch number for a given block hash from the database.
/// This is useful for converting a Cardano block hash to an epoch number.
pub async fn get_epoch_for_block_hash(
	pool: &sqlx::PgPool,
	block_hash: &McBlockHash,
) -> Result<Option<McEpochNumber>, Box<dyn Error + Send + Sync>> {
	Ok(db_model::get_epoch_for_block_hash(pool, &block_hash.0)
		.await?
		.map(|e| McEpochNumber(e.0)))
}
