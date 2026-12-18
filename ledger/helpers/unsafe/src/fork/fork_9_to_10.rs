// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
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

use std::collections::HashMap;

use tokio::sync::Mutex as MutexTokio;

use base_crypto::cost_model::CostDuration;
use ledger_storage_ledger_10::state_translation::TypedTranslationState;
use v9_to_v10_state_translation::StateTranslationTable;

type Db9 = crate::ledger_9::DefaultDB;
type Db10 = crate::ledger_10::DefaultDB;

use crate::ledger_9::{LedgerContext as LedgerContext9, SecretKeys as SecretKeys9};
use crate::ledger_10::{
	BlockContext as BlockContext10, DEFAULT_RESOLVER, DustWallet, HashOutput as HashOutput10,
	LedgerContext as LedgerContext10, LedgerState as LedgerState10, SecretKeys, ShieldedWallet,
	UnshieldedWallet, Wallet, WalletSeed, WalletState, default_storage,
};

pub fn old_to_new_sp<T1, T2>(
	mut t1: crate::ledger_9::Sp<T1, Db9>,
) -> Result<crate::ledger_10::Sp<T2, Db10>, std::io::Error>
where
	T1: crate::ledger_9::Storable<Db9> + crate::ledger_9::Tagged,
	T2: crate::ledger_10::Storable<Db10> + crate::ledger_10::Tagged,
{
	t1.persist();
	let old_root = t1.as_typed_key().key;
	// Both ArenaKey types are the same type (unified via midnight-storage-core patch).
	let new_arena_key: crate::ledger_10::ArenaKey = old_root;
	let new_root = crate::ledger_10::mn_ledger_storage::arena::TypedArenaKey::<
		T2,
		<Db9 as crate::ledger_10::DB>::Hasher,
	>::from(new_arena_key);
	default_storage::<Db10>().arena.get_lazy(&new_root)
}

/// Serialize with ledger-9 format, deserialize with ledger-10 format (tagged).
pub fn old_to_new_ser<
	T1: crate::ledger_9::Serializable + crate::ledger_9::Tagged,
	T2: crate::ledger_10::Deserializable + crate::ledger_10::Tagged,
>(
	t1: &T1,
) -> Result<T2, std::io::Error> {
	let t_bytes = crate::ledger_9::serialize(t1)?;
	crate::ledger_10::deserialize(&mut &t_bytes[..])
}

/// Serialize with ledger-9 format, deserialize with ledger-10 format (untagged).
pub fn old_to_new_ser_untagged<
	T1: crate::ledger_9::Serializable,
	T2: crate::ledger_10::Deserializable,
>(
	t1: &T1,
) -> Result<T2, std::io::Error> {
	let t_bytes = crate::ledger_9::serialize_untagged(t1)?;
	crate::ledger_10::deserialize_untagged(&mut &t_bytes[..])
}

/// Convert a ledger-9 BlockContext to a ledger-10 BlockContext.
///
pub fn block_context_9_to_10(ctx9: &crate::ledger_9::BlockContext) -> BlockContext10 {
	BlockContext10 {
		tblock: ctx9.tblock,
		tblock_err: ctx9.tblock_err,
		parent_block_hash: HashOutput10(ctx9.parent_block_hash.0),
		last_block_time: ctx9.last_block_time,
	}
}

pub fn fork_context_9_to_10(
	context9: LedgerContext9<Db9>,
) -> Result<LedgerContext10<Db10>, std::io::Error> {
	let ledger_state_9 = context9
		.ledger_state
		.lock()
		.map_err(|_| std::io::Error::other("failed to lock ledger state"))?;
	// Real v9->v10 state translation (NOT `old_to_new_sp`): the LedgerState tag
	// changed v18->v19 and storage 4 rebuilds part of it, so a bare arena-key reuse would
	// produce a v10 root the ledger-10 machinery can't read. Walk the v9 state
	// through the same `StateTranslationTable` the on-chain migration uses. Db9
	// == Db10 (both re-export `midnight_storage_core::DefaultDB`), so source and
	// target share one arena and a single-`D` `TypedTranslationState` applies.
	let ledger_state: crate::ledger_10::Sp<LedgerState10<Db9>, Db9> = {
		let mut tl = TypedTranslationState::<
			mn_ledger_9::structure::LedgerState<Db9>,
			mn_ledger_10::structure::LedgerState<Db10>,
			StateTranslationTable,
			Db9,
		>::start(ledger_state_9.clone())?;
		// Single-shot: a generous per-step budget drains the whole state in a
		// couple of iterations; the step cap is only a runaway backstop.
		// 1_000_000_000_000 pico-seconds == 1 second
		let budget = CostDuration::from_picoseconds(1_000_000_000_000);
		let mut steps = 0usize;
		loop {
			steps += 1;
			if steps > 100_000 {
				return Err(std::io::Error::other("v9->v10 state translation did not converge"));
			}
			tl = tl.run(budget)?;
			if let Some(mut result) = tl.result()? {
				// The result is lazy and its nodes are pinned only by `tl`; persist before `tl`
				// drops, or the in-memory arena evicts them (as the node's migration does).
				result.persist();
				break result;
			}
		}
	};

	let mut wallets = HashMap::new();
	for (k, v) in context9
		.wallets
		.lock()
		.map_err(|_| std::io::Error::other("failed to lock wallets"))?
		.iter()
	{
		let new_secret_keys: Result<Option<SecretKeys>, _> = v
			.shielded
			.secret_keys
			.as_ref()
			.map(|SecretKeys9 { coin_secret_key, encryption_secret_key }| {
				Ok::<_, std::io::Error>(SecretKeys {
					coin_secret_key: old_to_new_ser(coin_secret_key)?,
					encryption_secret_key: old_to_new_ser(encryption_secret_key)?,
				})
			})
			.transpose();
		let new_wallet = Wallet {
			root_seed: v.root_seed.as_ref().map(|s| {
				WalletSeed::try_from(s.as_bytes())
					.expect("wallet seed different length between versions")
			}),
			shielded: ShieldedWallet {
				state: (*old_to_new_sp::<_, WalletState<Db9>>(crate::ledger_9::Sp::new(
					v.shielded.state.clone(),
				))?)
				.clone(),
				coin_public_key: old_to_new_ser(&v.shielded.coin_public_key)?,
				enc_public_key: old_to_new_ser(&v.shielded.enc_public_key)?,
				secret_keys: new_secret_keys?,
			},
			unshielded: (*old_to_new_sp::<_, UnshieldedWallet>(crate::ledger_9::Sp::new(
				v.unshielded.clone(),
			))?)
			.clone(),
			dust: (*old_to_new_sp::<_, DustWallet<Db9>>(crate::ledger_9::Sp::new(v.dust.clone()))?)
				.clone(),
		};
		let new_key: WalletSeed = old_to_new_ser_untagged(&k)?;
		wallets.insert(new_key, new_wallet);
	}

	let latest_block_context = block_context_9_to_10(&context9.latest_block_context());

	Ok(LedgerContext10 {
		ledger_state: ledger_state.into(),
		latest_block_context: Some(latest_block_context).into(),
		wallets: wallets.into(),
		resolver: MutexTokio::new(&DEFAULT_RESOLVER),
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ledger_9::{UnshieldedSignatureScheme, WalletSeed as WalletSeed9};
	use midnight_node_ledger_helpers::ledger_10::Tagged;

	/// The fork keeps every wallet, under the same identities, and leaves the context on a
	/// ledger 10 state.
	#[test]
	fn wallets_and_state_cross_the_fork() {
		let seeds = [
			(WalletSeed9::Short([0x42; 16]), UnshieldedSignatureScheme::Schnorr),
			(WalletSeed9::Medium([0x43; 32]), UnshieldedSignatureScheme::Ecdsa),
		];
		let ctx9 = LedgerContext9::<Db9>::new_from_wallet_seeds_with_schemes("undeployed", &seeds);
		let before: Vec<_> = {
			let wallets = ctx9.wallets.lock().unwrap();
			seeds
				.iter()
				.map(|(seed, _)| {
					let wallet = &wallets[seed];
					(
						seed.as_bytes().to_vec(),
						wallet.unshielded.user_address.0.0,
						wallet.shielded.coin_public_key.0.0,
						crate::ledger_9::serialize_untagged(&wallet.dust.public_key).unwrap(),
					)
				})
				.collect()
		};

		let ctx10 = fork_context_9_to_10(ctx9).expect("fork 9 to 10");

		let state = ctx10.ledger_state.lock().unwrap();
		assert_eq!(state.network_id, "undeployed");
		assert!(LedgerState10::<Db10>::tag().contains("ledger-state[v19]"));
		let wallets = ctx10.wallets.lock().unwrap();
		assert_eq!(wallets.len(), seeds.len());
		for (seed, address, coin_public_key, dust_public_key) in before {
			let wallet = &wallets[&WalletSeed::try_from(seed.as_slice()).unwrap()];
			assert_eq!(wallet.unshielded.user_address.0.0, address);
			assert_eq!(wallet.shielded.coin_public_key.0.0, coin_public_key);
			assert_eq!(
				crate::ledger_10::serialize_untagged(&wallet.dust.public_key).unwrap(),
				dust_public_key
			);
		}
	}
}
