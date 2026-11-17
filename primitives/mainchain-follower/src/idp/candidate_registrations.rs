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

//! Candidate Registrations Inherent Data Provider

use crate::CandidateRegistrationsDataSource;
use midnight_primitives_candidate_registrations::{
	CandidateRegistrationsApi, INHERENT_IDENTIFIER, InherentError, RegistrationsObservation,
};
use parity_scale_codec::Decode;
use sidechain_domain::McBlockHash;
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_runtime::traits::Block as BlockT;
use std::error::Error;

/// Registration deposits observed on Cardano since the runtime's cursor.
///
/// `None` provides no inherent data, so the runtime neither creates nor
/// requires the registration inherent.
pub struct CandidateRegistrationsInherentDataProvider {
	pub observation: Option<RegistrationsObservation>,
}

impl CandidateRegistrationsInherentDataProvider {
	/// Observes deposits up to `mc_hash`, starting at the cursor stored in the
	/// state of `parent_hash` and bounded by the limit the runtime publishes.
	///
	/// Observes nothing when the runtime has no registrations pallet, or when
	/// no validator address is configured for it.
	pub async fn new<Block, C>(
		client: &C,
		data_source: &(dyn CandidateRegistrationsDataSource + Send + Sync),
		parent_hash: <Block as BlockT>::Hash,
		mc_hash: &McBlockHash,
	) -> Result<Self, Box<dyn Error + Send + Sync>>
	where
		Block: BlockT,
		C: ProvideRuntimeApi<Block>,
		C::Api: CandidateRegistrationsApi<Block>,
	{
		let api = client.runtime_api();
		if !api.has_api::<dyn CandidateRegistrationsApi<Block>>(parent_hash)? {
			return Ok(Self { observation: None });
		}

		let validator_address = String::from_utf8(api.validator_address(parent_hash)?)?;
		if validator_address.is_empty() {
			return Ok(Self { observation: None });
		}

		let start_position = api.next_cardano_position(parent_hash)?;
		let limit = api.max_registration_events_per_block(parent_hash)?;

		let observation = data_source
			.get_registrations(&validator_address, start_position, mc_hash, limit)
			.await?;

		Ok(Self { observation: Some(observation) })
	}
}

#[async_trait::async_trait]
impl sp_inherents::InherentDataProvider for CandidateRegistrationsInherentDataProvider {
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
