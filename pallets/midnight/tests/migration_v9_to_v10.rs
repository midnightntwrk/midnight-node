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

// In `tests/` rather than `src/tests.rs` so it gets its own test binary, isolating the
// global ledger storage backend from other pallet tests.

use frame_support::traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion};
use midnight_node_ledger::{
	ledger_9::storage::init_storage_paritydb_separate, ledger_state_tag_version,
	types::active_ledger_bridge as LedgerApi,
};
use pallet_midnight::{
	StateKey,
	migrations::v3::MigrateV2ToV3,
	mock::{self, Midnight, Test},
};

/// Block-0 state of the undeployed network as node 2.1.0-rc.4 built it: `ledger-state[v18]`.
const V9_GENESIS: &[u8] =
	include_bytes!("../../../ledger/test-data/genesis_state_undeployed_node_2_1_0_rc_4.raw");

/// A chain on a ledger-9 runtime (storage version 2, v18 `StateKey`) upgrades to this one.
#[test]
fn runtime_upgrade_translates_the_ledger_state_once() {
	let dir = tempfile::tempdir().unwrap();
	mock::new_test_ext().execute_with(|| {
		let v9_key = init_storage_paritydb_separate(dir.path(), V9_GENESIS, 1024 * 1024);
		Midnight::initialize_state("undeployed", &v9_key);
		StorageVersion::new(2).put::<Midnight>();
		assert_eq!(ledger_state_tag_version(&StateKey::<Test>::get()), Some(18));

		let weight = MigrateV2ToV3::<Test>::on_runtime_upgrade();

		let v10_key = StateKey::<Test>::get();
		assert_eq!(ledger_state_tag_version(&v10_key), Some(19));
		assert_eq!(Midnight::on_chain_storage_version(), StorageVersion::new(3));
		assert!(weight.ref_time() > 0, "the translation's cost is charged as weight");
		// The runtime's own ledger bridge reads the migrated state.
		LedgerApi::get_ledger_parameters(&v10_key).expect("ledger 10 reads the migrated state");

		// At storage version 3 the migration is spent.
		MigrateV2ToV3::<Test>::on_runtime_upgrade();
		assert_eq!(StateKey::<Test>::get(), v10_key);
	});
}
