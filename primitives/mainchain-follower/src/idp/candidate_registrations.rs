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
use authority_selection_inherents::{
	RegisteredCandidate, RegisteredCandidates, RegisteredCandidatesSource,
};
use midnight_primitives_candidate_registrations::{
	CandidateRegistrationsApi, INHERENT_IDENTIFIER, InherentError, RegistrationsObservation,
};
use midnight_primitives_snapshot::{SelectionCandidate, SnapshotApi};
use parity_scale_codec::Decode;
use sidechain_domain::{
	CandidateKey, CandidateKeys, McBlockHash, McEpochNumber, SidechainPublicKey, StakeDelegation,
};
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_runtime::traits::Block as BlockT;
use std::error::Error;
use std::sync::atomic::{AtomicU32, Ordering};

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

/// Reads the registered candidates selection takes for a Cardano epoch.
type SelectionSource<'a> = Box<
	dyn Fn(McEpochNumber) -> Result<RegisteredCandidates, Box<dyn Error + Send + Sync>>
		+ Send
		+ Sync
		+ 'a,
>;

/// The registered candidates committee selection takes (MIP rule 24): those of the epoch's
/// stake snapshot in the state of the parent block, each weighted by its virtual stake.
///
/// Every node reads the same consensus-checked snapshot, so all of them select from the same
/// candidates (rule 26); no node reads stake from its own db-sync.
pub struct RegisteredCandidatesForSelection<'a> {
	candidates: SelectionSource<'a>,
}

impl<'a> RegisteredCandidatesForSelection<'a> {
	/// The snapshot's candidates in the state of `parent_hash`; none when the runtime has
	/// no snapshot pallet.
	pub fn new<Block, C>(
		client: &'a C,
		parent_hash: <Block as BlockT>::Hash,
	) -> Result<Self, Box<dyn Error + Send + Sync>>
	where
		Block: BlockT,
		C: ProvideRuntimeApi<Block> + Sync,
		C::Api: SnapshotApi<Block>,
	{
		let has_api = client.runtime_api().has_api::<dyn SnapshotApi<Block>>(parent_hash)?;
		Ok(Self::from_fn(move |for_epoch| {
			if !has_api {
				return Ok(RegisteredCandidates::default());
			}
			let first_time_for_epoch = first_time_for_epoch(for_epoch);
			match client.runtime_api().selection_candidates(parent_hash, for_epoch)? {
				Some(selection) => {
					if selection.snapshot != for_epoch && first_time_for_epoch {
						log::info!(
							"The stake snapshot of Cardano epoch {for_epoch} is not ready; \
							 selecting from snapshot {} instead.",
							selection.snapshot
						);
					}
					Ok(RegisteredCandidates {
						snapshot: Some(selection.snapshot),
						candidates: selection
							.candidates
							.into_iter()
							.map(registered_candidate)
							.collect(),
					})
				},
				// Every node reads the same parent state, so they agree on no registered
				// candidates.
				None => {
					if first_time_for_epoch {
						log::warn!(
							"No stake snapshot is ready for Cardano epoch {for_epoch} or earlier. \
							 Selecting no registered candidates."
						);
					}
					Ok(RegisteredCandidates::default())
				},
			}
		}))
	}

	/// Candidates read by `candidates`.
	pub fn from_fn(
		candidates: impl Fn(McEpochNumber) -> Result<RegisteredCandidates, Box<dyn Error + Send + Sync>>
		+ Send
		+ Sync
		+ 'a,
	) -> Self {
		Self { candidates: Box::new(candidates) }
	}
}

/// The Cardano epoch selection last read candidates for, so that a snapshot that is not
/// ready is reported once per epoch, not on every block that builds selection inputs.
static LAST_SELECTION_EPOCH: AtomicU32 = AtomicU32::new(u32::MAX);

/// Whether `for_epoch` differs from the epoch selection read candidates for last time.
fn first_time_for_epoch(for_epoch: McEpochNumber) -> bool {
	LAST_SELECTION_EPOCH.swap(for_epoch.0, Ordering::Relaxed) != for_epoch.0
}

/// A snapshot's candidate as Ariadne takes it: virtual stake in place of ADA stake.
fn registered_candidate(candidate: SelectionCandidate) -> RegisteredCandidate {
	RegisteredCandidate {
		pool_id: candidate.pool_id,
		cross_chain_pub_key: SidechainPublicKey(candidate.cross_chain_pub_key),
		keys: CandidateKeys(
			candidate
				.keys
				.into_iter()
				.map(|(id, bytes)| CandidateKey { id, bytes })
				.collect(),
		),
		stake: StakeDelegation(candidate.virtual_stake),
	}
}

#[async_trait::async_trait]
impl RegisteredCandidatesSource for RegisteredCandidatesForSelection<'_> {
	async fn get_registered_candidates(
		&self,
		for_epoch: McEpochNumber,
	) -> Result<RegisteredCandidates, Box<dyn Error + Send + Sync>> {
		(self.candidates)(for_epoch)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use sidechain_domain::MainchainKeyHash;

	fn candidate(pool: u8, virtual_stake: u64) -> SelectionCandidate {
		SelectionCandidate {
			pool_id: MainchainKeyHash([pool; 28]),
			virtual_stake,
			cross_chain_pub_key: vec![pool; 33],
			keys: vec![(*b"aura", vec![pool; 32]), (*b"gran", vec![pool | 0x80; 32])],
		}
	}

	#[test]
	fn a_snapshot_candidate_enters_selection_with_its_virtual_stake() {
		assert_eq!(
			registered_candidate(candidate(1, 3_900_000_000)),
			RegisteredCandidate {
				pool_id: MainchainKeyHash([1; 28]),
				cross_chain_pub_key: SidechainPublicKey(vec![1; 33]),
				keys: CandidateKeys(vec![
					CandidateKey { id: *b"aura", bytes: vec![1; 32] },
					CandidateKey { id: *b"gran", bytes: vec![0x81; 32] },
				]),
				stake: StakeDelegation(3_900_000_000),
			}
		);
	}

	#[tokio::test]
	async fn selection_reads_the_candidates_for_the_epoch_it_selects_for() {
		let read_for = std::sync::Mutex::new(Vec::new());
		let source = RegisteredCandidatesForSelection::from_fn(|for_epoch| {
			read_for.lock().unwrap().push(for_epoch);
			Ok(RegisteredCandidates {
				snapshot: Some(McEpochNumber(6)),
				candidates: vec![registered_candidate(candidate(1, 10))],
			})
		});
		let selected = source.get_registered_candidates(McEpochNumber(7)).await.unwrap();
		assert_eq!(selected.candidates.len(), 1);
		assert_eq!(selected.snapshot, Some(McEpochNumber(6)));
		assert_eq!(*read_for.lock().unwrap(), vec![McEpochNumber(7)]);
	}
}

#[cfg(test)]
mod reporting {
	use super::*;

	#[test]
	fn an_epoch_is_reported_once_until_the_epoch_changes() {
		// Epochs no other test selects for, since the state is process-wide.
		assert!(first_time_for_epoch(McEpochNumber(900_001)));
		assert!(!first_time_for_epoch(McEpochNumber(900_001)));
		assert!(first_time_for_epoch(McEpochNumber(900_002)));
		assert!(!first_time_for_epoch(McEpochNumber(900_002)));
	}
}
