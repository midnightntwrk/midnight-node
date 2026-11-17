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
use db_sync_sqlx::{Address, Asset, BlockNumber, EpochNumber};
use midnight_primitives_candidate_registrations::{
	CardanoTxPosition, ObservedRegistration, RegistrationsObservation,
};
use partner_chains_plutus_data::permissioned_candidates::PermissionedCandidateDatums;
use registration_datum::decode_registration_datum;
use sidechain_domain::*;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::sync::Mutex;

pub mod cached;
mod db_model;
pub mod registration_datum;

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

		Ok(assemble_observation(rows, start_position, tip_block_no, limit))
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
/// Decoding failure is not skipping. A datum that does not decode stops the
/// batch at that transaction and leaves the cursor pointing *at* it, so the
/// deposits before it are applied and every later one waits. The next block
/// re-reads the same undecodable deposit and stalls again, which is the
/// intended behaviour: registration processing halts, loudly, until a node
/// that understands the datum ships. Block production is untouched, because
/// nothing about this batch is required for it.
fn assemble_observation(
	rows: Vec<db_model::RegistrationDepositRow>,
	start_position: CardanoTxPosition,
	tip_block_no: u32,
	limit: u32,
) -> RegistrationsObservation {
	let row_count = rows.len();
	let mut registrations = Vec::with_capacity(row_count);
	let mut stalled_at = None;

	for row in rows {
		let position = row.position();
		let utxo =
			UtxoId { tx_hash: McTxHash(row.utxo_tx_hash), index: UtxoIndex(row.utxo_index.0) };

		let Some(datum) = row.datum else {
			log::error!(
				"Registration {utxo:?} at {position} carries a Registration Token but no readable datum"
			);
			stalled_at = Some(position);
			break;
		};
		match decode_registration_datum(&datum.0) {
			Ok(datum) => registrations.push(ObservedRegistration { position, utxo, datum }),
			Err(e) => {
				log::error!("Failed to decode registration {utxo:?} at {position}: {e}");
				stalled_at = Some(position);
				break;
			},
		}
	}

	// A short batch means the query reached the tip with room to spare, so
	// everything up to and including the tip block has been seen. A full one
	// says nothing about what comes after the last row, so the cursor advances
	// only past that transaction — which is a whole deposit, because a
	// transaction carries at most one.
	let next_position = if let Some(position) = stalled_at {
		position
	} else if limit == 0 {
		start_position
	} else if row_count as u32 >= limit {
		registrations.last().map_or(start_position, |r| r.position.next())
	} else {
		CardanoTxPosition::new(tip_block_no.saturating_add(1), 0)
	};

	// The caller's tip can lag its own cursor — another node's observation may
	// already have been applied past it. The cursor never moves backwards.
	let next_position = next_position.max(start_position);

	RegistrationsObservation { registrations, next_position }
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
		Ok(Self { pool, metrics_opt, multi_asset_cache, block_numbers })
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

#[cfg(test)]
mod tests {
	use super::*;
	use hex_literal::hex;
	use sqlx::migrate::Migrator;
	use std::path::Path;
	use std::str::FromStr;
	use testcontainers::{
		ContainerAsync, GenericImage, ImageExt,
		core::{IntoContainerPort, Mount, WaitFor},
		runners::AsyncRunner,
	};

	const READY_MSG: &str = "database system is ready to accept connections";

	/// Starts a Postgres owned by the calling test and applies db-sync test migrations.
	/// The container is removed when the returned handle is dropped, including on panic.
	async fn test_db(migrations: &str) -> (PgPool, ContainerAsync<GenericImage>) {
		// The entrypoint logs the readiness message on stdout for its temporary init server
		// and on stderr for the final one.
		let container = GenericImage::new("postgres", "17.2")
			.with_exposed_port(5432.tcp())
			.with_wait_for(WaitFor::message_on_stderr(READY_MSG))
			.with_wait_for(WaitFor::message_on_stdout(READY_MSG))
			.with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
			// Many of these start at once in CI. Skipping initdb's fsyncs and keeping the
			// data on tmpfs cuts startup time and disk contention.
			.with_env_var("POSTGRES_INITDB_ARGS", "--no-sync")
			.with_mount(Mount::tmpfs_mount("/var/lib/postgresql/data"))
			.with_cmd(["postgres", "-c", "fsync=off"])
			.start()
			.await
			.expect("failed to start postgres container");
		// `get_host` returns "localhost", which can resolve to ::1, where Docker may publish
		// 5432 on a different port than the IPv4 one read here.
		let url = format!(
			"postgres://postgres@127.0.0.1:{}/postgres",
			container.get_host_port_ipv4(5432).await.unwrap()
		);
		let pool = PgPool::connect(&url).await.unwrap();
		let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
			.join("../../partner-chains/toolkit/data-sources/db-sync/testdata")
			.join(migrations);
		Migrator::new(dir).await.unwrap().run(&pool).await.unwrap();
		(pool, container)
	}

	// Fixtures also hold a 2^64 integer datum and a 64-deep nested list datum at this address.
	async fn undecodable_datums_do_not_fail_candidate_query(pool: PgPool) {
		let source = CandidatesDataSourceImpl::new(pool, None).await.unwrap();
		let candidates = source
			.get_candidates(McEpochNumber(191), MainchainAddress::from_str("script_addr").unwrap())
			.await
			.unwrap();
		let mut keys: Vec<_> = candidates.iter().map(|c| c.mainchain_pub_key().0).collect();
		keys.sort();
		assert_eq!(
			keys,
			vec![
				hex!("bfbee74ab533f40979101057f96de62e95233f2a5216eb16b54106f09fd7350d"),
				hex!("cfbee74ab533f40979101057f96de62e95233f2a5216eb16b54106f09fd7350d"),
			]
		);
	}

	#[tokio::test]
	async fn undecodable_datums_do_not_fail_candidate_query_tx_in_enabled() {
		let (pool, _db) = test_db("migrations-tx-in-enabled").await;
		undecodable_datums_do_not_fail_candidate_query(pool).await
	}

	#[tokio::test]
	async fn undecodable_datums_do_not_fail_candidate_query_tx_in_consumed() {
		let (pool, _db) = test_db("migrations-tx-in-consumed").await;
		undecodable_datums_do_not_fail_candidate_query(pool).await
	}
}
