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

//! `drop_all_default_storage` must close a unified parity-db even after block execution cached a
//! verified transaction. Own binary: default storage and the validation caches are process-global.

use midnight_node_ledger::{
	drop_all_default_storage, host_api::ledger_10::ledger_10_bridge as host,
	init_ledger_storage_unified, ledger_10::BlockContext,
};
use midnight_node_res::{
	networks::{MidnightNetwork, UndeployedNetwork},
	undeployed::transactions::DEPLOY_TX,
};
use midnight_primitives_ledger::{
	LedgerOnchainExt, LedgerStorage, LedgerStorageExt, NUM_COLUMNS_POLKADOT,
};
use midnight_storage_core::db::paritydb::{NUM_COLUMNS as NUM_COLUMNS_LEDGER, OwnedDb};
use sp_state_machine::BasicExternalities;
use std::sync::Arc;

const RUNTIME_VERSION: u32 = 1;
const CACHE_SIZE: usize = 1024;

#[test]
fn drop_all_default_storage_closes_unified_db_after_block_validation() {
	// Transaction validation needs more than the test thread's default stack.
	std::thread::Builder::new()
		.stack_size(64 * 1024 * 1024)
		.spawn(check_drop_all_default_storage_closes_unified_db)
		.unwrap()
		.join()
		.unwrap();
}

fn check_drop_all_default_storage_closes_unified_db() {
	let dir = tempfile::tempdir().unwrap();
	// Same column layout as the node's unified database.
	let options =
		parity_db::Options::with_columns(dir.path(), NUM_COLUMNS_POLKADOT + NUM_COLUMNS_LEDGER);
	let db = Arc::new(parity_db::Db::open_or_create(&options).unwrap());
	let db_alive = Arc::downgrade(&db);

	let genesis = init_ledger_storage_unified::<_, NUM_COLUMNS_POLKADOT>(
		OwnedDb(db.clone()),
		UndeployedNetwork.genesis_state(),
		CACHE_SIZE,
	);
	let (tx, ctx) = midnight_ledger_unsafe_helpers::ledger_10::extract_tx_with_context(DEPLOY_TX);
	let ctx: BlockContext = ctx.into();

	// Block execution validates against the shared storage and caches the verified transaction.
	let mut onchain = BasicExternalities::default();
	onchain.register_extension(LedgerStorageExt::new(LedgerStorage::new_existing(db, CACHE_SIZE)));
	onchain.register_extension(LedgerOnchainExt::default());
	sp_externalities::set_and_run_with_externalities(&mut onchain, || {
		host::validate_guaranteed_execution(&genesis, &tx, ctx, RUNTIME_VERSION).unwrap();
	});
	drop(onchain);

	drop_all_default_storage();

	assert!(db_alive.upgrade().is_none(), "parity-db still referenced after shutdown");
	parity_db::Db::open(&options).expect("parity-db lock still held after shutdown");
}
