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

//! Snapshot (Phase 1) Inherent Data Provider

use crate::SnapshotDataSource;
use midnight_primitives_snapshot::{
	INHERENT_IDENTIFIER, InherentError, PoolStakeHeaders, SnapshotApi,
};
use parity_scale_codec::Decode;
use sidechain_domain::McBlockHash;
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_runtime::traits::Block as BlockT;
use std::error::Error;

/// The pool stake headers of the snapshot the runtime takes next.
///
/// `None` provides no inherent data, so the runtime neither creates nor requires the
/// Phase 1 inherent.
pub struct SnapshotInherentDataProvider {
	pub headers: Option<PoolStakeHeaders>,
}

impl SnapshotInherentDataProvider {
	/// Reads the headers of the snapshot the state of `parent_hash` names next, for the
	/// candidates it names, from Cardano up to `mc_hash`.
	///
	/// Reads nothing when the runtime has no snapshot pallet, or no snapshot is due.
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
			return Ok(Self { headers: None });
		}
		let Some((snapshot, pools)) = api.next_pool_stake(parent_hash)? else {
			return Ok(Self { headers: None });
		};
		let headers = data_source.get_pool_stake_headers(snapshot, &pools, mc_hash).await?;
		Ok(Self { headers: Some(headers) })
	}
}

#[async_trait::async_trait]
impl sp_inherents::InherentDataProvider for SnapshotInherentDataProvider {
	async fn provide_inherent_data(
		&self,
		inherent_data: &mut sp_inherents::InherentData,
	) -> Result<(), sp_inherents::Error> {
		match &self.headers {
			Some(headers) => inherent_data.put_data(INHERENT_IDENTIFIER, headers),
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
