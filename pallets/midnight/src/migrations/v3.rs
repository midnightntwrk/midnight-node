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

//! Storage migration from v2 to v3: ledger-v9 -> ledger-v10 state translation.
//!
//! This is the on-chain half of the ledger 9 -> 10 hardfork. The pallet stores
//! only the ledger state's arena root in [`crate::StateKey`]; the `LedgerState`
//! itself lives in the ledger arena (parity-db). This migration hands the v9
//! root to the `migrate_state_v9_to_v10` host function, which translates the
//! state into the v10 shape, persists it, and returns the new v10 root — which
//! is written back into `StateKey`.
//!
//! It is a single-block migration: the host call translates the whole state in
//! one shot. [`VersionedMigration`] runs it at most once, when a runtime at
//! pallet-midnight storage version 2 upgrades to this runtime (storage version
//! 3). A chain whose genesis is already ledger-10 starts at storage version 3
//! and never runs it.
//!
//! Storage version 2 does not prove the *ledger* state is still v9, so the host
//! function checks the root itself and leaves a v10 one unchanged; the only
//! effect on that path is the storage-version bump.

#[cfg(feature = "try-runtime")]
extern crate alloc;

use crate::{Pallet, StateKey, pallet::Config};
use frame_support::{
	migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};
use midnight_node_ledger::types::active_ledger_bridge as LedgerApi;

#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;

/// [`UncheckedOnRuntimeUpgrade`] implementation wrapped by [`MigrateV2ToV3`].
pub struct InnerMigrateV2ToV3<T: Config>(core::marker::PhantomData<T>);

impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV2ToV3<T> {
	fn on_runtime_upgrade() -> Weight {
		let state_key = StateKey::<T>::get();

		// A failure here is unrecoverable: the chain would be left pointing at a v9 state
		// a ledger-10 runtime cannot read, so the upgrade is aborted.
		let (new_state_key, consumed_cost_ps) = LedgerApi::migrate_state_v9_to_v10(&state_key)
			.expect("FATAL: ledger v9->v10 state migration failed");

		StateKey::<T>::put(new_state_key);
		log::info!(
			target: "midnight::migration",
			"ledger v9->v10 state migration complete; StateKey re-pointed to v10 root ({consumed_cost_ps}ps synthetic cost)"
		);

		// The translation runs natively in the host call, so the pallet-side read/write is
		// negligible next to it; report the ledger's own synthetic cost as `ref_time`, the
		// same 1:1 mapping `get_tx_weight` uses for transactions. That cost model already
		// prices the arena reads/writes, so no `DbWeight` is added on top. `proof_size` is
		// 0: this chain doesn't build a PoV. Capped at the block's max weight, which a
		// large enough state would exceed.
		Weight::from_parts(consumed_cost_ps, 0).min(T::BlockWeights::get().max_block)
	}

	#[cfg(feature = "try-runtime")]
	fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
		frame_support::ensure!(
			!StateKey::<T>::get().is_empty(),
			"ledger StateKey must be populated before v9->v10 migration"
		);
		Ok(Vec::new())
	}

	#[cfg(feature = "try-runtime")]
	fn post_upgrade(_state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		frame_support::ensure!(
			!StateKey::<T>::get().is_empty(),
			"ledger StateKey must remain populated after v9->v10 migration"
		);
		Ok(())
	}
}

/// Translates the ledger state from v9 to v10 and bumps pallet-midnight storage
/// version 2 -> 3. Wired into the runtime's `SingleBlockMigrations`.
pub type MigrateV2ToV3<T> = VersionedMigration<
	2,
	3,
	InnerMigrateV2ToV3<T>,
	Pallet<T>,
	<T as frame_system::Config>::DbWeight,
>;
