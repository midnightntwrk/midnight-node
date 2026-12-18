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

//! The toolkit's ledger 8 -> 9 fork against the node's ledger 8 -> 9 state migration.

use midnight_ledger_unsafe_helpers::{fork::fork_8_to_9::fork_context_8_to_9, ledger_8};
use midnight_node_ledger::{
	host_api::ledger_9::ledger_9_bridge as host9,
	ledger_8::storage::init_storage_paritydb_separate, ledger_state_tag_version,
};
use midnight_primitives_ledger::LedgerOnchainExt;
use sp_externalities::set_and_run_with_externalities;
use sp_state_machine::BasicExternalities;

const V8_GENESIS: &[u8] = include_bytes!("../test-data/genesis_state_undeployed_node_0_22_0.raw");

/// The toolkit's `StateKey` matches the node's on both sides of the 8 -> 9 fork, tag included.
#[test]
fn toolkit_fork_reproduces_the_state_key_on_both_sides_of_the_migration() {
	let dir = tempfile::tempdir().unwrap();
	let v8_key = init_storage_paritydb_separate(dir.path(), V8_GENESIS, 1024);
	assert_eq!(ledger_state_tag_version(&v8_key), Some(13));

	let ctx8 = ledger_8::LedgerContext::<ledger_8::DefaultDB>::new("undeployed");
	ctx8.update_ledger_state_from_bytes(V8_GENESIS).unwrap();
	assert_eq!(ctx8.state_root().unwrap(), Some(v8_key.clone()));
	let ctx9 = fork_context_8_to_9(ctx8).unwrap();

	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	let (v9_key, _) =
		set_and_run_with_externalities(&mut ext, || host9::migrate_state_v8_to_v9(&v8_key))
			.unwrap();
	assert_eq!(ledger_state_tag_version(&v9_key), Some(18));
	assert_eq!(ctx9.state_root().unwrap(), Some(v9_key));
}
