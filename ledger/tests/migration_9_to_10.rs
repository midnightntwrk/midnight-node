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

//! The ledger 9 -> 10 state migration host call, over the storage a ledger 9 node leaves behind.
//!
//! A separate binary because `set_default_storage` is process-global and set-once.

use ledger_storage_ledger_10::{arena::TypedArenaKey, db::ParityDb};
use midnight_node_ledger::{
	host_api::{ledger_9::ledger_9_bridge as host9, ledger_10::ledger_10_bridge as host10},
	ledger_9::storage::init_storage_paritydb_separate,
	ledger_10::api::ledger::Ledger as Ledger10,
	ledger_state_tag_version,
};
use midnight_primitives_ledger::LedgerOnchainExt;
use parity_scale_codec::Encode;
use sp_externalities::set_and_run_with_externalities;
use sp_state_machine::BasicExternalities;

/// Block-0 state of the undeployed network as node 2.1.0-rc.4 built it: `ledger-state[v18]`.
const V9_GENESIS: &[u8] =
	include_bytes!("../test-data/genesis_state_undeployed_node_2_1_0_rc_4.raw");

type Key10 = TypedArenaKey<Ledger10<ParityDb>, storage_sha2::Sha256>;

#[test]
fn migrates_a_ledger_9_state_key_once() {
	let dir = tempfile::tempdir().unwrap();
	let v9_key = init_storage_paritydb_separate(dir.path(), V9_GENESIS, 1024);
	assert_eq!(ledger_state_tag_version(&v9_key), Some(18));

	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	set_and_run_with_externalities(&mut ext, || {
		let v9_parameters = host9::get_ledger_parameters(&v9_key).unwrap();
		let v9_zswap_root = host9::get_zswap_state_root(&v9_key).encode();

		let (v10_key, cost) = host10::migrate_state_v9_to_v10(&v9_key).unwrap();
		assert_eq!(ledger_state_tag_version(&v10_key), Some(19));
		assert!(cost > 0, "a translation that ran reports its cost");
		midnight_serialize::tagged_deserialize::<Key10>(&mut &v10_key[..])
			.expect("the migrated key is a ledger 10 arena root");

		// Ledger parameters and the zswap tree are tag-stable, so they read back unchanged.
		assert_eq!(host10::get_ledger_parameters(&v10_key).unwrap(), v9_parameters);
		assert_eq!(host10::get_zswap_state_root(&v10_key).encode(), v9_zswap_root);
		// The ledger 9 root is still readable: blocks before the fork replay against it.
		assert_eq!(host9::get_ledger_parameters(&v9_key).unwrap(), v9_parameters);

		// Already-migrated state is left alone, at no cost.
		assert_eq!(host10::migrate_state_v9_to_v10(&v10_key).unwrap(), (v10_key.to_vec(), 0));

		// Neither a ledger 9 nor a ledger 10 root.
		assert!(host10::migrate_state_v9_to_v10(b"not-a-state-key").is_err());
	});
}

/// The toolkit's `StateKey` matches the node's on both sides of the 9 -> 10 fork, tag included.
#[test]
fn toolkit_fork_reproduces_the_state_key_on_both_sides_of_the_migration() {
	use midnight_ledger_unsafe_helpers::{fork::fork_9_to_10::fork_context_9_to_10, ledger_9};

	let dir = tempfile::tempdir().unwrap();
	let v9_key = init_storage_paritydb_separate(dir.path(), V9_GENESIS, 1024);

	let ctx9 = ledger_9::LedgerContext::<ledger_9::DefaultDB>::new("undeployed");
	ctx9.update_ledger_state_from_bytes(V9_GENESIS).unwrap();
	assert_eq!(ctx9.state_root().unwrap(), Some(v9_key.clone()));
	let ctx10 = fork_context_9_to_10(ctx9).unwrap();

	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	let (v10_key, _) =
		set_and_run_with_externalities(&mut ext, || host10::migrate_state_v9_to_v10(&v9_key))
			.unwrap();
	assert_eq!(ctx10.state_root().unwrap(), Some(v10_key));
}
