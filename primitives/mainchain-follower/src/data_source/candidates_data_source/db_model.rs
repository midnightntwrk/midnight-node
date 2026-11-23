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

use crate::db::{DbDatum, DbDatumIfValid};
use db_sync_sqlx::{Address, BlockNumber, EpochNumber, SlotNumber, TxIndex, TxIndexInBlock};
use log::info;
use midnight_primitives_candidate_registrations::CardanoTxPosition;
use sqlx::{Pool, Postgres};

/// Error type returned by Db-Sync based data sources
#[derive(Debug, PartialEq, thiserror::Error)]
#[allow(dead_code, clippy::enum_variant_names)]
pub enum DataSourceError {
	/// Indicates that the Db-Sync database rejected a request as invalid
	#[error("Bad request: `{0}`.")]
	BadRequest(String),
	/// Indicates that an internal error occured when querying the Db-Sync database
	#[error("Internal error of data source: `{0}`.")]
	InternalDataSourceError(String),
	/// Indicates that expected data was not found when querying the Db-Sync database
	#[error(
		"'{0}' not found. Possible causes: data source configuration error, db-sync not synced fully, or data not set on the main chain."
	)]
	ExpectedDataNotFound(String),
	/// Indicates that data returned by the Db-Sync database is invalid
	#[error(
		"Invalid data. {0} Possible cause is an error in Plutus scripts or data source is outdated."
	)]
	InvalidData(String),
}

/// Wrapper error type for [sqlx::Error]
#[derive(Debug)]
pub struct SqlxError(sqlx::Error);

impl From<sqlx::Error> for SqlxError {
	fn from(value: sqlx::Error) -> Self {
		SqlxError(value)
	}
}

impl From<SqlxError> for DataSourceError {
	fn from(e: SqlxError) -> Self {
		DataSourceError::InternalDataSourceError(e.0.to_string())
	}
}

impl From<SqlxError> for Box<dyn std::error::Error + Send + Sync> {
	fn from(e: SqlxError) -> Self {
		e.0.into()
	}
}

/// Db-Sync `tx_in.value` configuration field
#[derive(Debug, PartialEq, Copy, Clone)]
pub(crate) enum TxInConfiguration {
	/// Transaction inputs are linked using `tx_in` table
	Enabled,
	/// Transaction inputs are linked using `consumed_by_tx_id` column in `tx_out` table
	Consumed,
}

impl TxInConfiguration {
	pub(crate) async fn from_connection(pool: &Pool<Postgres>) -> Result<Self, SqlxError> {
		let tx_in_exists = sqlx::query_scalar::<_, i64>(
			"select count(*) from information_schema.tables where table_name = 'tx_in';",
		)
		.fetch_one(pool)
		.await?
			== 1;

		if !tx_in_exists {
			return Ok(Self::Consumed);
		}

		let tx_in_populated = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM tx_in);")
			.fetch_one(pool)
			.await?;

		if tx_in_populated {
			return Ok(Self::Enabled);
		}

		Ok(Self::Consumed)
	}
}

/// Structure that queries, caches and provides Db-Sync configuration
pub struct DbSyncConfigurationProvider {
	/// Postgres connection pool
	pub(crate) pool: PgPool,
	/// Transaction input configuration used by Db-Sync
	pub(crate) tx_in_config: Arc<Mutex<OnceCell<TxInConfiguration>>>,
}

impl DbSyncConfigurationProvider {
	pub(crate) fn new(pool: PgPool) -> Self {
		Self { tx_in_config: Arc::new(Mutex::new(OnceCell::new())), pool }
	}

	pub(crate) async fn get_tx_in_config(
		&self,
	) -> std::result::Result<TxInConfiguration, DataSourceError> {
		let lock = self.tx_in_config.lock().await;
		if let Some(tx_in_config) = lock.get() {
			Ok(*tx_in_config)
		} else {
			let tx_in_config = TxInConfiguration::from_connection(&self.pool).await?;
			lock.set(tx_in_config).map_err(|_| {
				DataSourceError::InternalDataSourceError(
					"Failed to set tx_in_config in DbSyncConfigurationProvider".into(),
				)
			})?;
			Ok(tx_in_config)
		}
	}
}

#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct Block {
	pub block_no: BlockNumber,
	pub hash: [u8; 32],
	pub epoch_no: EpochNumber,
	pub slot_no: SlotNumber,
}

#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct MainchainTxOutput {
	pub utxo_id: UtxoId,
	pub tx_block_no: BlockNumber,
	pub tx_slot_no: SlotNumber,
	pub tx_epoch_no: EpochNumber,
	pub tx_index_in_block: TxIndexInBlock,
	pub address: String,
	pub datum: Option<PlutusData>,
	pub tx_inputs: Vec<UtxoId>,
}

impl TryFrom<MainchainTxOutputRow> for MainchainTxOutput {
	type Error = sqlx::Error;
	fn try_from(r: MainchainTxOutputRow) -> Result<Self, Self::Error> {
		let tx_inputs: Result<Vec<UtxoId>, _> =
			r.tx_inputs.into_iter().map(|i| UtxoId::from_str(i.as_str())).collect();
		let tx_inputs = tx_inputs.map_err(|e| sqlx::Error::Decode(e.into()))?;
		Ok(MainchainTxOutput {
			utxo_id: UtxoId {
				tx_hash: McTxHash(r.utxo_id_tx_hash),
				index: UtxoIndex(r.utxo_id_index.0),
			},
			tx_block_no: r.tx_block_no,
			tx_slot_no: r.tx_slot_no,
			tx_epoch_no: r.tx_epoch_no,
			tx_index_in_block: r.tx_index_in_block,
			address: r.address,
			datum: r.datum.map(|d| d.0),
			tx_inputs,
		})
	}
}

#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct MainchainTxOutputRow {
	pub utxo_id_tx_hash: [u8; 32],
	pub utxo_id_index: TxIndex,
	pub tx_block_no: BlockNumber,
	pub tx_slot_no: SlotNumber,
	pub tx_epoch_no: EpochNumber,
	pub tx_index_in_block: TxIndexInBlock,
	pub address: String,
	#[sqlx(try_from = "DbDatumIfValid")]
	pub datum: Option<DbDatum>,
	pub tx_inputs: Vec<String>,
}

#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct StakePoolEntry {
	pub pool_hash: [u8; 28],
	pub stake: db_sync_sqlx::StakeDelegation,
}

#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct TokenTxOutput {
	pub origin_tx_hash: [u8; 32],
	pub utxo_index: TxIndex,
	pub tx_epoch_no: EpochNumber,
	pub tx_block_no: BlockNumber,
	pub tx_slot_no: SlotNumber,
	pub tx_block_index: TxIndexInBlock,
	pub datum: Option<DbDatum>,
}

/// Cardano epoch nonce, ie. random 32 bytes generated by Cardano every epoch.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct MainchainEpochNonce(pub Vec<u8>);

/// Returns number of the latest epoch that is stable - no block in such an epoch can be rolled back.
/// The latest stable epoch is one less than epoch of the highest stable block (HSB),
/// because unstable part could be replaced with blocks sequence starting from the block that has
/// the same epoch as HSB.
pub(crate) async fn get_latest_stable_epoch(
	pool: &Pool<Postgres>,
	security_parameter: u32,
) -> Result<Option<EpochNumber>, SqlxError> {
	let sql = "SELECT stable_block.epoch_no - 1 as epoch_no
FROM block INNER JOIN block as stable_block ON block.block_no - $1 = stable_block.block_no
WHERE block.block_no IS NOT NULL
ORDER BY block.block_no DESC
LIMIT 1";
	#[allow(deprecated)]
	Ok(sqlx::query_as::<_, db_sync_sqlx::EpochNumberRow>(sql)
		.bind(BlockNumber(security_parameter))
		.fetch_optional(pool)
		.await?
		.map(EpochNumber::from))
}

/// Returns the token data of the given policy at the given slot.
/// Accepts a pre-resolved `multi_asset.id` (ident) to avoid joining the `multi_asset` table.
pub(crate) async fn get_token_utxo_for_epoch(
	pool: &Pool<Postgres>,
	ident: i64,
	epoch: EpochNumber,
) -> Result<Option<TokenTxOutput>, SqlxError> {
	let sql = "SELECT
			origin_tx.hash        AS origin_tx_hash,
        	tx_out.index          AS utxo_index,
        	origin_block.epoch_no AS tx_epoch_no,
        	origin_block.block_no AS tx_block_no,
        	origin_block.slot_no  AS tx_slot_no,
        	origin_tx.block_index AS tx_block_index,
        	datum.value           AS datum
        FROM ma_tx_out
        INNER JOIN tx_out               ON ma_tx_out.tx_out_id = tx_out.id
        INNER JOIN tx origin_tx         ON tx_out.tx_id = origin_tx.id
        INNER JOIN block origin_block   ON origin_tx.block_id = origin_block.id
        LEFT JOIN datum                 ON tx_out.data_hash = datum.hash
        WHERE ma_tx_out.ident = $1
        AND origin_block.epoch_no <= $2
        ORDER BY tx_block_no DESC, origin_tx.block_index DESC
        LIMIT 1";
	Ok(sqlx::query_as::<_, TokenTxOutput>(sql)
		.bind(ident)
		.bind(epoch)
		.fetch_optional(pool)
		.await?)
}

pub(crate) async fn get_epoch_nonce(
	pool: &Pool<Postgres>,
	epoch: EpochNumber,
) -> Result<Option<MainchainEpochNonce>, SqlxError> {
	let sql = "SELECT nonce FROM epoch_param WHERE epoch_no = $1";
	Ok(sqlx::query_as::<_, MainchainEpochNonce>(sql)
		.bind(epoch)
		.fetch_optional(pool)
		.await?)
}

/// Returns the epoch number for a given block hash
pub async fn get_epoch_for_block_hash(
	pool: &Pool<Postgres>,
	block_hash: &[u8; 32],
) -> Result<Option<EpochNumber>, SqlxError> {
	let sql = "SELECT epoch_no FROM block WHERE hash = $1";
	#[allow(deprecated)]
	Ok(sqlx::query_as::<_, db_sync_sqlx::EpochNumberRow>(sql)
		.bind(block_hash.as_slice())
		.fetch_optional(pool)
		.await?
		.map(EpochNumber::from))
}

/// Used by `get_token_utxo_for_epoch` (CandidatesDataSourceImpl),
pub(crate) async fn create_idx_ma_tx_out_ident(pool: &Pool<Postgres>) -> Result<(), SqlxError> {
	let exists = index_exists(pool, "idx_ma_tx_out_ident").await?;
	if exists {
		info!("Index 'idx_ma_tx_out_ident' already exists");
	} else {
		let sql = "CREATE INDEX IF NOT EXISTS idx_ma_tx_out_ident ON ma_tx_out(ident)";
		info!("Executing '{}', this might take a while", sql);
		sqlx::query(sql).execute(pool).await?;
		info!("Index 'idx_ma_tx_out_ident' has been created");
	}
	Ok(())
}

/// Used by multiple queries across functionalities.
pub(crate) async fn create_idx_tx_out_address(pool: &Pool<Postgres>) -> Result<(), SqlxError> {
	let exists = index_exists(pool, "idx_tx_out_address").await?;
	if exists {
		info!("Index 'idx_tx_out_address' already exists");
	} else {
		let sql = "CREATE INDEX IF NOT EXISTS idx_tx_out_address ON tx_out USING hash (address)";
		info!("Executing '{}', this might take a long time", sql);
		sqlx::query(sql).execute(pool).await?;
		info!("Index 'idx_tx_out_address' has been created");
	}
	Ok(())
}

pub(crate) async fn create_idx_ma_tx_out_id_ident(pool: &Pool<Postgres>) -> Result<(), SqlxError> {
	let exists = index_exists(pool, "idx_ma_tx_out_id_ident").await?;
	if exists {
		info!("Index 'idx_ma_tx_out_id_ident' already exists");
	} else {
		let sql = "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_ma_tx_out_id_ident ON ma_tx_out (tx_out_id, ident)";
		info!("Executing '{}', this might take a while", sql);
		sqlx::query(sql).execute(pool).await?;
		info!("Index 'idx_ma_tx_out_id_ident' has been created");
	}
	Ok(())
}

/// Check if the index exists.
async fn index_exists(pool: &Pool<Postgres>, index_name: &str) -> Result<bool, sqlx::Error> {
	sqlx::query("select * from pg_indexes where indexname = $1")
		.bind(index_name)
		.fetch_all(pool)
		.await
		.map(|rows| rows.len() == 1)
}

/// One transaction at the NIGHT registration set, as the registrations query
/// returns it: its first output at the validator address that carries the
/// set's token.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct RegistrationDepositRow {
	pub block_no: BlockNumber,
	pub epoch_no: EpochNumber,
	pub tx_index_in_block: TxIndexInBlock,
	pub utxo_tx_hash: [u8; 32],
	pub utxo_index: TxIndex,
	/// The output's datum. `None` for one that cannot be read out of the row
	/// at all, which stalls observation where it sits, like one whose datum
	/// reads but does not decode.
	#[sqlx(try_from = "DbDatumIfValid")]
	pub datum: Option<DbDatum>,
	/// The same datum's CBOR, as it is on Cardano.
	pub datum_bytes: Option<Vec<u8>>,
}

impl RegistrationDepositRow {
	/// Where the depositing transaction sits in Cardano's total order.
	pub(crate) fn position(&self) -> CardanoTxPosition {
		CardanoTxPosition::new(self.block_no.0, self.tx_index_in_block.0)
	}
}

/// Returns registration deposits in `(block_no, tx_index_in_block)` order,
/// starting at `start` and ending at the last transaction of `end_block`, at
/// most `limit` of them.
///
/// Only outputs carrying a token of `registration_policy_id` are returned. The
/// validator address is permissionless, so the token is what separates a node
/// of the registration set from anything anyone chose to leave there.
///
/// `DISTINCT ON` holds one transaction to one row, which the cursor's
/// granularity assumes: a transaction at the set may leave several nodes there
/// (the anchors of a `Create` or `Deactivate`, the nodes of `Init`). Ordering by
/// `tx_out.index` picks its first output there, which the validator fixes as
/// the node the transaction is about (rule 10, Changes).
///
/// Transactions that failed phase-2 validation are left out: they created no
/// outputs.
pub(crate) async fn get_registration_deposits(
	pool: &Pool<Postgres>,
	address: &Address,
	registration_policy_id: &[u8],
	start: CardanoTxPosition,
	end_block: BlockNumber,
	limit: u32,
) -> Result<Vec<RegistrationDepositRow>, SqlxError> {
	let sql = "SELECT DISTINCT ON (block.block_no, tx.block_index)
			block.block_no     AS block_no,
			block.epoch_no     AS epoch_no,
			tx.block_index     AS tx_index_in_block,
			tx.hash            AS utxo_tx_hash,
			tx_out.index       AS utxo_index,
			datum.value        AS datum,
			datum.bytes        AS datum_bytes
		FROM tx_out
		INNER JOIN tx                  ON tx.id = tx_out.tx_id
		INNER JOIN block               ON block.id = tx.block_id
		INNER JOIN ma_tx_out           ON ma_tx_out.tx_out_id = tx_out.id
		INNER JOIN multi_asset         ON multi_asset.id = ma_tx_out.ident
		LEFT JOIN datum                ON datum.hash = tx_out.data_hash
		WHERE tx_out.address = $1
			AND multi_asset.policy = $2
			AND tx.valid_contract
			AND block.block_no >= $3 AND block.block_no <= $5
			AND (block.block_no > $3 OR tx.block_index >= $4)
		ORDER BY block.block_no, tx.block_index, tx_out.index
		LIMIT $6";
	Ok(sqlx::query_as::<_, RegistrationDepositRow>(sql)
		.bind(&address.0)
		.bind(registration_policy_id)
		.bind(BlockNumber(start.block_no))
		.bind(start.tx_index_in_block as i32)
		.bind(end_block)
		.bind(limit as i64)
		.fetch_all(pool)
		.await?)
}

/// The first block of each Cardano epoch with a block in `from..=to`; the first
/// row starts at `from` itself when db-sync has that block.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct EpochStartRow {
	pub epoch_no: EpochNumber,
	pub block_no: BlockNumber,
}

pub(crate) async fn get_epoch_starts(
	pool: &Pool<Postgres>,
	from: BlockNumber,
	to: BlockNumber,
) -> Result<Vec<EpochStartRow>, SqlxError> {
	let sql = "SELECT epoch_no, MIN(block_no) AS block_no
		FROM block
		WHERE block_no >= $1 AND block_no <= $2
		GROUP BY epoch_no
		ORDER BY block_no";
	Ok(sqlx::query_as::<_, EpochStartRow>(sql)
		.bind(from)
		.bind(to)
		.fetch_all(pool)
		.await?)
}

/// The epoch of the Cardano block numbered `block_no`, if db-sync has it.
pub(crate) async fn get_block_epoch(
	pool: &Pool<Postgres>,
	block_no: BlockNumber,
) -> Result<Option<EpochNumber>, SqlxError> {
	let sql = "SELECT epoch_no FROM block WHERE block_no = $1";
	#[allow(deprecated)]
	Ok(sqlx::query_as::<_, db_sync_sqlx::EpochNumberRow>(sql)
		.bind(block_no)
		.fetch_optional(pool)
		.await?
		.map(EpochNumber::from))
}

/// Returns the stake delegated to each of `pool_ids` in `epoch`.
///
/// Pools Cardano states no stake for are absent from the result rather than
/// present with zero: the join against the registration set is an inner one,
/// and a pool with no stake is not a candidate this epoch.
pub(crate) async fn get_stake_distribution_for_pools(
	pool: &Pool<Postgres>,
	epoch: EpochNumber,
	pool_ids: &[[u8; 28]],
) -> Result<Vec<StakePoolEntry>, SqlxError> {
	let pool_ids: Vec<&[u8]> = pool_ids.iter().map(|id| id.as_slice()).collect();
	let sql = "
        SELECT ph.hash_raw as pool_hash, SUM(es.amount) as stake
        FROM epoch_stake es
        INNER JOIN pool_hash ph ON es.pool_id = ph.id
        WHERE es.epoch_no = $1 AND ph.hash_raw = ANY($2)
        GROUP BY ph.hash_raw";
	Ok(sqlx::query_as::<_, StakePoolEntry>(sql)
		.bind(epoch)
		.bind(pool_ids)
		.fetch_all(pool)
		.await?)
}

/// Returns the number of the newest Cardano block that cannot be rolled back,
/// which is `security_parameter` blocks behind the one db-sync has last.
///
/// This is deliberately not derived from any Midnight block's Cardano
/// reference. A node replaying history asks about references that are months
/// old, and reading ahead to them would read ahead by nothing; the point of
/// this bound is to reach the part of Cardano that exists *now*, so one query
/// can answer the whole replay.
pub(crate) async fn get_latest_stable_block(
	pool: &Pool<Postgres>,
	security_parameter: u32,
) -> Result<Option<BlockNumber>, SqlxError> {
	// Byron-era blocks have a null block_no, so they are not candidates for
	// being the chain's last block.
	let sql =
		"SELECT block_no FROM block WHERE block_no IS NOT NULL ORDER BY block_no DESC LIMIT 1";
	let latest: Option<i32> = sqlx::query_scalar(sql).fetch_optional(pool).await?;
	Ok(latest.map(|latest| {
		BlockNumber(u32::try_from(latest).unwrap_or(0).saturating_sub(security_parameter))
	}))
}

/// A Cardano block hash alongside the number it identifies.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct BlockNumberRow {
	pub hash: [u8; 32],
	pub block_no: BlockNumber,
}

/// Returns `hash` and the `window` - 1 block numbers that follow it, in order.
///
/// Resolving one hash costs the same query as resolving a run of them, and a
/// node works through Cardano forwards — replaying history or following the
/// tip — so the run is what it will ask for next. An empty result means
/// db-sync has no block of that hash.
pub(crate) async fn get_block_numbers_from(
	pool: &Pool<Postgres>,
	hash: &[u8; 32],
	window: u32,
) -> Result<Vec<BlockNumberRow>, SqlxError> {
	// Byron-era blocks have a null block_no; the range comparison drops them.
	let sql = "WITH anchor AS (SELECT block_no FROM block WHERE hash = $1)
		SELECT block.hash AS hash, block.block_no AS block_no
		FROM block, anchor
		WHERE block.block_no >= anchor.block_no
			AND block.block_no < anchor.block_no + $2
		ORDER BY block.block_no";
	Ok(sqlx::query_as::<_, BlockNumberRow>(sql)
		.bind(hash.as_slice())
		.bind(window as i32)
		.fetch_all(pool)
		.await?)
}
