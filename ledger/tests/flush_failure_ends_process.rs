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

//! A failed ledger flush ends the process, even inside a host function, where the executor
//! unwinds panics.
//!
//! storage-core empties the write cache before it commits, so a flush that panics and is caught
//! leaves an arena that takes for stored what never reached the disk. Each test runs itself again
//! as a child process with Substrate's panic hook installed, stages an over-release so the flush
//! panics, and expects the child to exit with the hook's status 1 instead of returning.

use ledger_storage_ledger_8::{
	arena::ArenaHash,
	db::{ParityDb, paritydb::OwnedDb},
	storage::default_storage,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::LedgerStorageExt;
use std::{
	panic::{AssertUnwindSafe, catch_unwind},
	process::Command,
};

type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;

const CHILD_ENV: &str = "MIDNIGHT_LEDGER_FLUSH_FAILURE_CHILD";
/// Exit status of a child whose flush returned or whose panic was caught.
const SURVIVED: i32 = 42;

/// In the child: stage an over-release, run `flush` the way the executor runs a host function
/// (`force_unwind` + `catch_unwind`) and exit with [`SURVIVED`] if that returns at all.
fn child(flush: fn()) {
	let dir = tempfile::tempdir().expect("tempdir");
	midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		64,
	);
	sp_panic_handler::set("test", "test");
	let mut bogus = ArenaHash::<storage_sha2::Sha256>::default();
	bogus.0.copy_from_slice(&[0x5a; 32]);
	default_storage::<Db>().with_backend(|b| b.unpersist(&bogus));

	let _unwind = sp_panic_handler::AbortGuard::force_unwind();
	let _ = catch_unwind(AssertUnwindSafe(flush));
	std::process::exit(SURVIVED);
}

fn run(test: &str, flush: fn()) {
	if std::env::var_os(CHILD_ENV).is_some() {
		child(flush);
	}
	let status = Command::new(std::env::current_exe().expect("test binary"))
		.args(["--exact", test, "--nocapture", "--test-threads=1"])
		.env(CHILD_ENV, "1")
		.status()
		.expect("spawn child");
	assert_eq!(status.code(), Some(1), "a failed flush must end the process: {status:?}");
}

#[test]
fn failed_flush_all_ends_the_process() {
	run("failed_flush_all_ends_the_process", midnight_node_ledger::ephemeral::flush_all::<Db>);
}

#[test]
fn failed_flush_if_dirty_ends_the_process() {
	run(
		"failed_flush_if_dirty_ends_the_process",
		midnight_node_ledger::ephemeral::flush_if_dirty::<Db>,
	);
}

#[test]
fn failed_flush_holding_ends_the_process() {
	run("failed_flush_holding_ends_the_process", || {
		midnight_node_ledger::ephemeral::flush_holding::<Db, _>(())
	});
}
