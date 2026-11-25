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
use crate::CandidateRegistrationsDataSource;
use crate::data_source::metrics::{MidnightDataSourceMetrics, start_sub_query_timer};
use crate::db::MultiAssetCache;
use authority_selection_inherents::*;

use db_sync_sqlx::{Asset, EpochNumber};
use partner_chains_plutus_data::permissioned_candidates::PermissionedCandidateDatums;
use sidechain_domain::*;
use sqlx::PgPool;

use db_sync_sqlx::{Address, Asset, BlockNumber, EpochNumber};
use midnight_primitives_candidate_registrations::{
	CardanoTxPosition, CrchHash, ObservedRegistration, RegistrationEvent, RegistrationNode,
	RegistrationsObservation,
};
use partner_chains_plutus_data::permissioned_candidates::PermissionedCandidateDatums;
use registration_datum::{ActiveNode, Node, attributes_bytes, decode_node};
use sidechain_domain::*;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};

use std::error::Error;
use std::sync::Mutex;

pub mod cached;
mod db_model;
pub mod night_staking;
pub mod registration_datum;
pub mod snapshot;

#[cfg(test)]
mod tests;

/// How many consecutive Cardano blocks to resolve the number of at a time.
///
/// Resolving one hash and resolving a run of them cost the same query, and a
/// node asks about Cardano forwards: a replay walks the references its blocks
/// carry, a caught-up node follows the tip. Ten thousand is a couple of days
/// of Cardano for well under a megabyte, so the lookup that cannot be read
/// ahead — each block naming a reference of its own — is paid once per window
/// instead of once per block.
const BLOCK_NUMBER_WINDOW: u32 = 10_000;

/// When the resolved block numbers outgrow this, they are dropped and re-read.
/// Two windows' worth leaves room for the run a node is working through and
/// the one before it, which is what re-verifying an older block reaches into.
const MAX_RESOLVED_BLOCK_NUMBERS: usize = 2 * BLOCK_NUMBER_WINDOW as usize;

/// Db-Sync data source serving data for Partner Chain committee selection
pub struct CandidatesDataSourceImpl {
	/// Postgres connection pool
	pool: PgPool,
	/// Prometheus metrics client
	metrics_opt: Option<MidnightDataSourceMetrics>,
	/// Cache for resolving multi_asset.id from (policy, name) pairs
	multi_asset_cache: MultiAssetCache,
	/// Cache for resolving a Cardano block hash to its block number
	block_numbers: Mutex<HashMap<McBlockHash, BlockNumber>>,
	/// The last block whose epoch was asked for: a caught-up node asks about
	/// the same block for every Midnight block until Cardano moves on.
	last_block_epoch: Mutex<Option<(u32, McEpochNumber)>>,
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

	// Always empty: registered candidates no longer reach Ariadne this way.
	//
	// This used to re-read every unspent output at the candidates address on every
	// epoch's selection and re-derive the candidate set from it. That path is gone.
	// Registrations are observed once, as deposits since a cursor
	// (`CandidateRegistrationsDataSource::get_registrations`), and the registration
	// set lives in runtime state, which selection reads directly. Nothing was
	// migrated because nothing was registered: no registration output exists on any
	// network, and `num_registered_candidates` is zero everywhere, so an empty
	// answer here is the answer the old query gave.
	async fn get_candidates(
			&self,
			_epoch: McEpochNumber,
			_committee_candidate_address: MainchainAddress
	)-> Result<Vec<CandidateRegistrations>, Box<dyn std::error::Error + Send + Sync>> {
		Ok(Vec::new())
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

observed_async_trait!(
impl CandidateRegistrationsDataSource for CandidatesDataSourceImpl {
	async fn get_registrations(
		&self,
		validator_address: &str,
		start_position: CardanoTxPosition,
		up_to_block: &McBlockHash,
		limit: u32,
	) -> Result<RegistrationsObservation, Box<dyn std::error::Error + Send + Sync>> {
		let registration_policy_id = registration_policy_id(validator_address)?;
		let tip_block_no = self.tip_block_number(up_to_block).await?.0;

		// Steady state: Cardano blocks are slower than Midnight's, so a run of
		// Midnight blocks observes the same tip, and the first of them leaves
		// the cursor past it. The deposits query would then be asking about an
		// empty range, so it is not asked — and because the tip resolves from
		// cache, the whole observation is served without touching db-sync.
		//
		// This is the common case, not an optimisation of a rare one: a node
		// that is caught up spends almost every block here.
		let rows = if start_position.block_no > tip_block_no {
			Vec::new()
		} else {
			self.registration_deposits(
				validator_address,
				&registration_policy_id,
				start_position,
				tip_block_no,
				limit,
			)
			.await?
		};

		let mut observation = assemble_observation(rows, start_position, tip_block_no, limit);
		observation.read_through_epoch = self.read_through_epoch(observation.next_position).await?;
		Ok(observation)
	}

	async fn get_registered_candidate_stake(
		&self,
		epoch: McEpochNumber,
		pool_ids: &[MainchainKeyHash],
	) -> Result<BTreeMap<MainchainKeyHash, StakeDelegation>, Box<dyn std::error::Error + Send + Sync>> {
		if pool_ids.is_empty() {
			return Ok(BTreeMap::new());
		}
		let epoch = EpochNumber::from(self.get_epoch_of_data_storage(epoch)?);
		let hashes: Vec<[u8; 28]> = pool_ids.iter().map(|id| id.0).collect();

		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "registrations_get_stake_distribution");
		let entries = db_model::get_stake_distribution_for_pools(&self.pool, epoch, &hashes).await?;
		drop(_sq_timer);

		Ok(entries
			.into_iter()
			.map(|e| (MainchainKeyHash(e.pool_hash), StakeDelegation(e.stake.0)))
			.collect())
	}
});

/// The policy id of the Registration Token deposited at `validator_address`.
///
/// By design the candidates validator and the Registration Token minting
/// policy are one script, so the policy id is the script hash that is the
/// payment credential of the validator's enterprise address.
pub(crate) fn registration_policy_id(
	validator_address: &str,
) -> Result<PolicyId, Box<dyn Error + Send + Sync>> {
	let invalid =
		|reason: &str| format!("Candidates validator address {validator_address:?} {reason}");

	let address = cardano_serialization_lib::Address::from_bech32(validator_address)
		.map_err(|e| invalid(&format!("is not a Bech32 Cardano address: {e}")))?;
	let script_hash = cardano_serialization_lib::EnterpriseAddress::from_address(&address)
		.ok_or_else(|| invalid("is not an enterprise address"))?
		.payment_cred()
		.to_scripthash()
		.ok_or_else(|| invalid("has a key hash, not a script hash, as its payment credential"))?;

	Ok(PolicyId(
		script_hash
			.to_bytes()
			.try_into()
			.map_err(|_| invalid("has a payment credential that is not a 28-byte script hash"))?,
	))
}

/// Turns the rows of one registrations query into the batch the runtime will
/// apply, and says where the cursor goes once it has.
///
/// A row that does not read as what the contract guarantees is not skipped. It
/// stops the batch at that transaction and leaves the cursor pointing *at* it,
/// so the events before it are applied and every later one waits. The next
/// block re-reads the same transaction and stalls again, which is the intended
/// behaviour: registration processing halts, loudly, until a node that
/// understands it ships. Block production is untouched, because nothing about
/// this batch is required for it.
fn assemble_observation(
	rows: Vec<db_model::RegistrationDepositRow>,
	start_position: CardanoTxPosition,
	tip_block_no: u32,
	limit: u32,
) -> RegistrationsObservation {
	let row_count = rows.len();
	let last_row_position = rows.last().map(|row| row.position());
	let mut registrations = Vec::with_capacity(row_count);
	let mut stalled_at = None;

	for row in rows {
		let position = row.position();
		let utxo =
			UtxoId { tx_hash: McTxHash(row.utxo_tx_hash), index: UtxoIndex(row.utxo_index.0) };

		match registration_event(&row) {
			Ok(Some(event)) => registrations.push(ObservedRegistration {
				position,
				mc_epoch: McEpochNumber(row.epoch_no.0),
				utxo,
				event,
			}),
			// Not a registration: nothing for the runtime, but the cursor
			// passes it.
			Ok(None) => {},
			Err(e) => {
				log::error!(
					"Cannot read NIGHT registration transaction {utxo:?} at {position}: {e}"
				);
				stalled_at = Some(position);
				break;
			},
		}
	}

	// A short batch means the query reached the tip with room to spare, so
	// everything up to and including the tip block has been seen. A full one
	// says nothing about what comes after the last row, so the cursor advances
	// only past that transaction — which is a whole event, because the query
	// returns one row per transaction.
	let next_position = if let Some(position) = stalled_at {
		position
	} else if limit == 0 {
		start_position
	} else if row_count as u32 >= limit {
		last_row_position.map_or(start_position, CardanoTxPosition::next)
	} else {
		CardanoTxPosition::new(tip_block_no.saturating_add(1), 0)
	};

	// The caller's tip can lag its own cursor — another node's observation may
	// already have been applied past it. The cursor never moves backwards.
	let next_position = next_position.max(start_position);

	// The epoch read through needs db-sync; the caller fills it in.
	RegistrationsObservation { registrations, next_position, read_through_epoch: None }
}

/// What one transaction at the registration set means for the runtime, read
/// from the datum of its output 0 alone (MIP rule 12): an event, or `None` when
/// that output is not a registration.
///
/// The validator fixes output 0 as the node the transaction is about; the
/// anchors after it are other nodes whose links changed, and are not events.
/// The datum does not say whether a `Create` or an `Update` left an active
/// node, and the runtime does not need to know: it is the pool's newest
/// registration either way.
fn registration_event(
	row: &db_model::RegistrationDepositRow,
) -> Result<Option<RegistrationEvent>, String> {
	let datum = row.datum.as_ref().ok_or("output 0 has no readable datum")?;
	match decode_node(&datum.0).map_err(|e| e.to_string())? {
		// `Init` leaves the Reserved nodes first, then the Tail; a Reserved
		// node is a permissioned candidate's crch, which Midnight does not read.
		Node::Tail | Node::Reserved => Ok(None),
		Node::Active(node) => Ok(Some(RegistrationEvent::Registered(registration_node(
			node,
			row.datum_bytes.as_deref(),
		)?))),
		// The deactivated node keeps only its crch, which is unique across the
		// set; the runtime knows which pool registered it.
		Node::Inactive { crch: deactivated } => {
			Ok(Some(RegistrationEvent::Deactivated { crch_hash: CrchHash::of(&deactivated) }))
		},
	}
}

/// The node a Create or an Update left, as the runtime admits it.
///
/// `crch` may be any length that fits a node (MIP rule 9, Nodes); the runtime
/// keeps its hash, so a key Midnight cannot read is recorded against its pool
/// like any other malformed node.
///
/// A readable node carries its `attributes` cut out of the datum's bytes.
fn registration_node(
	node: Box<ActiveNode>,
	datum_bytes: Option<&[u8]>,
) -> Result<RegistrationNode, String> {
	Ok(match node.registration {
		Some(mut datum) => {
			let datum_bytes = datum_bytes.ok_or("output 0's datum has no bytes")?;
			datum.attributes = attributes_bytes(datum_bytes).map_err(|e| e.to_string())?;
			RegistrationNode::Readable(datum)
		},
		None => RegistrationNode::Malformed {
			pool_id: node.pool_id,
			crch_hash: CrchHash::of(&node.crch),
			terms: node.terms,
		},
	})
}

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
		let block_numbers = Mutex::new(HashMap::new());
		let last_block_epoch = Mutex::new(None);
		Ok(Self { pool, metrics_opt, multi_asset_cache, block_numbers, last_block_epoch })
	}

	/// The epoch of the last Cardano block read in full once the cursor is at
	/// `next_position`: the block before its. `None` when there is no such
	/// block, or db-sync does not have it.
	pub(crate) async fn read_through_epoch(
		&self,
		next_position: CardanoTxPosition,
	) -> Result<Option<McEpochNumber>, Box<dyn Error + Send + Sync>> {
		let Some(block_no) = next_position.block_no.checked_sub(1) else {
			return Ok(None);
		};
		if let Ok(last) = self.last_block_epoch.lock()
			&& let Some((cached_block_no, epoch)) = *last
			&& cached_block_no == block_no
		{
			return Ok(Some(epoch));
		}

		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "registrations_get_block_epoch");
		let epoch = db_model::get_block_epoch(&self.pool, BlockNumber(block_no))
			.await?
			.map(|epoch| McEpochNumber(epoch.0));
		drop(_sq_timer);

		if let Some(epoch) = epoch
			&& let Ok(mut last) = self.last_block_epoch.lock()
		{
			*last = Some((block_no, epoch));
		}
		Ok(epoch)
	}

	/// The deposits query itself, bounded by a block number rather than by a
	/// tip hash, which is what reading ahead of the caller's tip needs.
	async fn registration_deposits(
		&self,
		validator_address: &str,
		registration_policy_id: &PolicyId,
		start_position: CardanoTxPosition,
		end_block_no: u32,
		limit: u32,
	) -> Result<Vec<db_model::RegistrationDepositRow>, Box<dyn Error + Send + Sync>> {
		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "registrations_get_deposits");
		Ok(db_model::get_registration_deposits(
			&self.pool,
			&Address(validator_address.to_string()),
			&registration_policy_id.0,
			start_position,
			BlockNumber(end_block_no),
			limit,
		)
		.await?)
	}

	/// The first block of each Cardano epoch with a block in `from..=to`.
	async fn epoch_starts(
		&self,
		from: u32,
		to: u32,
	) -> Result<Vec<(u32, McEpochNumber)>, Box<dyn Error + Send + Sync>> {
		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "registrations_get_epoch_starts");
		Ok(db_model::get_epoch_starts(&self.pool, BlockNumber(from), BlockNumber(to))
			.await?
			.into_iter()
			.map(|row| (row.block_no.0, McEpochNumber(row.epoch_no.0)))
			.collect())
	}

	/// The newest Cardano block that cannot be rolled back, or `None` if
	/// db-sync holds no block with a number yet.
	async fn latest_stable_block_no(
		&self,
		security_parameter: u32,
	) -> Result<Option<u32>, Box<dyn Error + Send + Sync>> {
		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "registrations_get_stable_block");
		Ok(db_model::get_latest_stable_block(&self.pool, security_parameter)
			.await?
			.map(|b| b.0))
	}

	/// The block number of a Cardano block hash, resolved together with the run
	/// of blocks that follows it.
	///
	/// Caching this alone would not help a node replaying history, because
	/// every block it replays names a reference it has not seen before, and a
	/// cache only pays on a repeat. Reading the window forward is what turns
	/// those first-time lookups into one query — the same argument the
	/// deposits buffer makes one layer up.
	///
	/// Entries never go stale: a block's number is part of the block, so a
	/// hash resolves to the same number forever. The mapping can only
	/// *disappear*, by db-sync dropping the block — but a caller bounds its
	/// observation by a stable tip, and a block that is stable is one that
	/// cannot be rolled back.
	async fn tip_block_number(
		&self,
		hash: &McBlockHash,
	) -> Result<BlockNumber, Box<dyn Error + Send + Sync>> {
		if let Ok(resolved) = self.block_numbers.lock()
			&& let Some(block_no) = resolved.get(hash)
		{
			return Ok(*block_no);
		}

		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "registrations_get_block_numbers");
		let window =
			db_model::get_block_numbers_from(&self.pool, &hash.0, BLOCK_NUMBER_WINDOW).await?;
		drop(_sq_timer);

		let block_no = window
			.iter()
			.find(|row| row.hash == hash.0)
			.map(|row| row.block_no)
			.ok_or_else(|| {
				db_model::DataSourceError::ExpectedDataNotFound(format!("Cardano block {hash:?}"))
			})?;

		if let Ok(mut resolved) = self.block_numbers.lock() {
			if resolved.len() >= MAX_RESOLVED_BLOCK_NUMBERS {
				resolved.clear();
			}
			resolved.extend(window.into_iter().map(|row| (McBlockHash(row.hash), row.block_no)));
		}
		Ok(block_no)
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
