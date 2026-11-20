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

use crate::CandidateRegistrationsDataSource;
use midnight_primitives_candidate_registrations::{CardanoTxPosition, RegistrationsObservation};
use sidechain_domain::{MainchainKeyHash, McBlockHash, McEpochNumber, StakeDelegation};
use std::collections::BTreeMap;

/// A Cardano with no registrations on it.
#[derive(Clone, Debug, Default)]
pub struct CandidateRegistrationsDataSourceMock;

impl CandidateRegistrationsDataSourceMock {
	pub fn new() -> Self {
		Self
	}
}

#[async_trait::async_trait]
impl CandidateRegistrationsDataSource for CandidateRegistrationsDataSourceMock {
	async fn get_registrations(
		&self,
		_validator_address: &str,
		start_position: CardanoTxPosition,
		_up_to_block: &McBlockHash,
		_limit: u32,
	) -> Result<RegistrationsObservation, Box<dyn std::error::Error + Send + Sync>> {
		Ok(RegistrationsObservation {
			registrations: Vec::new(),
			next_position: start_position,
			read_through_epoch: None,
		})
	}

	async fn get_registered_candidate_stake(
		&self,
		_epoch: McEpochNumber,
		_pool_ids: &[MainchainKeyHash],
	) -> Result<BTreeMap<MainchainKeyHash, StakeDelegation>, Box<dyn std::error::Error + Send + Sync>>
	{
		Ok(BTreeMap::new())
	}
}
