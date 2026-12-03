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

use crate::ledger_8::{
	BindingKind, BlockContext, ContractAddress, ContractState, DB, DUST_EXPECTED_FILES, Duration,
	DustResolver, Event, FetchMode, LedgerParameters, LedgerState, MidnightDataProvider, Offer,
	OutputMode, PUBLIC_PARAMS, PedersenDowngradeable, ProofKind, PureGeneratorPedersen, Resolver,
	SerdeTransaction, Serializable, SignatureKind, Sp, Storable, SyntheticCost, Tagged, Timestamp,
	Transaction, TransactionContext, TransactionResult, UnshieldedSignatureScheme, Utxo,
	VerifiedTransaction, Wallet, WalletAddress, WalletSeed, WellFormedStrictness, ZswapChainState,
	clamp_and_normalize, compute_overall_fullness, default_storage, deserialize,
};
use crate::replay_stats::{FAILED_TXS, PARTIALLY_FAILED_TXS};
use hex::encode as hex_encode;
use lazy_static::lazy_static;
use std::{
	collections::{HashMap, HashSet},
	sync::Mutex,
	time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::Mutex as MutexTokio;

pub mod builder_context;
pub mod indexer_context;
pub use crate::indexer_client::{IndexerClient, IndexerClientError};
pub use builder_context::BuilderContext;
pub use indexer_context::{IndexerContext, SyncedUtxo};

/// `slot_duration_secs * (1 + MaxSkippedSlots)` = 6 * 2. Fixed for every chain this
/// correction can apply to: those blocks were produced under `SLOT_DURATION = 6s` and
/// `MaxSkippedSlots = 1`. Must stay in step with the node-side constant of the same name in
/// `ledger/src/ledger_8/mod.rs`.
const TBLOCK_CORRECTION_OFFSET_SECS: i128 = 12;

/// The `tblock` to run `well_formed` against, mirroring `well_formed_tblock` in
/// `ledger/src/ledger_8/mod.rs`.
///
/// Historical blocks can contain a *first* transaction whose `ctime` runs ahead of the block
/// timestamp: the producing node served that transaction's `well_formed` result from the strict
/// cache, where it had been verified during mempool ingress at
/// `ParentTimestamp + slot_duration * (1 + MaxSkippedSlots)` (see
/// `<pallet_midnight::Pallet as ValidateUnsigned>::validate_unsigned`). Reproduce that exact
/// timestamp — and only for the first ledger tx in a block, the only position where that cache
/// could hit — so those blocks still replay.
///
/// `skew_tblock` mirrors the node's host-function gate: true when the runtime on-chain at that
/// height imports version 1 of `Ledger8Bridge::apply_transaction`. Decided per block by
/// `fork_aware_context::skews_tblock`. See
/// <https://github.com/midnightntwrk/midnight-node/issues/1924>.
fn well_formed_tblock(
	block_context: &BlockContext,
	is_block_start: bool,
	skew_tblock: bool,
) -> Timestamp {
	if skew_tblock && is_block_start {
		block_context.last_block_time + Duration::from_secs(TBLOCK_CORRECTION_OFFSET_SECS)
	} else {
		block_context.tblock
	}
}

#[cfg(test)]
mod tblock_correction_tests {
	use super::well_formed_tblock;
	use crate::ledger_8::{BlockContext, HashOutput, Timestamp, make_block_context};

	/// Preview #112450 and its parent #112449.
	const TBLOCK: u64 = 1_784_890_542;
	const PARENT: u64 = 1_784_890_536;

	fn ctx() -> BlockContext {
		make_block_context(
			Timestamp::from_secs(TBLOCK),
			HashOutput([1u8; 32]),
			Timestamp::from_secs(PARENT),
		)
	}

	/// The correction has to reach 1784890545 — the `DustActions.ctime` of Preview
	/// #112450's only transaction, 3s past the block's own timestamp — or the block
	/// replays to a different state root than the chain's.
	#[test]
	fn corrects_the_first_tx_when_the_gate_is_on() {
		let corrected = well_formed_tblock(&ctx(), true, true);
		assert_eq!(corrected, Timestamp::from_secs(PARENT + 12));
		assert!(corrected >= Timestamp::from_secs(1_784_890_545));
		assert!(Timestamp::from_secs(TBLOCK) < Timestamp::from_secs(1_784_890_545));
	}

	/// Post-#2002 runtimes import host-function v2 and verify against the block's own
	/// timestamp.
	#[test]
	fn uncorrected_when_the_gate_is_off() {
		assert_eq!(well_formed_tblock(&ctx(), true, false), Timestamp::from_secs(TBLOCK));
	}

	/// Only the block's *first* ledger tx could have hit the producer's warm strict cache.
	#[test]
	fn uncorrected_after_the_first_tx() {
		assert_eq!(well_formed_tblock(&ctx(), false, true), Timestamp::from_secs(TBLOCK));
	}
}

#[derive(Debug, Error)]
pub enum LedgerContextError {
	#[error("mutex poisoned: {0}")]
	MutexPoisoned(String),
	#[error("invalid transaction: {0}")]
	InvalidTransaction(String),
	#[error("cost calculation failed: {0}")]
	CostCalculation(String),
	#[error("block update failed: {0}")]
	BlockUpdate(String),
	#[error(
		"state root mismatch: expected {expected}, actual {actual} (parent block hash: {parent_block_hash})"
	)]
	StateRootMismatch { expected: String, actual: String, parent_block_hash: String },
	#[error(
		"could not compute the local ledger state root to compare against on-chain root {expected} (parent block hash: {parent_block_hash})"
	)]
	StateRootUnavailable { expected: String, parent_block_hash: String },
	#[error("deserialization failed: {0}")]
	Deserialization(String),
	#[error("dust update failed for tx {tx_hash}: {reason}")]
	DustUpdate { tx_hash: String, reason: String },
}

lazy_static! {
	pub static ref DEFAULT_RESOLVER: Resolver = Resolver::new(
		PUBLIC_PARAMS.clone(),
		DustResolver(
			MidnightDataProvider::new(
				FetchMode::OnDemand,
				OutputMode::Log,
				DUST_EXPECTED_FILES.to_owned(),
			)
			.expect("resolver could not be created")
		),
		Box::new(|_key_location| Box::pin(std::future::ready(Ok(None)))),
	);
}

pub struct LedgerContext<D: DB + Clone> {
	pub ledger_state: Mutex<Sp<LedgerState<D>, D>>,
	pub latest_block_context: Mutex<Option<BlockContext>>,
	pub wallets: Mutex<HashMap<WalletSeed, Wallet<D>>>,
	pub resolver: MutexTokio<&'static Resolver>,
}

impl<D: DB + Clone> LedgerContext<D> {
	pub fn new(network_id: impl Into<String>) -> Self {
		Self {
			ledger_state: Mutex::new(Sp::new(LedgerState::new(network_id))),
			wallets: Mutex::new(HashMap::new()),
			resolver: MutexTokio::new(&DEFAULT_RESOLVER),
			latest_block_context: Mutex::new(None),
		}
	}

	pub fn new_from_wallet_seeds(
		network_id: impl Into<String>,
		wallet_seeds: &[WalletSeed],
	) -> Self {
		let with_schemes: Vec<(WalletSeed, UnshieldedSignatureScheme)> = wallet_seeds
			.iter()
			.map(|seed| (seed.clone(), UnshieldedSignatureScheme::Schnorr))
			.collect();
		Self::new_from_wallet_seeds_with_schemes(network_id, &with_schemes)
	}

	/// Like [`Self::new_from_wallet_seeds`] but builds each seed's wallet with an explicit
	/// unshielded signature scheme. The `wallets` map is keyed by seed only, so a given seed
	/// resolves to a single scheme for the lifetime of the context.
	pub fn new_from_wallet_seeds_with_schemes(
		network_id: impl Into<String>,
		wallet_seeds: &[(WalletSeed, UnshieldedSignatureScheme)],
	) -> Self {
		let ledger_state = LedgerState::new(network_id);
		let wallets = Mutex::new(HashMap::new());

		// Use default `Resolver` for Zswaps
		let resolver = MutexTokio::new(&*DEFAULT_RESOLVER);

		for (seed, scheme) in wallet_seeds {
			let wallet = Wallet::new(seed.clone(), &ledger_state, *scheme);
			wallets
				.lock()
				.expect("Error locking `LedgerContext` wallets")
				.insert(seed.clone(), wallet);
		}

		Self {
			ledger_state: Mutex::new(Sp::new(ledger_state)),
			wallets,
			resolver,
			latest_block_context: Mutex::new(None),
		}
	}

	/// An independent copy to build a fork on: ledger state, wallets and block context are
	/// cloned, the resolver is shared.
	pub fn snapshot(&self) -> Self {
		Self {
			ledger_state: Mutex::new(self.ledger_state.lock().expect("ledger_state lock").clone()),
			latest_block_context: Mutex::new(
				self.latest_block_context.lock().expect("latest_block_context lock").clone(),
			),
			wallets: Mutex::new(self.wallets.lock().expect("wallets lock").clone()),
			resolver: MutexTokio::new(*self.resolver.try_lock().expect("resolver is not in use")),
		}
	}

	/// Apply all transactions in a block to the ledger, returning events without
	/// processing wallets. Also applies `post_block_update` (fee adjustments).
	/// `root_verified` must only be true when the caller checks the resulting
	/// state root against the chain.
	/// `skew_tblock` mirrors the node's host-function gate; see [`well_formed_tblock`].
	fn apply_txs_collect_events<S: SignatureKind<D>, P: ProofKind<D> + std::fmt::Debug>(
		&self,
		txs: &[SerdeTransaction<S, P, D>],
		block_context: &BlockContext,
		root_verified: bool,
		skew_tblock: bool,
	) -> Result<Vec<Event<D>>, LedgerContextError>
	where
		Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
	{
		let mut total_cost = SyntheticCost::ZERO;
		let mut all_events: Vec<Event<D>> = Vec::new();
		let strictness = Self::strictness_for(block_context, root_verified);
		// Mirrors the node's `Ledger::is_block_start()`, which is `block_fullness.is_zero()`:
		// fullness accrues in `apply_verified_transaction` / `apply_system_tx`, so a tx that
		// never got past `well_formed` leaves the next tx still at the block start.
		let mut is_block_start = true;
		for tx in txs {
			let corrected = well_formed_tblock(block_context, is_block_start, skew_tblock);
			let mut result =
				self.update_from_tx_at_tblock(tx, block_context, strictness, corrected);

			// The producer verified at whichever tblock its warm strict cache held, so a
			// historical first tx is valid at either. Mirrors the retry in
			// `Ledger::get_verified_transaction` (`ledger/src/ledger_8/mod.rs`); e.g. mainnet
			// #1788980's first tx is only valid uncorrected.
			if matches!(result, Err(LedgerContextError::InvalidTransaction(_)))
				&& corrected != block_context.tblock
			{
				// The speculative attempt above already bumped `FAILED_TXS`; the retry is the
				// authoritative outcome for this tx, so undo that before re-running.
				FAILED_TXS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
				result = self.update_from_tx_at_tblock(
					tx,
					block_context,
					strictness,
					block_context.tblock,
				);
			}

			match result {
				Ok((events, cost)) => {
					all_events.extend(events);
					total_cost = total_cost + cost;
					is_block_start = false;
				},
				// A `well_formed` rejection that survives the retry above is not evidence of an
				// invalid block: on-chain, `pallet_midnight::send_mn_transaction` hits this same
				// check via `LedgerApi::apply_transaction` and simply fails that one extrinsic's
				// dispatch (storage rolled back, `ExtrinsicFailed` emitted) without affecting
				// block validity. Already-committed, external chain history is replayed here, so
				// mirror that instead of aborting the whole replay.
				Err(LedgerContextError::InvalidTransaction(reason)) => {
					let hash = hex::encode(tx.transaction_hash().0.0);
					log::warn!(
						"Tolerating well_formed rejection {reason} of tx 0x{hash} while replaying block"
					);
				},
				Err(e) => return Err(e),
			}
		}

		let mut latest_ledger_state = self
			.ledger_state
			.lock()
			.map_err(|e| LedgerContextError::MutexPoisoned(format!("ledger_state: {e:?}")))?;
		let block_limits = latest_ledger_state.parameters.limits.block_limits;
		let normalized_fullness =
			clamp_and_normalize(&total_cost, &block_limits, "update_from_block");
		let overall_fullness = compute_overall_fullness(&normalized_fullness);
		*latest_ledger_state = Sp::new(
			latest_ledger_state
				.post_block_update(block_context.tblock, normalized_fullness, overall_fullness)
				.map_err(|e| LedgerContextError::BlockUpdate(format!("{e:?}")))?,
		);

		Ok(all_events)
	}

	/// Replay accumulated dust events to all wallets in parallel (no TTL processing).
	pub fn update_dust_from_events(&self, events: &[Event<D>])
	where
		D: Sync,
	{
		use rayon::prelude::*;
		log::debug!(
			target: crate::ledger_8::transaction::PERF_TARGET,
			"[perf] flushing {} events for {} wallets",
			events.len(),
			self.wallets.lock().expect("lock").len(),
		);
		self.wallets
			.lock()
			.expect("Error locking `LedgerContext` wallets")
			.par_iter_mut()
			.for_each(|(_, wallet)| {
				wallet
					.update_dust_from_tx(events)
					.unwrap_or_else(|e| panic!("failed to replay dust events: {e}"));
			});
	}

	pub fn update_dust_from_block(&self, block_context: &BlockContext)
	where
		D: Sync,
	{
		use rayon::prelude::*;
		self.wallets
			.lock()
			.expect("Error locking `LedgerContext` wallets")
			.par_iter_mut()
			.for_each(|(_, wallet)| {
				wallet.update_dust_from_block(block_context);
			});
	}

	pub fn update_ledger_state_from_bytes(&self, state: &[u8]) -> Result<(), LedgerContextError> {
		let mut latest_ledger_state = self
			.ledger_state
			.lock()
			.map_err(|e| LedgerContextError::MutexPoisoned(format!("ledger_state: {e:?}")))?;
		let new_state: LedgerState<D> = deserialize(state)
			.map_err(|e| LedgerContextError::Deserialization(format!("{e:?}")))?;
		*latest_ledger_state = Sp::new(new_state);
		Ok(())
	}

	/// Updates ledger state with transactions from a block and produces events. Caller must
	/// eventually call `update_dust_from_events` with accumulated events and `update_dust_from_block`
	/// with last processed block if he needs `self.wallets` to be up to date.
	///
	/// Safety: only use during cold-start replay where no concurrent `spend()`/`mark_spent()`
	/// calls are active — `pending_until` and `spent_utxos` clearing depend on per-block
	/// `process_ttls` which is deferred. This is naturally satisfied by the toolkit, which
	/// always replays all blocks to reconstruct state before building any transactions.
	pub fn update_from_block<S: SignatureKind<D>, P: ProofKind<D> + std::fmt::Debug>(
		&self,
		txs: &[SerdeTransaction<S, P, D>],
		block_context: &BlockContext,
		state_root: Option<&Vec<u8>>,
		state: Option<&Vec<u8>>,
		skew_tblock: bool,
	) -> Result<Vec<Event<D>>, LedgerContextError>
	where
		Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
	{
		// With a `state` override (genesis) the root is computed over the override,
		// not the tx effects, so the root check cannot stand in for verification.
		let root_verified = state_root.is_some() && state.is_none();
		let events =
			self.apply_txs_collect_events(txs, block_context, root_verified, skew_tblock)?;

		// Genesis block: overwrite ledger state with the canonical genesis state,
		// since constructor params aren't directly observable from genesis txs.
		if let Some(state) = state {
			self.update_ledger_state_from_bytes(state)?;
		}

		self.verify_state_root(block_context, state_root)?;

		*self.latest_block_context.lock().map_err(|e| {
			LedgerContextError::MutexPoisoned(format!("latest_block_context: {e:?}"))
		})? = Some(block_context.clone());

		Ok(events)
	}

	pub fn latest_block_context(&self) -> BlockContext {
		self.latest_block_context
			.lock()
			.expect("failed to lock latest_block_context")
			.as_ref()
			.cloned()
			.unwrap_or_else(|| {
				let now = Timestamp::from_secs(
					SystemTime::now()
						.duration_since(UNIX_EPOCH)
						.expect("time has run backwards")
						.as_secs(),
				);
				crate::ledger_8::make_block_context(now, Default::default(), Default::default())
			})
	}

	fn verify_state_root(
		&self,
		block_context: &BlockContext,
		state_root: Option<&Vec<u8>>,
	) -> Result<(), LedgerContextError> {
		let latest_ledger_state = self
			.ledger_state
			.lock()
			.map_err(|e| LedgerContextError::MutexPoisoned(format!("ledger_state: {e:?}")))?;
		if let Some(expected_root) = state_root {
			match Self::compute_state_root(&*latest_ledger_state) {
				Some(actual_root) if actual_root != *expected_root => {
					return Err(LedgerContextError::StateRootMismatch {
						expected: hex_encode(expected_root),
						actual: hex_encode(&actual_root),
						parent_block_hash: hex_encode(block_context.parent_block_hash.0),
					});
				},
				Some(_) => {},
				// Fail closed: the relaxed replay relies on this comparison.
				None => {
					return Err(LedgerContextError::StateRootUnavailable {
						expected: hex_encode(expected_root),
						parent_block_hash: hex_encode(block_context.parent_block_hash.0),
					});
				},
			}
		}
		Ok(())
	}

	/// Local ledger state root, in the encoding of the on-chain `Midnight.StateKey`.
	pub fn state_root(&self) -> Result<Option<Vec<u8>>, LedgerContextError> {
		let state = self
			.ledger_state
			.lock()
			.map_err(|e| LedgerContextError::MutexPoisoned(format!("ledger_state: {e:?}")))?;
		Ok(Self::compute_state_root(&state))
	}

	fn compute_state_root(state: &LedgerState<D>) -> Option<Vec<u8>> {
		let storage = default_storage::<D>();
		let sp = storage.arena.alloc(state.clone());
		super::serialize_untagged(&sp.as_typed_key()).ok()
	}

	/// Genesis blocks skip balancing. `replay` selects the relaxed verification for
	/// finalized history: the transaction is verified proof-erased, so ZK proofs,
	/// signatures (including unshielded-input signatures, which the ledger skips
	/// for erased transactions regardless of `verify_signatures`) and balancing
	/// (fee estimation differs for unproven transactions) are not re-checked, and
	/// the remaining structural checks run on the erased form. Correctness rests
	/// on the fail-closed per-block state-root comparison; the toolkit trusts the
	/// node it talks to and does not re-establish chain security.
	fn strictness_for(block_context: &BlockContext, replay: bool) -> WellFormedStrictness {
		let mut strictness: WellFormedStrictness = Default::default();
		if block_context.parent_block_hash == Default::default() {
			strictness.enforce_balancing = false;
		}
		if replay {
			strictness.verify_native_proofs = false;
			strictness.verify_contract_proofs = false;
			strictness.verify_signatures = false;
			strictness.enforce_balancing = false;
		}
		strictness
	}

	pub fn update_from_tx<S: SignatureKind<D>, P: ProofKind<D> + std::fmt::Debug>(
		&self,
		tx: &SerdeTransaction<S, P, D>,
		block_context: &BlockContext,
	) -> Result<(Vec<Event<D>>, SyntheticCost), LedgerContextError>
	where
		Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
	{
		self.update_from_tx_with_strictness(
			tx,
			block_context,
			Self::strictness_for(block_context, false),
		)
	}

	/// A `well_formed` rejection surfaces as `Err(LedgerContextError::InvalidTransaction(_))`,
	/// distinct from every other (fatal) error variant, so callers can decide for themselves
	/// whether to tolerate it: `apply_txs_collect_events` (block replay) does, `update_from_tx`
	/// (this function's only other caller, used to validate a transaction the caller is about
	/// to build more transactions on top of or submit itself) does not.
	fn update_from_tx_with_strictness<S: SignatureKind<D>, P: ProofKind<D> + std::fmt::Debug>(
		&self,
		tx: &SerdeTransaction<S, P, D>,
		block_context: &BlockContext,
		strictness: WellFormedStrictness,
	) -> Result<(Vec<Event<D>>, SyntheticCost), LedgerContextError>
	where
		Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
	{
		self.update_from_tx_at_tblock(tx, block_context, strictness, block_context.tblock)
	}

	/// As [`Self::update_from_tx_with_strictness`], but runs `well_formed` against
	/// `well_formed_tblock` instead of `block_context.tblock`. Only the `well_formed` check
	/// moves: `apply` still uses the unmodified `block_context`, exactly as the node does.
	fn update_from_tx_at_tblock<S: SignatureKind<D>, P: ProofKind<D> + std::fmt::Debug>(
		&self,
		tx: &SerdeTransaction<S, P, D>,
		block_context: &BlockContext,
		strictness: WellFormedStrictness,
		well_formed_tblock: Timestamp,
	) -> Result<(Vec<Event<D>>, SyntheticCost), LedgerContextError>
	where
		Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
	{
		let mut ledger_state_guard = self
			.ledger_state
			.lock()
			.map_err(|e| LedgerContextError::MutexPoisoned(format!("ledger_state: {e:?}")))?;
		let tx_context = TransactionContext {
			ref_state: (**ledger_state_guard).clone(),
			block_context: block_context.clone(),
			whitelist: None,
		};

		// Update Ledger State
		let (new_ledger_state, offers, events, cost) = match &tx {
			SerdeTransaction::Midnight(tx) => {
				// `(): ProofKind` turns the zswap/contract proof checks into no-ops;
				// the ledger has no strictness knob for zswap offer proofs.
				let ref_state = &tx_context.ref_state;
				let tblock = well_formed_tblock;
				let valid_tx: VerifiedTransaction<_> = if strictness.verify_native_proofs {
					tx.well_formed(ref_state, strictness, tblock)
				} else {
					tx.erase_proofs().well_formed(ref_state, strictness, tblock)
				}
				.map_err(|e| {
					FAILED_TXS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
					LedgerContextError::InvalidTransaction(format!("{e:?}"))
				})?;
				let cost = tx
					.cost(&tx_context.ref_state.parameters, false)
					.map_err(|e| LedgerContextError::CostCalculation(format!("{e:?}")))?;

				let (new_ledger_state, result) = tx_context.ref_state.apply(&valid_tx, &tx_context);
				let offers = Self::successful_shielded_offers(tx, &result);
				match result {
					TransactionResult::Success(events) => (new_ledger_state, offers, events, cost),
					TransactionResult::PartialSuccess(failure, events) => {
						PARTIALLY_FAILED_TXS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
						let hash = hex::encode(tx.transaction_hash().0.0);
						log::debug!(
							"Partially failing result {failure:?} of applying tx 0x{hash} to update Local Ledger State"
						);
						(new_ledger_state, offers, events, cost)
					},
					TransactionResult::Failure(failure) => {
						FAILED_TXS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
						let hash = hex::encode(tx.transaction_hash().0.0);
						log::warn!(
							"Failing result {failure:?} of applying tx 0x{hash} to update Local Ledger State"
						);
						(new_ledger_state, offers, vec![], SyntheticCost::ZERO)
					},
				}
			},
			SerdeTransaction::System(tx) => {
				let cost = tx.cost(&tx_context.ref_state.parameters);
				match tx_context.ref_state.apply_system_tx(tx, block_context.tblock) {
					Ok((new_state, events)) => (new_state, vec![], events, cost),
					Err(err) => {
						let hash = hex::encode(tx.transaction_hash().0.0);
						log::warn!(
							"Failing result {err:?} of applying system tx {hash} to update Local Ledger State"
						);
						(tx_context.ref_state.clone(), vec![], vec![], cost)
					},
				}
			},
		};

		{
			use rayon::prelude::*;
			self.wallets
				.lock()
				.map_err(|e| LedgerContextError::MutexPoisoned(format!("wallets: {e:?}")))?
				.par_iter_mut()
				.for_each(|(_, wallet)| {
					wallet.update_state_from_offers(&offers);
				});
		}

		*ledger_state_guard = Sp::new(new_ledger_state);
		Ok((events, cost))
	}

	fn successful_shielded_offers<S: SignatureKind<D>, P: ProofKind<D>>(
		tx: &Transaction<S, P, PureGeneratorPedersen, D>,
		result: &TransactionResult<D>,
	) -> Vec<Offer<P::LatestProof, D>> {
		let failed_segments = match result {
			TransactionResult::Success(_) => HashSet::new(),
			TransactionResult::Failure(_) => return vec![],
			TransactionResult::PartialSuccess(results, _) => {
				let mut failures = HashSet::new();
				for (segment, result) in results {
					if result.is_err() {
						failures.insert(segment);
					}
				}
				failures
			},
		};
		let Transaction::Standard(stx) = tx else {
			return vec![];
		};
		let mut offers = vec![];
		if let Some(guaranteed) = &stx.guaranteed_coins {
			offers.push((**guaranteed).clone());
		}
		for entry in stx.fallible_coins.iter() {
			let segment = *entry.0;
			let fallible = &entry.1;
			if !failed_segments.contains(&segment) {
				offers.push((**fallible).clone());
			}
		}
		offers
	}

	pub fn utxos(&self, address: WalletAddress) -> Vec<Utxo> {
		self.ledger_state
			.lock()
			.expect("Error locking `LedgerContext` ledger_state")
			.utxo
			.utxos
			.iter()
			.filter(|utxo| &utxo.0.owner.0.0.to_vec() == address.data())
			.map(|utxo| (*utxo.0).clone())
			.collect::<Vec<_>>()
	}

	pub async fn update_resolver(&self, resolver: &'static Resolver) {
		let mut resolver_guard = self.resolver.lock().await;

		*resolver_guard = resolver
	}

	pub async fn resolver(&self) -> &Resolver {
		self.resolver.lock().await.clone()
	}

	pub fn wallet_from_seed(&self, seed: WalletSeed) -> Wallet<D> {
		let mut wallet_guard = self.wallets.lock().expect("Error locking `LedgerContext` wallets");
		let wallet = Self::wallet_for_seed(&mut wallet_guard, seed);

		Wallet {
			root_seed: wallet.root_seed.clone(),
			shielded: wallet.shielded.clone(),
			unshielded: wallet.unshielded.clone(),
			dust: wallet.dust.clone(),
		}
	}

	/// Helper to get or create a wallet for a seed within an existing lock.
	fn wallet_for_seed(
		wallets: &mut HashMap<WalletSeed, Wallet<D>>,
		seed: WalletSeed,
	) -> &mut Wallet<D> {
		wallets.get_mut(&seed).unwrap_or_else(|| {
			panic!("Wallet with seed {seed:?} does not exists in the `LedgerContext")
		})
	}

	/// Operate on a single wallet identified by seed.
	pub fn with_wallet_from_seed<F, R>(&self, seed: WalletSeed, f: F) -> R
	where
		F: FnOnce(&mut Wallet<D>) -> R,
	{
		let mut wallet_guard = self.wallets.lock().expect("Error locking `LedgerContext` wallets");
		let wallet = Self::wallet_for_seed(&mut wallet_guard, seed);
		f(wallet)
	}

	/// Operate on two wallets identified by origin and destination seeds.
	///
	/// Acquires `self.wallets` exactly once and produces two disjoint
	/// `&mut Wallet<D>` references via `HashMap::get_disjoint_mut`. The two
	/// seeds must be distinct: passing the same seed twice panics, since a
	/// single wallet cannot be borrowed mutably twice. A seed that is not
	/// present in the wallets map also panics, matching the existing
	/// `wallet_for_seed` behaviour.
	pub fn with_wallets_from_seeds<F, R>(
		&self,
		origin_seed: WalletSeed,
		destination_seed: WalletSeed,
		f: F,
	) -> R
	where
		F: FnOnce(&mut Wallet<D>, &mut Wallet<D>) -> R,
	{
		assert!(
			origin_seed != destination_seed,
			"with_wallets_from_seeds: origin_seed and destination_seed must differ \
			 (cannot produce two disjoint &mut to the same wallet)"
		);

		let mut wallet_guard = self.wallets.lock().expect("Error locking `LedgerContext` wallets");

		let [origin_opt, destination_opt] =
			wallet_guard.get_disjoint_mut([&origin_seed, &destination_seed]);
		let origin_wallet = origin_opt.unwrap_or_else(|| {
			panic!("Wallet with seed {origin_seed:?} does not exist in the `LedgerContext`")
		});
		let destination_wallet = destination_opt.unwrap_or_else(|| {
			panic!("Wallet with seed {destination_seed:?} does not exist in the `LedgerContext`")
		});

		f(origin_wallet, destination_wallet)
	}

	pub fn with_ledger_state<F, R>(&self, f: F) -> R
	where
		F: FnOnce(&mut Sp<LedgerState<D>, D>) -> R,
	{
		let mut ledger_state =
			self.ledger_state.lock().expect("Error locking `LedgerContext` ledger_state");
		f(&mut ledger_state)
	}

	pub fn tx_context(&self, block_context: BlockContext) -> TransactionContext<D> {
		self.with_ledger_state(|ledger_state| TransactionContext {
			ref_state: (**ledger_state).clone(),
			block_context,
			whitelist: None,
		})
	}
}

#[async_trait::async_trait]
impl<D: DB + Clone> BuilderContext<D> for LedgerContext<D> {
	fn with_wallet_from_seed<F, R>(&self, seed: WalletSeed, f: F) -> R
	where
		F: FnOnce(&mut Wallet<D>) -> R,
	{
		self.with_wallet_from_seed(seed, f)
	}

	fn with_wallets_from_seeds<F, R>(
		&self,
		origin_seed: WalletSeed,
		destination_seed: WalletSeed,
		f: F,
	) -> R
	where
		F: FnOnce(&mut Wallet<D>, &mut Wallet<D>) -> R,
	{
		self.with_wallets_from_seeds(origin_seed, destination_seed, f)
	}

	async fn latest_block_context(&self) -> BlockContext {
		self.latest_block_context()
	}

	async fn ledger_parameters(&self) -> LedgerParameters {
		self.with_ledger_state(|ledger_state| (*ledger_state.parameters).clone())
	}

	async fn network_id(&self) -> String {
		self.with_ledger_state(|ledger_state| ledger_state.network_id.clone())
	}

	async fn unshielded_utxos(&self, seed: WalletSeed) -> Vec<(Utxo, Timestamp)> {
		self.with_ledger_state(|ledger_state| {
			self.with_wallet_from_seed(seed, |wallet| {
				wallet
					.unshielded_utxos(ledger_state)
					.into_iter()
					.map(|utxo| {
						let ctime = ledger_state
							.utxo
							.utxos
							.get(&utxo)
							.expect("utxo is from this ledger state")
							.ctime;
						(utxo, ctime)
					})
					.collect::<Vec<_>>()
			})
		})
	}

	async fn backs_dust_generation(&self, utxo: &Utxo) -> bool {
		self.with_ledger_state(|ledger_state| {
			ledger_state.dust.generation.night_indices.contains_key(&utxo.initial_nonce())
		})
	}

	async fn contract_zswap_state(&self, address: ContractAddress) -> ZswapChainState<D> {
		self.with_ledger_state(|ledger_state| {
			let mut state = ZswapChainState::new();
			state.coin_coms = ledger_state.zswap.filter(&[address]);
			state
		})
	}

	async fn contract_state(&self, address: ContractAddress) -> Option<ContractState<D>> {
		self.with_ledger_state(|ledger_state| ledger_state.index(address))
	}

	async fn resolver(&self) -> &'static Resolver {
		*self.resolver.lock().await
	}

	async fn update_resolver(&self, resolver: &'static Resolver) {
		self.update_resolver(resolver).await
	}

	fn well_formed<S, P, B>(
		&self,
		tx: &Transaction<S, P, B, D>,
		now: Timestamp,
	) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>
	where
		S: SignatureKind<D>,
		P: ProofKind<D> + Storable<D>,
		B: Storable<D> + Serializable + PedersenDowngradeable<D> + BindingKind<S, P, D> + Tagged,
	{
		let ref_state = self
			.ledger_state
			.lock()
			.map_err(|_| "ledger state lock was poisoned".to_string())?
			.clone();
		tx.well_formed(&*ref_state, WellFormedStrictness::default(), now)?;
		Ok(())
	}

	async fn apply_pending_tx<S, P>(
		&self,
		tx: &SerdeTransaction<S, P, D>,
		block_context: &BlockContext,
	) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>
	where
		S: SignatureKind<D>,
		P: ProofKind<D> + std::fmt::Debug,
		Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
	{
		self.update_from_tx(tx, block_context)?;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ledger_8::mn_ledger_storage as storage;
	use std::{
		sync::{
			Arc,
			atomic::{AtomicU64, Ordering},
			mpsc,
		},
		time::Duration,
	};

	type TestDB = storage::DefaultDB;

	/// Validates that `with_ledger_state` serializes concurrent read-modify-write
	/// operations on the `ledger_state` mutex — the same mutex that `update_from_tx`
	/// now holds for its full RMW cycle.
	///
	/// The test uses a non-atomic load/yield/store pattern on an external counter
	/// inside the lock scope. Without mutex serialization, `yield_now()` would widen
	/// the race window and cause lost updates (threads reading stale values before
	/// other threads' writes are visible).
	///
	/// Covers: PR767-TC-02 (no lost updates), PR767-TC-03 (no deadlock — test completes).
	#[test]
	fn concurrent_rmw_via_with_ledger_state_prevents_lost_updates() {
		let ctx: Arc<LedgerContext<TestDB>> = Arc::new(LedgerContext::new("test-net"));
		let counter = Arc::new(AtomicU64::new(0));
		let n_threads = 8u64;
		let iterations = 100u64;

		let handles: Vec<_> = (0..n_threads)
			.map(|_| {
				let ctx: Arc<LedgerContext<TestDB>> = Arc::clone(&ctx);
				let counter = Arc::clone(&counter);
				std::thread::spawn(move || {
					for _ in 0..iterations {
						ctx.with_ledger_state(|_state| {
							let current = counter.load(Ordering::Relaxed);
							std::thread::yield_now();
							counter.store(current + 1, Ordering::Relaxed);
						});
					}
				})
			})
			.collect();

		for h in handles {
			h.join().expect("thread panicked");
		}

		assert_eq!(
			counter.load(Ordering::SeqCst),
			n_threads * iterations,
			"Lost updates detected: ledger_state mutex did not serialize concurrent RMW"
		);
	}

	#[test]
	fn update_ledger_state_from_bytes_returns_error_on_invalid_bytes() {
		let ctx = LedgerContext::<TestDB>::new("test-net");
		let result = ctx.update_ledger_state_from_bytes(&[0xFF, 0xFE, 0xFD]);
		assert!(result.is_err());
		let err = result.unwrap_err();
		assert!(
			matches!(err, LedgerContextError::Deserialization(_)),
			"expected Deserialization error, got: {err}"
		);
	}

	/// Regression test for R-059: pins the fix for the deadlock in
	/// `with_wallets_from_seeds`. The previous implementation locked the wallets
	/// mutex twice — the second `lock()` deadlocks because `std::sync::Mutex` is
	/// not reentrant. The bug shape is "the call never returns", so this test
	/// runs the call on a worker thread and joins via a bounded `recv_timeout`
	/// on an `mpsc` channel. A 5s wall-clock deadline is several orders of
	/// magnitude above the expected return time but well below any plausible
	/// CI hard timeout, so it cleanly discriminates "fixed" from "still hung".
	///
	/// Covers: AC-3 (non-blocking completion), AC-2 (closure shape preserved).
	#[test]
	fn with_wallets_from_seeds_does_not_deadlock() {
		let seed_a = WalletSeed::Medium([0x01; 32]);
		let seed_b = WalletSeed::Medium([0x02; 32]);
		let ctx: Arc<LedgerContext<TestDB>> =
			Arc::new(LedgerContext::<TestDB>::new_from_wallet_seeds(
				"test-net",
				&[seed_a.clone(), seed_b.clone()],
			));
		let counter = Arc::new(AtomicU64::new(0));

		let (tx, rx) = mpsc::channel();
		let ctx_worker = Arc::clone(&ctx);
		let counter_worker = Arc::clone(&counter);
		let seed_a_worker = seed_a.clone();
		let seed_b_worker = seed_b.clone();
		std::thread::spawn(move || {
			ctx_worker.with_wallets_from_seeds(seed_a_worker, seed_b_worker, |_a, _b| {
				counter_worker.fetch_add(1, Ordering::SeqCst);
			});
			let _ = tx.send(());
		});

		match rx.recv_timeout(Duration::from_secs(5)) {
			Ok(()) => {},
			Err(_) => {
				panic!("with_wallets_from_seeds did not return within 5s — likely deadlocked")
			},
		}

		assert_eq!(
			counter.load(Ordering::SeqCst),
			1,
			"closure side-effect was not observed after with_wallets_from_seeds returned"
		);
	}

	/// Regression test for R-059: the same-seed-twice case cannot produce two
	/// disjoint `&mut Wallet` references, so the function panics with a clear
	/// message rather than relying on `get_disjoint_mut`'s opaque `None` for
	/// aliased keys.
	///
	/// Covers: AC-4 (aliased seed panics with stable substring).
	#[test]
	#[should_panic(expected = "origin_seed and destination_seed must differ")]
	fn with_wallets_from_seeds_panics_on_aliased_seed() {
		let seed_a = WalletSeed::Medium([0x01; 32]);
		let ctx = LedgerContext::<TestDB>::new_from_wallet_seeds(
			"test-net",
			std::slice::from_ref(&seed_a),
		);
		ctx.with_wallets_from_seeds(seed_a.clone(), seed_a, |_, _| ());
	}

	/// Regression test for R-059: a seed not registered in `self.wallets`
	/// panics with the same message style as the existing `wallet_for_seed`
	/// panic.
	///
	/// Covers: AC-4 (missing seed panics with stable substring).
	#[test]
	#[should_panic(expected = "Wallet with seed")]
	fn with_wallets_from_seeds_panics_on_missing_seed() {
		let seed_a = WalletSeed::Medium([0x01; 32]);
		let seed_b = WalletSeed::Medium([0x02; 32]);
		let ctx = LedgerContext::<TestDB>::new_from_wallet_seeds(
			"test-net",
			std::slice::from_ref(&seed_a),
		);
		ctx.with_wallets_from_seeds(seed_a, seed_b, |_, _| ());
	}

	#[tokio::test]
	async fn contract_zswap_state_keeps_root_and_contract_coin_paths() {
		use crate::ledger_8::{CoinInfo, Delta, Input, Offer, Output, ProofPreimage};
		use rand::{Rng, SeedableRng, rngs::StdRng};

		let mut rng = StdRng::seed_from_u64(7);
		let (a, b): (ContractAddress, ContractAddress) = (rng.r#gen(), rng.r#gen());
		let mut zswap = ZswapChainState::<TestDB>::new();
		let mut coins = Vec::new();
		for owner in [a, b, a, b] {
			let coin: CoinInfo = rng.r#gen();
			let offer: Offer<ProofPreimage, TestDB> = Offer {
				inputs: vec![].into(),
				outputs: vec![Output::new_contract_owned(&mut rng, &coin, None, owner).unwrap()]
					.into(),
				transient: vec![].into(),
				deltas: vec![Delta { token_type: coin.type_, value: -(coin.value as i128) }].into(),
			};
			coins.push((owner, coin.qualify(zswap.first_free)));
			zswap = zswap.try_apply(&offer, None).unwrap().0;
		}
		let zswap = zswap.post_block_update(Timestamp::from_secs(0));

		let ctx: LedgerContext<TestDB> = LedgerContext::new("test-net");
		ctx.with_ledger_state(|ls| {
			let mut state = (**ls).clone();
			state.zswap = Sp::new(zswap.clone());
			*ls = Sp::new(state);
		});
		let filtered = ctx.contract_zswap_state(a).await;

		assert_eq!(filtered.coin_coms.root(), zswap.coin_coms.root());
		for (_, coin) in coins.iter().filter(|(owner, _)| *owner == a) {
			assert_eq!(
				filtered.coin_coms.path_for_leaf(coin.mt_index, ()).unwrap().root(),
				zswap.coin_coms.path_for_leaf(coin.mt_index, ()).unwrap().root()
			);
			Input::<ProofPreimage, TestDB>::new_contract_owned(
				&mut rng,
				coin,
				None,
				a,
				&filtered.coin_coms,
			)
			.unwrap();
		}
	}
}
