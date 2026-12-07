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

//! The properties of [`TxValidationCache`], one section each, in the order of the cache's
//! property list. Each section quotes its property's statement, then states it as code, then
//! tests it, then checks the tests reach the cases the statement names, so it can't hold
//! vacuously. Everything else in the suite is harness: it runs calls and records what they saw,
//! and checks nothing.
//!
//! A change to what the cache must do is a change to this file.
//!
//! ```text
//! call                    one Bridge call, made of:
//!   entry_point             validate_transaction | validate_guaranteed_execution | apply_transaction
//!   tx                      the transaction bytes
//!   state                   the ledger state the call runs against (its state_key)
//!   tblock                  block_context.tblock
//!   runtime_version
//!   storage                 on-chain (D) | off-chain (EphemeralDb<D>)
//!   flags                   skew_tblock, check_utxos, filter_only_failed_segments, net_intra_tx_utxos
//!
//! effective_tblock(call)  the timestamp well_formed sees: parent block time + 12 s when skew_tblock
//!                         is set and the state is at a block start, otherwise call.tblock
//!
//! history                 a sequence of calls
//! empty_cache             a fresh TxValidationCache
//! after(cache, call)      the cache once the call has run against it
//! cache_after(history)    the cache left by running the whole history from empty_cache
//! reachable cache         any cache_after(history)
//!
//! result(cache, call)     the whole return value: the exact LedgerApiError, or the success value:
//!   validate_guaranteed_execution   nothing
//!   validate_transaction            tx_hash, and TransactionDetails when requested
//!   apply_transaction               TransactionAppliedStateRoot:
//!                                     state_root
//!                                     all_applied
//!                                     call_addresses
//!                                     deploy_addresses
//!                                     maintain_addresses
//!                                     claim_rewards
//!                                     unshielded_utxos_created
//!                                     unshielded_utxos_spent
//!
//! flushed(cache, call)    what the block flush after the call writes to disk
//! outcome(cache, call)    StrictHit | RevalidationHit | Miss
//! receipts(cache)         the cache viewed as a map: (runtime_version, tx) -> (state, tblock)
//! proofs_verified(cache, call)
//!                         the proofs the call hands to the verifier
//! well_formed(tx, reference, tblock)
//!                         the ledger check; reference is a state, or Revalidation { prev, new }
//! ```
//!
//! In the code, one [`Observed`] is one call: `before` and `after` are `receipts(cache)` and
//! `receipts(after(cache, call))`, `warm` is `result(cache_after(history), call)` and `cold` is
//! `result(empty_cache, call)`.
//!
//! Kinds follow Hughes, *How to Specify It!*:
//! - **Metamorphic:** compares the results of two related calls.
//! - **Postcondition:** checks one call's outcome against its inputs.
//! - **Model-based:** compares the implementation against a simpler model of it.
//! - **Invariant:** holds for every reachable cache. The validity invariant (P10) is the one every
//!   other property rests on.
//! - **Test-case generator requirement:** not a property of the cache, but a constraint on the
//!   test code that widens another property.

use super::history::{
	Class, Classes, Observed, ProofCase, Relation, Stage, Trace, Verdict, again, classify, history,
	record, stage,
};
use super::ledger::{
	ProofReceipt, TX_VALIDATION_CACHE_CAPACITY, Timestamp, TxValidationCache,
	TxValidationCacheOutcome, api,
	ledger_storage_local::{
		DefaultDB,
		arena::{ArenaKey, TypedArenaKey},
		db::DB,
	},
	mn_ledger_local::structure::ProofMarker,
	types::{LedgerApiError, TransactionError},
};
use super::{
	Action, At, Call, Exts, Lost, Step, Storage, at, cache_key, call, capacity, disk, lookup,
	missing_state,
	model::{self, ModelCall, Receipt},
	one_hot, peek, predict, proofs, run, shim, smoke_tree, smoke_trees, step, target, threads,
	tree::{RUNTIME_VERSION, Tree, TreeBridge, TxKind, build_tree},
	tree_spec,
};
use proptest::{
	prelude::*,
	sample::Index,
	strategy::ValueTree,
	test_runner::{Config, TestRunner},
};
use sp_externalities::Externalities;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

type Property = fn(&Trace) -> Result<(), TestCaseError>;

/// Every property stated over one history.
const OVER_A_HISTORY: [Property; 7] = [p1, p6, p8a, p8c, p8d, p8e, p10];

// --- P1 ---

/// #### P1: Same result
///
/// Kind: **metamorphic**
///
/// A warm cache returns exactly what an empty one does, so nodes with different histories cannot
/// disagree on a block.
///
/// ```text
/// for all history, call:
///   result(cache_after(history), call) == result(empty_cache, call)
///
/// note: fees have no field of their own. A stale fee changes state_root while the call
/// still succeeds, so comparing only success or failure would miss it.
/// ```
fn p1(trace: &Trace) -> Result<(), TestCaseError> {
	for call in &trace.calls {
		same_result(&call.step, &call.warm, &call.cold)?;
	}
	Ok(())
}

/// P1 for one call.
pub fn same_result(step: &Step, warm: &Verdict, cold: &Verdict) -> Result<(), TestCaseError> {
	prop_assert_eq!(warm, cold, "P1: {:?}", step);
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	/// At capacity 2, moka evicts and refuses receipts on its own, which is P4 against real
	/// eviction. A failure at capacity 2 may not replay exactly: moka's admission isn't driven by
	/// the seed. `Evict` is the reproducible form.
	fn p1_same_result(tree in smoke_tree(), capacity in capacity(), actions in history(40)) {
		p1(&record(&smoke_trees()[tree], capacity, &actions))?;
	}
}

/// P1's histories send every kind of tx, and fail at every stage.
fn p1_reaches_every_result() {
	let stages = [Stage::Accepted, Stage::WellFormed, Stage::DryRun, Stage::Apply];
	let (_, met) = coverage();
	reached(
		met,
		stages
			.into_iter()
			.flat_map(|s| [Class::Result(s), Class::ShieldedResult(s), Class::CallResult(s)])
			.chain([Class::SpentNullifier, Class::UnknownMerkleRoot]),
	);
}

// --- P3 ---

/// #### P3: History independence
///
/// Kind: **test-case generator requirement** (widens P1)
///
/// This checks the test code, not the cache: P1's histories must include reorgs and catch-up,
/// where a receipt comes from a fork or a long-gone ancestor.
///
/// ```text
/// P1, with history and call drawn from a block tree, so that a receipt's state can be:
///   the call's own state
///   an ancestor of it, near or distant
///   a descendant of it (after a reorg back)
///   on a sibling fork
/// and call.tblock can be earlier than the receipt's tblock
/// ```
fn p3_history_independence() {
	use Relation::*;
	let (_, met) = coverage();
	reached(
		met,
		[Own, Ancestor, Descendant, Sibling]
			.map(Class::Receipt)
			.into_iter()
			.chain([true, false].map(Class::EarlierTblock)),
	);
}

// --- P4 ---

/// #### P4: Eviction transparency
///
/// Kind: **metamorphic**
///
/// Losing a receipt, for any reason, doesn't change the result of any later call; it only costs
/// a full check.
///
/// ```text
/// for all history, call, receipt_keys:
///   let warm = cache_after(history)
///
///   capacity eviction:
///     result(remove(warm, receipt_keys), call) == result(warm, call)
///   unloadable state:
///     result(point_at_missing_state(warm, receipt_keys), call) == result(warm, call)
/// ```
///
/// `call` repeats an earlier call that wrote a receipt, and `receipt_keys` is its key, the only
/// receipt it reads. `Again` picks its call before losing the receipt, so both runs send the same
/// call. Returns how the receipt was lost, if there was one to lose.
fn p4(
	tree: &Tree,
	history: &[Action],
	call: &Action,
	lost: Lost,
) -> Result<Option<Lost>, TestCaseError> {
	let with_lose = |lose| {
		let mut call = call.clone();
		if let Action::Again { lose: l, .. } = &mut call {
			*l = lose;
		}
		record(tree, TX_VALIDATION_CACHE_CAPACITY, &[history, &[call]].concat())
	};
	let (lossy, warm) = (with_lose(Some(lost)), with_lose(None));
	let last = |trace: &Trace| {
		trace
			.calls
			.last()
			.filter(|c| c.action == history.len())
			.map(|c| (c.warm.clone(), c.lost))
	};
	let (Some((lossy, lost)), Some((warm, _))) = (last(&lossy), last(&warm)) else {
		return Ok(None);
	};
	prop_assert_eq!(&lossy, &warm, "P4 after {:?}: {:?}", lost, call);
	Ok(lost)
}

fn loss() -> impl Strategy<Value = Lost> {
	prop_oneof![Just(Lost::Evicted), Just(Lost::Orphaned)]
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p4_eviction_transparency(
		tree in smoke_tree(),
		actions in history(40),
		call in again(),
		lost in loss(),
	) {
		p4(&smoke_trees()[tree], &actions, &call, lost)?;
	}
}

/// P4 loses receipts the call would have found, both ways.
fn p4_reaches_lost_receipts() {
	let trees = smoke_trees();
	let mut seen = BTreeMap::<Lost, usize>::new();
	for (tree, history, call, lost) in samples((smoke_tree(), history(40), again(), loss()), 64) {
		if let Some(lost) = p4(&trees[tree], &history, &call, lost).unwrap() {
			*seen.entry(lost).or_default() += 1;
		}
	}
	println!("{seen:?}");
	for lost in [Lost::Evicted, Lost::Orphaned] {
		assert!(seen.contains_key(&lost), "P4 never lost a receipt by {lost:?}");
	}
}

// --- P5 ---

/// #### P5: Rejections are inert
///
/// Kind: **metamorphic**
///
/// A call that gets rejected doesn't change the result of any later call.
///
/// ```text
/// for all history, rejected_call, call, where rejected_call fails at any of:
///   well_formed
///   the guaranteed-segment dry-run
///   apply
/// then:
///   result(cache_after(history + [rejected_call]), call)
///     == result(cache_after(history), call)
/// ```
///
/// `call` sends `rejected_call`'s tx, so it meets the receipt the rejection left. Returns the
/// stage `rejected_call` failed at, or `None` if it passed.
fn p5(
	tree: &Tree,
	history: &[Action],
	rejected_call: &Step,
	call: &Step,
) -> Result<Option<Stage>, TestCaseError> {
	let [rejected_call, call] = [rejected_call, call].map(|s| Action::Call(s.clone()));
	let with = record(
		tree,
		TX_VALIDATION_CACHE_CAPACITY,
		&[history, &[rejected_call, call.clone()]].concat(),
	);
	let without = record(tree, TX_VALIDATION_CACHE_CAPACITY, &[history, &[call]].concat());
	let [.., rejection, after] = &with.calls[..] else { unreachable!("two calls appended") };
	if rejection.warm.is_ok() {
		return Ok(None);
	}
	let expected = &without.calls.last().unwrap().warm;
	prop_assert_eq!(&after.warm, expected, "P5 after {:?}: {:?}", rejection.step, after.step);
	Ok(Some(stage(&rejection.step.call, &rejection.warm)))
}

/// A rejected call, and a call sending the same tx elsewhere.
fn rejected_then_call() -> impl Strategy<Value = (Step, Step)> {
	(step(), at(), call())
		.prop_map(|(rejected, node, call)| (rejected.clone(), Step { node, call, ..rejected }))
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p5_rejections_are_inert(
		tree in smoke_tree(),
		actions in history(40),
		(rejected_call, call) in rejected_then_call(),
	) {
		p5(&smoke_trees()[tree], &actions, &rejected_call, &call)?;
	}
}

/// P5's rejected calls fail at each stage.
fn p5_reaches_every_stage() {
	let trees = smoke_trees();
	let mut seen = BTreeMap::<Stage, usize>::new();
	for (tree, history, (rejected, call)) in
		samples((smoke_tree(), history(40), rejected_then_call()), 64)
	{
		if let Some(stage) = p5(&trees[tree], &history, &rejected, &call).unwrap() {
			*seen.entry(stage).or_default() += 1;
		}
	}
	println!("{seen:?}");
	for stage in [Stage::WellFormed, Stage::DryRun, Stage::Apply] {
		assert!(seen.contains_key(&stage), "P5 never rejected at {stage:?}");
	}
}

// --- P6 ---

/// #### P6: Partitioning
///
/// Kind: **postcondition** (versions), **metamorphic** (storage)
///
/// Receipts never cross runtime versions, because rules can change with the runtime, but they
/// are shared between storage types, where sharing is safe.
///
/// ```text
/// runtime versions are separate:
///   for all cache, call:
///     (call.runtime_version, call.tx) not in receipts(cache)
///     implies outcome(cache, call) == Miss
/// storage types are shared, and sharing is sound:
///   P1 holds when history mixes on-chain and off-chain calls
/// ```
///
/// `outcome` here is what the real cache did: the metric the call moved, and the proofs it
/// verified, which a miss verifies as a cold call does. [`Observed::outcome`] looks up the call's
/// own receipt alone, so it can't see one served across versions. The storage half is
/// [`p1_same_result`], with [`p6_storage_is_shared`] checking its histories mix storage.
fn p6(trace: &Trace) -> Result<(), TestCaseError> {
	for (call, model) in modelled(trace) {
		if model.reaches_cache && call.receipt_before().is_none() {
			if call.warm.is_ok() {
				let miss = one_hot(&TxValidationCacheOutcome::CacheMiss);
				prop_assert_eq!(call.moved, miss, "P6 metric: {:?}", call.step);
			}
			prop_assert_eq!(call.warm_proofs, call.cold_proofs, "P6 proofs: {:?}", call.step);
		}
	}
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p6_versions_are_separate(tree in smoke_tree(), actions in history(40)) {
		p6(&record(&smoke_trees()[tree], TX_VALIDATION_CACHE_CAPACITY, &actions))?;
	}
}

/// P1's histories serve receipts across storage types both ways, and call each runtime version
/// while only the other holds a receipt.
fn p6_storage_is_shared() {
	use Storage::*;
	let (_, met) = coverage();
	reached(
		met,
		[(OnChain, OnChain), (OnChain, OffChain), (OffChain, OnChain), (OffChain, OffChain)]
			.map(|(call, receipt)| Class::Storage(call, receipt))
			.into_iter()
			.chain([1, 2].map(Class::OtherVersionOnly)),
	);
}

// --- P7 ---
//
// #### P7: Revalidation equals a full check (midnight-ledger)
//
// Kind: **model-based** (the full check is the reference implementation)
//
// ```text
// for all tx, prev_state, new_state, prev_tblock, tblock:
//   well_formed(tx, prev_state, prev_tblock) is Ok
//   implies
//     well_formed(tx, Revalidation { prev: prev_state, new: new_state }, tblock)
//       == well_formed(tx, new_state, tblock)
//   where == means: both Ok, or the same MalformedTransaction error
// ```
//
// The ledger's to test. With P10 it implies P1: every receipt is true, and revalidating from a
// true receipt equals a full check.

// --- P8a ---

/// #### P8a: Hit table
///
/// Kind: **model-based** (the table is the model)
///
/// Every call gets the outcome, and leaves the receipt, that the table predicts; everything above
/// holds for a cache that never hits, and this makes it skip proof verification when it can.
///
/// ```text
/// for all cache, call that reaches the cache:
///   let receipt = receipts(cache)[(call.runtime_version, call.tx)]
///
///   outcome(cache, call) ==
///     no receipt                                                       -> Miss
///     receipt.state == call.state, receipt.tblock == effective_tblock  -> StrictHit
///     receipt.state == call.state, receipt.tblock != effective_tblock  -> RevalidationHit
///     receipt.state != call.state, receipt.state loadable              -> RevalidationHit
///     receipt.state not loadable                                       -> Miss
///
///   receipts(after(cache, call))[(call.runtime_version, call.tx)] ==
///     call passed well_formed                                 -> (call.state, effective_tblock(call))
///     call failed, receipt.state loadable                     -> receipt, unchanged
///     call failed, receipt.state not loadable, or no receipt  -> absent
/// ```
///
/// Also as operators see it: a call that succeeds moves the metric of the outcome its last
/// attempt got, and one that fails moves none, as the entry points record outcomes on success
/// only.
fn p8a(trace: &Trace) -> Result<(), TestCaseError> {
	for (call, model) in modelled(trace) {
		let (receipt, loadable) = (call.receipt_before(), call.loadable());
		if model.reaches_cache {
			let (row, outcome) = outcome_table(receipt, loadable, &model.state_key, model.tblock);
			let actual = call.outcome.as_ref();
			prop_assert_eq!(actual, Some(&outcome), "P8a outcome, row {:?}: {:?}", row, call.step);
		}

		let (row, after) = receipt_table(receipt, loadable, model);
		let actual = call.receipt_after();
		prop_assert_eq!(actual, after.as_ref(), "P8a receipt, row {:?}: {:?}", row, call.step);

		let metric = match model::attempts(receipt, loadable, model).last() {
			Some(outcome) if call.warm.is_ok() && model.reaches_cache => one_hot(outcome),
			_ => [0; 3],
		};
		prop_assert_eq!(call.moved, metric, "P8a outcome metric: {:?}", call.step);
	}
	Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OutcomeRow {
	NoReceipt,
	SameStateSameTblock,
	SameStateOtherTblock,
	OtherStateLoadable,
	NotLoadable,
}

/// P8a's outcome table.
pub fn outcome_table(
	receipt: Option<&Receipt>,
	loadable: bool,
	call_state: &[u8],
	effective_tblock: Timestamp,
) -> (OutcomeRow, TxValidationCacheOutcome) {
	use OutcomeRow::*;
	use TxValidationCacheOutcome::*;
	match receipt {
		None => (NoReceipt, CacheMiss),
		Some((state, tblock)) if state == call_state && *tblock == effective_tblock => {
			(SameStateSameTblock, StrictCacheHit)
		},
		Some((state, _)) if state == call_state => (SameStateOtherTblock, RevalidationHit),
		Some(_) if loadable => (OtherStateLoadable, RevalidationHit),
		Some(_) => (NotLoadable, CacheMiss),
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReceiptRow {
	Passed,
	FailedLoadable,
	FailedNotLoadable,
	FailedNoReceipt,
	NeverReached,
}

/// P8a's receipt table, and a call that never reaches the cache leaves its receipt alone. With
/// ledger 8's retry, a call's effective tblock is that of the attempt that passed.
pub fn receipt_table(
	receipt: Option<&Receipt>,
	loadable: bool,
	call: &ModelCall,
) -> (ReceiptRow, Option<Receipt>) {
	use ReceiptRow::*;
	match receipt {
		_ if !call.reaches_cache => (NeverReached, receipt.cloned()),
		_ if call.passes_well_formed => {
			(Passed, Some((call.state_key.clone(), *call.attempts.last().unwrap())))
		},
		Some(receipt) if loadable => (FailedLoadable, Some(receipt.clone())),
		Some(_) => (FailedNotLoadable, None),
		None => (FailedNoReceipt, None),
	}
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p8a_hit_table(tree in smoke_tree(), actions in history(40)) {
		p8a(&record(&smoke_trees()[tree], TX_VALIDATION_CACHE_CAPACITY, &actions))?;
	}
}

/// P8a, and every property over a history, for a call ledger 8 retries: a skewed call at a block
/// start, an hour after its parent block. Its corrected tblock is an hour before the block's,
/// where every tree tx fails `well_formed`, so ledger 8 retries at the block's own.
///
/// Random steps never pass a retry: every tree state is minutes from every build, so the
/// corrected tblock fails no check the block's passes. Run with and without a mempool receipt at
/// the block's tblock, which the retry then strictly hits.
fn p8a_retry_at_the_block_tblock() {
	let trees = smoke_trees();
	let mut classes = Classes::new();
	let strategy = (smoke_tree(), any::<[Index; 2]>(), any::<[bool; 2]>(), 1u32..=2);
	for (tree, [kind, tx], [apply, receipt], runtime_version) in samples(strategy, 64) {
		let step = |call, parent_gap| {
			Action::Call(Step {
				kind,
				tx,
				node: At::Parent,
				dt: 0,
				parent_gap,
				runtime_version,
				call,
			})
		};
		let mempool = Call::Validate {
			pre_dispatch: false,
			skew_tblock: false,
			check_utxos: true,
			ephemeral: false,
			get_tx_details: false,
		};
		let skewed = if apply {
			Call::Apply {
				skew_tblock: true,
				filter_only_failed_segments: true,
				net_intra_tx_utxos: true,
			}
		} else {
			Call::Validate {
				pre_dispatch: true,
				skew_tblock: true,
				check_utxos: true,
				ephemeral: false,
				get_tx_details: false,
			}
		};
		let actions: Vec<_> = receipt
			.then(|| step(mempool, 0))
			.into_iter()
			.chain([step(skewed, 3600)])
			.collect();
		let trace = record(&trees[tree], TX_VALIDATION_CACHE_CAPACITY, &actions);
		for property in OVER_A_HISTORY {
			property(&trace).unwrap();
		}
		classify(&trace, &mut classes);
	}
	println!("{classes:#?}");
	if shim::RETRY_AT_BLOCK_TBLOCK {
		assert!(classes.contains_key(&Class::Retried(true)), "no retry passed");
	}
}

/// P8a's not-loadable row, for a receipt whose ledger root is small enough to be stored inline in
/// its key, and one of whose children is gone: a miss, and the receipt is evicted.
///
/// Random histories only orphan receipts by referenced roots. A root is inlined when it
/// serializes to at most `SMALL_OBJECT_LIMIT` bytes, children inlined in it included. Genesis
/// after a block end still fits, and `Bridge` keys a state before persisting it, which would turn
/// the key into a reference.
fn p8a_gone_inline_root_misses() {
	let tree = &smoke_trees()[0];
	let genesis = &tree.nodes[0];
	let root = TreeBridge::post_block_update(
		&mut Exts::new().onchain.ext(),
		&genesis.state_key,
		genesis.block_context.clone(),
	)
	.unwrap();
	let key: TypedArenaKey<api::Ledger<DefaultDB>, <DefaultDB as DB>::Hasher> =
		api::new().tagged_deserialize(&root).unwrap();
	assert!(matches!(key.key, ArenaKey::Direct(_)), "genesis after a block end is inlined");
	let node = &tree.nodes[tree.txs[0].parent];
	let key = cache_key(tree, 0, RUNTIME_VERSION);
	let tblock = Timestamp::from_secs(node.block_context.tblock);
	let cache = TxValidationCache::new(TX_VALIDATION_CACHE_CAPACITY);
	cache
		.0
		.insert(key.clone(), ProofReceipt { state_key: missing_state(&root), tblock });

	let outcome = lookup(&mut Exts::new(), Storage::OnChain, &node.state_key, tblock, &key, &cache);
	assert_eq!(outcome, TxValidationCacheOutcome::CacheMiss, "P8a");
	assert_eq!(peek(&cache, &key), None, "P8a: the receipt is evicted");
}

/// P8a's histories reach every row of both tables.
fn p8a_reaches_every_row() {
	use OutcomeRow::*;
	use ReceiptRow::*;
	let (_, met) = coverage();
	reached(
		met,
		[NoReceipt, SameStateSameTblock, SameStateOtherTblock, OtherStateLoadable, NotLoadable]
			.map(Class::Outcome)
			.into_iter()
			.chain(
				[Passed, FailedLoadable, FailedNotLoadable, FailedNoReceipt, NeverReached]
					.map(Class::ReceiptAfter),
			)
			// `p8a_retry_at_the_block_tblock` reaches the passing retries.
			.chain(shim::RETRY_AT_BLOCK_TBLOCK.then_some(Class::Retried(false))),
	);
}

// --- P8b ---

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	/// #### P8b: Off-chain receipt serves on-chain
	///
	/// Kind: **postcondition**
	///
	/// A transaction accepted at mempool admission hits the cache when the node builds or imports
	/// the block, so its proofs are not verified twice.
	///
	/// ```text
	/// for all cache, tx, state:
	///   let offchain = validate_transaction(tx, state) with storage off-chain
	///   result(cache, offchain) is a success
	///   implies, in after(cache, offchain):
	///     outcome of validate_guaranteed_execution(tx, state) on-chain != Miss
	///     outcome of apply_transaction(tx, state) on-chain            != Miss
	/// ```
	///
	/// Its own test: random histories rarely send one tx through the mempool and then on-chain at
	/// the same state.
	fn p8b_offchain_receipt_serves_onchain(
		tree in any::<Index>(),
		[kind, tx] in any::<[Index; 2]>(),
		node in prop_oneof![Just(At::Parent), any::<Index>().prop_map(At::Any)],
		dt in -60i64..=60,
		runtime_version in 1u32..=2,
		[check_utxos, skew_tblock] in any::<[bool; 2]>(),
	) {
		let trees = smoke_trees();
		let tree = &trees[tree.index(trees.len())];
		let step =
			|call| Step { kind, tx, node: node.clone(), dt, parent_gap: 0, runtime_version, call };
		let offchain = step(Call::Validate {
			pre_dispatch: false,
			skew_tblock: false,
			check_utxos,
			ephemeral: true,
			get_tx_details: false,
		});
		let onchain = [
			Call::Validate {
				pre_dispatch: true,
				skew_tblock,
				check_utxos,
				ephemeral: false,
				get_tx_details: false,
			},
			Call::Apply { skew_tblock, filter_only_failed_segments: true, net_intra_tx_utxos: true },
		];
		for call in onchain.map(step) {
			let mut exts = Exts::new();
			let cache = TxValidationCache::new(TX_VALIDATION_CACHE_CAPACITY);
			if run::<DefaultDB>(tree, &offchain, &mut exts, &cache).is_err() {
				return Ok(());
			}
			let model = ModelCall::new(tree, &call);
			let key = cache_key(tree, target(tree, &call).0, runtime_version);
			let receipt = peek(&cache, &key);
			let outcome = predict(
				&mut exts,
				Storage::OnChain,
				&model.state_key,
				model.tblock,
				&key,
				receipt.as_ref(),
			);
			prop_assert_ne!(&outcome, &TxValidationCacheOutcome::CacheMiss, "P8b: {:?}", call);
			let passing = model::attempts(receipt.as_ref(), true, &model).pop().unwrap();

			let (result, moved) = exts.outcome_moved(|exts| run::<DefaultDB>(tree, &call, exts, &cache));
			if result.is_ok() {
				prop_assert_eq!(moved, one_hot(&passing), "P8b metric: {:?}", call);
			}
		}
	}
}

// --- P8c ---

/// #### P8c: Rejection keeps the receipt
///
/// Kind: **postcondition**
///
/// A rejected call keeps the transaction's receipt, because a failed transaction can become valid
/// again after a reorg, and should then be revalidated, not re-proved.
///
/// ```text
/// for all cache, call, key:
///   key in receipts(cache), its state loadable, and result(cache, call) is an error
///   implies key in receipts(after(cache, call))
/// ```
///
/// Below production capacity moka drops receipts on its own, so only an exact trace is checked.
fn p8c(trace: &Trace) -> Result<(), TestCaseError> {
	if !trace.exact {
		return Ok(());
	}
	for call in trace.calls.iter().filter(|call| call.warm.is_err()) {
		for (key, (state, _)) in &call.before {
			if trace.loads(state) {
				prop_assert!(
					call.after.contains_key(key),
					"P8c: lost {:?} to {:?}",
					key,
					call.step
				);
			}
		}
	}
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p8c_rejection_keeps_the_receipt(tree in smoke_tree(), actions in history(40)) {
		p8c(&record(&smoke_trees()[tree], TX_VALIDATION_CACHE_CAPACITY, &actions))?;
	}
}

// --- P8d ---

/// #### P8d: Success writes a receipt
///
/// Kind: **postcondition**
///
/// Every check that passes writes a receipt, so a lost receipt costs one full verification, not
/// one per call.
///
/// ```text
/// for all cache, call, including straight after an unloadable-state eviction:
///   call passes well_formed
///   implies receipts(after(cache, call))[(call.runtime_version, call.tx)]
///             == (call.state, effective_tblock(call))
/// ```
///
/// With ledger 8's retry, `effective_tblock(call)` is that of the attempt that passed.
fn p8d(trace: &Trace) -> Result<(), TestCaseError> {
	for (call, model) in modelled(trace) {
		if model.reaches_cache && model.passes_well_formed {
			let receipt = (model.state_key.clone(), *model.attempts.last().unwrap());
			prop_assert_eq!(call.receipt_after(), Some(&receipt), "P8d: {:?}", call.step);
		}
	}
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p8d_success_writes_a_receipt(tree in smoke_tree(), actions in history(40)) {
		p8d(&record(&smoke_trees()[tree], TX_VALIDATION_CACHE_CAPACITY, &actions))?;
	}
}

/// P8d's histories pass `well_formed` straight after each kind of loss.
fn p8d_reaches_after_eviction() {
	let (_, met) = coverage();
	reached(met, [Lost::Evicted, Lost::Orphaned].map(Class::PassedAfter));
}

// --- P8e ---

/// #### P8e: A hit verifies only the proofs it has to
///
/// Kind: **postcondition**
///
/// A hit verifies only the proofs whose inputs changed since the receipt, which is the saving the
/// cache exists for and which the outcome label alone doesn't show.
///
/// ```text
/// for all cache, call where outcome(cache, call) != Miss:
///   let receipt = receipts(cache)[(call.runtime_version, call.tx)]
///
///   proofs_verified(cache, call) ==
///     each contract call proof   whose operation differs between receipt.state and call.state
///     each dust spend proof      whose dust parameters, commitment root at ctime, or
///                                generation root at ctime differ between receipt.state
///                                and call.state
///     no zswap proof
///
///   so on a StrictHit, where receipt.state == call.state: none
/// ```
///
/// Which proofs a revalidation hit verifies again is left to the ledger's tests: predicting it
/// here would re-implement `RevalidationReference`. This checks what can be predicted without it:
/// - a warm call verifies no more of each kind than the cold call;
/// - a call that stops before the cache verifies none;
/// - a miss that passes on its first attempt verifies each of the tx's proofs once;
/// - a strict hit verifies none.
fn p8e(trace: &Trace) -> Result<(), TestCaseError> {
	for (call, model) in modelled(trace) {
		let (warm, cold) = (call.warm_proofs, call.cold_proofs);
		prop_assert!(
			warm.contract <= cold.contract && warm.dust <= cold.dust && warm.zswap <= cold.zswap,
			"P8e: the warm call verified {:?}, more than the cold call's {:?}",
			warm,
			cold
		);
		if !model.reaches_cache {
			prop_assert_eq!(warm, proofs::Counts::default(), "P8e: verified before the cache");
			continue;
		}
		// A retried cold call verifies its failed first attempt's proofs too.
		if model.attempts.len() == 1 && model.passes_well_formed {
			let all = model::proofs_in(trace.tree, call.tx);
			prop_assert_eq!(cold, all, "P8e: a miss verifies each proof once");
		}
		let attempts = model::attempts(call.receipt_before(), call.loadable(), model);
		if attempts.iter().all(|a| *a == TxValidationCacheOutcome::StrictCacheHit) {
			prop_assert_eq!(warm, proofs::Counts::default(), "P8e: a strict hit verifies nothing");
		}
	}
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p8e_hit_verifies_only_what_it_must(tree in smoke_tree(), actions in history(40)) {
		p8e(&record(&smoke_trees()[tree], TX_VALIDATION_CACHE_CAPACITY, &actions))?;
	}
}

/// P8e's histories reach strict hits, misses, and revalidation hits that skip proofs and that
/// verify each kind again.
fn p8e_reaches_every_case() {
	use ProofCase::*;
	let (_, met) = coverage();
	reached(
		met,
		[StrictHit, Miss, Skipped, ContractReverified, DustReverified].map(Class::ProofCount),
	);
}

// --- P9a ---

/// #### P9a: Disk parity
///
/// Kind: **metamorphic**
///
/// A warm node writes the same data to disk as a cold one, or the cache would grow the database.
///
/// ```text
/// for all history, call:
///   flushed(cache_after(history), call) == flushed(empty_cache, call)
/// ```
pub fn flushes_match(
	step: &Step,
	warm: &disk::Writes,
	cold: &disk::Writes,
) -> Result<(), TestCaseError> {
	prop_assert!(
		warm == cold,
		"P9a after {:?}\nwarm only: {:?}\ncold only: {:?}",
		step,
		warm.difference(cold).collect::<Vec<_>>(),
		cold.difference(warm).collect::<Vec<_>>(),
	);
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	/// [`disk::check_disk_parity`] flushes at block ends, as the node does, and checks P1 too.
	fn p9a_disk_parity(tree in any::<Index>(), steps in disk::steps()) {
		let _worlds = disk::worlds();
		let trees = smoke_trees();
		disk::check_disk_parity(&trees[tree.index(trees.len())], &steps, None)?;
	}
}

/// P9a only says something if the warm world loads states the cold one doesn't, and is rejected
/// or applies on a hit.
fn p9a_reaches_hits() {
	use disk::Seen;
	let trees = smoke_trees();
	let mut seen = BTreeMap::new();
	for (tree, steps) in samples((any::<Index>(), disk::steps()), 16) {
		let _worlds = disk::worlds();
		disk::check_disk_parity(&trees[tree.index(trees.len())], &steps, Some(&mut seen)).unwrap();
	}
	println!("{seen:#?}");
	let missing: Vec<_> =
		[Seen::OnChainHitFromOtherState, Seen::OnChainRejectedOnHit, Seen::AppliedOnHit]
			.into_iter()
			.filter(|s| !seen.contains_key(s))
			.collect();
	assert!(missing.is_empty(), "never reached {missing:?}");
}

// --- P9b ---

/// #### P9b: No allocations held
///
/// Kind: **invariant** (holds by the type of ProofReceipt)
///
/// The cache holds no ledger allocation, which is why P9a holds: a flush writes every live ledger
/// allocation, and a receipt keeps none alive.
///
/// ```text
/// for all history:
///   cache_after(history) holds no ledger allocation
/// ```
///
/// Checked when it compiles: the pattern names every field, and each is plain data.
fn p9b_receipt_holds_no_allocation() {
	let _fields =
		|ProofReceipt { state_key, tblock }| -> (Vec<u8>, Timestamp) { (state_key, tblock) };
}

// --- P10 ---

/// #### P10: Receipts are true
///
/// Kind: **invariant (validity)**
///
/// Every receipt records a check that really passed, so no order of calls or threads can plant a
/// false one.
///
/// ```text
/// for all reachable caches, for each receipt ((runtime_version, tx) -> (state, tblock)):
///   well_formed(tx, state, tblock) is Ok
/// ```
fn p10(trace: &Trace) -> Result<(), TestCaseError> {
	let mut checked = HashSet::new();
	for receipts in &trace.snapshots {
		for ((_, hash), receipt) in receipts {
			let tx = trace.tx_of(hash);
			if checked.insert((tx, receipt.clone())) {
				receipt_is_true(trace.tree, tx, receipt, &trace.orphans)?;
			}
		}
	}
	Ok(())
}

/// P10 for one receipt. Receipts on `orphans` are false by construction, planted by the harness.
pub fn receipt_is_true(
	tree: &Tree,
	tx: usize,
	(state_key, tblock): &Receipt,
	orphans: &HashSet<Vec<u8>>,
) -> Result<(), TestCaseError> {
	if orphans.contains(state_key) {
		return Ok(());
	}
	prop_assert_ne!(tree.txs[tx].kind, TxKind::WrongKey, "P10: a receipt for the wrong-key call");
	let ledger = TreeBridge::load_ledger(&api::new(), state_key).expect("tree states stay stored");
	let verdict = model::well_formed(tree, tx, &ledger.state, *tblock);
	prop_assert!(
		verdict.is_ok(),
		"P10: false receipt for tx {} at node {:?}, {:?}: {:?}",
		tx,
		tree.nodes.iter().position(|n| n.state_key == *state_key),
		tblock,
		verdict.err()
	);
	Ok(())
}

proptest! {
	#![proptest_config(Config { cases: 64, ..Config::default() })]

	fn p10_receipts_are_true(tree in smoke_tree(), capacity in capacity(), actions in history(40)) {
		p10(&record(&smoke_trees()[tree], capacity, &actions))?;
	}
}

proptest! {
	#![proptest_config(Config { cases: 16, ..Config::default() })]

	/// P10 and P1 with threads sharing one cache, as pool validation and block import do. The
	/// properties over a history assume one sequence of calls; this one holds whatever the order.
	///
	/// Interleavings don't replay from the seed: rerun a failing case several times.
	fn p10_receipts_are_true_across_threads(case in threads::case()) {
		let trees = smoke_trees();
		let (tree, histories) = threads::restrict(&trees[case.tree.index(trees.len())], &case);
		threads::check_threads(&tree, case.capacity, &histories)?;
	}
}

/// The threads in [`p10_receipts_are_true_across_threads`] do race: calls find receipts other
/// threads wrote, and run alongside calls for the same key. Interleavings vary between runs; the
/// inputs don't.
fn p10_threads_collide() {
	let trees = smoke_trees();
	let mut total = threads::Collisions::default();
	for case in samples(threads::case(), 8) {
		let (tree, histories) = threads::restrict(&trees[case.tree.index(trees.len())], &case);
		let seen = threads::check_threads(&tree, case.capacity, &histories).unwrap();
		println!("{seen:?}");
		total.calls += seen.calls;
		total.foreign += seen.foreign;
		total.overlap += seen.overlap;
		total.passes += seen.passes;
	}
	println!("total {total:?}");
	assert!(total.foreign > 0, "no call found another thread's receipt");
	assert!(total.overlap > 0, "no two calls for one key ran at once");
}

// --- Every property over a history, on generated trees ---

proptest! {
	/// As the tests above, with a fresh tree per case, so a failure shrinks the tree as well as
	/// the history.
	///
	/// Every tree's states stay in the process-wide storage, about 0.6 MB per case. Scale by
	/// running repeatedly rather than raising `PROPTEST_CASES` without limit: each run draws a new
	/// seed.
	///
	/// `PROPTEST_CASES=1000 cargo test --release -p midnight-node-ledger --lib -- --ignored \
	///     every_property_on_generated_trees`
	#[test]
	#[ignore = "slow: run nightly, scaled with PROPTEST_CASES"]
	fn every_property_on_generated_trees(
		spec in tree_spec(),
		capacity in capacity(),
		actions in history(60),
	) {
		let tree = build_tree(&spec);
		let trace = record(&tree, capacity, &actions);
		for property in OVER_A_HISTORY {
			property(&trace)?;
		}
	}
}

// --- The harness tests what production runs ---

/// The dummy proofs are the only thing letting tree transactions through, and their bytes
/// deserialize under both proof kinds. Otherwise the suite would test a ledger that skips checks
/// production runs.
fn dummy_proofs_pass_only_unverified() {
	let tree = &smoke_trees()[0];
	let tx = &tree.txs[0];
	let node = &tree.nodes[tx.parent];
	let mut ext = sp_io::TestExternalities::default();
	let mut ext = ext.ext();
	let validate = |ext: &mut dyn Externalities, real: bool| {
		let cache = TxValidationCache::new(1);
		let bc = node.block_context.clone();
		if real {
			shim::validate_transaction::<DefaultDB, ProofMarker>(
				ext,
				&node.state_key,
				&tx.bytes,
				bc,
				RUNTIME_VERSION,
				u64::MAX,
				false,
				true,
				&cache,
			)
		} else {
			shim::validate_transaction::<DefaultDB, proofs::UnverifiedProofs>(
				ext,
				&node.state_key,
				&tx.bytes,
				bc,
				RUNTIME_VERSION,
				u64::MAX,
				false,
				true,
				&cache,
			)
		}
	};

	validate(&mut ext, false).expect("UnverifiedProofs accepts the dummy proofs");
	let real = validate(&mut ext, true).unwrap_err();
	assert!(
		matches!(real, LedgerApiError::Transaction(TransactionError::Malformed(_))),
		"ProofMarker must reject the dummy proofs as malformed, got {real:?}"
	);
}

/// A `store` call proved for a key no contract holds is rejected wherever it is sent: the dummy
/// proofs still bind a call to its verifier key.
fn wrong_key_call_is_rejected() {
	let (traces, met) = coverage();
	for trace in traces {
		for call in &trace.calls {
			if trace.tree.txs[call.tx].kind == TxKind::WrongKey {
				assert!(call.warm.is_err(), "the wrong-key call passed: {:?}", call.step);
			}
		}
	}
	reached(met, [Class::WrongKeyRejected]);
}

// --- Helpers ---

/// The calls of an exact trace, with their [`ModelCall`].
fn modelled<'a>(trace: &'a Trace) -> impl Iterator<Item = (&'a Observed, &'a ModelCall)> {
	trace.calls.iter().filter_map(|call| Some((call, call.model.as_ref()?)))
}

/// `n` values of `strategy`, the same on every run.
fn samples<S: Strategy>(strategy: S, n: usize) -> Vec<S::Value> {
	let mut runner = TestRunner::deterministic();
	(0..n).map(|_| strategy.new_tree(&mut runner).unwrap().current()).collect()
}

/// 64 of the histories the tests above draw, recorded at production capacity, where moka evicts
/// nothing on its own and the counts don't vary between runs.
fn coverage() -> &'static (Vec<Trace<'static>>, Classes) {
	static COVERAGE: OnceLock<(Vec<Trace<'static>>, Classes)> = OnceLock::new();
	COVERAGE.get_or_init(|| {
		let trees = smoke_trees();
		let traces: Vec<_> = samples((smoke_tree(), history(40)), 64)
			.into_iter()
			.map(|(tree, actions)| record(&trees[tree], TX_VALIDATION_CACHE_CAPACITY, &actions))
			.collect();
		let mut classes = Classes::new();
		for trace in &traces {
			classify(trace, &mut classes);
		}
		(traces, classes)
	})
}

fn reached(met: &Classes, classes: impl IntoIterator<Item = Class>) {
	let missing: Vec<_> = classes.into_iter().filter(|class| !met.contains_key(class)).collect();
	assert!(missing.is_empty(), "never reached {missing:?}; reached {met:#?}");
}

suite_tests!(
	p1_same_result,
	p1_reaches_every_result,
	p3_history_independence,
	p4_eviction_transparency,
	p4_reaches_lost_receipts,
	p5_rejections_are_inert,
	p5_reaches_every_stage,
	p6_versions_are_separate,
	p6_storage_is_shared,
	p8a_hit_table,
	p8a_retry_at_the_block_tblock,
	p8a_gone_inline_root_misses,
	p8a_reaches_every_row,
	p8b_offchain_receipt_serves_onchain,
	p8c_rejection_keeps_the_receipt,
	p8d_success_writes_a_receipt,
	p8d_reaches_after_eviction,
	p8e_hit_verifies_only_what_it_must,
	p8e_reaches_every_case,
	p9a_disk_parity,
	p9a_reaches_hits,
	p9b_receipt_holds_no_allocation,
	p10_receipts_are_true,
	p10_receipts_are_true_across_threads,
	p10_threads_collide,
	dummy_proofs_pass_only_unverified,
	wrong_key_call_is_rejected,
);
