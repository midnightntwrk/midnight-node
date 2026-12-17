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

use crate::NightStakingDataSource;
use midnight_primitives_night_staking::{CardanoTxPosition, LockObservation};
use sidechain_domain::McBlockHash;

/// A Cardano with no locks on it.
#[derive(Clone, Debug, Default)]
pub struct NightStakingDataSourceMock;

impl NightStakingDataSourceMock {
	pub fn new() -> Self {
		Self
	}
}

#[async_trait::async_trait]
impl NightStakingDataSource for NightStakingDataSourceMock {
	async fn get_lock_events(
		&self,
		_validator_address: &str,
		start_position: CardanoTxPosition,
		_up_to_block: &McBlockHash,
		_limit: u32,
	) -> Result<LockObservation, Box<dyn std::error::Error + Send + Sync>> {
		Ok(LockObservation {
			events: Vec::new(),
			next_position: start_position,
			read_through_epoch: None,
		})
	}
}
