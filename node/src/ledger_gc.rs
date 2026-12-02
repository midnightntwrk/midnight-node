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

//! Ledger GC worker: releases the tagged-root wrappers of ledger states far enough behind
//! finality and sweeps the arena incrementally.
//!
//! Release rule: block `n` is released once `n + window < finalized`, read off the wrapper
//! with no chain lookup; genesis and unknown blocks are kept. Import and authoring only
//! execute at or above finality, so the window is a margin for readers, not for consensus.
//!
//! On each finality notification: scan, then release with the scan's counts, never retried
//! (over-release panics at flush). The scan nets releases staged since the last flush, so a
//! second slice before it releases nothing twice.
//!
//! After block imports: sweep slices paced to [`SWEEP_MAX_DUTY_PCT`] % of wall time, so the
//! sweep keeps up during a resync; refused while the write cache is dirty. A wrapper flushed
//! mid-sweep survives it: storage-core rescans roots on every flush that changes a root count
//! (`gc::tests::wrapper_flushed_mid_sweep_survives_without_pins`).
//!
//! On-chain code reads the state under `pallet_midnight::StateKey`, which the newest block's
//! wrapper holds. A state read across blocks by a migration must be reachable from `StateKey`, or
//! have been under it within the window: the cNIGHT dust replay of the ledger 8 to 9 hardfork
//! (`pallet_cnight_observation::PreForkStateKey`) read the hardfork block's state for 48 blocks on
//! mainnet, inside [`MIN_LEDGER_WINDOW`].
//!
//! A panicking release slice is logged and counted, not fatal; a panicking sweep ends the
//! process, as a failed block flush does ([`run_slice`]).

use std::{
	sync::{Arc, Mutex},
	time::{Duration, Instant},
};

use futures::{FutureExt, StreamExt};
use log::{debug, error, info, warn};
use midnight_node_ledger::{
	gc::{self, Db, TaggedRootInfo},
	tagged_root::UNKNOWN_BLOCK,
};
use midnight_primitives_ledger::{LedgerMetrics, LedgerMetricsExt};
use midnight_storage_core::{arena::ArenaHash, db::DB};
use sc_client_api::BlockchainEvents;
use sc_client_db::PruningMode;
use sc_service::SpawnTaskHandle;
use sp_blockchain::HeaderBackend;
use sp_runtime::SaturatedConversion;

use crate::service::FullClient;

const LOG_TARGET: &str = "midnight::ledger_gc";

/// Default `--ledger-state-pruning` (about 6.8 h at 6 s blocks).
pub const DEFAULT_LEDGER_WINDOW: u32 = 4096;
/// Smallest accepted `--ledger-state-pruning`: Substrate's default state window, so every block
/// whose state Substrate keeps by default has its ledger state too.
pub const MIN_LEDGER_WINDOW: u32 = 256;
/// Wrappers released per slice at most, oldest first, so a backlog does not hold the arena in
/// one go.
const MAX_RELEASES_PER_SLICE: usize = 1000;
/// Arena sweep budget per slice (25 ms and 100 ms fell behind on perfnet).
const SWEEP_SLICE: Duration = Duration::from_millis(200);
/// Maximum share of wall time (percent) the sweep may hold the arena mutex.
const SWEEP_MAX_DUTY_PCT: u32 = 20;
/// Hold-time warning threshold for the scan and release holds.
const HOLD_WARN: Duration = Duration::from_millis(50);

type Hash = ArenaHash<<Db as DB>::Hasher>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcConfig {
	/// `false` = `--disable-ledger-gc`.
	pub enabled: bool,
	/// `--ledger-state-pruning`.
	pub window: u32,
	/// Whether the database has the current storage format; the worker runs only on it.
	pub storage_format_current: bool,
	/// The `--state-pruning` window (`u32::MAX` for an archive database, whether `--state-pruning`
	/// says so or the database was created as one); only used to warn when it exceeds `window`.
	pub state_window: Option<u32>,
}

impl GcConfig {
	pub fn new(
		enabled: bool,
		window: u32,
		storage_format_current: bool,
		state_pruning: &Option<PruningMode>,
		archive_database: bool,
	) -> Self {
		let state_window = match state_pruning {
			// An archive database stays one when reopened without `--state-pruning`.
			_ if archive_database => Some(u32::MAX),
			Some(PruningMode::Constrained(c)) => c.max_blocks,
			Some(PruningMode::ArchiveAll | PruningMode::ArchiveCanonical) => Some(u32::MAX),
			None => None,
		};
		Self { enabled, window, storage_format_current, state_window }
	}
}

/// Sweep rate limit: after a slice that started at `s` and took `t`, the next may start at
/// `s + t * 100 / SWEEP_MAX_DUTY_PCT`. A refused sweep is not recorded: it held the mutex for
/// one length check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SweepPacer {
	next_allowed: Option<Instant>,
}

impl SweepPacer {
	pub fn ready(&self, now: Instant) -> bool {
		self.next_allowed.is_none_or(|t| now >= t)
	}

	pub fn record(&mut self, started: Instant, took: Duration) {
		let period = took.saturating_mul(100) / SWEEP_MAX_DUTY_PCT;
		self.next_allowed = Some(started + period);
	}
}

/// The wrappers to release (block `n` iff `n + window < finalized`), with the scan's counts, at
/// most `limit` and oldest first. Genesis and unknown blocks are kept.
pub fn dead(
	finalized: u32,
	window: u32,
	roots: &[TaggedRootInfo],
	limit: usize,
) -> Vec<(Hash, u32)> {
	let mut due: Vec<&TaggedRootInfo> = roots
		.iter()
		.filter(|root| root.count > 0 && root.block != 0 && root.block != UNKNOWN_BLOCK)
		// u64 so nothing overflows.
		.filter(|root| u64::from(root.block) + u64::from(window) < u64::from(finalized))
		.collect();
	due.sort_by_key(|root| root.block);
	due.truncate(limit);
	due.into_iter().map(|root| (root.wrapper.clone(), root.count)).collect()
}

pub type SharedMetrics = Arc<Mutex<Option<LedgerMetrics>>>;

fn with_metrics(metrics: &SharedMetrics, f: impl FnOnce(&mut LedgerMetricsExt)) {
	f(&mut LedgerMetricsExt::new(metrics.clone()));
}

/// One reclaim slice at finalized block `finalized`. Returns how many wrappers it released.
pub fn reclaim_slice(finalized: u32, metrics: &SharedMetrics, window: u32) -> usize {
	let (scan, hold) = gc::scan::<Db>();
	if hold > HOLD_WARN {
		warn!(target: LOG_TARGET, "⏱️  Ledger root scan held the arena for {hold:?}");
	}
	with_metrics(metrics, |m| m.set_gc_roots(scan.wrappers.len() as u64, scan.untagged as u64));

	let release = dead(finalized, window, &scan.wrappers, MAX_RELEASES_PER_SLICE);
	if release.is_empty() {
		return 0;
	}
	let (released, hold) = gc::release_to_zero::<Db>(&release);
	if hold > HOLD_WARN {
		warn!(target: LOG_TARGET, "⏱️  Ledger release held the arena for {hold:?}");
	}
	with_metrics(metrics, |m| m.inc_gc_released(released as u64));
	debug!(target: LOG_TARGET, "🧹 Released {released} ledger state(s) more than {window} blocks behind finality");
	released
}

/// One sweep slice. Returns whether it ran, for the pacer.
fn sweep_slice(metrics: &SharedMetrics) -> bool {
	match gc::try_collect_garbage::<Db>(SWEEP_SLICE) {
		(Some(culled), hold) => {
			if hold > SWEEP_SLICE * 2 {
				warn!(target: LOG_TARGET, "⏱️  Arena gc held the arena for {hold:?}");
			}
			with_metrics(metrics, |m| m.inc_gc_culled(culled as u64));
			debug!(target: LOG_TARGET, "🗑️  Arena gc culled {culled} node(s) in {hold:?}");
			true
		},
		(None, _) => {
			with_metrics(metrics, |m| m.inc_gc_sweeps_refused());
			debug!(target: LOG_TARGET, "⏸️  Arena gc refused: the write cache is not flushed");
			false
		},
	}
}

/// What a slice did.
enum Slice {
	/// A reclaim.
	Reclaim,
	/// A sweep; whether it ran, for the pacer.
	Sweep(bool),
}

/// Run one slice on the blocking pool.
///
/// The release slice runs under a forced unwind, so its panic is a `JoinError` here instead of
/// the panic hook exiting the process; it staged at most part of its releases, at worst a leak.
/// The arena lock (re-entrant `parking_lot` mutex around a `RefCell`) is released unpoisoned.
///
/// The sweep does not: it panics only on a parity-db read or commit failure, possibly after
/// deleting a batch whose nodes the arena's caches still hold, so the process must not go on.
async fn run_slice(
	reclaim: bool,
	client: &Arc<FullClient>,
	metrics: &SharedMetrics,
	window: u32,
) -> Result<Slice, tokio::task::JoinError> {
	let (c, m) = (client.clone(), metrics.clone());
	tokio::task::spawn_blocking(move || {
		if reclaim {
			let _unwind = sp_panic_handler::AbortGuard::force_unwind();
			reclaim_slice(c.info().finalized_number.saturated_into(), &m, window);
			Slice::Reclaim
		} else {
			Slice::Sweep(sweep_slice(&m))
		}
	})
	.await
}

async fn run(client: Arc<FullClient>, metrics: SharedMetrics, window: u32) {
	// Subscribe before the first slice: the every-import sink must exist before a block
	// is imported to see it (the plain import stream is silent during major sync).
	let mut finality = client.finality_notification_stream();
	let mut imports = client.every_import_notification_stream();
	let mut pacer = SweepPacer::default();
	// `Some(true)` = reclaim, `Some(false)` = sweep; one reclaim at startup.
	let mut next = Some(true);

	loop {
		if let Some(reclaim) = next.take() {
			let started = Instant::now();
			match run_slice(reclaim, &client, &metrics, window).await {
				Ok(Slice::Sweep(true)) => pacer.record(started, started.elapsed()),
				Ok(Slice::Sweep(false)) => {},
				Ok(Slice::Reclaim) => {},
				Err(e) if reclaim => {
					// Retried at the next finality notification.
					error!(target: LOG_TARGET, "💥 Ledger GC release slice failed: {e}");
					with_metrics(&metrics, |m| m.inc_gc_failures());
				},
				// A sweep panic ends the process through the panic hook, so this is the blocking
				// pool shutting down; anything else must not stop the GC silently.
				Err(e) => {
					if e.is_cancelled() {
						debug!(target: LOG_TARGET, "Ledger GC stopped: {e}");
					} else {
						error!(target: LOG_TARGET, "💥 Ledger GC sweep slice failed, GC stopped: {e}");
					}
					return;
				},
			}
		}

		// Finality first; notifications queued while a slice ran are coalesced.
		tokio::select! {
			biased;
			note = finality.next() => {
				if note.is_none() {
					warn!(target: LOG_TARGET, "⚠️  Finality stream closed; stopping ledger GC");
					return;
				}
				while let Some(Some(_)) = finality.next().now_or_never() {}
				next = Some(true);
			},
			note = imports.next() => {
				if note.is_none() {
					warn!(target: LOG_TARGET, "⚠️  Import stream closed; stopping ledger GC");
					return;
				}
				while let Some(Some(_)) = imports.next().now_or_never() {}
				if pacer.ready(Instant::now()) {
					next = Some(false);
				}
			},
		}
	}
}

/// Spawn the ledger GC worker unless it is disabled or the storage format is not the current
/// one.
pub fn try_spawn(
	spawn: &SpawnTaskHandle,
	client: Arc<FullClient>,
	metrics: SharedMetrics,
	config: GcConfig,
) {
	if !config.enabled {
		info!(target: LOG_TARGET, "ℹ️  Ledger GC disabled by --disable-ledger-gc");
		return;
	}
	if !config.storage_format_current {
		debug!(target: LOG_TARGET, "Ledger GC off: the storage format is not the current one");
		return;
	}
	let window = config.window;
	if let Some(state_window) = config.state_window
		&& state_window > window
	{
		let kept = if state_window == u32::MAX {
			"every block's state".to_string()
		} else {
			format!("{state_window} blocks")
		};
		warn!(
			target: LOG_TARGET,
			"⚠️  --state-pruning keeps {kept} but the ledger state of only the last {window}; \
			 runtime API calls at blocks in between may return an error"
		);
	}
	info!(target: LOG_TARGET, "♻️  Ledger GC enabled: ledger states more than {window} blocks behind finality are released");
	spawn.spawn("ledger-gc", Some("ledger"), run(client, metrics, window));
}

#[cfg(test)]
mod tests {
	use super::*;

	fn hash(i: u8) -> Hash {
		let mut h = Hash::default();
		h.0.copy_from_slice(&[i; 32]);
		h
	}

	/// Wrapper `i` of the state of block `n`.
	fn root(i: u8, n: u32, count: u32) -> TaggedRootInfo {
		TaggedRootInfo { wrapper: hash(i), block: n, count }
	}

	#[test]
	fn releases_exactly_the_blocks_past_the_window_with_their_scan_counts() {
		// finalized 1000, window 256: block n is released iff n + 256 < 1000, i.e. n <= 743.
		let roots = [root(1, 743, 1), root(2, 744, 1), root(3, 100, 3), root(4, 900, 1)];
		let release = dead(1000, 256, &roots, usize::MAX);
		// Oldest first. Counts above 1 are normal (authored and imported): all of them go.
		assert_eq!(release, vec![(hash(3), 3), (hash(1), 1)]);
		assert_eq!(dead(1000, 256, &[root(4, 900, 1)], usize::MAX), vec![]);
	}

	#[test]
	fn fork_tips_go_with_their_height() {
		// Two blocks at height 500 on different forks, and the same state on both (count 2).
		let roots = [root(1, 500, 1), root(2, 500, 1), root(3, 500, 2)];
		let release = dead(1000, 256, &roots, usize::MAX);
		assert_eq!(release, vec![(hash(1), 1), (hash(2), 1), (hash(3), 2)]);
	}

	#[test]
	fn keeps_genesis_and_unknown_blocks() {
		let roots = [root(1, 0, 1), root(2, UNKNOWN_BLOCK, 1), root(3, 1, 0)];
		assert_eq!(dead(u32::MAX, 0, &roots, usize::MAX), vec![]);
	}

	#[test]
	fn a_backlog_is_released_oldest_first_in_bounded_slices() {
		// 10 blocks past the window; at most 4 per slice.
		let roots: Vec<_> = (1..=10u32).rev().map(|n| root(n as u8, n, 1)).collect();
		let first = dead(1000, 256, &roots, 4);
		assert_eq!(first, (1..=4u8).map(|i| (hash(i), 1)).collect::<Vec<_>>());
	}

	#[test]
	fn pacer_caps_the_sweep_share_of_wall_time() {
		let t0 = Instant::now();
		let ms = Duration::from_millis;
		let mut p = SweepPacer::default();
		assert!(p.ready(t0), "the first sweep is never held back");
		// 200 ms at 20 %: the next sweep may start one second after this one started.
		p.record(t0, ms(200));
		assert!(!p.ready(t0 + ms(200)));
		assert!(!p.ready(t0 + ms(999)));
		assert!(p.ready(t0 + ms(1000)));
		// A short (finished or nearly idle) sweep earns a short pause.
		p.record(t0 + ms(1000), ms(10));
		assert!(p.ready(t0 + ms(1050)));

		// During a resync (imports every 166 ms, every sweep using its whole 200 ms budget,
		// a sweep whenever an import finds the pacer ready) the share converges to the duty.
		let mut p = SweepPacer::default();
		let mut now = t0;
		let mut swept = Duration::ZERO;
		while now < t0 + Duration::from_secs(600) {
			if p.ready(now) {
				p.record(now, ms(200));
				swept += ms(200);
				now += ms(200);
			}
			now += ms(166);
		}
		let share = swept.as_secs_f64() / (now - t0).as_secs_f64();
		assert!((0.15..=0.20).contains(&share), "sweep share {share}");
	}

	#[test]
	fn config_reads_the_state_window_of_the_flag_or_an_archive_database() {
		let c = GcConfig::new(true, 4096, true, &Some(PruningMode::blocks_pruning(10_000)), false);
		assert_eq!(c.state_window, Some(10_000));
		assert_eq!(GcConfig::new(true, 4096, true, &None, false).state_window, None);
		// Archive modes keep every state, so the warning fires for them too.
		for archive in [PruningMode::ArchiveAll, PruningMode::ArchiveCanonical] {
			assert_eq!(
				GcConfig::new(true, 4096, true, &Some(archive), false).state_window,
				Some(u32::MAX)
			);
		}
		// An archive database reopened without `--state-pruning` is still one.
		assert_eq!(GcConfig::new(true, 4096, true, &None, true).state_window, Some(u32::MAX));
	}
}
