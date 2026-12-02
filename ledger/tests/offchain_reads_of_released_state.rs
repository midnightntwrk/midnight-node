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

//! Off-chain runtime calls at a block read its ledger state only while it is retained on disk
//! as that block's state, so a read of a released state fails the same way whether or not the
//! shared caches still hold it; states the call produced itself stay readable.
//!
//! A separate binary: the default storage is process-global.

use ledger_storage_ledger_8::db::{ParityDb, paritydb::OwnedDb};
use midnight_node_ledger::{
	gc, host_api::ledger_10::ledger_10_bridge as host, ledger_10::BlockContext,
	ledger_10::types::LedgerApiError, tagged_root::system_number_key,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerEphemeralExt, LedgerOnchainExt, LedgerStorageExt};
use sp_state_machine::BasicExternalities;

/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;

fn ctx(tag: u8, t: u64) -> BlockContext {
	BlockContext {
		tblock: t,
		tblock_err: 30,
		parent_block_hash: vec![tag; 32],
		last_block_time: t - 6,
	}
}

/// An off-chain runtime call at block `at`, as the node's extensions factory sets it up; `None`
/// is a call without a registered block.
fn offchain(at: Option<u32>) -> BasicExternalities {
	let mut ext = BasicExternalities::default();
	ext.register_extension(at.map_or_else(LedgerEphemeralExt::default, LedgerEphemeralExt::at));
	ext
}

fn read(ext: &mut BasicExternalities, key: &[u8]) -> Result<Vec<u8>, LedgerApiError> {
	ext.execute_with(|| host::get_ledger_parameters(key))
}

#[test]
fn offchain_reads_accept_only_the_retained_state_of_their_block() {
	let dir = tempfile::tempdir().expect("tempdir");
	let k0 = midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);

	// Blocks 1 and 2, imported.
	let mut onchain = BasicExternalities::default();
	onchain.register_extension(LedgerOnchainExt::default());
	let mut import = |key: &[u8], number: u8| -> Vec<u8> {
		onchain.insert(system_number_key(), u32::from(number).to_le_bytes().to_vec());
		let key = key.to_vec();
		let out = onchain.execute_with(|| {
			host::apply_post_block_update(&key, ctx(number, 1_000_000 + 6 * u64::from(number)))
				.unwrap()
		});
		onchain.execute_with(host::flush_storage);
		out
	};
	let k1 = import(&k0, 1);
	let k2 = import(&k1, 2);

	// Genesis and block 1 are read at their own blocks.
	assert!(read(&mut offchain(Some(0)), &k0).is_ok(), "genesis at block 0");
	assert!(read(&mut offchain(Some(1)), &k1).is_ok(), "block 1 at block 1");
	// Another block's state is refused, though it is on disk.
	assert_eq!(read(&mut offchain(Some(2)), &k1), Err(LedgerApiError::NoLedgerState));

	// A state the call produced and holds is readable, though it is retained nowhere.
	let mut call = offchain(Some(1));
	let k1_next = call.execute_with(|| host::post_block_update(&k1, ctx(9, 1_000_100)).unwrap());
	assert_ne!(k1_next, k2, "setup: a state of its own");
	assert!(read(&mut call, &k1_next).is_ok(), "a state the call holds");

	// Release block 1 as the worker does and flush: its nodes are still on disk and in the
	// caches, but an off-chain read at block 1 is refused now.
	let roots = gc::scan::<Db>().0.wrappers;
	let w = roots.iter().find(|r| r.block == 1).expect("wrapper of block 1");
	assert_eq!(gc::release_to_zero::<Db>(&[(w.wrapper.clone(), w.count)]).0, 1);
	midnight_node_ledger::latest::storage::flush_default_storage_for_test();
	assert!(midnight_node_ledger::has_ledger_state(&k1), "setup: block 1 is not swept yet");
	assert_eq!(read(&mut offchain(Some(1)), &k1), Err(LedgerApiError::NoLedgerState));
	// Without a registered block the read is not checked.
	assert!(read(&mut offchain(None), &k1).is_ok(), "unchecked without a block");
	// Block 2 is untouched.
	assert!(read(&mut offchain(Some(2)), &k2).is_ok(), "block 2 at block 2");
}
