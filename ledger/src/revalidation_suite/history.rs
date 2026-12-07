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

//! Runs a history of calls against one warm cache and records what each call saw, in the terms
//! the properties are stated in. Checks nothing: the properties do, over the [`Trace`].

use super::ledger::{
	ProofReceipt, TX_VALIDATION_CACHE_CAPACITY, Timestamp, TxValidationCache,
	TxValidationCacheOutcome,
	ledger_storage_local::DefaultDB,
	types::{InvalidError, LedgerApiError, TransactionError, ZswapInvalidErrorCode},
};
use super::{
	Action, At, Call, Exts, Lost, Step, Storage, action, cache_key, call, is_ancestor,
	missing_state,
	model::{self, ModelCall, Receipt},
	peek, predict,
	proofs::{self, Counts},
	properties, run, storage, target,
	tree::{Tree, TxKind},
};
use crate::boundary::types::Hash;
use proptest::{prelude::*, sample::Index};
use std::collections::{BTreeMap, HashMap, HashSet};

pub type Verdict = Result<Vec<u8>, LedgerApiError>;

/// `receipts(cache)`: `(runtime_version, tx_hash) -> (state, tblock)`. Keyed by the key's fields,
/// as `peek` reads them.
pub type Receipts = BTreeMap<(u32, Hash), Receipt>;

pub fn receipts(cache: &TxValidationCache) -> Receipts {
	cache
		.0
		.iter()
		.map(|(k, r)| ((k.runtime_version, k.tx_hash), (r.state_key, r.tblock)))
		.collect()
}

/// Where a receipt's state sits relative to the call's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Relation {
	Absent,
	Own,
	Ancestor,
	Descendant,
	Sibling,
	/// Orphaned: its state is in no storage.
	Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
	Accepted,
	WellFormed,
	DryRun,
	Apply,
}

/// What a warm call that reached the cache did to the proofs, for P8e.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProofCase {
	StrictHit,
	/// A call that passed on its first attempt, checked against the tx's proofs.
	Miss,
	/// A hit that verified fewer proofs than the cold call.
	Skipped,
	/// A hit that verified a contract proof again.
	ContractReverified,
	/// A hit that verified a dust spend again.
	DustReverified,
}

/// What a warm call met, judged by the receipt it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
	Receipt(Relation),
	/// Whether the call's effective tblock is earlier than the receipt's.
	EarlierTblock(bool),
	Result(Stage),
	/// The result of a call sending a shielded tx.
	ShieldedResult(Stage),
	/// A shielded tx rejected because its coin was spent on the way to the call's state.
	SpentNullifier,
	/// A shielded tx rejected at a state that never recorded its Merkle root.
	UnknownMerkleRoot,
	/// The result of a call sending a `store` call.
	CallResult(Stage),
	/// The wrong-key call sent, and rejected.
	WrongKeyRejected,
	/// The call's storage, then that of the call that wrote the receipt.
	Storage(Storage, Storage),
	Outcome(properties::OutcomeRow),
	ReceiptAfter(properties::ReceiptRow),
	/// The call's runtime version has no receipt, the other one has. Holds the call's.
	OtherVersionOnly(u32),
	/// A call that passed `well_formed` straight after its receipt was lost.
	PassedAfter(Lost),
	ProofCount(ProofCase),
	/// A call retried at the block's tblock, and whether the retry passed `well_formed`.
	Retried(bool),
}

pub type Classes = BTreeMap<Class, usize>;

/// One call, and what it saw.
pub struct Observed {
	/// The index of the action that made the call.
	pub action: usize,
	pub step: Step,
	pub tx: usize,
	pub key: (u32, Hash),
	pub before: Receipts,
	pub after: Receipts,
	pub relation: Relation,
	/// The tblock `well_formed` sees on the call's first attempt.
	pub effective_tblock: Timestamp,
	/// The storage of the call that wrote the receipt the call found.
	pub writer: Option<Storage>,
	/// Only in an exact [`Trace`].
	pub model: Option<ModelCall>,
	/// `lookup_receipt` against the receipt the call found, alone. Only for a modelled call that
	/// reaches the cache.
	pub outcome: Option<TxValidationCacheOutcome>,
	pub warm: Verdict,
	pub cold: Verdict,
	/// Which outcome metric the warm call moved.
	pub moved: [u64; 3],
	pub warm_proofs: Counts,
	pub cold_proofs: Counts,
	/// How the call's receipt was lost, if it was since the key's last call that reached the cache.
	pub lost: Option<Lost>,
}

impl Observed {
	pub fn receipt_before(&self) -> Option<&Receipt> {
		self.before.get(&self.key)
	}

	pub fn receipt_after(&self) -> Option<&Receipt> {
		self.after.get(&self.key)
	}

	pub fn loadable(&self) -> bool {
		self.relation != Relation::Gone
	}
}

pub struct Trace<'t> {
	pub tree: &'t Tree,
	/// At production capacity, where moka never evicts or refuses a receipt on its own, so the
	/// cache holds exactly what the calls left and the P8a tables predict it.
	pub exact: bool,
	pub calls: Vec<Observed>,
	/// `receipts(cache)` after every action.
	pub snapshots: Vec<Receipts>,
	/// States `Orphan` pointed receipts at. Receipts on them are false by construction.
	pub orphans: HashSet<Vec<u8>>,
}

impl Trace<'_> {
	pub fn loads(&self, state: &[u8]) -> bool {
		self.tree.nodes.iter().any(|n| n.state_key == state)
	}

	pub fn tx_of(&self, hash: &Hash) -> usize {
		self.tree.txs.iter().position(|tx| tx.hash == *hash).expect("a tree tx")
	}
}

/// An action with its targets resolved against the tree and the calls made so far.
enum Op {
	Call(Step),
	/// The tx and runtime version of the receipt lost.
	Lose(Lost, usize, u32),
}

fn relation(tree: &Tree, node: usize, receipt_state: Option<&[u8]>) -> Relation {
	let Some(state) = receipt_state else { return Relation::Absent };
	if tree.nodes[node].state_key == state {
		return Relation::Own;
	}
	match tree.nodes.iter().position(|n| n.state_key == state) {
		None => Relation::Gone,
		Some(r) if is_ancestor(tree, r, node) => Relation::Ancestor,
		Some(r) if is_ancestor(tree, node, r) => Relation::Descendant,
		Some(_) => Relation::Sibling,
	}
}

pub fn stage(call: &Call, result: &Verdict) -> Stage {
	match (result, call) {
		(Ok(_), _) => Stage::Accepted,
		(Err(LedgerApiError::Transaction(TransactionError::Malformed(_))), _) => Stage::WellFormed,
		(Err(_), Call::Validate { .. }) => Stage::DryRun,
		(Err(_), Call::Apply { .. }) => Stage::Apply,
	}
}

fn ops(tree: &Tree, action: &Action, receipted: &BTreeMap<TxKind, Vec<Step>>) -> Vec<Op> {
	match action {
		Action::Call(step) => vec![Op::Call(step.clone())],
		Action::Evict { tx, runtime_version } => {
			vec![Op::Lose(Lost::Evicted, tx.index(tree.txs.len()), *runtime_version)]
		},
		Action::Orphan { tx, runtime_version } => {
			vec![Op::Lose(Lost::Orphaned, tx.index(tree.txs.len()), *runtime_version)]
		},
		Action::Again { .. } if receipted.is_empty() => vec![],
		Action::Again { kind, earlier, node, call, other_version, lose } => {
			let steps = receipted.values().nth(kind.index(receipted.len())).unwrap();
			let mut step = steps[earlier.index(steps.len())].clone();
			step.call = call.clone();
			if *other_version {
				step.runtime_version = 3 - step.runtime_version;
			}
			step.node = node.clone().unwrap_or(step.node);
			let tx = target(tree, &step).0;
			let lose = lose.map(|lost| Op::Lose(lost, tx, step.runtime_version));
			lose.into_iter().chain([Op::Call(step)]).collect()
		},
	}
}

/// Runs `actions` against one warm cache of `capacity`, and each call against an empty cache too.
pub fn record<'t>(tree: &'t Tree, capacity: u64, actions: &[Action]) -> Trace<'t> {
	let exact = capacity == TX_VALIDATION_CACHE_CAPACITY;
	let mut trace =
		Trace { tree, exact, calls: vec![], snapshots: vec![], orphans: HashSet::new() };
	let mut exts = Exts::new();
	let warm = TxValidationCache::new(capacity);
	let mut writers = HashMap::new();
	let mut lost = HashMap::new();
	let mut receipted: BTreeMap<TxKind, Vec<Step>> = BTreeMap::new();
	for (i, action) in actions.iter().enumerate() {
		for op in ops(tree, action, &receipted) {
			match op {
				Op::Call(step) => {
					let (tx, node, block_context) = target(tree, &step);
					let key = cache_key(tree, tx, step.runtime_version);
					let before = receipts(&warm);
					let found = peek(&warm, &key);
					let relation = relation(tree, node, found.as_ref().map(|(s, _)| &s[..]));

					let model = exact.then(|| ModelCall::new(tree, &step));
					let reaches_cache = model.as_ref().is_some_and(|call| call.reaches_cache);
					let outcome = model.as_ref().filter(|_| reaches_cache).map(|call| {
						predict(
							&mut exts,
							storage(&step.call),
							&call.state_key,
							call.tblock,
							&key,
							found.as_ref(),
						)
					});

					let ((warm_result, moved), warm_proofs) = proofs::counting(|| {
						exts.outcome_moved(|exts| run::<DefaultDB>(tree, &step, exts, &warm))
					});
					let cold = TxValidationCache::new(TX_VALIDATION_CACHE_CAPACITY);
					let (cold_result, cold_proofs) =
						proofs::counting(|| run::<DefaultDB>(tree, &step, &mut exts, &cold));
					let after = receipts(&warm);

					let effective_tblock = model::effective_tblock(
						&step.call,
						tree.nodes[node].block_start,
						&block_context,
					);
					let writer = found.as_ref().and_then(|_| writers.get(&key).copied());
					let lost = if reaches_cache { lost.remove(&key) } else { None };
					let key_fields = (key.runtime_version, key.tx_hash);
					if let Some(receipt) = after.get(&key_fields)
						&& found.as_ref() != Some(receipt)
					{
						writers.insert(key.clone(), storage(&step.call));
						receipted.entry(tree.txs[tx].kind).or_default().push(step.clone());
					}
					trace.calls.push(Observed {
						action: i,
						step,
						tx,
						key: key_fields,
						before,
						after,
						relation,
						effective_tblock,
						writer,
						model,
						outcome,
						warm: warm_result,
						cold: cold_result,
						moved,
						warm_proofs,
						cold_proofs,
						lost,
					});
				},
				Op::Lose(Lost::Evicted, tx, runtime_version) => {
					let key = cache_key(tree, tx, runtime_version);
					if peek(&warm, &key).is_some() {
						lost.insert(key.clone(), Lost::Evicted);
					}
					warm.0.invalidate(&key);
				},
				Op::Lose(Lost::Orphaned, tx, runtime_version) => {
					let key = cache_key(tree, tx, runtime_version);
					if let Some((state_key, tblock)) =
						peek(&warm, &key).filter(|(state, _)| !trace.orphans.contains(state))
					{
						let state_key = missing_state(&state_key);
						trace.orphans.insert(state_key.clone());
						warm.0.insert(key.clone(), ProofReceipt { state_key, tblock });
						lost.insert(key, Lost::Orphaned);
					}
				},
			}
			trace.snapshots.push(receipts(&warm));
		}
	}
	trace
}

/// The P8e cases a call reached.
fn proof_cases(call: &Observed, model: &ModelCall) -> Vec<ProofCase> {
	use TxValidationCacheOutcome::*;
	if !model.reaches_cache {
		return vec![];
	}
	let (warm, cold) = (call.warm_proofs, call.cold_proofs);
	let mut cases = vec![];
	if model.attempts.len() == 1 && model.passes_well_formed {
		cases.push(ProofCase::Miss);
	}
	let attempts = model::attempts(call.receipt_before(), call.loadable(), model);
	if attempts.iter().all(|a| *a == StrictCacheHit) {
		cases.push(ProofCase::StrictHit);
	} else if attempts.iter().all(|a| *a != CacheMiss) {
		if warm != cold {
			cases.push(ProofCase::Skipped);
		}
		if warm.contract > 0 {
			cases.push(ProofCase::ContractReverified);
		}
		if warm.dust > 0 {
			cases.push(ProofCase::DustReverified);
		}
	}
	cases
}

/// Counts what each call in `trace` met, for coverage.
pub fn classify(trace: &Trace, classes: &mut Classes) {
	let mut count = |class| *classes.entry(class).or_default() += 1;
	for call in &trace.calls {
		let before = call.receipt_before();
		if let Some(model) = &call.model {
			if model.reaches_cache {
				let (state, tblock) = (&model.state_key, model.tblock);
				let row = properties::outcome_table(before, call.loadable(), state, tblock).0;
				count(Class::Outcome(row));
				let other = (3 - call.key.0, call.key.1);
				if before.is_none() && call.before.contains_key(&other) {
					count(Class::OtherVersionOnly(call.key.0));
				}
			}
			let row = properties::receipt_table(before, call.loadable(), model).0;
			count(Class::ReceiptAfter(row));
			for case in proof_cases(call, model) {
				count(Class::ProofCount(case));
			}
			if model.reaches_cache && model.attempts.len() > 1 {
				count(Class::Retried(model.passes_well_formed));
			}
			if let Some(lost) = call.lost
				&& row == properties::ReceiptRow::Passed
			{
				count(Class::PassedAfter(lost));
			}
		}

		count(Class::Receipt(call.relation));
		let stage = stage(&call.step.call, &call.warm);
		count(Class::Result(stage));
		match trace.tree.txs[call.tx].kind {
			TxKind::Shielded => count(Class::ShieldedResult(stage)),
			TxKind::Store => count(Class::CallResult(stage)),
			TxKind::WrongKey if call.warm.is_err() => count(Class::WrongKeyRejected),
			_ => {},
		}
		if let Err(LedgerApiError::Transaction(TransactionError::Invalid(InvalidError::Zswap(
			code,
		)))) = &call.warm
		{
			match code {
				ZswapInvalidErrorCode::NullifierAlreadyPresent => count(Class::SpentNullifier),
				ZswapInvalidErrorCode::UnknownMerkleRoot => count(Class::UnknownMerkleRoot),
				_ => {},
			}
		}
		if let Some((_, tblock)) = before {
			count(Class::EarlierTblock(call.effective_tblock < *tblock));
			if let Some(writer) = call.writer {
				count(Class::Storage(storage(&call.step.call), writer));
			}
		}
	}
}

pub fn again() -> impl Strategy<Value = Action> {
	let lose = prop::option::weighted(0.25, prop_oneof![Just(Lost::Evicted), Just(Lost::Orphaned)]);
	let node = prop_oneof![
		1 => Just(None),
		1 => any::<Index>().prop_map(|n| Some(At::Below(n))),
		2 => any::<Index>().prop_map(|n| Some(At::Across(n))),
	];
	(any::<[Index; 2]>(), node, call(), prop::bool::weighted(0.2), lose).prop_map(
		|([kind, earlier], node, call, other_version, lose)| Action::Again {
			kind,
			earlier,
			node,
			call,
			other_version,
			lose,
		},
	)
}

pub fn history(max_len: usize) -> impl Strategy<Value = Vec<Action>> {
	prop::collection::vec(prop_oneof![1 => action(), 2 => again()], 1..max_len)
}
