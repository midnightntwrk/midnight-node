use crate::db_datum::{DbDatum, DbDatumIfValid};
use crate::{DataSourceError, SqlxError};
use bigdecimal::ToPrimitive;
use cardano_serialization_lib::PlutusData;
use chrono::NaiveDateTime;
pub use db_sync_sqlx::*;
use log::info;
use sidechain_domain::{
	MainchainBlock, McBlockHash, McBlockNumber, McEpochNumber, McSlotNumber, McTxHash, UtxoId,
	UtxoIndex,
};
use sqlx::{
	Decode, PgPool, Pool, Postgres, database::Database, error::BoxDynError, postgres::PgTypeInfo,
};
#[cfg(feature = "bridge")]
use sqlx::{ValueRef, types::JsonValue};
use std::{cell::OnceCell, str::FromStr, sync::Arc};
use tokio::sync::Mutex;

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
			return Ok(*tx_in_config);
		} else {
			let tx_in_config = TxInConfiguration::from_connection(&self.pool).await?;
			lock.set(tx_in_config).map_err(|_| {
				DataSourceError::InternalDataSourceError(
					"Failed to set tx_in_config in DbSyncConfigurationProvider".into(),
				)
			})?;
			return Ok(tx_in_config);
		}
	}
}

#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct Block {
	pub block_no: BlockNumber,
	pub hash: [u8; 32],
	pub epoch_no: EpochNumber,
	pub slot_no: SlotNumber,
	pub time: NaiveDateTime,
}

#[cfg(feature = "block-source")]
impl From<Block> for MainchainBlock {
	fn from(b: Block) -> Self {
		MainchainBlock {
			number: McBlockNumber(b.block_no.0),
			hash: McBlockHash(b.hash),
			epoch: McEpochNumber(b.epoch_no.0),
			slot: McSlotNumber(b.slot_no.0),
			timestamp: b.time.and_utc().timestamp().try_into().expect("i64 timestamp is valid u64"),
		}
	}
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
	pub stake: StakeDelegation,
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

/// Reflect native token amount type, Db-sync uses:
/// CREATE DOMAIN "word64type" AS numeric(20,0)	CONSTRAINT flyway_needs_this CHECK (VALUE >= 0::numeric AND VALUE <= '18446744073709551615'::numeric);
#[derive(Debug, Clone, PartialEq, Copy, PartialOrd)]
pub struct NativeTokenAmount(pub u64);

impl From<NativeTokenAmount> for sidechain_domain::NativeTokenAmount {
	fn from(value: NativeTokenAmount) -> Self {
		Self(value.0.into())
	}
}

impl From<NativeTokenAmount> for u64 {
	fn from(value: NativeTokenAmount) -> Self {
		value.0
	}
}

impl NativeTokenAmount {
	pub fn checked_sub(self, rhs: NativeTokenAmount) -> Option<NativeTokenAmount> {
		self.0.checked_sub(rhs.0).map(NativeTokenAmount)
	}

	pub fn saturating_sub(self, rhs: NativeTokenAmount) -> NativeTokenAmount {
		NativeTokenAmount(self.0.saturating_sub(rhs.0))
	}

	pub fn is_zero(&self) -> bool {
		self.0 == 0
	}
}

impl sqlx::Type<Postgres> for NativeTokenAmount {
	fn type_info() -> <Postgres as sqlx::Database>::TypeInfo {
		PgTypeInfo::with_name("NUMERIC")
	}
}

impl<'r> Decode<'r, Postgres> for NativeTokenAmount {
	fn decode(value: <Postgres as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
		let decoded = <sqlx::types::BigDecimal as Decode<Postgres>>::decode(value)?;
		let i = decoded.to_u64().ok_or("NativeTokenQuantity is always a u64".to_string())?;
		Ok(Self(i))
	}
}

#[cfg(feature = "block-source")]
pub(crate) async fn get_latest_block_info(
	pool: &Pool<Postgres>,
) -> Result<Option<Block>, SqlxError> {
	Ok(sqlx::query_as::<_, Block>(
		"
SELECT
  block.block_no,
  block.hash,
  block.epoch_no,
  block.slot_no,
  block.time
FROM
  block
WHERE block.block_no IS NOT NULL
ORDER BY block.block_no DESC
LIMIT 1
    ",
	)
	.fetch_optional(pool)
	.await?)
}

/// Query to get the block in the given range, ordered by block number
/// # Arguments
/// * `from` - the lowest included block number
/// * `to` - the highest included block number
#[cfg(feature = "block-source")]
pub(crate) async fn get_blocks_by_numbers(
	pool: &Pool<Postgres>,
	from: BlockNumber,
	to: BlockNumber,
) -> Result<Vec<Block>, SqlxError> {
	Ok(sqlx::query_as::<_, Block>(
		"
SELECT block_no, hash, epoch_no, slot_no, time
FROM block
WHERE block_no >= $1 AND block_no <= $2
ORDER BY block_no ASC",
	)
	.bind(from)
	.bind(to)
	.fetch_all(pool)
	.await?)
}

/// Query to get the highest block in the given time range, not higher than a given block
/// # Arguments
/// * `max_block_number` - block number upper boundary
/// * `min_time` - time lower boundary
/// * `min_slot` - slot lower boundary, for efficiency, because time is not indexed
/// * `max_time` - time upper boundary
/// * `max_slot` - slot upper boundary, for efficiency, because time is not indexed
#[cfg(feature = "block-source")]
pub(crate) async fn get_highest_block(
	pool: &Pool<Postgres>,
	max_block_number: BlockNumber,
	min_time: NaiveDateTime,
	min_slot: SlotNumber,
	max_time: NaiveDateTime,
	max_slot: SlotNumber,
) -> Result<Option<Block>, SqlxError> {
	Ok(sqlx::query_as::<_, Block>(
		"
SELECT block_no, hash, epoch_no, slot_no, time
FROM block
WHERE block_no <= $1 AND $2 <= slot_no AND slot_no <= $3 AND $4 <= time AND time <= $5
ORDER BY block_no DESC
LIMIT 1",
	)
	.bind(max_block_number)
	.bind(min_slot)
	.bind(max_slot)
	.bind(min_time)
	.bind(max_time)
	.fetch_optional(pool)
	.await?)
}

/// Query to get the block by its hash
#[cfg(feature = "block-source")]
pub(crate) async fn get_block_by_hash(
	pool: &Pool<Postgres>,
	hash: McBlockHash,
) -> Result<Option<Block>, SqlxError> {
	Ok(sqlx::query_as::<_, Block>(
		"SELECT block_no, hash, epoch_no, slot_no, time FROM block WHERE hash = $1",
	)
	.bind(hash.0)
	.fetch_optional(pool)
	.await?)
}

#[cfg(feature = "candidate-source")]
pub(crate) async fn get_latest_block_for_epoch(
	pool: &Pool<Postgres>,
	epoch: EpochNumber,
) -> Result<Option<Block>, SqlxError> {
	// Query below contains additional filters for slot_no and block_no not null, because
	// there exists blocks in Byron Era with Ouroboros classic consensus that have null values for these fields.
	let sql = "SELECT block.block_no, block.hash, block.epoch_no, block.slot_no, block.time
		FROM block
		WHERE block.epoch_no <= $1 AND block.slot_no IS NOT NULL AND block.block_no IS NOT NULL
		ORDER BY block.slot_no DESC
		LIMIT 1";
	Ok(sqlx::query_as::<_, Block>(sql).bind(epoch).fetch_optional(pool).await?)
}

#[cfg(feature = "candidate-source")]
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
	Ok(sqlx::query_as::<_, EpochNumberRow>(sql)
		.bind(BlockNumber(security_parameter))
		.fetch_optional(pool)
		.await?
		.map(EpochNumber::from))
}

#[cfg(feature = "candidate-source")]
pub(crate) async fn get_stake_distribution(
	pool: &Pool<Postgres>,
	epoch: EpochNumber,
) -> Result<Vec<StakePoolEntry>, SqlxError> {
	let sql = "
        SELECT ph.hash_raw as pool_hash, SUM(es.amount) as stake
        FROM epoch_stake es
        INNER JOIN pool_hash ph ON es.pool_id = ph.id
        WHERE es.epoch_no = $1
        GROUP BY ph.hash_raw";
	Ok(sqlx::query_as::<_, StakePoolEntry>(sql).bind(epoch).fetch_all(pool).await?)
}

/// Returns the token data of the given policy at the given slot.
#[cfg(feature = "candidate-source")]
pub(crate) async fn get_token_utxo_for_epoch(
	pool: &Pool<Postgres>,
	asset: &Asset,
	epoch: EpochNumber,
) -> Result<Option<TokenTxOutput>, SqlxError> {
	// In practice queried assets always have empty name.
	// However, it's important to keep multi_asset.name condition, to enable use of compound index on multi_asset policy and name.
	let sql = "SELECT
			origin_tx.hash        AS origin_tx_hash,
        	tx_out.index          AS utxo_index,
        	origin_block.epoch_no AS tx_epoch_no,
        	origin_block.block_no AS tx_block_no,
        	origin_block.slot_no  AS tx_slot_no,
        	origin_tx.block_index AS tx_block_index,
        	datum.value           AS datum
        FROM ma_tx_out
        INNER JOIN multi_asset          ON ma_tx_out.ident = multi_asset.id
        INNER JOIN tx_out               ON ma_tx_out.tx_out_id = tx_out.id
        INNER JOIN tx origin_tx         ON tx_out.tx_id = origin_tx.id
        INNER JOIN block origin_block   ON origin_tx.block_id = origin_block.id
        LEFT JOIN datum                 ON tx_out.data_hash = datum.hash
        WHERE multi_asset.policy = $1
		AND multi_asset.name = $2
        AND origin_block.epoch_no <= $3
        ORDER BY tx_block_no DESC, origin_tx.block_index DESC
        LIMIT 1";
	Ok(sqlx::query_as::<_, TokenTxOutput>(sql)
		.bind(&asset.policy_id.0)
		.bind(&asset.asset_name.0)
		.bind(epoch)
		.fetch_optional(pool)
		.await?)
}

#[cfg(feature = "candidate-source")]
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
#[cfg(feature = "candidate-source")]
pub(crate) async fn get_utxos_for_address(
	pool: &Pool<Postgres>,
	address: &Address,
	block: BlockNumber,
	tx_in_configuration: TxInConfiguration,
) -> Result<Vec<MainchainTxOutput>, SqlxError> {
	match tx_in_configuration {
		TxInConfiguration::Enabled => {
			get_utxos_for_address_tx_in_enabled(pool, address, block).await
		},
		TxInConfiguration::Consumed => {
			get_utxos_for_address_tx_in_consumed(pool, address, block).await
		},
	}
}

#[cfg(feature = "candidate-source")]
pub(crate) async fn get_utxos_for_address_tx_in_enabled(
	pool: &Pool<Postgres>,
	address: &Address,
	block: BlockNumber,
) -> Result<Vec<MainchainTxOutput>, SqlxError> {
	let query = "SELECT
          		origin_tx.hash as utxo_id_tx_hash,
          		tx_out.index as utxo_id_index,
          		origin_block.block_no as tx_block_no,
          		origin_block.slot_no as tx_slot_no,
          		origin_block.epoch_no as tx_epoch_no,
          		origin_tx.block_index as tx_index_in_block,
          		tx_out.address,
          		datum.value as datum,
          		array_agg(concat_ws('#', encode(consumes_tx.hash, 'hex'), consumes_tx_in.tx_out_index) ORDER BY consumes_tx.hash, consumes_tx_in.tx_out_index) as tx_inputs
			FROM tx_out
			INNER JOIN tx    origin_tx       ON tx_out.tx_id = origin_tx.id
			INNER JOIN block origin_block    ON origin_tx.block_id = origin_block.id
          	LEFT JOIN tx_in consuming_tx_in  ON tx_out.tx_id = consuming_tx_in.tx_out_id AND tx_out.index = consuming_tx_in.tx_out_index
          	LEFT JOIN tx    consuming_tx     ON consuming_tx_in.tx_in_id = consuming_tx.id
          	LEFT JOIN block consuming_block  ON consuming_tx.block_id = consuming_block.id
			LEFT JOIN tx_in consumes_tx_in   ON consumes_tx_in.tx_in_id = origin_tx.id
          	LEFT JOIN tx_out consumes_tx_out ON consumes_tx_out.tx_id = consumes_tx_in.tx_out_id AND consumes_tx_in.tx_out_index = consumes_tx_out.index
          	LEFT JOIN tx consumes_tx         ON consumes_tx.id = consumes_tx_out.tx_id
          	LEFT JOIN datum                  ON tx_out.data_hash = datum.hash
          	WHERE
          		tx_out.address = $1 AND origin_block.block_no <= $2
          		AND (consuming_tx_in.id IS NULL OR consuming_block.block_no > $2)
          		GROUP BY (
					utxo_id_tx_hash,
					utxo_id_index,
					tx_block_no,
					tx_slot_no,
					tx_epoch_no,
					tx_index_in_block,
					tx_out.address,
					datum
				)";
	let rows = sqlx::query_as::<_, MainchainTxOutputRow>(query)
		.bind(&address.0)
		.bind(block)
		.fetch_all(pool)
		.await?;
	let result: Result<Vec<MainchainTxOutput>, sqlx::Error> =
		rows.into_iter().map(MainchainTxOutput::try_from).collect();
	Ok(result?)
}

#[cfg(feature = "candidate-source")]
pub(crate) async fn get_utxos_for_address_tx_in_consumed(
	pool: &Pool<Postgres>,
	address: &Address,
	block: BlockNumber,
) -> Result<Vec<MainchainTxOutput>, SqlxError> {
	let query = "SELECT
          		origin_tx.hash as utxo_id_tx_hash,
          		tx_out.index as utxo_id_index,
          		origin_block.block_no as tx_block_no,
          		origin_block.slot_no as tx_slot_no,
          		origin_block.epoch_no as tx_epoch_no,
          		origin_tx.block_index as tx_index_in_block,
          		tx_out.address,
          		datum.value as datum,
          		array_agg(concat_ws('#', encode(consumes_tx.hash, 'hex'), consumes_tx_out.index) ORDER BY consumes_tx.hash, consumes_tx_out.index) as tx_inputs
			FROM tx_out
			INNER JOIN tx    origin_tx       ON tx_out.tx_id = origin_tx.id
			INNER JOIN block origin_block    ON origin_tx.block_id = origin_block.id
			LEFT JOIN tx    consuming_tx     ON tx_out.consumed_by_tx_id = consuming_tx.id
			LEFT JOIN block consuming_block  ON consuming_tx.block_id = consuming_block.id
			LEFT JOIN tx_out consumes_tx_out ON consumes_tx_out.consumed_by_tx_id = origin_tx.id
			LEFT JOIN tx consumes_tx         ON consumes_tx.id = consumes_tx_out.tx_id
			LEFT JOIN datum                  ON tx_out.data_hash = datum.hash
          	WHERE
          		tx_out.address = $1 AND origin_block.block_no <= $2
          		AND (tx_out.consumed_by_tx_id IS NULL OR consuming_block.block_no > $2)
          		GROUP BY (
					utxo_id_tx_hash,
					utxo_id_index,
					tx_block_no,
					tx_slot_no,
					tx_epoch_no,
					tx_index_in_block,
					tx_out.address,
					datum
				)";
	let rows = sqlx::query_as::<_, MainchainTxOutputRow>(query)
		.bind(&address.0)
		.bind(block)
		.fetch_all(pool)
		.await?;
	let result: Result<Vec<MainchainTxOutput>, sqlx::Error> =
		rows.into_iter().map(MainchainTxOutput::try_from).collect();
	Ok(result?)
}
/// Used by `get_token_utxo_for_epoch` (CandidatesDataSourceImpl),
#[cfg(feature = "candidate-source")]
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
#[cfg(any(feature = "candidate-source"))]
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

/// Check if the index exists.
async fn index_exists(pool: &Pool<Postgres>, index_name: &str) -> Result<bool, sqlx::Error> {
	sqlx::query("select * from pg_indexes where indexname = $1")
		.bind(index_name)
		.fetch_all(pool)
		.await
		.map(|rows| rows.len() == 1)
}

#[cfg(test)]
/// Check if the index exists. Panics on errors.
pub(crate) async fn index_exists_unsafe(pool: &Pool<Postgres>, index_name: &str) -> bool {
	index_exists(pool, index_name).await.unwrap()
}

#[cfg(test)]
mod tests {
	use super::*;
	use hex_literal::hex;

	#[tokio::test]
	async fn tx_in_configuration_is_enabled_if_tx_in_table_exists() {
		let (pool, _db) = crate::test_db::test_db("./testdata/migrations-tx-in-enabled").await;
		let tx_in_config = TxInConfiguration::from_connection(&pool).await.unwrap();

		assert_eq!(tx_in_config, TxInConfiguration::Enabled)
	}

	#[tokio::test]
	async fn tx_in_configuration_is_consumed_if_tx_in_table_does_not_exist() {
		let (pool, _db) = crate::test_db::empty_test_db().await;
		let tx_in_config = TxInConfiguration::from_connection(&pool).await.unwrap();

		assert_eq!(tx_in_config, TxInConfiguration::Consumed)
	}

	#[tokio::test]
	async fn get_block_info_for_utxo_works() {
		let (pool, _db) = crate::test_db::test_db("./testdata/migrations-tx-in-consumed").await;
		// utxo 1 of `consumed_tx_id` in test migration
		let utxo = UtxoId::new(
			hex!("cdefe62b0a0016c2ccf8124d7dda71f6865283667850cc7b471f761d2bc1eb13"),
			1,
		);

		let result = get_block_info_for_tx_hash(&pool, utxo.tx_hash.into())
			.await
			.expect("Should succeed")
			.expect("Should find data");

		assert_eq!(result, TxBlockInfo { block_number: BlockNumber(0), tx_ix: TxIndexInBlock(0) });
	}
}

/// Decodes transaction metadata that is NULL or not valid JSON as `None`
///
/// Anyone can pay to the illiquid circulating supply address and attach whatever metadata they
/// like, so one unreadable metadatum must not fail the whole query. In particular, serde_json
/// rejects JSON nested 128 levels or deeper, which a metadatum of 128 nested lists reaches.
#[cfg(feature = "bridge")]
pub(crate) struct C2mMetadataIfValid(Option<JsonValue>);

#[cfg(feature = "bridge")]
impl sqlx::Type<Postgres> for C2mMetadataIfValid {
	fn type_info() -> <Postgres as Database>::TypeInfo {
		<JsonValue as sqlx::Type<Postgres>>::type_info()
	}

	fn compatible(ty: &<Postgres as Database>::TypeInfo) -> bool {
		<JsonValue as sqlx::Type<Postgres>>::compatible(ty)
	}
}

#[cfg(feature = "bridge")]
impl<'r> Decode<'r, Postgres> for C2mMetadataIfValid {
	fn decode(value: <Postgres as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
		if value.is_null() {
			return Ok(Self(None));
		}
		Ok(Self(<JsonValue as Decode<Postgres>>::decode(value).ok()))
	}
}

#[cfg(feature = "bridge")]
impl From<C2mMetadataIfValid> for Option<JsonValue> {
	fn from(metadata: C2mMetadataIfValid) -> Self {
		metadata.0
	}
}

#[cfg(feature = "bridge")]
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct BridgeTx {
	pub(crate) block_number: BlockNumber,
	pub(crate) block_hash: [u8; 32],
	pub(crate) tx_ix: TxIndexInBlock,
	pub(crate) tx_hash: TxHash,
	/// Value of transaction metadata with a specific C-to-M key.
	/// Not the full metadata JSON. Db-sync metadata uses a separate row per metadata key.
	///
	/// Metadata that cannot be decoded is read as `None`, which makes the transfer's recipient
	/// [sp_partner_chains_bridge::TransferRecipient::Invalid], same as any other unusable value.
	#[sqlx(try_from = "C2mMetadataIfValid")]
	pub(crate) c2m_metadata: Option<JsonValue>,
	/// Sum of bridge token amounts in inputs at bridge address for given tx
	pub(crate) bridge_in: NativeTokenAmount,
	/// Sum of bridge token amounts in outputs at bridge address for given tx
	pub(crate) bridge_out: NativeTokenAmount,
	// Sum of bridge token amounts in inputs at reserve address for given tx
	pub(crate) reserve_in: NativeTokenAmount,
	/// Sum of bridge token amounts in outputs at reserve address for given tx
	pub(crate) reserve_out: NativeTokenAmount,
	/// The Reserve state UTXOs the transaction spent and produced, read only for a transaction
	/// that takes bridge tokens out of the reserve
	#[sqlx(skip)]
	pub(crate) reserve_state: ReserveStateTransition,
}
#[cfg(feature = "bridge")]
impl BridgeTx {
	pub(crate) fn tx_id(&self) -> McTxHash {
		self.tx_hash.into()
	}

	pub(crate) fn ordering_key(&self) -> TxOrderingKey {
		(self.block_number, self.tx_ix)
	}
}

#[cfg(feature = "bridge")]
pub(crate) type TxOrderingKey = (BlockNumber, TxIndexInBlock);

/// A Reserve state UTXO: an output at the reserve address holding the Reserve's forever NFT, whose
/// policy is the script hash of that address and whose asset name is empty.
#[cfg(feature = "bridge")]
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct ReserveStateUtxo {
	pub(crate) tx_hash: [u8; 32],
	pub(crate) output_index: TxIndex,
	/// Its datum; `None` when it has none or one that is not Plutus data.
	#[sqlx(try_from = "DbDatumIfValid")]
	pub(crate) datum: Option<DbDatum>,
}

/// The Reserve state UTXOs a transaction spent and the ones it produced.
#[cfg(feature = "bridge")]
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ReserveStateTransition {
	pub(crate) spent: Vec<ReserveStateUtxo>,
	pub(crate) produced: Vec<ReserveStateUtxo>,
}

/// Returns the Reserve state UTXOs transaction `tx_hash` spent and produced at `reserve_address`.
#[cfg(feature = "bridge")]
pub(crate) async fn get_reserve_state_transition(
	tx_in_configuration: TxInConfiguration,
	pool: &Pool<Postgres>,
	reserve_address: &Address,
	tx_hash: TxHash,
) -> Result<ReserveStateTransition, SqlxError> {
	// The forever NFT: the policy is the script hash of the address the output sits at.
	let state_utxo = "
		JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
		JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
		JOIN tx out_tx   ON out_tx.id = tx_out.tx_id
		LEFT JOIN datum  ON datum.hash = tx_out.data_hash
		WHERE tx_out.address = $2
		  AND multi_asset.policy = tx_out.payment_cred
		  AND multi_asset.name = ''::bytea
	";
	let spent_query = match tx_in_configuration {
		TxInConfiguration::Consumed => format!(
			"
			SELECT out_tx.hash AS tx_hash, tx_out.index AS output_index, datum.value AS datum
			FROM tx_out
				JOIN tx consuming_tx ON consuming_tx.id = tx_out.consumed_by_tx_id
			{state_utxo}
			  AND consuming_tx.hash = $1
			ORDER BY out_tx.hash, tx_out.index
			"
		),
		TxInConfiguration::Enabled => format!(
			"
			SELECT out_tx.hash AS tx_hash, tx_out.index AS output_index, datum.value AS datum
			FROM tx_in
				JOIN tx consuming_tx ON consuming_tx.id = tx_in.tx_in_id
				JOIN tx_out ON tx_out.tx_id = tx_in.tx_out_id AND tx_out.index = tx_in.tx_out_index
			{state_utxo}
			  AND consuming_tx.hash = $1
			ORDER BY out_tx.hash, tx_out.index
			"
		),
	};
	let produced_query = format!(
		"
		SELECT out_tx.hash AS tx_hash, tx_out.index AS output_index, datum.value AS datum
		FROM tx_out
		{state_utxo}
		  AND out_tx.hash = $1
		ORDER BY tx_out.index
		"
	);
	let fetch = |query: String| {
		let address = reserve_address.0.clone();
		async move {
			sqlx::query_as::<_, ReserveStateUtxo>(&query)
				.bind(tx_hash)
				.bind(address)
				.fetch_all(pool)
				.await
		}
	};
	Ok(ReserveStateTransition {
		spent: fetch(spent_query).await?,
		produced: fetch(produced_query).await?,
	})
}

#[cfg(feature = "bridge")]
#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum ResolvedBridgeDataCheckpoint {
	Tx {
		block_number: BlockNumber,
		tx_ix: TxIndexInBlock,
	},
	/// A transaction that has to be returned again, without its reserve transfer, which has
	/// already been processed by the runtime.
	TxReserveTransfer {
		block_number: BlockNumber,
		tx_ix: TxIndexInBlock,
	},
	Block {
		number: BlockNumber,
	},
}

#[cfg(feature = "bridge")]
impl ResolvedBridgeDataCheckpoint {
	pub(crate) fn get_block_number(&self) -> BlockNumber {
		match self {
			ResolvedBridgeDataCheckpoint::Block { number } => *number,
			ResolvedBridgeDataCheckpoint::Tx { block_number, .. } => *block_number,
			ResolvedBridgeDataCheckpoint::TxReserveTransfer { block_number, .. } => *block_number,
		}
	}
}

#[cfg(feature = "bridge")]
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct TxBlockInfo {
	pub(crate) block_number: BlockNumber,
	pub(crate) tx_ix: TxIndexInBlock,
}

#[cfg(feature = "bridge")]
pub(crate) async fn get_block_info_for_tx_hash(
	pool: &Pool<Postgres>,
	tx_hash: TxHash,
) -> Result<Option<TxBlockInfo>, SqlxError> {
	let query = sqlx::query_as::<_, TxBlockInfo>(
		"
SELECT
	block.block_no AS block_number,
	tx.block_index AS tx_ix
FROM tx
JOIN block  ON block.id = tx.block_id
WHERE tx.hash = $1
;
",
	)
	.bind(tx_hash);

	Ok(query.fetch_optional(pool).await?)
}

#[cfg(feature = "bridge")]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn get_bridge_txs(
	tx_in_configuration: TxInConfiguration,
	pool: &Pool<Postgres>,
	ics_address: &Address,
	reserve_address: &Address,
	native_token: Asset,
	checkpoint: ResolvedBridgeDataCheckpoint,
	to_block: BlockNumber,
	max_txs: Option<u32>,
) -> Result<Vec<BridgeTx>, SqlxError> {
	use partner_chains_plutus_data::bridge::TOKEN_TRANSFER_METADATUM_KEY;
	use sqlx::QueryBuilder;

	let max_rows = max_txs.as_ref().map(ToString::to_string).unwrap_or("null".into());

	let checkpoint_limit = match checkpoint {
		ResolvedBridgeDataCheckpoint::Block { number } => {
			format!("block.block_no > {}", number.0)
		},
		ResolvedBridgeDataCheckpoint::Tx { block_number, tx_ix } => {
			format!("(block.block_no, tx.block_index) > ({}, {})", block_number.0, tx_ix.0)
		},
		// The transaction itself may still have its ICS transfer left to process, so it is
		// included. Its reserve transfer is filtered out by the caller.
		ResolvedBridgeDataCheckpoint::TxReserveTransfer { block_number, tx_ix } => {
			format!("(block.block_no, tx.block_index) >= ({}, {})", block_number.0, tx_ix.0)
		},
	};

	// Collects every native-token tx_out at the ICS address that has
	// been consumed by another tx, attributed to the consuming tx. Two variants depending on
	// whether db-sync's `tx_out.consumed_by_tx_id` denormalization is populated.
	let bridge_inputs_subquery = match tx_in_configuration {
		TxInConfiguration::Consumed => {
			"
			SELECT
				  tx_out.consumed_by_tx_id  AS consuming_tx_id
				, ma_tx_out.quantity        AS quantity
			FROM tx_out
				JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
				JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
			WHERE multi_asset.policy = $3
			  AND multi_asset.name = $4
			  AND tx_out.address = $1
			  AND tx_out.consumed_by_tx_id IS NOT NULL
		"
		},
		TxInConfiguration::Enabled => {
			"
			SELECT
			    tx_in.tx_in_id     AS consuming_tx_id
			  , ma_tx_out.quantity AS quantity
			FROM tx_in
				JOIN tx_out      ON tx_out.tx_id = tx_in.tx_out_id AND tx_out.index = tx_in.tx_out_index
				JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
				JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
			WHERE multi_asset.policy = $3
				AND multi_asset.name = $4
				AND tx_out.address = $1
		"
		},
	};

	let reserve_inputs_subquery = match tx_in_configuration {
		TxInConfiguration::Consumed => {
			"
			SELECT
				  tx_out.consumed_by_tx_id  AS consuming_tx_id
				, ma_tx_out.quantity        AS quantity
			FROM tx_out
				JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
				JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
			WHERE multi_asset.policy = $3
			  AND multi_asset.name = $4
			  AND tx_out.address = $2
			  AND tx_out.consumed_by_tx_id IS NOT NULL
		"
		},
		TxInConfiguration::Enabled => {
			"
			SELECT
			    tx_in.tx_in_id     AS consuming_tx_id
			  , ma_tx_out.quantity AS quantity
			FROM tx_in
				JOIN tx_out      ON tx_out.tx_id = tx_in.tx_out_id AND tx_out.index = tx_in.tx_out_index
				JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
				JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
			WHERE multi_asset.policy = $3
				AND multi_asset.name = $4
				AND tx_out.address = $2
		"
		},
	};

	// Collects every native-token tx_out at the ICS address, attributed to the producing tx.
	let bridge_outputs_subquery = "
		SELECT
			  tx_out.tx_id       AS producing_tx_id
			, ma_tx_out.quantity AS quantity
		FROM tx_out
			JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
			JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
		WHERE multi_asset.policy = $3
		  AND multi_asset.name = $4
		  AND tx_out.address = $1
	";

	let reserve_outputs_subquery = "
		SELECT
			  tx_out.tx_id       AS producing_tx_id
			, ma_tx_out.quantity AS quantity
		FROM tx_out
			JOIN ma_tx_out   ON ma_tx_out.tx_out_id = tx_out.id
			JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
		WHERE multi_asset.policy = $3
		  AND multi_asset.name = $4
		  AND tx_out.address = $2
	";

	// TODO: improve query by using metadata.ident "cache" and tx, tx_out, ma_tx_out,
	// tx_metadata and tx_in ids boundaries. https://github.com/midnightntwrk/partner-chains/issues/26
	let mut query_builder = QueryBuilder::new(&format!(
		"
		WITH
			bridge_inputs  AS ({bridge_inputs_subquery}),
			bridge_outputs AS ({bridge_outputs_subquery}),
			reserve_inputs  AS ({reserve_inputs_subquery}),
			reserve_outputs AS ({reserve_outputs_subquery}),
			relevant_txs AS (SELECT DISTINCT producing_tx_id AS tx_id FROM bridge_outputs)
		SELECT * FROM
			(SELECT
				  block.block_no   AS block_number
				, block.hash       AS block_hash
				, tx.block_index   AS tx_ix
				, tx.hash          AS tx_hash
				, tx_metadata.json AS c2m_metadata
				, COALESCE((SELECT sum(quantity) FROM bridge_inputs WHERE consuming_tx_id = tx.id), 0) AS bridge_in
				, COALESCE((SELECT sum(quantity) FROM bridge_outputs WHERE producing_tx_id = tx.id), 0) AS bridge_out
				, COALESCE((SELECT sum(quantity) FROM reserve_inputs WHERE consuming_tx_id = tx.id), 0) AS reserve_in
				, COALESCE((SELECT sum(quantity) FROM reserve_outputs WHERE producing_tx_id = tx.id), 0) AS reserve_out
			FROM tx
			    JOIN block        ON block.id = tx.block_id
			    JOIN relevant_txs ON relevant_txs.tx_id = tx.id
			    LEFT JOIN tx_metadata ON tx_metadata.tx_id = tx.id AND tx_metadata.key = $5
			WHERE block.block_no <= $6
				AND {checkpoint_limit}) AS bridge_tx_totals
		WHERE bridge_out > bridge_in OR reserve_in > reserve_out
		ORDER BY block_number, tx_ix
		LIMIT {max_rows};
		"
	));

	let query = query_builder
		.build_query_as::<BridgeTx>()
		.bind(&ics_address.0)
		.bind(&reserve_address.0)
		.bind(&native_token.policy_id.0)
		.bind(&native_token.asset_name.0)
		.bind(i64::try_from(TOKEN_TRANSFER_METADATUM_KEY).expect("Constant is valid i64"))
		.bind(to_block);
	let mut txs = query.fetch_all(pool).await?;
	for tx in txs.iter_mut().filter(|tx| tx.reserve_in > tx.reserve_out) {
		tx.reserve_state =
			get_reserve_state_transition(tx_in_configuration, pool, reserve_address, tx.tx_hash)
				.await?;
	}
	Ok(txs)
}
