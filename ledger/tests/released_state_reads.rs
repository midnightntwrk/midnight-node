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

//! Node-side reads racing the release and sweep of their state.
//!
//! A reader thread serializes block 1's state in a loop while the main thread releases its
//! wrapper as the worker does, flushes, and sweeps until the state is gone. Every read must
//! return the whole state, byte-identical, or an error: a read that starts after the flush is
//! refused; one that was running when its state was swept ends in a panic the guard turns
//! into an error.
//!
//! The node's panic hook is installed (`sp_panic_handler::set`), so a panic escaping the guard
//! ends this binary.
//!
//! A separate binary because `set_default_storage` and the panic hook are process-global.

use ledger_storage_ledger_8::{
	db::{ParityDb, paritydb::OwnedDb},
	storage::default_storage,
};
use midnight_node_ledger::{
	gc, host_api::ledger_10::ledger_10_bridge as host, ledger_10::BlockContext,
};
use midnight_node_res::networks::{MidnightNetwork, UndeployedNetwork};
use midnight_primitives_ledger::{LedgerOnchainExt, LedgerStorageExt};

/// The parity-db instantiation `init_ledger_storage_standalone` sets up.
type Db = ParityDb<storage_sha2::Sha256, OwnedDb, { LedgerStorageExt::COLUMN_OFFSET }>;
use sp_state_machine::BasicExternalities;
use std::{
	sync::atomic::{AtomicBool, Ordering},
	time::{Duration, Instant},
};

/// Panics caught by the guard are returned with this prefix (`read_guard::guard_arena_read`).
const CAUGHT: &str = "ledger arena read panicked";
const REFUSED: &str = "released by --ledger-state-pruning";
const DEADLINE: Duration = Duration::from_secs(300);

fn flush() {
	midnight_node_ledger::latest::storage::flush_default_storage_for_test();
}

#[derive(Debug, Default)]
struct Reads {
	whole: u32,
	refused: u32,
	missing: u32,
	caught: Vec<String>,
	wrong: u32,
}

#[test]
fn reads_racing_a_release_return_the_whole_state_or_an_error() {
	sp_panic_handler::set("test", "test");

	let dir = tempfile::tempdir().expect("tempdir");
	let k0 = midnight_node_ledger::init_ledger_storage_standalone(
		dir.path(),
		UndeployedNetwork.genesis_state(),
		100_000,
	);

	// Unrooted filler so one sweep cycle takes many slices.
	let arena = default_storage::<Db>().arena.clone();
	let filler: Vec<_> = (0..30_000u32)
		.map(|i| {
			let mut bytes = [0u8; 1024];
			bytes[..4].copy_from_slice(&i.to_le_bytes());
			let mut sp = arena.alloc(bytes);
			sp.persist();
			sp.hash()
		})
		.collect();
	flush();
	default_storage::<Db>().with_backend(|b| filler.iter().for_each(|h| b.unpersist(h)));
	flush();

	let mut ext = BasicExternalities::default();
	ext.register_extension(LedgerOnchainExt::default());
	let mut step = |key: &[u8], tag: u8, t: u64| -> Vec<u8> {
		let ctx = BlockContext {
			tblock: t,
			tblock_err: 30,
			parent_block_hash: vec![tag; 32],
			last_block_time: t - 6,
		};
		let key = key.to_vec();
		// The block's number, from which its tip's wrapper is tagged.
		ext.insert(
			midnight_node_ledger::tagged_root::system_number_key(),
			u32::from(tag).to_le_bytes().to_vec(),
		);
		let out = ext.execute_with(|| host::apply_post_block_update(&key, ctx).unwrap());
		ext.execute_with(host::flush_storage);
		out
	};
	let k1 = step(&k0, 1, 1_000_000);
	let k2 = step(&k1, 2, 1_000_006);
	let expected = midnight_node_ledger::serialize_ledger_snapshot(&k1, 1).unwrap();
	assert!(midnight_node_ledger::ledger_stats(&k1, 1).is_ok());

	let stop = AtomicBool::new(false);
	let reads = std::thread::scope(|s| {
		let reader = s.spawn(|| {
			let mut reads = Reads::default();
			while !stop.load(Ordering::SeqCst) {
				match midnight_node_ledger::serialize_ledger_snapshot(&k1, 1) {
					Ok(blob) if blob == expected => reads.whole += 1,
					Ok(_) => reads.wrong += 1,
					Err(e) if e.contains(REFUSED) => reads.refused += 1,
					Err(e) if e.starts_with(CAUGHT) => reads.caught.push(e),
					Err(_) => reads.missing += 1,
				}
			}
			reads
		});

		// Let the reader run on the live state first.
		std::thread::sleep(Duration::from_millis(200));

		let roots = gc::scan::<Db>().0.wrappers;
		let w = roots.iter().find(|r| r.block == 1).expect("wrapper of block 1");
		assert_eq!(gc::release_to_zero::<Db>(&[(w.wrapper.clone(), w.count)]).0, 1);
		flush();
		assert!(!midnight_node_ledger::ledger_state_available(&k1, 1));
		assert!(midnight_node_ledger::ledger_stats(&k1, 1).is_err_and(|e| e.contains(REFUSED)));

		// Sweep in small slices until block 1's state is gone.
		let started = Instant::now();
		let mut budget = Duration::from_micros(50);
		let mut culled_recent = 0usize;
		let mut i = 0u32;
		while midnight_node_ledger::has_ledger_state(&k1) {
			assert!(started.elapsed() < DEADLINE, "the sweep made no progress");
			flush();
			let culled = gc::try_collect_garbage::<Db>(budget).0.unwrap_or(0);
			culled_recent += culled;
			// A budget below the collector's estimate for one sweep batch stalls the sweep.
			if i % 50 == 49 {
				if culled_recent == 0 {
					budget *= 2;
				}
				culled_recent = 0;
			}
			i += 1;
		}
		stop.store(true, Ordering::SeqCst);
		reader.join().expect("reader thread")
	});
	assert_eq!(reads.wrong, 0, "a read returned a different snapshot");
	assert_eq!(reads.missing, 0, "a read failed with an unexpected error: {reads:?}");
	assert!(reads.whole > 0, "the reader never read the live state");
	assert!(reads.refused > 0, "the reader never saw the release");

	// The live tip is untouched.
	assert!(midnight_node_ledger::ledger_stats(&k2, 2).is_ok());
	assert!(midnight_node_ledger::ledger_state_available(&k2, 2));
	assert!(!midnight_node_ledger::ledger_state_available(&k1, 1));
}
