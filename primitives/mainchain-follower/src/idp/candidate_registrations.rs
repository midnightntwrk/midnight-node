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
use authority_selection_inherents::{RegisteredCandidate, RegisteredCandidatesSource};
use midnight_primitives_candidate_registrations::{
	ActiveRegistration, CandidateRegistrationsApi, INHERENT_IDENTIFIER, InherentError,
	RegistrationsObservation,
};
use parity_scale_codec::Decode;
use sidechain_domain::{
	CandidateKey, CandidateKeys, MainchainKeyHash, McBlockHash, McEpochNumber, SidechainPublicKey,
};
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

/// Reads the active registrations selection takes for a Cardano epoch.
type ActiveRegistrations<'a> = Box<
	dyn Fn(McEpochNumber) -> Result<Vec<ActiveRegistration>, Box<dyn Error + Send + Sync>>
		+ Send
		+ Sync
		+ 'a,
>;

/// The registered candidates committee selection takes: the pools the state of
/// the parent block holds as active at the epoch's snapshot, each weighted by
/// the stake Cardano delegates to it.
pub struct RegisteredCandidatesForSelection<'a> {
	active: ActiveRegistrations<'a>,
	data_source: &'a (dyn CandidateRegistrationsDataSource + Send + Sync),
}

impl<'a> RegisteredCandidatesForSelection<'a> {
	/// The active registrations in the state of `parent_hash`; none when the
	/// runtime has no registrations pallet.
	pub fn new<Block, C>(
		client: &'a C,
		data_source: &'a (dyn CandidateRegistrationsDataSource + Send + Sync),
		parent_hash: <Block as BlockT>::Hash,
	) -> Result<Self, Box<dyn Error + Send + Sync>>
	where
		Block: BlockT,
		C: ProvideRuntimeApi<Block> + Sync,
		C::Api: CandidateRegistrationsApi<Block>,
	{
		let has_api = client
			.runtime_api()
			.has_api::<dyn CandidateRegistrationsApi<Block>>(parent_hash)?;
		Ok(Self::from_fn(
			move |for_epoch| {
				if !has_api {
					return Ok(Vec::new());
				}
				match client.runtime_api().active_registrations(parent_hash, for_epoch)? {
					Some(active) => Ok(active),
					// Every node reads the same parent state, so they agree on
					// no registered candidates. What selection should do
					// instead is MIP Open Question 5.
					None => {
						log::warn!(
							"The registrations snapshot for Cardano epoch {for_epoch} is not \
							 complete: Cardano has not been read through to its start. \
							 Selecting no registered candidates."
						);
						Ok(Vec::new())
					},
				}
			},
			data_source,
		))
	}

	/// Active registrations read by `active`.
	pub fn from_fn(
		active: impl Fn(McEpochNumber) -> Result<Vec<ActiveRegistration>, Box<dyn Error + Send + Sync>>
		+ Send
		+ Sync
		+ 'a,
		data_source: &'a (dyn CandidateRegistrationsDataSource + Send + Sync),
	) -> Self {
		Self { active: Box::new(active), data_source }
	}
}

#[async_trait::async_trait]
impl RegisteredCandidatesSource for RegisteredCandidatesForSelection<'_> {
	/// The pools active at `for_epoch`'s snapshot that have stake in the epoch
	/// whose stake distribution backs `for_epoch`; a pool without it is left out.
	async fn get_registered_candidates(
		&self,
		for_epoch: McEpochNumber,
	) -> Result<Vec<RegisteredCandidate>, Box<dyn Error + Send + Sync>> {
		let active = (self.active)(for_epoch)?;
		if active.is_empty() {
			return Ok(Vec::new());
		}
		let pool_ids: Vec<MainchainKeyHash> =
			active.iter().map(|registration| registration.pool_id).collect();
		let stakes = self.data_source.get_registered_candidate_stake(for_epoch, &pool_ids).await?;

		Ok(active
			.iter()
			.filter_map(|registration| {
				Some(RegisteredCandidate {
					pool_id: registration.pool_id,
					cross_chain_pub_key: SidechainPublicKey(
						registration.cross_chain_pub_key.0.to_vec(),
					),
					keys: CandidateKeys(
						registration
							.keys
							.iter()
							.map(|(id, bytes)| CandidateKey { id: *id, bytes: bytes.clone() })
							.collect(),
					),
					stake: *stakes.get(&registration.pool_id)?,
				})
			})
			.collect())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use midnight_primitives_candidate_registrations::{
		CardanoTxPosition, CrossChainPublicKeyBytes, PoolTerms, RewardAddressBytes,
	};
	use sidechain_domain::StakeDelegation;
	use std::collections::BTreeMap;
	use std::sync::Mutex;

	/// Stake for the pools it was given, recording each query.
	struct Stakes {
		stakes: BTreeMap<MainchainKeyHash, StakeDelegation>,
		queries: Mutex<Vec<(McEpochNumber, Vec<MainchainKeyHash>)>>,
	}

	#[async_trait::async_trait]
	impl CandidateRegistrationsDataSource for Stakes {
		async fn get_registrations(
			&self,
			_validator_address: &str,
			_start_position: CardanoTxPosition,
			_up_to_block: &McBlockHash,
			_limit: u32,
		) -> Result<RegistrationsObservation, Box<dyn Error + Send + Sync>> {
			unimplemented!("not read by selection")
		}

		async fn get_registered_candidate_stake(
			&self,
			epoch: McEpochNumber,
			pool_ids: &[MainchainKeyHash],
		) -> Result<BTreeMap<MainchainKeyHash, StakeDelegation>, Box<dyn Error + Send + Sync>>
		{
			self.queries.lock().unwrap().push((epoch, pool_ids.to_vec()));
			Ok(self.stakes.clone())
		}
	}

	fn stakes(stakes: &[(u8, u64)]) -> Stakes {
		Stakes {
			stakes: stakes
				.iter()
				.map(|(pool, stake)| (MainchainKeyHash([*pool; 28]), StakeDelegation(*stake)))
				.collect(),
			queries: Mutex::new(Vec::new()),
		}
	}

	fn active(pool: u8) -> ActiveRegistration {
		ActiveRegistration {
			pool_id: MainchainKeyHash([pool; 28]),
			cross_chain_pub_key: CrossChainPublicKeyBytes([pool; 33]),
			keys: vec![(*b"aura", vec![pool; 32]), (*b"gran", vec![pool | 0x80; 32])],
			terms: PoolTerms { reward_address: RewardAddressBytes([pool; 32]), fixed_cost: 0 },
		}
	}

	#[tokio::test]
	async fn active_registrations_with_stake_are_candidates() {
		let data_source = stakes(&[(1, 100), (3, 300)]);
		let read_for = Mutex::new(Vec::new());
		let source = RegisteredCandidatesForSelection::from_fn(
			|for_epoch| {
				read_for.lock().unwrap().push(for_epoch);
				Ok(vec![active(1), active(2), active(3)])
			},
			&data_source,
		);

		let candidates = source.get_registered_candidates(McEpochNumber(7)).await.unwrap();

		assert_eq!(
			candidates,
			vec![
				RegisteredCandidate {
					pool_id: MainchainKeyHash([1; 28]),
					cross_chain_pub_key: SidechainPublicKey(vec![1; 33]),
					keys: CandidateKeys(vec![
						CandidateKey { id: *b"aura", bytes: vec![1; 32] },
						CandidateKey { id: *b"gran", bytes: vec![0x81; 32] },
					]),
					stake: StakeDelegation(100),
				},
				RegisteredCandidate {
					pool_id: MainchainKeyHash([3; 28]),
					cross_chain_pub_key: SidechainPublicKey(vec![3; 33]),
					keys: CandidateKeys(vec![
						CandidateKey { id: *b"aura", bytes: vec![3; 32] },
						CandidateKey { id: *b"gran", bytes: vec![0x83; 32] },
					]),
					stake: StakeDelegation(300),
				},
			]
		);
		assert_eq!(
			*data_source.queries.lock().unwrap(),
			vec![(
				McEpochNumber(7),
				vec![
					MainchainKeyHash([1; 28]),
					MainchainKeyHash([2; 28]),
					MainchainKeyHash([3; 28])
				]
			)]
		);
		assert_eq!(*read_for.lock().unwrap(), vec![McEpochNumber(7)]);
	}

	#[tokio::test]
	async fn no_active_registrations_need_no_stake() {
		let data_source = stakes(&[(1, 100)]);
		let source = RegisteredCandidatesForSelection::from_fn(|_| Ok(vec![]), &data_source);

		assert_eq!(source.get_registered_candidates(McEpochNumber(7)).await.unwrap(), vec![]);
		assert!(data_source.queries.lock().unwrap().is_empty());
	}
}
