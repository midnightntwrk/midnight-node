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

//! A ledger state missing from storage fails block execution with a panic, never with an error
//! the runtime would act on (record a failed transaction, abandon a migration): the block's
//! result must not depend on what one node's storage lost. Off-chain the read is an error.
//!
//! A separate binary: the default storage is process-global.

use midnight_node_ledger::{
	host_api::ledger_10::ledger_10_bridge as host, ledger_10::BlockContext,
	ledger_10::types::LedgerApiError, tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::LedgerOnchainExt;
use sp_state_machine::BasicExternalities;
use std::panic::{AssertUnwindSafe, catch_unwind};

fn open(dir: &std::path::Path) -> Vec<u8> {
	midnight_node_ledger::init_ledger_storage_standalone(
		dir,
		UndeployedNetwork.genesis_state(),
		100_000,
	)
}

fn onchain() -> BasicExternalities {
	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	ext.insert(system_number_key(), 1u32.to_le_bytes().to_vec());
	ext
}

#[test]
fn a_missing_state_panics_onchain_and_is_an_error_offchain() {
	// Block 1's state, on another node's database.
	let other = tempfile::tempdir().expect("tempdir");
	let genesis = open(other.path());
	let ctx = BlockContext {
		tblock: 1_000_006,
		tblock_err: 30,
		parent_block_hash: vec![1; 32],
		last_block_time: 1_000_000,
	};
	let mut ext = onchain();
	let k1 = ext.execute_with(|| host::apply_post_block_update(&genesis, ctx).unwrap());
	ext.execute_with(host::flush_storage);
	drop(ext);
	midnight_node_ledger::drop_all_default_storage();

	// This node never had it.
	let dir = tempfile::tempdir().expect("tempdir");
	open(dir.path());
	assert!(!midnight_node_ledger::has_ledger_state(&k1), "setup: the state is not here");

	let onchain_read = catch_unwind(AssertUnwindSafe(|| {
		onchain().execute_with(|| host::get_ledger_parameters(&k1))
	}));
	assert!(onchain_read.is_err(), "block execution panics: {onchain_read:?}");

	let offchain_read =
		BasicExternalities::default().execute_with(|| host::get_ledger_parameters(&k1));
	assert_eq!(offchain_read, Err(LedgerApiError::NoLedgerState));
}
