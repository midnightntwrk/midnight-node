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

use prometheus_endpoint::{
	self as prometheus, Counter, CounterVec, Gauge, GaugeVec, HistogramOpts, HistogramVec, Opts,
	PrometheusError, Registry, U64,
};
use sp_externalities::{Externalities, ExternalitiesExt};
use std::{
	any::Any,
	sync::{Arc, Mutex},
};

// Number of columns used by Polkadot in the underlying parity-db. Use this value for column offset
// when initializing the ledger parity-db backend.
pub const NUM_COLUMNS_POLKADOT: u8 = 13;

const LOG_TARGET: &str = "ledger::primitives";
/// Ledger metrics exposed through Prometheus
#[derive(Clone, Debug)]
pub struct LedgerMetrics {
	/// Transactions processing time
	pub txs_processing_time: HistogramVec,
	/// System Transactions processing time
	pub system_txs_processing_time: HistogramVec,
	/// Transactions validation time
	pub txs_validating_time: HistogramVec,
	/// Transactions size
	pub txs_size: HistogramVec,
	/// Storage fetch time
	pub storage_fetch_time: HistogramVec,
	/// Storage flush time
	pub storage_flush_time: HistogramVec,
	/// Transaction validation cache hits (labeled by cache_type: "strict" or "soft")
	pub tx_validation_cache_hits: CounterVec<U64>,
	/// Transaction validation cache misses
	pub tx_validation_cache_misses: CounterVec<U64>,
	/// Current cache entry count (labeled by cache_type: "strict" or "soft")
	pub tx_validation_cache_size: GaugeVec<U64>,
	/// Tagged GC roots seen by the last ledger GC scan
	pub ledger_gc_tagged_roots: Gauge<U64>,
	/// GC roots that are not tagged-root wrappers, skipped by the last ledger GC scan
	/// (contract state references held by a block in flight; never released)
	pub ledger_gc_untagged_roots: Gauge<U64>,
	/// Storage format of the node's database (labels `version`, `status`); the matching series is 1
	pub storage_format: GaugeVec<U64>,
	/// Tagged GC roots released by the ledger GC
	pub ledger_gc_released_total: Counter<U64>,
	/// Nodes culled by the ledger GC arena sweep
	pub ledger_gc_culled_total: Counter<U64>,
	/// Ledger GC release slices that panicked
	pub ledger_gc_failures_total: Counter<U64>,
	/// Ledger GC sweep slices refused because the write cache was not flushed
	pub ledger_gc_sweeps_refused_total: Counter<U64>,
}

/// Time constants to build a Prometheus Histogram bucket
const TIME_INTERVAL_LINEAR: f64 = 0.05; // 50 ms
const TIME_MAX_LINEAR: f64 = 1.0; // 1 second
const TIME_INCREASE_EXP: f64 = 1.5; // Increase by 50% each step
const TIME_MAX_EXP: f64 = 60.0; // 1 minute

/// Size constants to build a Prometheus Histogram bucket
const KB: f64 = 1024.0; // 1 KiB = 1024 bytes
const MB: f64 = KB * 1024.0; // 1 MiB = 1024 KB
const SIZE_INTERVAL_LINEAR: f64 = 10.0 * KB; // 10 KiB
const SIZE_MAX_LINEAR: f64 = 200.0 * KB; // 200 KiB
const SIZE_INCREASE_EXP: f64 = 1.5; // Increase by 50% each step
const SIZE_MAX_EXP: f64 = 5.0 * MB; // 5 MiB

/// Combine linear and exponential buckets to get more precise measurements for
/// short transactions while still efficiently capturing longer ones.
fn hybrid_buckets(
	interval_linear: f64,
	max_linear: f64,
	increase_exp: f64,
	max_exp: f64,
) -> Vec<f64> {
	let mut buckets = Vec::new();

	// Linear buckets from 0 to `max_linear` second (every 10ms)
	for i in 0..(max_linear / interval_linear) as u64 {
		let interval = f64::trunc(i as f64 * interval_linear * 100.0) / 100.0; // trunc to 2 decimals
		buckets.push(interval);
	}

	// Exponential buckets from `max_linear` onward
	let mut value = max_linear;
	while value < max_exp {
		// Capture up to `max_exp` second transactions
		buckets.push(value);
		value *= increase_exp; // Increase by `increase_exp` each step
		value = f64::trunc(value * 100.0) / 100.0; // trunc to 2 decimals
	}

	buckets
}

impl LedgerMetrics {
	pub fn register(registry: &Registry) -> Result<Self, PrometheusError> {
		let time_buckets =
			hybrid_buckets(TIME_INTERVAL_LINEAR, TIME_MAX_LINEAR, TIME_INCREASE_EXP, TIME_MAX_EXP);
		let size_buckets =
			hybrid_buckets(SIZE_INTERVAL_LINEAR, SIZE_MAX_LINEAR, SIZE_INCREASE_EXP, SIZE_MAX_EXP);

		Ok(Self {
			txs_processing_time: prometheus::register(
				HistogramVec::new(
					HistogramOpts::new(
						"ledger_txs_processing_time",
						"Time spent for processing a transaction",
					)
					.buckets(time_buckets.clone()),
					&["tx_type"],
				)?,
				registry,
			)?,
			system_txs_processing_time: prometheus::register(
				HistogramVec::new(
					HistogramOpts::new(
						"ledger_system_txs_processing_time",
						"Time spent for processing a system transaction",
					)
					.buckets(time_buckets.clone()),
					&["tx_type"],
				)?,
				registry,
			)?,
			txs_validating_time: prometheus::register(
				HistogramVec::new(
					HistogramOpts::new(
						"ledger_txs_validating_time",
						"Time spent for validating a transaction",
					)
					.buckets(time_buckets.clone()),
					&["tx_type"],
				)?,
				registry,
			)?,
			txs_size: prometheus::register(
				HistogramVec::new(
					HistogramOpts::new("ledger_txs_size", "Transaction size").buckets(size_buckets),
					&["tx_type"],
				)?,
				registry,
			)?,
			storage_fetch_time: prometheus::register(
				HistogramVec::new(
					HistogramOpts::new(
						"storage_fetch_time",
						"Time spent fetching the ledger state",
					)
					.buckets(time_buckets.clone()),
					&["storage"],
				)?,
				registry,
			)?,
			storage_flush_time: prometheus::register(
				HistogramVec::new(
					HistogramOpts::new(
						"storage_flush_time",
						"Time spent flushing the ledger state to disk",
					)
					.buckets(time_buckets.clone()),
					&["storage"],
				)?,
				registry,
			)?,
			tx_validation_cache_hits: prometheus::register(
				CounterVec::new(
					Opts::new(
						"ledger_tx_validation_cache_hits_total",
						"Transaction validation cache hits",
					),
					&["cache_type"],
				)?,
				registry,
			)?,
			tx_validation_cache_misses: prometheus::register(
				CounterVec::new(
					Opts::new(
						"ledger_tx_validation_cache_misses_total",
						"Transaction validation cache misses",
					),
					&[],
				)?,
				registry,
			)?,
			tx_validation_cache_size: prometheus::register(
				GaugeVec::new(
					Opts::new(
						"ledger_tx_validation_cache_size",
						"Current number of entries in transaction validation cache",
					),
					&["cache_type"],
				)?,
				registry,
			)?,
			ledger_gc_tagged_roots: prometheus::register(
				Gauge::new(
					"ledger_gc_tagged_roots",
					"Tagged GC roots seen by the last ledger GC scan",
				)?,
				registry,
			)?,
			ledger_gc_untagged_roots: prometheus::register(
				Gauge::new(
					"ledger_gc_untagged_roots",
					"GC roots that are not tagged-root wrappers, skipped by the last ledger GC scan",
				)?,
				registry,
			)?,
			storage_format: prometheus::register(
				GaugeVec::new(
					Opts::new(
						"midnight_storage_format",
						"Storage format of the node's database (1 = legacy, 2 = current bundle); \
						 the matching series is 1",
					),
					&["version", "status"],
				)?,
				registry,
			)?,
			ledger_gc_released_total: prometheus::register(
				Counter::new(
					"ledger_gc_released_total",
					"Tagged GC roots released by the ledger GC",
				)?,
				registry,
			)?,
			ledger_gc_culled_total: prometheus::register(
				Counter::new(
					"ledger_gc_culled_total",
					"Nodes culled by the ledger GC arena sweep",
				)?,
				registry,
			)?,
			ledger_gc_failures_total: prometheus::register(
				Counter::new("ledger_gc_failures_total", "Ledger GC release slices that panicked")?,
				registry,
			)?,
			ledger_gc_sweeps_refused_total: prometheus::register(
				Counter::new(
					"ledger_gc_sweeps_refused_total",
					"Ledger GC sweep slices refused because the write cache was not flushed",
				)?,
				registry,
			)?,
		})
	}
}

sp_externalities::decl_extension! {
	/// The `LedgerMetrics`` extension to register/retrieve from the externalities.
	#[derive(Debug)]
	pub struct LedgerMetricsExt(Arc<Mutex<Option<LedgerMetrics>>>);
}

impl LedgerMetricsExt {
	pub fn new(metrics: Arc<Mutex<Option<LedgerMetrics>>>) -> Self {
		LedgerMetricsExt(metrics)
	}

	fn observe<F>(&mut self, op: F)
	where
		F: FnOnce(&LedgerMetrics),
	{
		let metrics = self.0.clone();
		let metrics_result = metrics.lock();

		if let Ok(write_metrics) = metrics_result {
			if let Some(m) = write_metrics.as_ref() {
				op(m);
			}
		} else {
			log::error!(target: LOG_TARGET, "Ledger Metrics's lock is already held by the current thread");
		}
	}

	pub fn observe_system_txs_processing_time(&mut self, time: f64, label: &'static str) {
		self.observe(|m| {
			m.system_txs_processing_time.with_label_values(&[label]).observe(time);
		});
	}

	pub fn observe_txs_processing_time(&mut self, time: f64, label: &'static str) {
		self.observe(|m| {
			m.txs_processing_time.with_label_values(&[label]).observe(time);
		});
	}

	pub fn observe_txs_validating_time(&mut self, time: f64, label: &'static str) {
		self.observe(|m| {
			m.txs_validating_time.with_label_values(&[label]).observe(time);
		});
	}

	pub fn observe_txs_size(&mut self, size: f64, label: &'static str) {
		self.observe(|m| {
			m.txs_size.with_label_values(&[label]).observe(size);
		});
	}

	pub fn observe_storage_fetch_time(&mut self, time: f64, label: &'static str) {
		self.observe(|m| {
			m.storage_fetch_time.with_label_values(&[label]).observe(time);
		});
	}

	pub fn observe_storage_flush_time(&mut self, time: f64, label: &'static str) {
		self.observe(|m| {
			m.storage_flush_time.with_label_values(&[label]).observe(time);
		});
	}

	pub fn inc_tx_validation_cache_hit(&mut self, cache_type: &str) {
		self.observe(|m| {
			m.tx_validation_cache_hits.with_label_values(&[cache_type]).inc();
		});
	}

	pub fn inc_tx_validation_cache_miss(&mut self) {
		self.observe(|m| {
			m.tx_validation_cache_misses.with_label_values(&[]).inc();
		});
	}

	pub fn set_tx_validation_cache_size(&mut self, cache_type: &str, size: u64) {
		self.observe(|m| {
			m.tx_validation_cache_size.with_label_values(&[cache_type]).set(size);
		});
	}

	/// Record one ledger GC root scan.
	pub fn set_gc_roots(&mut self, tagged: u64, untagged: u64) {
		self.observe(|m| {
			m.ledger_gc_tagged_roots.set(tagged);
			m.ledger_gc_untagged_roots.set(untagged);
		});
	}

	pub fn inc_gc_failures(&mut self) {
		self.observe(|m| m.ledger_gc_failures_total.inc());
	}

	pub fn inc_gc_released(&mut self, n: u64) {
		self.observe(|m| m.ledger_gc_released_total.inc_by(n));
	}

	pub fn inc_gc_culled(&mut self, n: u64) {
		self.observe(|m| m.ledger_gc_culled_total.inc_by(n));
	}

	pub fn inc_gc_sweeps_refused(&mut self) {
		self.observe(|m| m.ledger_gc_sweeps_refused_total.inc());
	}
}

/// Ledger Storage info to be sent to host functions.
///
/// The ledger arena lives in columns appended after Substrate's in the node's single parity-db
/// instance (offset [`LedgerStorageExt::COLUMN_OFFSET`]), so `db` is that shared instance.
#[derive(Clone)]
pub struct LedgerStorage {
	pub db: Arc<parity_db::Db>,
	pub cache_size: usize,
}

impl LedgerStorage {
	pub fn new(db: Arc<parity_db::Db>, cache_size: usize) -> Self {
		Self { db, cache_size }
	}
}

sp_externalities::decl_extension! {
	/// The `LedgerStorageExt`` extension to set default `Storage` in case of a Ledger's hard-fork.
	pub struct LedgerStorageExt(LedgerStorage);
}

impl LedgerStorageExt {
	pub const COLUMN_OFFSET: u8 = NUM_COLUMNS_POLKADOT;

	pub fn new(storage: LedgerStorage) -> Self {
		LedgerStorageExt(storage)
	}
}

sp_externalities::decl_extension! {
	/// Marks a runtime call as block authoring or block import.
	///
	/// Ledger state is persisted only during block authoring and import, i.e. when this is
	/// present. Other runtime calls use an ephemeral storage, discarded with their extensions.
	#[derive(Debug, Default)]
	pub struct LedgerOnchainExt(());
}

/// A ledger value kept alive for the rest of an off-chain execution, with its serialized root.
pub type HeldState = (Vec<u8>, Box<dyn std::any::Any + Send>);

/// What [`LedgerEphemeralExt`] keeps for one off-chain execution.
#[derive(Default)]
pub struct EphemeralExecution {
	held: Vec<HeldState>,
	at: Option<u32>,
}

sp_externalities::decl_extension! {
	/// Ledger states produced by an off-chain execution, and the number of the block it runs at.
	///
	/// The states are not persisted, so they stay resolvable only while held here; dropping the
	/// extension releases them.
	#[derive(Default)]
	pub struct LedgerEphemeralExt(EphemeralExecution);
}

impl LedgerEphemeralExt {
	/// For an execution at the block numbered `at`, whose ledger state off-chain reads accept only
	/// while it is retained on disk as that block's state.
	pub fn at(at: u32) -> Self {
		Self(EphemeralExecution { held: Vec::new(), at: Some(at) })
	}

	/// Keep `state` alive under its serialized root `state_root`.
	pub fn hold(&mut self, state_root: Vec<u8>, state: Box<dyn std::any::Any + Send>) {
		self.0.held.push((state_root, state));
	}

	/// The number of the block the execution runs at, if the node registered it.
	pub fn at_block(&self) -> Option<u32> {
		self.0.at
	}

	/// The serialized roots of the states held so far.
	pub fn held_roots(&self) -> impl Iterator<Item = &[u8]> {
		self.0.held.iter().map(|(root, _)| root.as_slice())
	}
}

sp_externalities::decl_extension! {
	/// Keeps a block's intra-block ledger states, which are never persisted, addressable.
	///
	/// The node registers one per runtime-API instance, so they live as long as the block's
	/// execution. Not transactional on purpose: a FRAME storage rollback reverts `StateKey`
	/// to a state still held here.
	#[derive(Default)]
	pub struct LedgerStatesExt(Vec<Box<dyn Any + Send>>);
}

impl LedgerStatesExt {
	/// Hold `state` until [`Self::release_all`] or until the extension is dropped.
	///
	/// Where the node didn't register one (tests, benchmarks) it is registered here, and
	/// then lives only as long as the current externalities.
	pub fn hold(
		mut ext: &mut dyn Externalities,
		state: Box<dyn Any + Send>,
	) -> Result<(), sp_externalities::Error> {
		match ext.extension::<Self>() {
			Some(held) => held.0.push(state),
			None => ext.register_extension(Self(vec![state]))?,
		}
		Ok(())
	}

	/// Drop every held state. `flush_storage` calls it after the end-of-block flush has written
	/// them, and flushes again if dropping them staged anything.
	pub fn release_all(mut ext: &mut dyn Externalities) {
		if let Some(held) = ext.extension::<Self>() {
			held.0.clear();
		}
	}
}
