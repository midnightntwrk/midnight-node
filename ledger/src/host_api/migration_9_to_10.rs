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
//! (`pallet_midnight::StateKey`, a `tagged_serialize`d `TypedArenaKey<Ledger>`);
//! the `LedgerState` itself lives in the process-global ledger arena (parity-db).
//! When the runtime upgrades from a ledger-9 runtime to a ledger-10 one, the on-chain
//! migration (`pallet_midnight::migrations`) calls
//! [`Ledger10Bridge::migrate_state_v9_to_v10`](super::ledger_10::Ledger10Bridge), which lands
//! here: it reads the v9 arena root, translates the v9 `LedgerState` into a v10 one,
//! persists it, and returns the new v10 arena root for the pallet to store back into
//! `StateKey`.
//!
//! Why a translation at all, when most of the state keeps its tags: storage 4 rejects
//! tries that storage 3 could build (short extension chains), and `ContractOperation`
//! gains a verifier-key slot. The table rebuilds exactly those parts and recasts the rest.
//!
//! v9 (midnight-storage 3.x) and v10 (midnight-storage 4.x) are distinct storage crates
//! but share one `midnight-storage-core`, hence one arena: the translation reads and
//! writes the same parity-db instance the pre-fork ledger-9 blocks populated. The
//! translation machinery lives on the v10 side.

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

/// Picoseconds granted to each `TypedTranslationState::run` step. The migration
/// is single-block (it must complete within one host call), so we loop over
/// `run` with a per-step budget until the translation reports a result.
///
/// This budget also doubles as the quantization granularity of the synthetic
/// cost reported back to the pallet (see `consumed_cost_ps` below): `run`
/// doesn't return unused budget, so every completed step is charged in full.
const RUN_BUDGET_PS: u64 = 10_000_000_000;
/// Runaway backstop only.
const MAX_STEPS: u64 = 100_000;

/// Translate the ledger state referenced by a v9 arena root (`state_key_v9`,
/// the pallet's `StateKey` bytes) into a v10 ledger state, persist it, and
/// return the new v10 arena root (to store back into `StateKey`) together with
/// the synthetic cost, in picoseconds, the translation consumed against the
/// ledger's deterministic cost model — for the pallet to charge as this
/// migration's weight.
///
/// If `state_key_v9` already references a ledger-10 state this is a no-op: it
/// returns the key unchanged with zero cost.
///
/// On-chain the v10 state is persisted under a wrapper tagged with `block`, the overlay's
/// `System::Number`, which before `System::initialize` is still the previous block's. The GC may
/// release it one block early: safe, as it is an intra-block state superseded by the migrating
/// block's own tip. Re-running on the same v9 key yields the same v10 key and bumps the wrapper's
/// count.
pub fn migrate_state_v9_to_v10<D: DB>(
	ext: &mut dyn Externalities,
	state_key_v9: &[u8],
	block: u32,
) -> Result<(Vec<u8>, u64), LedgerApiError> {
	let t_total = std::time::Instant::now();

	// 0. Idempotency guard: no-op if the state is already ledger-10.
	//
	// The pallet gates this on its storage version, which is not a faithful proxy for the
	// ledger version: a chain whose genesis was built by a ledger-10 node starts with a v10
	// `StateKey` whatever storage version its chain-spec carries. Feeding that root to the
	// v9 decode below would fail on the tag mismatch and abort the upgrade.
	// `TypedArenaKey`'s tag embeds the `LedgerState` version, so a successful tagged decode
	// as a v10 key is a reliable, arena-free discriminator.
	if tagged_deserialize::<TypedArenaKey<Ledger10<D>, D::Hasher>>(&mut &state_key_v9[..]).is_ok() {
		log::info!(
			target: LOG_TARGET,
			"StateKey already references a ledger-10 state; skipping v9->v10 translation (no-op)"
		);
		return Ok((state_key_v9.to_vec(), 0));
	}

	let onchain = crate::ephemeral::is_onchain(ext);
	let result = translate_v9_to_v10::<D>(ext, state_key_v9, block);
	// `translate_v9_to_v10` flushed while the new state was alive; what dropping it and the
	// v9 state staged is written now (see `ephemeral::flush_holding`).
	if onchain && result.is_ok() {
		crate::ephemeral::flush_if_dirty::<D>();
	}
	log::debug!(target: LOG_TARGET, "[perf] migrate_state_v9_to_v10 took {:?}", t_total.elapsed());
	result
}

fn translate_v9_to_v10<D: DB>(
	ext: &mut dyn Externalities,
	state_key_v9: &[u8],
	block: u32,
) -> Result<(Vec<u8>, u64), LedgerApiError> {
	// 1. Decode the v9 arena root and load the v9 ledger wrapper from the arena.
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

	// 2. Run the state translation table over the inner v9 `LedgerState`.
	let t_translate = std::time::Instant::now();
	let input: Sp<LedgerState9<D>, D> = Sp::new(ledger9.state.clone());
	let mut tl = TypedTranslationState::<
		LedgerState9<D>,
		LedgerState10<D>,
		StateTranslationTable,
		D,
	>::start(input)
	.map_err(|e| {
		log::error!(target: LOG_TARGET, "failed to start v9->v10 translation: {e:?}");
		LedgerApiError::HostApiError
	})?;

	let run_budget = CostDuration::from_picoseconds(RUN_BUDGET_PS);
	let mut steps = 0u64;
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
	// Every `run` before the last exhausted its full `RUN_BUDGET_PS` — otherwise
	// `tl.result()` would already have been `Some`. `steps * RUN_BUDGET_PS` is therefore a
	// deterministic upper bound on the synthetic cost consumed, accurate to one quantum.
	let consumed_cost_ps = steps * RUN_BUDGET_PS;
	log::info!(
		target: LOG_TARGET,
		"v9->v10 ledger state translation complete in {steps} step(s), {:?}, {consumed_cost_ps}ps synthetic cost",
		t_translate.elapsed()
	);

	// 3. Wrap the translated state in the v10 ledger wrapper, persist it, and flush the arena
	//    while it is alive, so the new root is durable and whole before the pallet stores it.
	let t_persist = std::time::Instant::now();
	let ledger10 = Ledger10::new((*state10).clone());
	// `into_tracked` promotes a `Direct` key to the `Ref` form `persist` would give it, so the
	// returned key is the same whether or not anything is persisted below.
	let sp10: Sp<Ledger10<D>, D> = default_storage::<D>().arena.alloc(ledger10).into_tracked();
	let onchain = crate::ephemeral::is_onchain(ext);
	if onchain {
		crate::tagged_root::persist_tagged(&default_storage::<D>().arena, block, &sp10);
		crate::ephemeral::flush_all::<D>();
	}
	log::debug!(
		target: LOG_TARGET,
		"[perf] migrate_state_v9_to_v10 persist+flush took {:?}",
		t_persist.elapsed()
	);

	// 4. Serialize the new v10 arena root for the pallet to store in `StateKey`.
	let mut bytes = Vec::new();
	tagged_serialize(&sp10.as_typed_key(), &mut bytes).map_err(|e| {
		log::error!(target: LOG_TARGET, "failed to serialize v10 state key: {e:?}");
		LedgerApiError::Serialization(SerializationError::TypedArenaKey)
	})?;
	if !onchain {
		// Off-chain: held in the ephemeral storage only; nothing touches the shared storage.
		crate::ephemeral::hold_offchain(ext, &bytes, sp10);
	}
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

	/// The table hardcodes tag literals. Rebuild every ID from the node's own crate types so a
	/// drifted `#[tag]` fails here instead of mis-dispatching the migration.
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
