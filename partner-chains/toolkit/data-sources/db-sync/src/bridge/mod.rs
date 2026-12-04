//! Db-Sync data source used by the Partner Chain token bridge observability
//!
//! # Assumptions
//!
//! The data source implementation assumes that the utxos found at the illiquid circulating
//! supply address conform to rules that are enforced by the Partner Chains smart contracts.
//!
//! Most importantly, transactions that spend any UTXOs from the ICS can only create at most
//! one new UTXO at the ICS address. Conversely, transactions that create more than one UTXO
//! at the illiquid supply address can only spend UTXOs from outside of it. This guarantees
//! that the observability layer can always correctly identify the number of tokens transfered
//! by calculating the delta of `tokens in the new UTXO` - `tokens in the old ICS UTXOs`.
//!
//! # Usage
//!
//! ```rust
//! use partner_chains_db_sync_data_sources::*;
//! use sidechain_domain::mainchain_epoch::MainchainEpochConfig;
//! use sqlx::PgPool;
//! use std::sync::Arc;
//!
//! // Number of stable blocks ahead the bridge data source should try to cache.
//! // This is only possible when the node is catching up and speeds up syncing.
//! const BRIDGE_TRANSFER_CACHE_LOOKAHEAD: u32 = 128;
//!
//! pub fn create_data_sources(
//!     pool: PgPool,
//!     block_config: DbSyncBlockDataSourceConfig,
//!     mc_epoch_config: &MainchainEpochConfig,
//!     metrics_opt: Option<McFollowerMetrics>,
//! ) -> (/* other data sources */ CachedTokenBridgeDataSourceImpl) {
//!     // block data source is reused between various other data sources
//!     let block = Arc::new(BlockDataSourceImpl::from_config(pool.clone(), block_config, mc_epoch_config));
//!
//!     // create other data sources
//!
//!     let bridge = CachedTokenBridgeDataSourceImpl::new(
//!         pool,
//!         metrics_opt,
//!         block,
//!         BRIDGE_TRANSFER_CACHE_LOOKAHEAD,
//!	    );
//!
//!     (/* other data sources */ bridge)
//! }
//! ```

use crate::McFollowerMetrics;
use crate::db_model::*;
use crate::metrics::observed_async_trait;
use sidechain_domain::{McBlockHash, McTxHash, UtxoId};
use sp_partner_chains_bridge::*;
use sqlx::PgPool;
use sqlx::types::JsonValue;
use std::fmt::Debug;

#[cfg(test)]
mod tests;

pub(crate) mod cache;

/// Db-Sync data source serving data for Partner Chains token bridge
pub struct TokenBridgeDataSourceImpl {
	/// Postgres connection pool
	pool: PgPool,
	/// Prometheus metrics client
	metrics_opt: Option<McFollowerMetrics>,
	/// Configuration used by Db-Sync
	db_sync_config: DbSyncConfigurationProvider,
}

impl TokenBridgeDataSourceImpl {
	/// Crates a new token bridge data source
	pub fn new(pool: PgPool, metrics_opt: Option<McFollowerMetrics>) -> Self {
		Self { db_sync_config: DbSyncConfigurationProvider::new(pool.clone()), pool, metrics_opt }
	}
}

observed_async_trait!(
	impl<RecipientAddress> TokenBridgeDataSource<RecipientAddress> for TokenBridgeDataSourceImpl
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
		) -> Result<
			(Vec<BridgeTransferV1<RecipientAddress>>, BridgeDataCheckpoint),
			Box<dyn std::error::Error + Send + Sync>,
		> {
			let asset = Asset {
				policy_id: main_chain_scripts.token_policy_id.into(),
				asset_name: main_chain_scripts.token_asset_name.into(),
			};

			let current_mc_block = get_block_by_hash(&self.pool, current_mc_block_hash.clone())
				.await?
				.ok_or(format!("Could not find block for hash {current_mc_block_hash:?}"))?;

			let resolved_checkpoint = match &data_checkpoint {
				BridgeDataCheckpoint::Tx(tx_hash) => {
					let TxBlockInfo { block_number, tx_ix } =
						self.resolve_tx_position(*tx_hash).await?;
					ResolvedBridgeDataCheckpoint::Tx { block_number, tx_ix }
				},
				// The reserve transfer of this transaction, which the runtime has already
				// handled, is left out of the returned data below.
				BridgeDataCheckpoint::TxReserveTransfer(tx) => {
					let TxBlockInfo { block_number, tx_ix } = self.resolve_tx_position(*tx).await?;
					ResolvedBridgeDataCheckpoint::TxReserveTransfer { block_number, tx_ix }
				},
				BridgeDataCheckpoint::Block(number) => {
					ResolvedBridgeDataCheckpoint::Block { number: (*number).into() }
				},
			};

			// Moving a checkpoint ahead of the current block back to it would return transfers it
			// has already passed.
			if resolved_checkpoint.get_block_number() > current_mc_block.block_no {
				return Ok((vec![], data_checkpoint));
			}

			let txs = get_bridge_txs(
				self.db_sync_config.get_tx_in_config().await?,
				&self.pool,
				&main_chain_scripts.illiquid_circulation_supply_validator_address.into(),
				&main_chain_scripts.reserve_validator_address.into(),
				asset,
				resolved_checkpoint,
				current_mc_block.block_no,
				Some(max_txs_to_read(max_transfers)),
			)
			.await?;

			Ok(txs_to_transfers(txs, &data_checkpoint, max_transfers, current_mc_block.block_no))
		}
	}
);

impl TokenBridgeDataSourceImpl {
	async fn resolve_tx_position(
		&self,
		tx_hash: McTxHash,
	) -> Result<TxBlockInfo, Box<dyn std::error::Error + Send + Sync>> {
		get_block_info_for_tx_hash(&self.pool, tx_hash.into()).await?.ok_or_else(|| {
			format!("Could not find block info for data checkpoint tx: {tx_hash:?}").into()
		})
	}
}

/// Number of Cardano transaction rows to read in order to return up to `max_transfers` transfers
///
/// One transaction yields at least one transfer, of which at most one is dropped as already
/// processed, so reading one transaction more than the transfer limit guarantees that the limit
/// can always be filled if there is enough data for it. In particular, progress is always
/// possible, even with a limit of a single transfer.
fn max_txs_to_read(max_transfers: u32) -> u32 {
	max_transfers.saturating_add(1)
}

/// Turns the observed Cardano transactions into the transfers to be handled next
///
/// Transfers are returned in the order they were made, cut off at `max_transfers`. The cut can
/// fall between the two transfers of one Cardano transaction, in which case the returned
/// checkpoint is a [BridgeDataCheckpoint::TxReserveTransfer].
fn txs_to_transfers<RecipientAddress>(
	txs: Vec<BridgeTx>,
	current_checkpoint: &BridgeDataCheckpoint,
	max_transfers: u32,
	block_bound: BlockNumber,
) -> (Vec<BridgeTransferV1<RecipientAddress>>, BridgeDataCheckpoint)
where
	RecipientAddress: for<'a> TryFrom<&'a [u8]>,
{
	// Hitting the transaction limit means there may be further transactions before `block_bound`
	// that were not read.
	let all_txs_read = txs.len() < max_txs_to_read(max_transfers) as usize;

	let mut remaining = txs
		.into_iter()
		.flat_map(tx_to_transfers::<RecipientAddress>)
		// The transfer that the current checkpoint points at has already been handled. This only
		// ever matches the reserve transfer of a `TxReserveTransfer` checkpoint's transaction,
		// because transactions the checkpoint has passed are not returned by the query at all.
		.filter(|transfer| transfer.checkpoint() != *current_checkpoint)
		.peekable();

	let transfers: Vec<BridgeTransferV1<RecipientAddress>> =
		remaining.by_ref().take(max_transfers as usize).collect();

	let checkpoint = if all_txs_read && remaining.peek().is_none() {
		BridgeDataCheckpoint::Block(block_bound.into())
	} else {
		match transfers.last() {
			Some(tx) => tx.checkpoint(),
			None => current_checkpoint.clone(),
		}
	};

	(transfers, checkpoint)
}

/// This function from [BridgeTx] to [Vec<BridgeTransferV1>] works under assumption that
/// Reserve can unlock only to ICS. If reserve shrinked, then delta went to ICS.
/// User transfer is computed in the second place as the rest of ICS surplus.
/// In case the second step took tokens out of ICS, it means it was ICS withdrawal.
/// ICS are not supported by this bride, so no additional [BridgeTransferV1] is emmited in such a case.
fn tx_to_transfers<RecipientAddress>(tx: BridgeTx) -> Vec<BridgeTransferV1<RecipientAddress>>
where
	RecipientAddress: for<'a> TryFrom<&'a [u8]>,
{
	let mc_tx_hash = tx.tx_id();
	let release = reserve_release(&tx);
	let reserve_debit: u64 = tx.reserve_in.saturating_sub(tx.reserve_out).into();
	let ics_credit: u64 = tx.bridge_out.saturating_sub(tx.bridge_in).into();
	let locked_amount = ics_credit.saturating_sub(reserve_debit);

	let mut transfers = Vec::with_capacity(2);

	if reserve_debit > 0 {
		let recipient = TransferRecipient::Reserve { release };
		transfers.push(BridgeTransferV1 { mc_tx_hash, amount: reserve_debit, recipient })
	}

	if locked_amount > 0 {
		let recipient = metadata_to_recipient(tx.c2m_metadata);
		transfers.push(BridgeTransferV1 { mc_tx_hash, amount: locked_amount, recipient })
	}

	transfers
}

/// What `tx` did to the Reserve's state. A state is read only from a transaction that spent exactly
/// one Reserve state UTXO and produced exactly one.
fn reserve_release(tx: &BridgeTx) -> ReserveRelease {
	let only = |utxos: &[ReserveStateUtxo]| match utxos {
		[utxo] => Some(utxo.clone()),
		_ => None,
	};
	let spent = only(&tx.reserve_state.spent);
	let produced = only(&tx.reserve_state.produced);
	let state = |utxo: &Option<ReserveStateUtxo>| {
		let utxo = utxo.as_ref()?;
		match reserve_reward_state(utxo.datum.as_deref()?) {
			Ok(state) => Some(state),
			Err(err) => {
				// The Reserve's own output, so a datum that does not read is a bug to see, not
				// noise to skip; the release is still reported, without that state.
				log::warn!(
					"Reserve state datum of {}#{} is unreadable: {err}",
					hex::encode(utxo.tx_hash),
					utxo.output_index.0
				);
				None
			},
		}
	};
	ReserveRelease {
		cardano_block_hash: McBlockHash(tx.block_hash),
		cardano_block_number: tx.block_number.0,
		reserve_input: spent.as_ref().map(|utxo| UtxoId::new(utxo.tx_hash, utxo.output_index.0)),
		state_before: state(&spent),
		state_after: state(&produced),
	}
}

/// Decodes `reserve_logic_v2`'s `ReserveRewardState` from its datum's CBOR, as on Cardano:
/// `Constr 0 [curve_remaining_star, cumulative_released_star, next_interval_start_ms, paused]`,
/// where `paused` is Aiken's `Bool`, `Constr 0 []` for `False` and `Constr 1 []` for `True`.
/// Field lists may be definite or indefinite arrays; Aiken writes non-empty ones indefinite.
fn reserve_reward_state(datum: &[u8]) -> Result<ReserveRewardState, minicbor::decode::Error> {
	use minicbor::decode::Error;
	let mut d = minicbor::Decoder::new(datum);
	if constructor(&mut d)? != 0 {
		return Err(Error::message("not ReserveRewardState's constructor"));
	}
	let fields = d.array()?;
	if fields.is_some_and(|n| n != 4) {
		return Err(Error::message("ReserveRewardState has 4 fields"));
	}
	let curve_remaining_star = d.u64()?;
	let cumulative_released_star = d.u64()?;
	let next_interval_start_ms = d.u64()?;
	let paused = match constructor(&mut d)? {
		0 => false,
		1 => true,
		_ => return Err(Error::message("paused is not a Bool")),
	};
	// A Bool's field list is empty, definite or not; iterating it reads its end.
	if d.array_iter::<minicbor::data::Int>()?.next().is_some() {
		return Err(Error::message("a Bool has no fields"));
	}
	if fields.is_none() && d.datatype()? != minicbor::data::Type::Break {
		return Err(Error::message("ReserveRewardState has 4 fields"));
	}
	Ok(ReserveRewardState {
		curve_remaining_star: curve_remaining_star.into(),
		cumulative_released_star: cumulative_released_star.into(),
		next_interval_start_ms,
		paused,
	})
}

/// A Plutus data constructor's alternative: tags 121 to 127 for 0 to 6, 1280 to 1400 for 7 to
/// 127, or 102 before `[alternative, fields]`. Leaves the decoder at the field list.
fn constructor(d: &mut minicbor::Decoder) -> Result<u64, minicbor::decode::Error> {
	match d.tag()?.as_u64() {
		tag @ 121..=127 => Ok(tag - 121),
		tag @ 1280..=1400 => Ok(tag - 1280 + 7),
		102 => {
			if d.array()? != Some(2) {
				return Err(minicbor::decode::Error::message("a general constructor is [alternative, fields]"));
			}
			d.u64()
		},
		_ => Err(minicbor::decode::Error::message("not a Plutus data constructor")),
	}
}

fn metadata_to_recipient<RecipientAddress>(
	metadata: Option<JsonValue>,
) -> TransferRecipient<RecipientAddress>
where
	RecipientAddress: for<'a> TryFrom<&'a [u8]>,
{
	match metadata {
		Some(JsonValue::Array(values)) => match values.as_slice() {
			[JsonValue::String(str)] => {
				match str
					.strip_prefix("0x")
					.and_then(|str| hex::decode(str).ok())
					.and_then(|bytes| RecipientAddress::try_from(&bytes).ok())
				{
					Some(recipient) => TransferRecipient::Address { recipient },
					_ => TransferRecipient::Invalid,
				}
			},
			_ => TransferRecipient::Invalid,
		},
		_ => TransferRecipient::Invalid,
	}
}
