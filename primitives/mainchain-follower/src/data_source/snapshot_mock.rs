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

use crate::SnapshotDataSource;
use midnight_primitives_snapshot::{PoolStakeHeaders, StakeRow, StakeRowsRequest};
use sidechain_domain::{MainchainKeyHash, McBlockHash, McEpochNumber};

/// A Cardano with no stake: every pool has none, and an empty certificate.
#[derive(Clone, Debug, Default)]
pub struct SnapshotDataSourceMock;

impl SnapshotDataSourceMock {
	pub fn new() -> Self {
		Self
	}
}

#[async_trait::async_trait]
impl SnapshotDataSource for SnapshotDataSourceMock {
	async fn get_pool_stake_headers(
		&self,
		snapshot: McEpochNumber,
		pools: &[MainchainKeyHash],
		_up_to_block: &McBlockHash,
	) -> Result<PoolStakeHeaders, Box<dyn std::error::Error + Send + Sync>> {
		Ok(PoolStakeHeaders {
			snapshot,
			pools: pools
				.iter()
				.map(|pool_id| midnight_primitives_snapshot::PoolStakeHeader {
					pool_id: *pool_id,
					ada: 0,
					delegator_count: 0,
					status: midnight_primitives_snapshot::PoolStatus::Registered,
					margin: (0, 1),
					owners: Vec::new(),
				})
				.collect(),
		})
	}

	async fn get_stake_rows(
		&self,
		_request: &StakeRowsRequest,
		_up_to_block: &McBlockHash,
	) -> Result<Vec<StakeRow>, Box<dyn std::error::Error + Send + Sync>> {
		Ok(Vec::new())
	}
}
