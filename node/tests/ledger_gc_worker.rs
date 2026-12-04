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

//! The ledger GC worker's reclaim slice on the node's real database: the parity-db opened
//! as the node opens it and the ledger states produced by the host functions.
//!
//! One test, in order: release past the window, a second reclaim before the flush, the sweep,
//! a restart with a wider and then a narrower window, and a stop before a release is flushed.
//!
//! A separate binary: the default storage is process-global.

mod common;

use common::{blocks, close, flush, open, readable, refused};
use midnight_node::ledger_gc::{SharedMetrics, reclaim_slice};
use midnight_node_ledger::gc::{self, Db};
use std::{
	sync::{Arc, Mutex},
	time::{Duration, Instant},
};

fn wrapper_of(number: u32) -> bool {
	gc::scan::<Db>().0.wrappers.iter().any(|w| w.block == number)
}

#[test]
fn reclaim_sweep_and_restarts_on_the_node_database() {
	let base = tempfile::tempdir().expect("tempdir");
	let metrics: SharedMetrics = Arc::new(Mutex::new(None));

	let node = open(base.path());
	assert!(node.storage_format_current, "a new database has the current storage format");

	let tips = blocks(&node.genesis, 8);
	let tip = |n: u32| tips[n as usize - 1].clone();
	for n in 1..=8 {
		assert!(readable(&tip(n), n), "block {n} before any release");
	}

	// Finalized 8, window 3: blocks 1..=4 are released (n + 3 < 8).
	assert_eq!(reclaim_slice(8, &metrics, 3), 4);
	assert!(!wrapper_of(4) && wrapper_of(5));

	// Before the flush, a second reclaim sees the staged releases: nothing is released twice
	// (an over-release would panic at the flush).
	assert_eq!(reclaim_slice(8, &metrics, 3), 0);
	flush();

	for n in 1..=4 {
		assert!(refused(&tip(n), n), "block {n} is released");
	}
	for n in 5..=8 {
		assert!(readable(&tip(n), n), "block {n} is inside the window");
	}

	// Sweep until the released states are gone; the window and genesis stay whole.
	let deadline = Instant::now() + Duration::from_secs(300);
	while (1..=4).any(|n| midnight_node_ledger::has_ledger_state(&tip(n))) {
		assert!(Instant::now() < deadline, "the sweep made no progress");
		flush();
		gc::try_collect_garbage::<Db>(Duration::from_millis(200));
	}
	for n in 5..=8 {
		assert!(readable(&tip(n), n), "block {n} survives the sweep");
	}
	assert!(readable(&node.genesis, 0), "genesis is never released");
	close(node);

	// Restart with a wider window (6) at finalized 10: blocks 1..=4 stay released although the
	// new window would keep 4..=9.
	let node = open(base.path());
	assert_eq!(reclaim_slice(10, &metrics, 6), 0, "nothing below 4 is left");
	assert!(refused(&tip(4), 4), "a released block stays refused under a wider window");
	assert!(!midnight_node_ledger::has_ledger_state(&tip(4)), "the sweep's deletions are durable");
	for n in 5..=8 {
		assert!(readable(&tip(n), n), "block {n} after the restart");
	}

	// Narrower window (1) at finalized 10: blocks 5..=8 go (n + 1 < 10). Stopped before the
	// flush, the release is lost and the states stay readable.
	assert_eq!(reclaim_slice(10, &metrics, 1), 4);
	close(node);
	let node = open(base.path());
	for n in 5..=8 {
		assert!(readable(&tip(n), n), "block {n} after an unflushed release");
	}
	assert_eq!(reclaim_slice(10, &metrics, 1), 4, "released again");
	flush();
	for n in 5..=8 {
		assert!(refused(&tip(n), n), "block {n} after narrowing the window");
	}
	assert!(readable(&node.genesis, 0));
	close(node);

	// Still refused after another restart.
	let node = open(base.path());
	for n in 1..=8 {
		assert!(refused(&tip(n), n), "block {n} after the last restart");
	}
	assert!(readable(&node.genesis, 0));
	close(node);
}
