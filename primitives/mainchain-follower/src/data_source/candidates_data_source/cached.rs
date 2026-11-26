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

//! Provides caches for call which results are immutable,
//! like epoch candidates queries made by inherent data producers.
//! Also provides a way of batching and caching incoming transactions,
//! to allow efficient queries when syncing the chain.

use super::{CandidatesDataSourceImpl, assemble_observation, db_model, registration_policy_id};
use crate::CandidateRegistrationsDataSource;
use async_trait::async_trait;
use authority_selection_inherents::*;
use figment::{Figment, providers::Env};
use log::info;
use lru::LruCache;
use midnight_primitives_candidate_registrations::{CardanoTxPosition, RegistrationsObservation};
use serde::Deserialize;
use sidechain_domain::*;
use std::{
	collections::BTreeMap,
	error::Error,
	sync::{Arc, Mutex},
};

pub type ArcMut<T> = Arc<Mutex<T>>;

/// How many registration deposits to hold in the read-ahead buffer.
const MAX_BUFFERED_DEPOSITS: usize = 10_000;

type AriadneParametersCacheKey = (McEpochNumber, PolicyId, PolicyId);
type CandidatesCacheKey = (McEpochNumber, String);
pub struct CandidateDataSourceCached {
	inner: CandidatesDataSourceImpl,
	get_ariadne_parameters_for_epoch_cache:
		ArcMut<LruCache<AriadneParametersCacheKey, AriadneParameters>>,
	get_candidates_for_epoch_cache:
		ArcMut<LruCache<CandidatesCacheKey, Vec<CandidateRegistrations>>>,
	get_epoch_nonce_for_epoch_cache: ArcMut<LruCache<McEpochNumber, Option<EpochNonce>>>,
	deposit_buffer: ArcMut<Option<DepositBuffer>>,
	security_parameter: u32,
	highest_seen_stable_epoch: ArcMut<Option<McEpochNumber>>,
}

/// One block's worth of question about registration deposits.
struct DepositRequest<'a> {
	validator_address: &'a str,
	registration_policy_id: &'a PolicyId,
	start_position: CardanoTxPosition,
	/// Number of the Cardano block the caller named as its tip.
	tip_block_no: u32,
	limit: u32,
}

impl DepositRequest<'_> {
	/// First position past the range the caller asked about. Positions are
	/// ordered by `(block_no, tx_index_in_block)`, so this is the start of the
	/// block after the caller's tip.
	fn end(&self) -> CardanoTxPosition {
		CardanoTxPosition::new(self.tip_block_no.saturating_add(1), 0)
	}
}

/// Registration deposits read ahead of any one caller's tip.
///
/// Rows are kept as they came out of db-sync rather than decoded, so that a
/// datum this node cannot decode is a stall the caller is told about at the
/// position it occurs — exactly as an unbuffered query would have reported it
/// — instead of a hole in the buffer that has to be described separately.
struct DepositBuffer {
	/// Also determines the policy id the deposits were filtered by.
	validator_address: String,
	/// Earliest position the buffer is authoritative for.
	from: CardanoTxPosition,
	/// First position it is *not* authoritative for: every deposit below this
	/// one and at or after `from` is in `rows`.
	below: CardanoTxPosition,
	rows: Vec<db_model::RegistrationDepositRow>,
	/// The first block of each Cardano epoch, ascending, for the blocks from
	/// just before `from` through `epochs_through`: what the epoch read through
	/// is answered from without db-sync.
	epoch_starts: Vec<(u32, McEpochNumber)>,
	/// The last block `epoch_starts` covers.
	epochs_through: u32,
}

impl DepositBuffer {
	/// The epoch of block `block_no`, if the buffer covers it.
	fn epoch_of(&self, block_no: u32) -> Option<McEpochNumber> {
		if block_no > self.epochs_through {
			return None;
		}
		self.epoch_starts
			.iter()
			.rev()
			.find(|(start, _)| *start <= block_no)
			.map(|(_, epoch)| *epoch)
	}

	/// Whether this buffer was filled from the place `request` is asking about.
	fn answers_for(&self, request: &DepositRequest<'_>) -> bool {
		self.validator_address == request.validator_address
	}

	/// Answers `request` from the buffer, or `None` if the buffer cannot.
	///
	/// Two things make an answer possible. Either the buffer reaches past the
	/// caller's tip, in which case it holds every deposit the caller could be
	/// told about; or it holds a full batch before running out, in which case
	/// the caller's limit truncates the answer before the buffer's own edge
	/// could affect it. Anything else, and the deposits beyond the edge might
	/// have changed what the caller is owed.
	fn serve(&self, request: &DepositRequest<'_>) -> Option<RegistrationsObservation> {
		if !self.answers_for(request) || request.start_position < self.from {
			return None;
		}

		let known_through = self.below.min(request.end());
		let rows: Vec<_> = self
			.rows
			.iter()
			.filter(|row| (request.start_position..known_through).contains(&row.position()))
			.take(request.limit as usize)
			.cloned()
			.collect();

		if self.below >= request.end() || rows.len() == request.limit as usize {
			Some(assemble_observation(
				rows,
				request.start_position,
				request.tip_block_no,
				request.limit,
			))
		} else {
			None
		}
	}
}

#[async_trait]
impl AuthoritySelectionDataSource for CandidateDataSourceCached {
	async fn get_ariadne_parameters(
		&self,
		epoch: McEpochNumber,
		d_parameter_policy: PolicyId,
		permissioned_candidates_policy: PolicyId,
	) -> Result<AriadneParameters, Box<dyn std::error::Error + Send + Sync>> {
		if self.can_use_caching_for_request(epoch).await? {
			self.get_ariadne_parameters_with_caching(
				epoch,
				d_parameter_policy,
				permissioned_candidates_policy,
			)
			.await
		} else {
			self.inner
				.get_ariadne_parameters(epoch, d_parameter_policy, permissioned_candidates_policy)
				.await
		}
	}

	async fn get_candidates(
		&self,
		epoch: McEpochNumber,
		committee_candidate_address: MainchainAddress,
	) -> Result<Vec<CandidateRegistrations>, Box<dyn std::error::Error + Send + Sync>> {
		if self.can_use_caching_for_request(epoch).await? {
			self.get_candidates_with_caching(epoch, committee_candidate_address).await
		} else {
			self.inner.get_candidates(epoch, committee_candidate_address).await
		}
	}

	async fn get_epoch_nonce(
		&self,
		epoch: McEpochNumber,
	) -> Result<Option<EpochNonce>, Box<dyn std::error::Error + Send + Sync>> {
		if let Ok(mut cache) = self.get_epoch_nonce_for_epoch_cache.lock()
			&& let Some(resp) = cache.get(&epoch)
		{
			log::debug!("Serving cached epoch nonce for epoch: {:?}", epoch.0);
			return Ok(resp.clone());
		}

		let response = self.inner.get_epoch_nonce(epoch).await?;
		// Only cache a present nonce. A `None` here means the db-sync `epoch_param`
		// row for this epoch hasn't been populated yet; caching it would pin the
		// miss and keep serving `None` even after the row lands.
		if response.is_some()
			&& let Ok(mut cache) = self.get_epoch_nonce_for_epoch_cache.lock()
		{
			log::debug!("Caching epoch nonce for epoch: {:?}", epoch.0);
			cache.put(epoch, response.clone());
		}
		Ok(response)
	}

	async fn data_epoch(
		&self,
		for_epoch: McEpochNumber,
	) -> Result<McEpochNumber, Box<dyn std::error::Error + Send + Sync>> {
		self.inner.data_epoch(for_epoch).await
	}
}

/// Registrations are served from a buffer read ahead of the caller's tip.
///
/// An LRU on the arguments would almost never hit, because the cursor moves
/// with every block a registration is applied in. What repeats is not the
/// question but the *answer*: a block asks for at most a handful of deposits,
/// and the deposits that exist were all on Cardano long before any of them was
/// asked for.
///
/// So a miss reads to the newest Cardano block that cannot be rolled back,
/// rather than to the tip the caller named, and keeps what it finds. A node
/// replaying months of history names Cardano references that are months old
/// and advances over a few blocks of Cardano at a time; reading ahead to its
/// own reference would read ahead by nothing. Reading ahead to where Cardano
/// *is* turns that replay into one query.
#[async_trait]
impl CandidateRegistrationsDataSource for CandidateDataSourceCached {
	async fn get_registrations(
		&self,
		validator_address: &str,
		start_position: CardanoTxPosition,
		up_to_block: &McBlockHash,
		limit: u32,
	) -> Result<RegistrationsObservation, Box<dyn std::error::Error + Send + Sync>> {
		if limit as usize > MAX_BUFFERED_DEPOSITS {
			// The buffer could not answer a batch this size even when full, so
			// there is nothing to gain by filling it.
			return self
				.inner
				.get_registrations(validator_address, start_position, up_to_block, limit)
				.await;
		}

		let registration_policy_id = &registration_policy_id(validator_address)?;
		let tip_block_no = self.inner.tip_block_number(up_to_block).await?.0;
		let request = DepositRequest {
			validator_address,
			registration_policy_id,
			start_position,
			tip_block_no,
			limit,
		};

		self.discard_deposits_from_elsewhere(&request);
		let observation = match self.serve_buffered_deposits(&request) {
			Some(observation) => Some(observation),
			None => {
				let buffer = self.read_deposits_ahead(&request).await?;
				let observation = buffer.serve(&request);
				if let Ok(mut cached) = self.deposit_buffer.lock() {
					*cached = Some(buffer);
				}
				observation
			},
		};

		match observation {
			Some(mut observation) => {
				let next = observation.next_position;
				observation.read_through_epoch =
					match next.block_no.checked_sub(1).and_then(|block| self.buffered_epoch(block))
					{
						Some(epoch) => Some(epoch),
						None => self.inner.read_through_epoch(next).await?,
					};
				Ok(observation)
			},
			// Unreachable: a buffer filled from this very request either
			// reaches past its tip or holds more rows than its limit. Asking
			// db-sync again is a wasted query; panicking on the authoring path
			// would be worse.
			None => {
				log::warn!("Read-ahead buffer could not answer the request that filled it");
				self.inner
					.get_registrations(validator_address, start_position, up_to_block, limit)
					.await
			},
		}
	}

	async fn get_registered_candidate_stake(
		&self,
		epoch: McEpochNumber,
		pool_ids: &[MainchainKeyHash],
	) -> Result<BTreeMap<MainchainKeyHash, StakeDelegation>, Box<dyn std::error::Error + Send + Sync>>
	{
		self.inner.get_registered_candidate_stake(epoch, pool_ids).await
	}
}

#[derive(Debug, Clone, Deserialize)]
pub struct CandidateDataSourceCacheConfig {
	pub cardano_security_parameter: u32,
}

impl CandidateDataSourceCacheConfig {
	pub fn from_env() -> std::result::Result<Self, Box<dyn Error + Send + Sync + 'static>> {
		let config: Self = Figment::new()
			.merge(Env::raw())
			.extract()
			.map_err(|e| format!("Failed to read candidates data source config: {e}"))?;
		info!("Using candidate data source configuration: {config:?}");
		Ok(config)
	}
}

impl CandidateDataSourceCached {
	pub fn new(
		inner: CandidatesDataSourceImpl,
		candidates_for_epoch_cache_size: usize,
		security_parameter: u32,
	) -> Self {
		Self {
			inner,
			get_ariadne_parameters_for_epoch_cache: Arc::new(Mutex::new(LruCache::new(
				candidates_for_epoch_cache_size.try_into().unwrap(),
			))),
			get_candidates_for_epoch_cache: Arc::new(Mutex::new(LruCache::new(
				candidates_for_epoch_cache_size.try_into().unwrap(),
			))),
			get_epoch_nonce_for_epoch_cache: Arc::new(Mutex::new(LruCache::new(
				candidates_for_epoch_cache_size.try_into().unwrap(),
			))),
			deposit_buffer: Arc::new(Mutex::new(None)),
			security_parameter,
			highest_seen_stable_epoch: Arc::new(Mutex::new(None)),
		}
	}

	pub fn new_from_env(
		inner: CandidatesDataSourceImpl,
		candidates_for_epoch_cache_size: usize,
	) -> std::result::Result<Self, Box<dyn Error + Send + Sync + 'static>> {
		let config = CandidateDataSourceCacheConfig::from_env()?;
		Ok(Self::new(inner, candidates_for_epoch_cache_size, config.cardano_security_parameter))
	}

	/// Empties the buffer when the validator address or the Registration policy
	/// has moved.
	///
	/// A runtime upgrade can change either, and deposits read under the old one
	/// are not a stale answer to the new question — they are deposits from
	/// somewhere else entirely. Dropping them here, rather than leaving
	/// [`DepositBuffer::serve`] to keep declining them, means nothing can read
	/// them and the memory goes back even if the read that replaces them
	/// fails.
	fn discard_deposits_from_elsewhere(&self, request: &DepositRequest<'_>) {
		if let Ok(mut buffer) = self.deposit_buffer.lock()
			&& buffer.as_ref().is_some_and(|buffered| !buffered.answers_for(request))
		{
			log::info!(
				"Candidates validator address or Registration policy changed; \
				 dropping buffered registration deposits"
			);
			*buffer = None;
		}
	}

	fn buffered_epoch(&self, block_no: u32) -> Option<McEpochNumber> {
		self.deposit_buffer.lock().ok()?.as_ref()?.epoch_of(block_no)
	}

	fn serve_buffered_deposits(
		&self,
		request: &DepositRequest<'_>,
	) -> Option<RegistrationsObservation> {
		self.deposit_buffer.lock().ok()?.as_ref()?.serve(request)
	}

	/// Reads every deposit from the caller's cursor to the newest Cardano
	/// block that cannot be rolled back, or to the caller's own tip if that is
	/// somehow newer still.
	///
	/// The result always answers `request`. Either the read reached the end of
	/// its range, so it covers the caller's tip; or it filled up, and a buffer
	/// of [`MAX_BUFFERED_DEPOSITS`] holds far more than the batch limit a
	/// block can carry, so the limit truncates the answer first.
	async fn read_deposits_ahead(
		&self,
		request: &DepositRequest<'_>,
	) -> Result<DepositBuffer, Box<dyn std::error::Error + Send + Sync>> {
		let stable_block_no =
			self.inner.latest_stable_block_no(self.security_parameter).await?.unwrap_or(0);
		let end_block_no = stable_block_no.max(request.tip_block_no);

		let rows = self
			.inner
			.registration_deposits(
				request.validator_address,
				request.registration_policy_id,
				request.start_position,
				end_block_no,
				MAX_BUFFERED_DEPOSITS as u32,
			)
			.await?;

		let below = if rows.len() == MAX_BUFFERED_DEPOSITS {
			// Filled up before the end of the range: nothing is known about
			// what comes after the last row.
			rows.last().map_or(request.start_position, |row| row.position().next())
		} else {
			CardanoTxPosition::new(end_block_no.saturating_add(1), 0)
		};

		log::debug!(
			"Buffered {} registration deposit(s) from {} below {below}",
			rows.len(),
			request.start_position,
		);

		let epochs_from = request.start_position.block_no.saturating_sub(1);
		let epoch_starts = self.inner.epoch_starts(epochs_from, end_block_no).await?;

		Ok(DepositBuffer {
			validator_address: request.validator_address.to_string(),
			from: request.start_position,
			below,
			rows,
			epoch_starts,
			epochs_through: end_block_no,
		})
	}

	async fn get_candidates_with_caching(
		&self,
		epoch: McEpochNumber,
		committee_candidate_address: MainchainAddress,
	) -> Result<Vec<CandidateRegistrations>, Box<dyn std::error::Error + Send + Sync>> {
		log::debug!("get_candidates_with_caching({:?})", epoch.0);
		let key = (epoch, committee_candidate_address.to_string());
		if let Ok(mut cache) = self.get_candidates_for_epoch_cache.lock()
			&& let Some(resp) = cache.get(&key)
		{
			log::debug!("Serving cached candidates for epoch: {:?}", epoch.0);
			return Ok(resp.clone());
		}

		let response = self.inner.get_candidates(epoch, committee_candidate_address).await?;
		if let Ok(mut cache) = self.get_candidates_for_epoch_cache.lock() {
			log::debug!("Caching candidates for epoch: {:?}", epoch.0);
			cache.put(key, response.clone());
		}
		Ok(response)
	}

	// Use only for stable epochs
	async fn get_ariadne_parameters_with_caching(
		&self,
		epoch: McEpochNumber,
		d_parameter_validator: PolicyId,
		permissioned_candidates_validator: PolicyId,
	) -> Result<AriadneParameters, Box<dyn std::error::Error + Send + Sync>> {
		log::debug!("get_ariadne_parameters_with_caching({:?})", epoch.0);
		let key = (epoch, d_parameter_validator.clone(), permissioned_candidates_validator.clone());
		if let Ok(mut cache) = self.get_ariadne_parameters_for_epoch_cache.lock()
			&& let Some(resp) = cache.get(&key)
		{
			log::debug!("Serving cached ariadne parameters for epoch: {:?}", epoch.0);
			return Ok(resp.clone());
		}

		let response = self
			.inner
			.get_ariadne_parameters(epoch, d_parameter_validator, permissioned_candidates_validator)
			.await?;
		if let Ok(mut cache) = self.get_ariadne_parameters_for_epoch_cache.lock() {
			log::debug!("Caching ariadne parameters for epoch: {:?}", epoch.0);
			cache.put(key, response.clone());
		}
		Ok(response)
	}

	async fn can_use_caching_for_request(
		&self,
		request_epoch: McEpochNumber,
	) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
		let data_epoch = self.inner.data_epoch(request_epoch).await?;
		if let Ok(stable_epoch) = self.highest_seen_stable_epoch.lock()
			&& stable_epoch.is_some_and(|stable_epoch| stable_epoch >= data_epoch)
		{
			return Ok(true);
		}
		match db_model::get_latest_stable_epoch(&self.inner.pool, self.security_parameter).await? {
			Some(stable_epoch) => {
				let stable_epoch = McEpochNumber(stable_epoch.0);
				if let Ok(mut highest_seen_stable_epoch) = self.highest_seen_stable_epoch.lock() {
					*highest_seen_stable_epoch = Some(stable_epoch);
				}
				Ok(data_epoch <= stable_epoch)
			},
			None => Ok(false),
		}
	}
}

/// Lock events are not buffered: they are read straight from db-sync.
#[async_trait]
impl crate::NightStakingDataSource for CandidateDataSourceCached {
	async fn get_lock_events(
		&self,
		validator_address: &str,
		start_position: midnight_primitives_night_staking::CardanoTxPosition,
		up_to_block: &McBlockHash,
		limit: u32,
	) -> Result<
		midnight_primitives_night_staking::LockObservation,
		Box<dyn std::error::Error + Send + Sync>,
	> {
		crate::NightStakingDataSource::get_lock_events(
			&self.inner,
			validator_address,
			start_position,
			up_to_block,
			limit,
		)
		.await
	}
}

/// Snapshot headers are read once per snapshot, so they are not cached.
#[async_trait]
impl crate::SnapshotDataSource for CandidateDataSourceCached {
	async fn get_pool_stake_headers(
		&self,
		snapshot: McEpochNumber,
		pools: &[MainchainKeyHash],
		up_to_block: &McBlockHash,
	) -> Result<
		midnight_primitives_snapshot::PoolStakeHeaders,
		Box<dyn std::error::Error + Send + Sync>,
	> {
		crate::SnapshotDataSource::get_pool_stake_headers(&self.inner, snapshot, pools, up_to_block)
			.await
	}

	async fn get_stake_rows(
		&self,
		request: &midnight_primitives_snapshot::StakeRowsRequest,
		up_to_block: &McBlockHash,
	) -> Result<Vec<midnight_primitives_snapshot::StakeRow>, Box<dyn std::error::Error + Send + Sync>>
	{
		crate::SnapshotDataSource::get_stake_rows(&self.inner, request, up_to_block).await
	}
}
