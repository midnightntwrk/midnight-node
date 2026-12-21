use super::*;
use crate::BlockDataSourceImpl;
use crate::db_model::BridgeTx;
use futures::lock::Mutex;
use log::debug;
use sidechain_domain::{MainchainBlock, McBlockHash, McTxHash};
use std::{
	cmp::{max, min},
	collections::HashMap,
	error::Error,
	sync::Arc,
};

/// Bridge transfer data source with block range-based caching
///
/// This data source caches utxos in some range [from_block, to_block] (inclusive) and serves
/// queries from the cache. In case of a cache miss, the cache is first replaced before serving
/// data. The cache is filled with utxos in range:
///     [lower_query_bound, max(upper_query_bound, min(upper_query_bound + cache_lookahead, current_stable_tip))]
///
/// In case of queries where the lower bound is a UTXO, all UTXOs from the containing
/// block are stored. Technically servable case where the lower bound UTXO is the last one in its
/// block but the block is not stored, is treated as a cache miss.
pub struct CachedTokenBridgeDataSourceImpl {
	/// Postgres connection pool
	pool: PgPool,
	/// Prometheus metrics client
	metrics_opt: Option<McFollowerMetrics>,
	/// Configuration used by Db-Sync
	db_sync_config: DbSyncConfigurationProvider,
	/// [BlockDataSourceImpl] instance shared with other data sources for cache reuse.
	blocks: Arc<BlockDataSourceImpl>,
	/// Internal data cache
	cache: Arc<Mutex<TokenUtxoCache>>,
	/// Number of additional blocks that should be loaded into cache when refreshing
	cache_lookahead: u32,
}

#[derive(Default)]
pub(crate) struct TokenUtxoCache {
	mc_scripts: MainChainScripts,
	/// The transactions read depend on it, so a change of it empties the cache as a change of the
	/// scripts does
	classification: ReserveClassification,
	start_block: BlockNumber,
	end_block: BlockNumber,
	transfers: Vec<BridgeTx>,
	tx_cache: HashMap<McTxHash, BridgeTx>,
}

impl TokenUtxoCache {
	pub(crate) fn new() -> Self {
		Self::default()
	}

	pub(crate) fn set_query(
		&mut self,
		mc_scripts: MainChainScripts,
		classification: ReserveClassification,
	) {
		if self.mc_scripts != mc_scripts || self.classification != classification {
			self.mc_scripts = mc_scripts;
			self.classification = classification;
			self.transfers = vec![];
			self.tx_cache = HashMap::new();
			self.start_block = BlockNumber(0);
			self.end_block = BlockNumber(0);
		}
	}

	pub(crate) fn set_cached_transfers(
		&mut self,
		start_block: BlockNumber,
		end_block: BlockNumber,
		transfers: Vec<BridgeTx>,
	) {
		self.start_block = start_block;
		self.end_block = end_block;
		self.tx_cache = transfers.iter().map(|tx| (tx.tx_id(), tx.clone())).collect();
		self.transfers = transfers;
	}

	pub(crate) fn serve_from_cache(
		&self,
		checkpoint: &ResolvedBridgeDataCheckpoint,
		to_block: BlockNumber,
		max_txs: u32,
	) -> Option<Vec<BridgeTx>> {
		if self.end_block < to_block {
			return None;
		}

		let skip_pred: Box<dyn FnMut(&&BridgeTx) -> bool> = match checkpoint {
			ResolvedBridgeDataCheckpoint::Block { number }
				if self.start_block <= number.saturating_add(1u32) =>
			{
				Box::new(move |utxo| *number >= utxo.block_number)
			},
			ResolvedBridgeDataCheckpoint::Tx { block_number, tx_ix, tx_hash }
				if self.start_block <= *block_number =>
			{
				Box::new(move |utxo| utxo.ordering_key() <= (*block_number, *tx_ix, *tx_hash))
			},
			// The transaction may still have its ICS transfer left to process, so it is served
			// again. Its reserve transfer is filtered out by the caller.
			ResolvedBridgeDataCheckpoint::TxReserveTransfer { block_number, tx_ix, tx_hash }
				if self.start_block <= *block_number =>
			{
				Box::new(move |utxo| utxo.ordering_key() < (*block_number, *tx_ix, *tx_hash))
			},
			_ => return None,
		};

		Some(
			self.transfers
				.iter()
				.skip_while(skip_pred)
				.take_while(|utxo| to_block.0 >= utxo.block_number.0)
				.take(max_txs as usize)
				.cloned()
				.collect(),
		)
	}

	pub(crate) fn try_resolve_tx_position_from_cache(
		&self,
		tx_id: &McTxHash,
	) -> Option<TxOrderingKey> {
		Some(self.tx_cache.get(tx_id)?.ordering_key())
	}
}

observed_async_trait!(
	impl<RecipientAddress> TokenBridgeDataSource<RecipientAddress> for CachedTokenBridgeDataSourceImpl
	where
		RecipientAddress: Debug,
		RecipientAddress: (for<'a> TryFrom<&'a [u8]>),
	{
		async fn get_transfers(
			&self,
			main_chain_scripts: MainChainScripts,
			data_checkpoint: BridgeDataCheckpoint,
			max_transfers: u32,
			current_mc_block_hash: McBlockHash,
			classification: ReserveClassification,
		) -> Result<
			(Vec<BridgeTransferV1<RecipientAddress>>, BridgeDataCheckpoint),
			Box<dyn std::error::Error + Send + Sync>,
		> {
			let context = ReadContext::new(&main_chain_scripts, classification);
			self.set_cache_query(main_chain_scripts.clone(), classification).await;

			let to_block = self.get_block_by_hash(&current_mc_block_hash).await?.number.into();

			let resolved_checkpoint = self.resolve_data_checkpoint(&data_checkpoint).await?;

			let max_txs = max_txs_to_read(max_transfers);

			let txs = match self.try_serve_from_cache(&resolved_checkpoint, to_block, max_txs).await
			{
				Some(utxos) => utxos,
				None => {
					self.fill_cache(
						main_chain_scripts,
						&resolved_checkpoint,
						to_block,
						classification,
					)
					.await?;
					self.try_serve_from_cache(&resolved_checkpoint, to_block, max_txs)
						.await
						.ok_or("Data should be present in cache after filling cache succeeded")?
				},
			};

			Ok(txs_to_transfers(txs, &data_checkpoint, max_transfers, to_block, &context))
		}
	}
);

impl CachedTokenBridgeDataSourceImpl {
	/// Crates a new token bridge data source
	pub fn new(
		pool: PgPool,
		metrics_opt: Option<McFollowerMetrics>,
		blocks: Arc<BlockDataSourceImpl>,
		cache_lookahead: u32,
	) -> Self {
		Self {
			db_sync_config: DbSyncConfigurationProvider::new(pool.clone()),
			pool,
			metrics_opt,
			blocks,
			cache: Arc::new(Mutex::new(TokenUtxoCache::new())),
			cache_lookahead,
		}
	}

	async fn set_cache_query(
		&self,
		main_chain_scripts: MainChainScripts,
		classification: ReserveClassification,
	) {
		let mut cache = self.cache.lock().await;
		cache.set_query(main_chain_scripts, classification);
	}

	async fn try_serve_from_cache(
		&self,
		data_checkpoint: &ResolvedBridgeDataCheckpoint,
		to_block: BlockNumber,
		max_transfers: u32,
	) -> Option<Vec<BridgeTx>> {
		let cache = self.cache.lock().await;
		cache.serve_from_cache(data_checkpoint, to_block, max_transfers)
	}

	async fn fill_cache(
		&self,
		main_chain_scripts: MainChainScripts,
		data_checkpoint: &ResolvedBridgeDataCheckpoint,
		to_block: BlockNumber,
		classification: ReserveClassification,
	) -> Result<(), Box<dyn Error + Send + Sync>> {
		let from_block = data_checkpoint.get_block_number();

		// We want to load all data in the block of `data_checkpoint`, so we go one block back.
		let effective_data_checkpoint =
			ResolvedBridgeDataCheckpoint::Block { number: from_block.saturating_sub(1u32) };

		let latest_block = match self.get_latest_stable_block().await? {
			Some(block) => block,
			None => {
				debug!(
					"No stable Cardano block found, bridge cache lookahead capped at block {}",
					to_block.0
				);
				to_block
			},
		};

		// The requested block passed stability against the partner-chain block's timestamp, which can
		// be ahead of this node's clock, so it can be above the stable tip and must still be covered.
		let to_block: BlockNumber =
			max(to_block, min(to_block.saturating_add(self.cache_lookahead), latest_block));

		let utxos = get_bridge_txs(
			self.db_sync_config.get_tx_in_config().await?,
			&self.pool,
			&main_chain_scripts.illiquid_circulation_supply_validator_address.clone().into(),
			&main_chain_scripts.reserve_validator_address.clone().into(),
			main_chain_scripts.asset_id().into(),
			effective_data_checkpoint,
			to_block.into(),
			None,
			classification,
		)
		.await?;

		self.set_cached_transfers(from_block, to_block, utxos).await;

		Ok(())
	}

	async fn set_cached_transfers(
		&self,
		start_block: BlockNumber,
		end_block: BlockNumber,
		txs: Vec<BridgeTx>,
	) {
		let mut cache = self.cache.lock().await;
		cache.set_cached_transfers(start_block, end_block, txs);
	}

	pub(super) async fn get_latest_stable_block(
		&self,
	) -> Result<Option<BlockNumber>, Box<dyn Error + Send + Sync>> {
		// Measured from the current time, not the latest Cardano block's: a block that arrived
		// too early becomes stable as time passes, even if Cardano produces no further blocks.
		Ok(self
			.blocks
			.get_latest_stable_block_now()
			.await?
			.map(|block| block.number.into()))
	}

	async fn resolve_tx_position(
		&self,
		tx_hash: &McTxHash,
	) -> Result<TxOrderingKey, Box<dyn Error + Send + Sync>> {
		if let Some(position) = self.cache.lock().await.try_resolve_tx_position_from_cache(tx_hash)
		{
			return Ok(position);
		}
		let tx_hash = (*tx_hash).into();
		let TxBlockInfo { block_number, tx_ix } = get_block_info_for_tx_hash(&self.pool, tx_hash)
			.await?
			.ok_or(format!("Could not find block info for tx: {tx_hash:?}"))?;
		Ok((block_number, tx_ix, tx_hash))
	}

	async fn resolve_data_checkpoint(
		&self,
		data_checkpoint: &BridgeDataCheckpoint,
	) -> Result<ResolvedBridgeDataCheckpoint, Box<dyn Error + Send + Sync>> {
		match data_checkpoint {
			BridgeDataCheckpoint::Block(number) => {
				Ok(ResolvedBridgeDataCheckpoint::Block { number: (*number).into() })
			},
			BridgeDataCheckpoint::Tx(tx_hash) => {
				let (block_number, tx_ix, tx_hash) = self.resolve_tx_position(tx_hash).await?;
				Ok(ResolvedBridgeDataCheckpoint::Tx { block_number, tx_ix, tx_hash })
			},
			BridgeDataCheckpoint::TxReserveTransfer(tx) => {
				let (block_number, tx_ix, tx_hash) = self.resolve_tx_position(tx).await?;
				Ok(ResolvedBridgeDataCheckpoint::TxReserveTransfer { block_number, tx_ix, tx_hash })
			},
		}
	}

	async fn get_block_by_hash(
		&self,
		mc_block_hash: &McBlockHash,
	) -> Result<MainchainBlock, Box<dyn Error + Send + Sync>> {
		Ok(self
			.blocks
			.get_block_by_hash(mc_block_hash.clone())
			.await?
			.ok_or(format!("Could not find block for hash {mc_block_hash:?}"))?)
	}
}
