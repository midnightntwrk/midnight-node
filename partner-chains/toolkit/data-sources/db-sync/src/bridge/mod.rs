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
			classification: ReserveClassification,
		) -> Result<
			(Vec<BridgeTransferV1<RecipientAddress>>, BridgeDataCheckpoint),
			Box<dyn std::error::Error + Send + Sync>,
		> {
			let context = ReadContext::new(&main_chain_scripts, classification);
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
					let tx_hash = (*tx_hash).into();
					ResolvedBridgeDataCheckpoint::Tx { block_number, tx_ix, tx_hash }
				},
				// The reserve transfer of this transaction, which the runtime has already
				// handled, is left out of the returned data below.
				BridgeDataCheckpoint::TxReserveTransfer(tx) => {
					let TxBlockInfo { block_number, tx_ix } = self.resolve_tx_position(*tx).await?;
					let tx_hash = (*tx).into();
					ResolvedBridgeDataCheckpoint::TxReserveTransfer { block_number, tx_ix, tx_hash }
				},
				BridgeDataCheckpoint::Block(number) => {
					ResolvedBridgeDataCheckpoint::Block { number: (*number).into() }
				},
			};

			let txs = get_bridge_txs(
				self.db_sync_config.get_tx_in_config().await?,
				&self.pool,
				&main_chain_scripts.illiquid_circulation_supply_validator_address.into(),
				&main_chain_scripts.reserve_validator_address.into(),
				asset,
				resolved_checkpoint,
				current_mc_block.block_no,
				Some(max_txs_to_read(max_transfers)),
				classification,
			)
			.await?;

			Ok(txs_to_transfers(
				txs,
				&data_checkpoint,
				max_transfers,
				current_mc_block.block_no,
				&context,
			))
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
	context: &ReadContext,
) -> (Vec<BridgeTransferV1<RecipientAddress>>, BridgeDataCheckpoint)
where
	RecipientAddress: for<'a> TryFrom<&'a [u8]>,
{
	// Hitting the transaction limit means there may be further transactions before `block_bound`
	// that were not read.
	let all_txs_read = txs.len() < max_txs_to_read(max_transfers) as usize;

	let mut remaining = txs
		.into_iter()
		.flat_map(|tx| tx_to_transfers::<RecipientAddress>(tx, context))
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

/// What reading a transaction needs besides the transaction: how the Reserve is read, and the
/// addresses and asset it is read for
pub(crate) struct ReadContext {
	classification: ReserveClassification,
	ics_address: String,
	reserve_address: String,
	night_policy: Vec<u8>,
	night_name: Vec<u8>,
}

impl ReadContext {
	pub(crate) fn new(
		main_chain_scripts: &MainChainScripts,
		classification: ReserveClassification,
	) -> Self {
		Self {
			classification,
			ics_address: main_chain_scripts
				.illiquid_circulation_supply_validator_address
				.to_string(),
			reserve_address: main_chain_scripts.reserve_validator_address.to_string(),
			night_policy: main_chain_scripts.token_policy_id.0.to_vec(),
			night_name: main_chain_scripts.token_asset_name.0.to_vec(),
		}
	}
}

/// The transfers of one transaction: a reserve transfer, if any, then the user transfer, if any
fn tx_to_transfers<RecipientAddress>(
	tx: BridgeTx,
	context: &ReadContext,
) -> Vec<BridgeTransferV1<RecipientAddress>>
where
	RecipientAddress: for<'a> TryFrom<&'a [u8]>,
{
	match context.classification {
		ReserveClassification::Netting => netted_transfers(tx),
		ReserveClassification::Positive => classified_transfers(tx, context),
	}
}

/// Under [ReserveClassification::Positive]: a release is the NIGHT it pays the ICS, and the rest
/// of the ICS credit is the user's. An unexpected Reserve spend is a reserve transfer of the NIGHT
/// that left the Reserve address, and that NIGHT is taken out of the ICS credit too, since it may
/// have gone there: the user is never credited NIGHT that may be the Reserve's. Any other Reserve
/// spend leaves the ICS credit whole to the user.
fn classified_transfers<RecipientAddress>(
	tx: BridgeTx,
	context: &ReadContext,
) -> Vec<BridgeTransferV1<RecipientAddress>>
where
	RecipientAddress: for<'a> TryFrom<&'a [u8]>,
{
	let mc_tx_hash = tx.tx_id();
	let ics_credit: u64 = tx.bridge_out.saturating_sub(tx.bridge_in).into();
	let reserve = match &tx.reserve_spend {
		Some(spend) => classify_reserve_spend(&tx, spend, context),
		None => None,
	};
	let mut transfers = Vec::with_capacity(2);
	let user_amount = match reserve {
		Some((amount, release)) => {
			let recipient = TransferRecipient::Reserve { release };
			transfers.push(BridgeTransferV1 { mc_tx_hash, amount, recipient });
			ics_credit.saturating_sub(amount)
		},
		None => ics_credit,
	};
	if user_amount > 0 {
		let recipient = metadata_to_recipient(tx.c2m_metadata);
		transfers.push(BridgeTransferV1 { mc_tx_hash, amount: user_amount, recipient });
	}
	transfers
}

/// What a transaction that spends the Reserve did to it (Reserve MIP, Release destination and
/// classification): a release, with the NIGHT it released, or an unexpected spend, with the NIGHT
/// that left the Reserve address, 0 included; `None` for a spend that leaves the Reserve's NIGHT
/// and release state as they were.
fn classify_reserve_spend(
	tx: &BridgeTx,
	spend: &ReserveSpend,
	context: &ReadContext,
) -> Option<(u64, ReserveRelease)> {
	let is_reserve = |utxo: &&SpendUtxo| utxo.address == context.reserve_address;
	let reserve_inputs: Vec<&SpendUtxo> = spend.inputs.iter().filter(is_reserve).collect();
	let reserve_outputs: Vec<&SpendUtxo> = spend.outputs.iter().filter(is_reserve).collect();
	let state_inputs: Vec<&SpendUtxo> =
		reserve_inputs.iter().copied().filter(|u| holds_forever_nft(u)).collect();
	let state_outputs: Vec<&SpendUtxo> =
		reserve_outputs.iter().copied().filter(|u| holds_forever_nft(u)).collect();
	let (state_input, state_output) = (only(&state_inputs), only(&state_outputs));
	let release = ReserveRelease {
		cardano_block_hash: McBlockHash(tx.block_hash),
		cardano_block_number: tx.block_number.0,
		reserve_input: state_input.map(|utxo| UtxoId::new(utxo.tx_hash, utxo.output_index)),
		state_before: state_input.and_then(reserve_state),
		state_after: state_output.and_then(reserve_state),
		kind: ReserveSpendKind::Release,
	};
	if let Some(amount) = released(spend, &reserve_inputs, context, &release) {
		return Some((amount, release));
	}

	let night_in: u64 =
		reserve_inputs.iter().map(|u| night(u, context)).fold(0, u64::saturating_add);
	let night_out: u64 =
		reserve_outputs.iter().map(|u| night(u, context)).fold(0, u64::saturating_add);
	let state_kept = match (&state_inputs[..], &state_outputs[..]) {
		// The merge before Init, which moves no forever NFT.
		([], []) => true,
		([input], [output]) => match (reserve_state(input), reserve_state(output)) {
			// Pause or Unpause: only `paused` changes.
			(Some(before), Some(after)) => {
				ReserveRewardState { paused: before.paused, ..after } == before
			},
			// Init: a first state, of which nothing is released yet.
			(None, Some(after)) => after.cumulative_released_star == 0 && !after.paused,
			// The NFT moves without a release state: the Reserve logic before Init.
			(None, None) => true,
			(Some(_), None) => false,
		},
		_ => false,
	};
	if night_in == night_out && state_kept {
		return None;
	}
	let amount = night_in.saturating_sub(night_out);
	Some((amount, ReserveRelease { kind: ReserveSpendKind::Unexpected, ..release }))
}

/// The NIGHT `spend` released, if it has the one shape `reserve_logic_v2`'s `Release` permits: the
/// one Reserve input, holding the forever NFT, NIGHT and nothing else, with a state that is not
/// paused; no input at the ICS; first the ICS output, holding exactly the released NIGHT, then
/// the Reserve output, holding the forever NFT, the rest of the NIGHT and nothing else, with the
/// state the release leaves; and no other output at either address. The released NIGHT must be
/// what the two states differ by. Whether it is what the schedule gives is the runtime's to check.
fn released(
	spend: &ReserveSpend,
	reserve_inputs: &[&SpendUtxo],
	context: &ReadContext,
	release: &ReserveRelease,
) -> Option<u64> {
	let is_reserve = |utxo: &SpendUtxo| utxo.address == context.reserve_address;
	let is_ics = |utxo: &SpendUtxo| utxo.address == context.ics_address;
	let [input] = reserve_inputs else { return None };
	let [ics_output, reserve_output, rest @ ..] = &spend.outputs[..] else { return None };
	if spend.inputs.iter().any(is_ics)
		|| rest.iter().any(|u| is_reserve(u) || is_ics(u))
		|| !is_ics(ics_output)
		|| !is_reserve(reserve_output)
	{
		return None;
	}
	let only_nft_and_night = |utxo: &SpendUtxo| {
		holds_forever_nft(utxo)
			&& utxo
				.tokens
				.iter()
				.all(|token| is_forever_nft(utxo, token) || is_night(token, context))
	};
	let amount = match &ics_output.tokens[..] {
		[token] if is_night(token, context) && token.2 > 0 => token.2,
		_ => return None,
	};
	if !only_nft_and_night(input)
		|| !only_nft_and_night(reserve_output)
		|| night(input, context).checked_sub(amount) != Some(night(reserve_output, context))
	{
		return None;
	}
	let (before, after) = (release.state_before.as_ref()?, release.state_after.as_ref()?);
	let amount_star = u128::from(amount);
	let moved = before.curve_remaining_star.checked_sub(after.curve_remaining_star)
		== Some(amount_star)
		&& after.cumulative_released_star.checked_sub(before.cumulative_released_star)
			== Some(amount_star);
	(!before.paused && !after.paused && moved).then_some(amount)
}

fn only<'a>(utxos: &[&'a SpendUtxo]) -> Option<&'a SpendUtxo> {
	match utxos {
		[utxo] => Some(*utxo),
		_ => None,
	}
}

/// Whether `token` is the forever NFT of the script `utxo` sits at: its policy is that script's
/// hash and its name is empty.
fn is_forever_nft(utxo: &SpendUtxo, (policy, name, quantity): &(Vec<u8>, Vec<u8>, u64)) -> bool {
	utxo.payment_cred.as_ref() == Some(policy) && name.is_empty() && *quantity == 1
}

fn holds_forever_nft(utxo: &SpendUtxo) -> bool {
	utxo.tokens.iter().any(|token| is_forever_nft(utxo, token))
}

fn is_night((policy, name, _): &(Vec<u8>, Vec<u8>, u64), context: &ReadContext) -> bool {
	*policy == context.night_policy && *name == context.night_name
}

fn night(utxo: &SpendUtxo, context: &ReadContext) -> u64 {
	utxo.tokens
		.iter()
		.filter(|token| is_night(token, context))
		.map(|token| token.2)
		.fold(0, u64::saturating_add)
}

/// The release state in a Reserve UTXO's datum, `None` when it has none or another one
fn reserve_state(utxo: &SpendUtxo) -> Option<ReserveRewardState> {
	reserve_reward_state(utxo.datum.as_deref()?).ok()
}

/// Under [ReserveClassification::Netting]: works under the assumption that the Reserve can unlock
/// only to the ICS. If the Reserve shrank, the delta went to the ICS. The user transfer is the
/// rest of the ICS surplus. If that took tokens out of the ICS, it was an ICS withdrawal, which
/// this bridge does not support, so it yields no [BridgeTransferV1].
fn netted_transfers<RecipientAddress>(tx: BridgeTx) -> Vec<BridgeTransferV1<RecipientAddress>>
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
		kind: ReserveSpendKind::Release,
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
				return Err(minicbor::decode::Error::message(
					"a general constructor is [alternative, fields]",
				));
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
