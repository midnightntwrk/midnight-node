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

//! Snapshot Inherent Data Provider: Phase 1 headers and Phase 2 rows

use crate::SnapshotDataSource;
use midnight_primitives_snapshot::{
	INHERENT_IDENTIFIER, InherentError, SnapshotApi, SnapshotObservation, StakeRowsPage,
};
use parity_scale_codec::Decode;
use sidechain_domain::McBlockHash;
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_runtime::traits::Block as BlockT;
use std::error::Error;

/// What the state of the parent block says is due of the stake snapshot: the headers of
/// the snapshot due next, the next page of rows, or both.
///
/// `None` provides no inherent data, so the runtime neither creates nor requires the
/// snapshot inherent.
pub struct SnapshotInherentDataProvider {
	pub observation: Option<SnapshotObservation>,
}

impl SnapshotInherentDataProvider {
	/// Reads what the state of `parent_hash` says is due, from Cardano up to `mc_hash`.
	///
	/// Reads nothing when the runtime has no snapshot pallet, or nothing is due.
	pub async fn new<Block, C>(
		client: &C,
		data_source: &(dyn SnapshotDataSource + Send + Sync),
		parent_hash: <Block as BlockT>::Hash,
		mc_hash: &McBlockHash,
	) -> Result<Self, Box<dyn Error + Send + Sync>>
	where
		Block: BlockT,
		C: ProvideRuntimeApi<Block>,
		C::Api: SnapshotApi<Block>,
	{
		let api = client.runtime_api();
		if !api.has_api::<dyn SnapshotApi<Block>>(parent_hash)? {
			return Ok(Self { observation: None });
		}
		let pool_stake = match api.next_pool_stake(parent_hash)? {
			Some((snapshot, pools)) => {
				Some(data_source.get_pool_stake_headers(snapshot, &pools, mc_hash).await?)
			},
			None => None,
		};
		let stake_rows = match api.next_stake_rows(parent_hash)? {
			Some(request) => {
				let rows = data_source.get_stake_rows(&request, mc_hash).await?;
				if rows.is_empty() {
					// The headers promised rows these pools do not have: db-sync disagrees
					// with itself, or lags. Nothing to propose; the runtime would refuse it.
					log::warn!(
						"No stake rows for snapshot {} after {:?} although its headers count \
						 delegators",
						request.snapshot.0,
						request.after,
					);
					None
				} else {
					Some(StakeRowsPage { snapshot: request.snapshot, rows })
				}
			},
			None => None,
		};
		let observation = (pool_stake.is_some() || stake_rows.is_some())
			.then_some(SnapshotObservation { pool_stake, stake_rows });
		Ok(Self { observation })
	}
}

#[async_trait::async_trait]
impl sp_inherents::InherentDataProvider for SnapshotInherentDataProvider {
	async fn provide_inherent_data(
		&self,
		inherent_data: &mut sp_inherents::InherentData,
	) -> Result<(), sp_inherents::Error> {
		match &self.observation {
			Some(observation) => inherent_data.put_data(INHERENT_IDENTIFIER, observation),
			None => Ok(()),
		}
	}

	async fn try_handle_error(
		&self,
		identifier: &sp_inherents::InherentIdentifier,
		mut error: &[u8],
	) -> Option<Result<(), sp_inherents::Error>> {
		if *identifier != INHERENT_IDENTIFIER {
			return None;
		}
		let error = InherentError::decode(&mut error).ok()?;
		Some(Err(sp_inherents::Error::Application(Box::from(error))))
	}
}
