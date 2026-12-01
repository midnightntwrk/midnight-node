// This file is part of midnight-node.
// Copyright (C) 2025-2026 Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Host-side v9 -> v10 ledger state translation, driven by the ledger team's
//! [`v9_to_v10_state_translation::StateTranslationTable`].
//!
//! The on-chain pallet stores only the arena root of the ledger state
//! (`pallet_midnight::StateKey`); the `LedgerState` itself lives in the process-global ledger
//! arena. On the runtime upgrade into ledger 10 the pallet migration calls
//! [`Ledger10Bridge::migrate_state_v9_to_v10`](super::ledger_10::ledger_10_bridge), which lands
//! here: it reads the v9 root, translates the `LedgerState` into v10, re-persists it, and returns
//! the new v10 root for the pallet to store back into `StateKey`.
//!
//! v9 (midnight-storage 3.x) and v10 (midnight-storage 4.x) share one `midnight-storage-core`,
//! hence one arena. Most of the state is tag-stable and recast in place; only contract state and
//! `charged_keys` tries are rebuilt (see the table crate's docs).

use crate::ledger_9::api::Ledger as Ledger9;
use crate::ledger_10::api::Ledger as Ledger10;
use crate::ledger_10::types::{DeserializationError, LedgerApiError, SerializationError};
use v9_to_v10_state_translation::StateTranslationTable;

use base_crypto::cost_model::CostDuration;
use ledger_storage_ledger_10 as storage;
use midnight_serialize::{tagged_deserialize, tagged_serialize};
use sp_externalities::Externalities;
use storage::{
	arena::{Sp, TypedArenaKey},
	db::DB,
	state_translation::TypedTranslationState,
	storage::default_storage,
};

type LedgerState9<D> = mn_ledger_9::structure::LedgerState<D>;
type LedgerState10<D> = mn_ledger_10::structure::LedgerState<D>;

const LOG_TARGET: &str = "midnight::ledger::migration_9_to_10";

/// Per-step `TypedTranslationState::run` budget, looped until done within one host call. `run`
/// doesn't return unused budget, so this is also the granularity of the reported cost.
/// `MAX_STEPS` is a runaway backstop only.
const RUN_BUDGET_PS: u64 = 10_000_000_000;
const MAX_STEPS: usize = 100_000;

/// Translate the ledger state at the v9 root `state_key_v9`, persist it, and return the new v10
/// root together with the synthetic cost in picoseconds, for the pallet to charge as weight.
/// A key that already roots a ledger-10 state comes back unchanged at zero cost.
pub fn migrate_state_v9_to_v10<D: DB>(
	ext: &mut dyn Externalities,
	state_key_v9: &[u8],
) -> Result<(Vec<u8>, u64), LedgerApiError> {
	let t_total = std::time::Instant::now();

	// 0. Idempotency guard: no-op if the state is already ledger-10. The pallet's storage
	// version is not a faithful proxy for the ledger version, and a v10 root fed to the v9
	// decode below would abort the upgrade.
	if tagged_deserialize::<TypedArenaKey<Ledger10<D>, D::Hasher>>(&mut &state_key_v9[..]).is_ok() {
		log::info!(
			target: LOG_TARGET,
			"StateKey already references a ledger-10 state; skipping v9->v10 translation (no-op)"
		);
		return Ok((state_key_v9.to_vec(), 0));
	}

	let t_load = std::time::Instant::now();
	let key9: TypedArenaKey<Ledger9<D>, D::Hasher> = tagged_deserialize(&mut &state_key_v9[..])
		.map_err(|e| {
			log::error!(target: LOG_TARGET, "failed to deserialize v9 state key: {e:?}");
			LedgerApiError::Deserialization(DeserializationError::TypedArenaKey)
		})?;
	let ledger9: Sp<Ledger9<D>, D> = default_storage::<D>().arena.get_lazy(&key9).map_err(|e| {
		log::error!(target: LOG_TARGET, "failed to load v9 ledger from arena: {e:?}");
		LedgerApiError::NoLedgerState
	})?;
	log::debug!(target: LOG_TARGET, "[perf] migrate_state_v9_to_v10 load took {:?}", t_load.elapsed());

	let t_translate = std::time::Instant::now();
	let input: Sp<LedgerState9<D>, D> = Sp::new(ledger9.state.clone());
	let mut tl =
		TypedTranslationState::<LedgerState9<D>, LedgerState10<D>, StateTranslationTable, D>::start(
			input,
		)
		.map_err(|e| {
			log::error!(target: LOG_TARGET, "failed to start v9->v10 translation: {e:?}");
			LedgerApiError::HostApiError
		})?;

	let run_budget = CostDuration::from_picoseconds(RUN_BUDGET_PS);
	let mut steps = 0usize;
	let state10: Sp<LedgerState10<D>, D> = loop {
		steps += 1;
		if steps > MAX_STEPS {
			log::error!(target: LOG_TARGET, "v9->v10 translation did not converge in {MAX_STEPS} steps");
			return Err(LedgerApiError::HostApiError);
		}
		tl = tl.run(run_budget).map_err(|e| {
			log::error!(target: LOG_TARGET, "v9->v10 translation step failed: {e:?}");
			LedgerApiError::HostApiError
		})?;
		if let Some(result) = tl.result().map_err(|e| {
			log::error!(target: LOG_TARGET, "v9->v10 translation result failed: {e:?}");
			LedgerApiError::HostApiError
		})? {
			break result;
		}
	};
	// Every `run` but the last used its full budget, so this over-counts by under one quantum.
	let consumed_cost_ps = steps as u64 * RUN_BUDGET_PS;
	log::info!(
		target: LOG_TARGET,
		"v9->v10 ledger state translation complete in {steps} step(s), {:?}, {consumed_cost_ps}ps synthetic cost",
		t_translate.elapsed()
	);

	let t_persist = std::time::Instant::now();
	let ledger10 = Ledger10::new((*state10).clone());
	let mut sp10: Sp<Ledger10<D>, D> = default_storage::<D>().arena.alloc(ledger10);
	// The root is serialized after `persist`, which can change its key form, so the ephemeral
	// path persists too (into the ephemeral storage only) and drops the root again below.
	sp10.persist();
	let onchain = crate::ephemeral::is_onchain(ext);
	if onchain {
		default_storage::<D>().with_backend(|backend| backend.flush_all_changes_to_db());
	}
	log::debug!(
		target: LOG_TARGET,
		"[perf] migrate_state_v9_to_v10 persist+flush took {:?}",
		t_persist.elapsed()
	);

	let mut bytes = Vec::new();
	tagged_serialize(&sp10.as_typed_key(), &mut bytes).map_err(|e| {
		log::error!(target: LOG_TARGET, "failed to serialize v10 state key: {e:?}");
		LedgerApiError::Serialization(SerializationError::TypedArenaKey)
	})?;
	if !onchain {
		sp10.unpersist();
		crate::ephemeral::retain(ext, &bytes, sp10);
	}

	log::debug!(target: LOG_TARGET, "[perf] migrate_state_v9_to_v10 took {:?}", t_total.elapsed());
	Ok((bytes, consumed_cost_ps))
}

#[cfg(test)]
mod tests {
	use super::*;
	use ledger_storage_ledger_10::db::InMemoryDB;
	use midnight_serialize::Tagged;
	use std::borrow::Cow;
	use std::ops::Deref;
	use storage::state_translation::TranslationTable;

	fn translate_to_completion(v9: LedgerState9<InMemoryDB>) -> LedgerState10<InMemoryDB> {
		let tl = TypedTranslationState::<
			LedgerState9<InMemoryDB>,
			LedgerState10<InMemoryDB>,
			StateTranslationTable,
			InMemoryDB,
		>::start(Sp::new(v9))
		.expect("failed to start translation");

		tl.run(CostDuration::from_picoseconds(1_000_000_000_000))
			.expect("translation failed")
			.result()
			.expect("failed to get result")
			.expect("translation did not complete")
			.deref()
			.clone()
	}

	/// Every `TranslationId` a table entry requires must itself be in the table,
	/// or translation errors at runtime the first time the entry is needed.
	#[test]
	fn table_is_closed() {
		<StateTranslationTable as TranslationTable<InMemoryDB>>::assert_closure();
	}

	/// The table hardcodes tag literals validated upstream against *its* pins, not this
	/// workspace's rc pins. Rebuild every ID from the node's own crate types so a drifted
	/// `#[tag]` fails here instead of mis-dispatching the migration.
	#[test]
	fn table_tags_match_types() {
		use ledger_storage_ledger_9::{
			delta_tracking::ChildRef as ChildRef9,
			merkle_patricia_trie::{MerklePatriciaTrie as Mpt9, Node as Node9},
			storable::SizeAnn as SizeAnn9,
		};
		use storage::{
			delta_tracking::ChildRef as ChildRef10,
			merkle_patricia_trie::{MerklePatriciaTrie as Mpt10, Node as Node10},
			storable::SizeAnn as SizeAnn10,
		};

		type Ann9 = mn_ledger_9::annotation::NightAnn;
		type Ann10 = mn_ledger_10::annotation::NightAnn;
		type Contract9 = onchain_state_ledger_9::state::ContractState<InMemoryDB>;
		type Contract10 = onchain_state_ledger_10::state::ContractState<InMemoryDB>;
		type Db = InMemoryDB;

		let expected: Vec<(Cow<'static, str>, Cow<'static, str>)> = vec![
			(LedgerState9::<Db>::tag(), LedgerState10::<Db>::tag()),
			(Contract9::tag(), Contract10::tag()),
			(Mpt9::<Contract9, Db, Ann9>::tag(), Mpt10::<Contract10, Db, Ann10>::tag()),
			(Node9::<Contract9, Db, Ann9>::tag(), Node10::<Contract10, Db, Ann10>::tag()),
			(ChildRef9::<Db>::tag(), ChildRef10::<Db>::tag()),
			(
				Mpt9::<ChildRef9<Db>, Db, SizeAnn9>::tag(),
				Mpt10::<ChildRef10<Db>, Db, SizeAnn10>::tag(),
			),
			(
				Node9::<ChildRef9<Db>, Db, SizeAnn9>::tag(),
				Node10::<ChildRef10<Db>, Db, SizeAnn10>::tag(),
			),
		];

		let actual: Vec<_> = <StateTranslationTable as TranslationTable<InMemoryDB>>::TABLE
			.iter()
			.map(|(id, _)| (id.0.clone(), id.1.clone()))
			.collect();

		assert_eq!(actual, expected);
	}

	/// Unlike v8->v9, this translation must carry dust over untouched: no cNIGHT re-apply
	/// migration backs it.
	#[test]
	fn dust_state_is_preserved() {
		let mut v9 = LedgerState9::<InMemoryDB>::new("test-network");
		let mut dust = (*v9.dust).clone();
		dust.generation.generating_tree_first_free = 7;
		dust.utxo.commitments_first_free = 3;
		v9.dust = Sp::new(dust);

		let v10 = translate_to_completion(v9);

		assert_eq!(v10.dust.generation.generating_tree_first_free, 7);
		assert_eq!(v10.dust.utxo.commitments_first_free, 3);
	}
}
