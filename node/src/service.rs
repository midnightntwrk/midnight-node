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

//! Service and ServiceFactory implementation. Specialized wrapper over substrate service.

use crate::aura_to_babe_migration_keystore::AuraToBabeMigrationKeystore;
use crate::babe_key_readiness::{
	self,
	probe::{BabeKeyProbe, ProbeCandidatesDataSource},
	reporter::BabeKeyMetrics,
};
use crate::backend::{create_database_source, open_paritydb};
use crate::main_chain_follower::create_cached_main_chain_follower_data_sources;
use crate::{
	cfg::midnight_cfg::MidnightCfg,
	extensions::{ExtensionsFactory, LedgerContextExecutor},
	inherent_data::{CreateInherentDataConfig, ProposalCIDP, VerifierCIDP},
	main_chain_follower::DataSources,
	metrics_push::{MetricsPushConfig, run_metrics_push_task},
	rpc::{BeefyDeps, GrandpaDeps},
	subscription_bounds::{SubscriptionMetrics, SubscriptionTracker},
};
use futures::FutureExt;
use midnight_node_runtime::storage::child::StateVersion;
use midnight_node_runtime::{self, RuntimeApi, opaque::Block};
use midnight_primitives_ledger::LedgerMetrics;
use midnight_primitives_mainchain_follower::MidnightDataSourceMetrics;
use parity_scale_codec::{Decode, Encode};
use partner_chains_db_sync_data_sources::register_metrics_warn_errors;
use sc_client_api::{Backend, BlockImportOperation, ExecutorProvider};
use sc_consensus_aura::{SlotProportion, StartAuraParams};
use sc_consensus_grandpa::SharedVoterState;
use sc_consensus_slots::BackoffAuthoringOnFinalizedHeadLagging;
use sc_executor::RuntimeVersionOf;
use sc_service::DatabaseSource;
use sc_service::{
	BuildGenesisBlock, Configuration, TaskManager, WarpSyncConfig, error::Error as ServiceError,
};
use sc_telemetry::{Telemetry, TelemetryWorker};
use sc_transaction_pool_api::OffchainTransactionPoolFactory;
use sidechain_domain::mainchain_epoch::MainchainEpochConfig;
use sidechain_mc_hash::McHashInherentDigest;
use sp_consensus_aura::sr25519::AuthorityPair as AuraPair;
use sp_consensus_beefy::ecdsa_crypto::AuthorityId as BeefyId;

use crate::consensus_engine_dispatch::{
	AuraWeightBlockImport, EngineDispatchBlockImport, EngineDispatchVerifier, in_block_gap,
};
use crate::engine_digests::EngineSlotExtractor;
use crate::filtering_pool::{FilteringMetrics, FilteringTransactionPool, TxFilterConfig};
use crate::reference_hardware::MIDNIGHT_REFERENCE_HARDWARE;
use mmr_gadget::MmrGadget;
use sc_partner_chains_consensus::{
	PartnerChainsBlockImport, PartnerChainsBodyRestore, PartnerChainsProposerFactory,
	PartnerChainsVerifier,
};
use sc_rpc::SubscriptionTaskExecutor;
use sp_core::storage::Storage;
use sp_runtime::traits::{Block as BlockT, Hash as HashT, HashingFor, Header as HeaderT, Zero};
use sp_runtime::{Digest, DigestItem};
use std::{
	marker::PhantomData,
	path::PathBuf,
	sync::{Arc, Mutex},
	time::Duration,
};
use time_source::SystemTimeSource;

pub struct StorageInit {
	/// Where the removed `separate` storage layout kept its own ledger parity-db
	/// (`<base-path>/ledger_storage`). Its presence means the data directory predates the
	/// unified layout and the node refuses to start on it.
	pub legacy_ledger_db_path: PathBuf,
	pub genesis_state: Vec<u8>,
	pub cache_size: usize,
}

/// Based on `sc_chain_spec::resolve_state_version_from_wasm`, but returns the full
/// `RuntimeVersion` so we can read `spec_version` from the chainspec WASM blob rather
/// than from the compiled-in native runtime constant.
fn resolve_runtime_version_from_wasm<E, H>(
	storage: &Storage,
	executor: &E,
) -> sp_blockchain::Result<sp_version::RuntimeVersion>
where
	E: RuntimeVersionOf,
	H: HashT,
{
	let wasm = storage.top.get(sp_core::storage::well_known_keys::CODE).ok_or_else(|| {
		sp_blockchain::Error::VersionInvalid(
			"Runtime missing from initial storage, could not read runtime version.".into(),
		)
	})?;
	let mut ext = sp_state_machine::BasicExternalities::new_empty();
	let code_fetcher = sp_core::traits::WrappedRuntimeCode(wasm.as_slice().into());
	let runtime_code = sp_core::traits::RuntimeCode {
		code_fetcher: &code_fetcher,
		heap_pages: None,
		hash: <H as HashT>::hash(wasm).encode(),
	};
	RuntimeVersionOf::runtime_version(executor, &mut ext, &runtime_code)
		.map_err(|e| sp_blockchain::Error::VersionInvalid(e.to_string()))
}

pub struct GenesisBlockBuilder<Block: BlockT, B, E> {
	genesis_storage: Storage,
	commit_genesis_state: bool,
	backend: Arc<B>,
	executor: E,
	genesis_extrinsics: Vec<Vec<u8>>,
	_phantom: PhantomData<Block>,
}

impl<Block: BlockT, B: Backend<Block>, E: RuntimeVersionOf> GenesisBlockBuilder<Block, B, E> {
	/// Constructs a new instance of [`GenesisBlockBuilder`].
	pub fn new(
		genesis_storage: Storage,
		commit_genesis_state: bool,
		backend: Arc<B>,
		executor: E,
		genesis_extrinsics: Vec<Vec<u8>>,
	) -> sp_blockchain::Result<Self> {
		Ok(Self {
			genesis_storage,
			commit_genesis_state,
			backend,
			executor,
			genesis_extrinsics,
			_phantom: PhantomData::<Block>,
		})
	}
}

impl<Block: BlockT, B: Backend<Block>, E: RuntimeVersionOf> BuildGenesisBlock<Block>
	for GenesisBlockBuilder<Block, B, E>
{
	type BlockImportOperation = <B as Backend<Block>>::BlockImportOperation;

	fn build_genesis_block(self) -> sp_blockchain::Result<(Block, Self::BlockImportOperation)> {
		let Self {
			genesis_storage,
			commit_genesis_state,
			backend,
			executor,
			genesis_extrinsics,
			_phantom,
		} = self;

		let mut extrinsics = Vec::new();
		for ext_bytes in genesis_extrinsics {
			let extrinsic = <<Block as BlockT>::Extrinsic>::decode(&mut &ext_bytes[..])
				.map_err(|e| sp_blockchain::Error::Application(Box::new(e)))?;
			extrinsics.push(extrinsic);
		}

		let runtime_version =
			resolve_runtime_version_from_wasm::<_, HashingFor<Block>>(&genesis_storage, &executor)?;
		let genesis_state_version = runtime_version.state_version();
		let mut op = backend.begin_operation()?;
		let state_root =
			op.set_genesis_state(genesis_storage, commit_genesis_state, genesis_state_version)?;
		let genesis_block = construct_genesis_block::<Block>(
			state_root,
			genesis_state_version,
			extrinsics,
			runtime_version.spec_version,
		);

		Ok((genesis_block, op))
	}
}

/// Construct genesis block.
pub fn construct_genesis_block<Block: BlockT>(
	state_root: Block::Hash,
	state_version: StateVersion,
	extrinsics: Vec<<Block as BlockT>::Extrinsic>,
	spec_version: u32,
) -> Block {
	let extrinsics_root =
		<<<Block as BlockT>::Header as HeaderT>::Hashing as HashT>::ordered_trie_root(
			extrinsics.iter().map(Encode::encode).collect(),
			state_version,
		);

	let block_digest = Digest {
		logs: vec![DigestItem::Consensus(midnight_node_runtime::VERSION_ID, spec_version.encode())],
	};

	Block::new(
		<<Block as BlockT>::Header as HeaderT>::new(
			Zero::zero(),
			extrinsics_root,
			state_root,
			Default::default(),
			block_digest,
		),
		extrinsics,
	)
}

/// Only enable the benchmarking host functions when we actually want to benchmark.
#[cfg(feature = "runtime-benchmarks")]
pub type HostFunctions = (
	sp_io::SubstrateHostFunctions,
	frame_benchmarking::benchmarking::HostFunctions,
	midnight_node_ledger::host_api::ledger_8::ledger_8_bridge::HostFunctions,
	midnight_node_ledger::host_api::ledger_9::ledger_9_bridge::HostFunctions,
);
/// Otherwise we only use the default Substrate host functions.
#[cfg(not(feature = "runtime-benchmarks"))]
pub type HostFunctions = (
	sp_io::SubstrateHostFunctions,
	midnight_node_ledger::host_api::ledger_8::ledger_8_bridge::HostFunctions,
	midnight_node_ledger::host_api::ledger_9::ledger_9_bridge::HostFunctions,
);

/// A specialized `WasmExecutor` intended to use across the substrate node. It provides all the
/// required `HostFunctions`, and marks block authoring and import for the ledger host functions.
pub type RuntimeExecutor = LedgerContextExecutor<sc_executor::WasmExecutor<HostFunctions>>;

pub(crate) type FullClient = sc_service::TFullClient<Block, RuntimeApi, RuntimeExecutor>;
pub(crate) type FullBackend = sc_service::TFullBackend<Block>;
type FullSelectChain = sc_consensus::LongestChain<FullBackend, Block>;

/// The minimum period of blocks on which justifications will be
/// imported and generated.
const GRANDPA_JUSTIFICATION_PERIOD: u32 = 512;

type TransactionPool = FilteringTransactionPool<Block, FullClient>;

type GrandpaBlockImport =
	sc_consensus_grandpa::GrandpaBlockImport<FullBackend, Block, FullClient, FullSelectChain>;

/// Import queue that dispatches between the AURA and BABE pipelines by the engine that authored
/// each block (its first AURA/BABE pre-runtime digest).
type MidnightImportQueue = sc_consensus::DefaultImportQueue<Block>;

type MidnightService = sc_service::PartialComponents<
	FullClient,
	FullBackend,
	FullSelectChain,
	MidnightImportQueue,
	TransactionPool,
	(
		GrandpaBlockImport,
		sc_consensus_grandpa::LinkHalf<Block, FullClient, FullSelectChain>,
		sc_consensus_beefy::BeefyVoterLinks<Block, BeefyId>,
		sc_consensus_beefy::BeefyRPCLinks<Block, BeefyId>,
		Option<Telemetry>,
		DataSources,
		// Shared warp ledger-sync recovery gate (gates block import + authoring until the arena is
		// recovered). Created in `new_partial` so it can wrap the import queue's block import.
		Arc<crate::warp_ledger_sync::oracle::RecoveryGate>,
		sc_consensus_babe::BabeLink<Block>,
		// Raw BABE block import (sharing `BabeLink`'s epoch tree) for the BABE authoring worker.
		// Boxed because the concrete type embeds an unnameable CIDP closure.
		sc_consensus::BoxBlockImport<Block>,
		// Shared ledger metrics handle (also given to the `ExtensionsFactory`), for the ledger GC worker.
		Arc<Mutex<Option<LedgerMetrics>>>,
		// Whether the database was created at the current storage format (ledger GC gate).
		bool,
	),
>;

fn log_storage_format(format: &crate::backend::custom_parity_db::StorageFormat) {
	use crate::backend::custom_parity_db::{CURRENT_STORAGE_FORMAT, NODE_VERSION};
	if format.is_current() {
		log::info!(
			target: "midnight::storage",
			"Storage format: {} (current), created by node {}",
			format.version,
			format.created_by.as_deref().unwrap_or("unknown"),
		);
	} else {
		log::info!(
			target: "midnight::storage",
			"Storage format: {} (legacy): created before node {NODE_VERSION}; resync to enable \
			 ledger GC and compressed ledger columns",
			format.version,
		);
	}
	if let Some(raw) = &format.unparsable {
		log::warn!(
			target: "midnight::storage",
			"Storage format marker {raw:?} is not a number; treating the database as legacy"
		);
	}
	if format.version > CURRENT_STORAGE_FORMAT {
		log::warn!(
			target: "midnight::storage",
			"The database has storage format {}, newer than this node's {CURRENT_STORAGE_FORMAT}; \
			 it was created by node {}",
			format.version,
			format.created_by.as_deref().unwrap_or("unknown"),
		);
	}
}

#[allow(clippy::result_large_err)]
fn parse_genesis_extrinsic_values(
	values: &[serde_json::Value],
) -> Result<Vec<Vec<u8>>, ServiceError> {
	values
		.iter()
		.map(|v| {
			let s = v
				.as_str()
				.ok_or(ServiceError::Other(format!("extrinsic not a string: {v:?}")))?;
			hex::decode(s).map_err(|e| {
				ServiceError::Other(format!("error decoding extrinsic as hex: {s:?}. Error: {e}"))
			})
		})
		.collect()
}

#[allow(clippy::result_large_err)]
pub fn new_partial(
	config: &Configuration,
	epoch_config: MainchainEpochConfig,
	midnight_cfg: MidnightCfg,
	storage_config: StorageInit,
	tx_filter_config: TxFilterConfig,
) -> Result<MidnightService, ServiceError> {
	let mc_follower_metrics = register_metrics_warn_errors(config.prometheus_registry());
	let midnight_metrics =
		MidnightDataSourceMetrics::register_warn_errors(config.prometheus_registry());
	let data_sources = tokio::task::block_in_place(|| {
		config.tokio_handle.block_on(create_cached_main_chain_follower_data_sources(
			midnight_cfg.clone(),
			mc_follower_metrics.clone(),
			midnight_metrics.clone(),
		))
	})?;

	let telemetry = config
		.telemetry_endpoints
		.clone()
		.filter(|x| !x.is_empty())
		.map(|endpoints| -> Result<_, sc_telemetry::Error> {
			let worker = TelemetryWorker::new(16)?;
			let telemetry = worker.handle().new_telemetry(endpoints);
			Ok((worker, telemetry))
		})
		.transpose()?;

	let executor = LedgerContextExecutor(sc_service::new_wasm_executor(&config.executor));

	let mut db_config = config.db_config();
	let DatabaseSource::ParityDb { path: db_path } = db_config.source else {
		panic!("Midnight node support only parity-db as a backend");
	};

	let (parity_db_instance, ledger_storage, require_create) =
		open_paritydb(&db_path, &storage_config)?;
	let storage_format = crate::backend::custom_parity_db::storage_format(&parity_db_instance.0)
		.map_err(|e| ServiceError::Other(format!("reading the storage format marker: {e}")))?;
	log_storage_format(&storage_format);
	db_config.source = create_database_source(parity_db_instance, require_create)?;
	let backend = sc_service::new_db_backend(db_config)?;

	let genesis_extrinsics = parse_genesis_extrinsic_values(
		config
			.chain_spec
			.properties()
			.get("genesis_extrinsics")
			.ok_or(ServiceError::Other("missing genesis extrinsics in chain spec".into()))?
			.as_array()
			.ok_or(ServiceError::Other("genesis_extrinsics is not a vec".into()))?,
	);

	let is_warp_sync = config.network.sync_mode.is_warp();

	let genesis_storage = config
		.chain_spec
		.as_storage_builder()
		.build_storage()
		.map_err(sp_blockchain::Error::Storage)?;

	let genesis_block_builder = GenesisBlockBuilder::<Block, _, _>::new(
		genesis_storage,
		!is_warp_sync,
		backend.clone(),
		executor.clone(),
		genesis_extrinsics?,
	)?;

	let (client, backend, keystore_container, task_manager) =
		sc_service::new_full_parts_with_genesis_builder::<
			Block,
			RuntimeApi,
			_,
			GenesisBlockBuilder<Block, FullBackend, RuntimeExecutor>,
		>(
			config,
			telemetry.as_ref().map(|(_, telemetry)| telemetry.handle()),
			executor,
			backend,
			genesis_block_builder,
			false,
		)?;
	let client = Arc::new(client);

	// Register Prometheus Ledger Metrics
	let ledger_metrics =
		config
			.prometheus_registry()
			.map(LedgerMetrics::register)
			.and_then(|result| match result {
				Ok(metrics) => {
					log::debug!(target: "prometheus", "Registered Ledger metrics");
					Some(metrics)
				},
				Err(_err) => {
					log::error!(target: "prometheus", "Failed to register Ledger metrics");
					None
				},
			});

	if let Some(m) = &ledger_metrics {
		m.storage_format
			.with_label_values(&[&storage_format.version.to_string(), storage_format.status()])
			.set(1);
	}
	let ledger_metrics_arc = Arc::new(Mutex::new(ledger_metrics));
	client
		.execution_extensions()
		.set_extensions_factory(ExtensionsFactory::<Block>::new(
			ledger_metrics_arc.clone(),
			ledger_storage,
		));

	let telemetry = telemetry.map(|(worker, telemetry)| {
		task_manager.spawn_handle().spawn("telemetry", None, worker.run());
		telemetry
	});

	let select_chain = sc_consensus::LongestChain::new(backend.clone());

	let transaction_pool = sc_transaction_pool::Builder::new(
		task_manager.spawn_essential_handle(),
		client.clone(),
		config.role.is_authority().into(),
	)
	.with_options(config.transaction_pool.clone())
	.with_prometheus(config.prometheus_registry())
	.build();

	let transaction_pool = {
		let metrics = FilteringMetrics::new(config.prometheus_registry());
		Arc::new(FilteringTransactionPool::new(
			tx_filter_config,
			transaction_pool,
			client.clone(),
			metrics,
		))
	};

	let (grandpa_block_import, grandpa_link) = sc_consensus_grandpa::block_import(
		client.clone(),
		GRANDPA_JUSTIFICATION_PERIOD,
		&client,
		select_chain.clone(),
		telemetry.as_ref().map(|x| x.handle()),
	)?;

	let (_, beefy_voter_links, beefy_rpc_links) = sc_consensus_beefy::beefy_block_import_and_links(
		grandpa_block_import.clone(),
		backend.clone(),
		client.clone(),
		config.prometheus_registry().cloned(),
	);

	let sc_slot_config = sidechain_slots::runtime_api_client::slot_config(&*client)
		.map_err(sp_blockchain::Error::from)?;
	let slots_per_epoch = sc_slot_config.slots_per_epoch.0;

	let time_source = Arc::new(SystemTimeSource);
	let inherent_config = CreateInherentDataConfig::new(epoch_config, sc_slot_config, time_source)
		.map_err(|e| {
			log::error!(target: "midnight", "Incoherent consensus timing configuration: {e}");
			ServiceError::Other(format!("incoherent consensus timing configuration: {e}"))
		})?;

	// Warp ledger-sync recovery gate, shared by the import queue (below), the authoring oracle, and
	// the recovery monitor (both in `new_full`). Wrapping the import queue's block import holds
	// post-warp block imports until the arena is recovered + verified.
	let recovery_gate = crate::warp_ledger_sync::oracle::RecoveryGate::new();

	let slot_duration = sc_consensus_aura::slot_duration(&*client)?;

	let aura_verifier = sc_consensus_aura::build_verifier::<AuraPair, _, _, _>(
		sc_consensus_aura::BuildVerifierParams {
			client: client.clone(),
			create_inherent_data_providers: move |_parent_hash, ()| async move {
				let timestamp = sp_timestamp::InherentDataProvider::from_system_time();
				let slot = sp_consensus_aura::inherents::InherentDataProvider::from_timestamp_and_slot_duration(
					*timestamp,
					slot_duration,
				);
				Ok((slot, timestamp))
			},
			check_for_equivocation: Default::default(),
			telemetry: telemetry.as_ref().map(|x| x.handle()),
			compatibility_mode: Default::default(),
		},
	);

	let verifier_cidp = VerifierCIDP::new(
		inherent_config.clone(),
		client.clone(),
		data_sources.mc_hash.clone(),
		data_sources.authority_selection.clone(),
		data_sources.cnight_observation.clone(),
		data_sources.federated_authority_observation.clone(),
		data_sources.bridge.clone(),
	);

	let aura_verifier =
		PartnerChainsVerifier::<_, _, _, _, EngineSlotExtractor, McHashInherentDigest>::new(
			aura_verifier,
			client.clone(),
			verifier_cidp.clone(),
		);

	// BABE import pipeline (post-flip). Composed as the partner-chains "sandwich"
	// `PartnerChainsBlockImport<BabeBlockImport<PartnerChainsBodyRestore<GrandpaBlockImport>>>`: the
	// outer layer runs the body-gated inherent check, withholding the body from BABE so BABE's own
	// (redundant) inherent check is skipped while its header-based epoch/equivocation logic still
	// runs; the body is then restored for the GRANDPA import beneath.
	//
	// Constructed at startup on the real client, including while the chain is still on AURA.
	// `prune_finalized` skips headers with no BABE pre-digest (paritytech/polkadot-sdk#12754),
	// so this no longer panics at genesis or on a finalized AURA block. The configuration
	// helper also tolerates a runtime that does not yet implement `BabeApi` (AURA-only WASM
	// before the pallet-babe upgrade): it synthesizes a placeholder so start does not fail
	// with `VersionInvalid`.
	let babe_config =
		crate::babe_authoring::configuration_at_startup(&*client, slot_duration, slots_per_epoch)?;
	let babe_slot_duration = babe_config.slot_duration();
	let (babe_block_import, babe_link) = sc_consensus_babe::block_import(
		babe_config,
		PartnerChainsBodyRestore::new(grandpa_block_import.clone()),
		client.clone(),
		move |_parent, ()| async move {
			let timestamp = sp_timestamp::InherentDataProvider::from_system_time();
			let slot =
				sp_consensus_babe::inherents::InherentDataProvider::from_timestamp_and_slot_duration(
					*timestamp,
					babe_slot_duration,
				);
			Ok((slot, timestamp))
		},
		select_chain.clone(),
		OffchainTransactionPoolFactory::new(transaction_pool.clone()),
	)?;

	// Unlike AURA's, the BABE verifier is used as is: it checks only the header and never runs an
	// inherent check, so there is nothing to withhold from it. The Partner Chains inherent check of a
	// BABE block runs once, in the `PartnerChainsBlockImport` around `BabeBlockImport` below;
	// wrapping the verifier as well would run it (and select the committee) a second time.
	let babe_verifier = sc_consensus_babe::build_verifier(sc_consensus_babe::BuildVerifierParams {
		client: client.clone(),
		slot_duration: babe_slot_duration,
		config: babe_link.config().clone(),
		epoch_changes: babe_link.epoch_changes().clone(),
		telemetry: telemetry.as_ref().map(|x| x.handle()),
	});

	// The BABE authoring worker imports its own blocks through the *same* partner-chains sandwich as
	// the import queue — not the raw `BabeBlockImport`. `BabeBlockImport::import_block` always runs
	// its own body-gated inherent check against inherent data built from the minimal CIDP above
	// (timestamp + slot only, no Partner Chains inherents), which panics on a block carrying the
	// committee `set` inherent. Wrapping it in `PartnerChainsBlockImport` runs the real check with
	// the full `VerifierCIDP` and withholds the body from BABE, so BABE's redundant check is skipped.
	// A clone of the raw import shares `babe_link`'s epoch tree with the import-queue instance.
	let babe_authoring_block_import: sc_consensus::BoxBlockImport<Block> =
		Box::new(PartnerChainsBlockImport::<
			_,
			_,
			_,
			Block,
			EngineSlotExtractor,
			McHashInherentDigest,
		>::new(babe_block_import.clone(), client.clone(), verifier_cidp.clone()));

	let babe_block_import =
		PartnerChainsBlockImport::<_, _, _, Block, EngineSlotExtractor, McHashInherentDigest>::new(
			babe_block_import,
			client.clone(),
			verifier_cidp,
		);

	// One import queue serves both engines. Each block is routed to the AURA or BABE verifier and
	// block import by the engine that authored it (its first AURA/BABE pre-runtime digest), and
	// BABE's epoch tree is seeded at the flip block right before its first child is verified. The
	// queue's single worker verifies and imports blocks in order, so the first BABE block is only
	// verified once the flip block is in. Warp ledger-sync gates every post-warp import, whichever
	// engine authored it, until the arena is recovered + verified.
	let import_queue = sc_consensus::import_queue::BasicQueue::new(
		EngineDispatchVerifier::new(
			Arc::new(crate::babe_authoring::BabeEpochSeeder::new(
				client.clone(),
				babe_link.clone(),
			)),
			{
				let client = client.clone();
				Arc::new(move |hash| client.header(hash).map_err(|e| e.to_string()))
			},
			aura_verifier,
			babe_verifier,
		),
		Box::new(crate::warp_ledger_sync::block_import::GatedBlockImport::new(
			EngineDispatchBlockImport::new(
				AuraWeightBlockImport::new(
					grandpa_block_import.clone(),
					in_block_gap(client.clone()),
				),
				babe_block_import,
			),
			recovery_gate.clone(),
			backend.clone(),
		)),
		Some(Box::new(grandpa_block_import.clone())),
		&task_manager.spawn_essential_handle(),
		config.prometheus_registry(),
	);

	let partial_components = sc_service::PartialComponents {
		client: client.clone(),
		backend,
		task_manager,
		import_queue,
		keystore_container,
		select_chain,
		transaction_pool,
		other: (
			grandpa_block_import,
			grandpa_link,
			beefy_voter_links,
			beefy_rpc_links,
			telemetry,
			data_sources,
			recovery_gate,
			babe_link,
			babe_authoring_block_import,
			ledger_metrics_arc,
			storage_format.is_current(),
		),
	};

	Ok(partial_components)
}

/// Builds a new service for a full client.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)]
pub async fn new_full<Network: sc_network::NetworkBackend<Block, <Block as BlockT>::Hash>>(
	config: Configuration,
	epoch_config: MainchainEpochConfig,
	midnight_cfg: MidnightCfg,
	storage_monitor_params: sc_storage_monitor::StorageMonitorParams,
	memory_monitor_params: crate::memory_monitor::MemoryMonitorParams,
	storage_config: StorageInit,
	metrics_push_config: Option<MetricsPushConfig>,
	hwbench: Option<sc_sysinfo::HwBench>,
	tx_filter_config: TxFilterConfig,
	max_finality_subscriptions: u32,
	serve_warp_ledger_sync: bool,
	ledger_state_pruning: Option<u32>,
) -> Result<(TaskManager, Arc<FullBackend>), ServiceError> {
	if !matches!(config.network.sync_mode, sc_network::config::SyncMode::Full) {
		return Err(ServiceError::Other("only --sync full is supported".into()));
	}
	// Refuse a ledger window smaller than an explicit state window before anything is
	// spawned, so the reason reaches the operator (an error from a half-built service is
	// lost in the shutdown of its essential tasks). Without `--state-pruning` the state
	// window is only known once the database is open (an existing archive database
	// restarted without the flag is still archive), so that case is decided below.
	if config.state_pruning.is_some() {
		crate::ledger_gc::window_for(&config.state_pruning, false, ledger_state_pruning)
			.map_err(ServiceError::Other)?;
	}
	let database_source = config.database.clone();
	let new_partial_components =
		new_partial(&config, epoch_config.clone(), midnight_cfg, storage_config, tx_filter_config)?;

	let sc_service::PartialComponents {
		client,
		backend,
		mut task_manager,
		import_queue,
		keystore_container,
		select_chain,
		transaction_pool,
		other:
			(
				block_import,
				grandpa_link,
				beefy_voter_links,
				beefy_rpc_links,
				mut telemetry,
				data_sources,
				warp_ledger_recovery_gate,
				babe_link,
				babe_authoring_block_import,
				ledger_metrics_arc,
				storage_format_current,
			),
	} = new_partial_components;

	let mut net_config = sc_network::config::FullNetworkConfiguration::<_, _, Network>::new(
		&config.network,
		config.prometheus_registry().cloned(),
	);
	let genesis_hash = client.chain_info().genesis_hash;

	let grandpa_protocol_name =
		sc_consensus_grandpa::protocol_standard_name(&genesis_hash, &config.chain_spec);
	let metrics = Network::register_notification_metrics(
		config.prometheus_config.as_ref().map(|cfg| &cfg.registry),
	);
	let peer_store_handle = net_config.peer_store_handle();
	let (grandpa_protocol_config, grandpa_notification_service) =
		sc_consensus_grandpa::grandpa_peers_set_config::<_, Network>(
			grandpa_protocol_name.clone(),
			metrics.clone(),
			Arc::clone(&peer_store_handle),
		);
	net_config.add_notification_protocol(grandpa_protocol_config);

	let prometheus_registry = config.prometheus_registry().cloned();
	let beefy_gossip_proto_name =
		sc_consensus_beefy::gossip_protocol_name(genesis_hash, config.chain_spec.fork_id());
	// `beefy_on_demand_justifications_handler` is given to `beefy-gadget` task to be run,
	// while `beefy_req_resp_cfg` is added to `config.network.request_response_protocols`.
	let (beefy_on_demand_justifications_handler, beefy_req_resp_cfg) =
		sc_consensus_beefy::communication::request_response::BeefyJustifsRequestHandler::new::<
			_,
			Network,
		>(
			&genesis_hash, config.chain_spec.fork_id(), client.clone(), prometheus_registry.clone()
		);

	// enable beefy
	let (beefy_notification_config, beefy_notification_service) =
		sc_consensus_beefy::communication::beefy_peers_set_config::<_, Network>(
			beefy_gossip_proto_name.clone(),
			metrics.clone(),
			Arc::clone(&peer_store_handle),
		);

	net_config.add_notification_protocol(beefy_notification_config);
	net_config.add_request_response_protocol(beefy_req_resp_cfg);

	// Warp ledger-sync: register the request/response protocol that serves / recovers the
	// Midnight ledger arena after warp+state-sync. The server handler is spawned after the network
	// is built; `ledger_sync_protocol_name` is reused by the client driver in the monitor.
	//
	// Nodes serve only when the operator opts in via `--serve-warp-ledger-sync`: arena
	// serialization is the protocol's most CPU-expensive operation. Every node still registers
	// the protocol as a client, so it can recover its own arena.
	let serve_ledger_sync = serve_warp_ledger_sync;
	if serve_warp_ledger_sync && config.role.is_authority() {
		log::warn!(
			"--serve-warp-ledger-sync is enabled on an authority: serializing ledger snapshots \
			 for warp-syncing peers is CPU-expensive and may compete with block authoring and \
			 finality duties"
		);
	}
	let ledger_sync_protocol_name: sc_network::ProtocolName =
		crate::warp_ledger_sync::protocol::ledger_sync_protocol_name(
			genesis_hash,
			config.chain_spec.fork_id(),
		)
		.into();
	let (ledger_sync_handler, ledger_sync_cfg) =
		crate::warp_ledger_sync::server::LedgerSyncRequestHandler::<Block, FullClient, FullBackend>::new::<
			Network,
		>(
			genesis_hash,
			config.chain_spec.fork_id(),
			client.clone(),
			config.network.default_peers_set_num_full as usize,
			serve_ledger_sync,
		);
	net_config.add_request_response_protocol(ledger_sync_cfg);

	let warp_sync = Arc::new(sc_consensus_grandpa::warp_proof::NetworkProvider::new(
		backend.clone(),
		grandpa_link.shared_authority_set().clone(),
		Vec::default(),
	));

	let (network, system_rpc_tx, tx_handler_controller, sync_service, _bitswap_handle) =
		sc_service::build_network(sc_service::BuildNetworkParams {
			config: &config,
			net_config,
			client: client.clone(),
			transaction_pool: transaction_pool.clone(),
			spawn_handle: task_manager.spawn_handle(),
			spawn_essential_handle: task_manager.spawn_essential_handle(),
			import_queue,
			block_announce_validator_builder: None,
			warp_sync_config: Some(WarpSyncConfig::WithProvider(warp_sync)),
			block_relay: None,
			metrics,
			gap_sync_body_policy: None,
		})?;

	// Capture peer_id before network is moved
	let peer_id = network.local_peer_id().to_base58();

	// Warp ledger-sync: `warp_ledger_recovery_gate` (threaded from `new_partial`, where it
	// also gates the import queue) is shared with the monitor (which flips its flags) and the
	// authoring SyncOracle (which reads them).

	// Serve ledger snapshots to warp-syncing peers when opted in via `--serve-warp-ledger-sync`.
	// When not serving, `ledger_sync_handler` is `None` and no server task is spawned.
	if let Some(ledger_sync_handler) = ledger_sync_handler {
		// `spawn_blocking`: on a cache miss the handler serializes + compresses the multi-million
		// node arena synchronously — seconds of CPU work that must not stall the shared async
		// executor the node's other tasks run on. A dedicated thread confines the stall to this
		// protocol (subsequent range requests are served from the memoized blob).
		task_manager.spawn_handle().spawn_blocking(
			"midnight-ledger-sync-server",
			Some("midnight-ledger-sync"),
			ledger_sync_handler.run(),
		);
	}
	// Drive recovery on this node after warp completes (no-op on full sync). Needed by any
	// warp-synced node — authority or not — to repopulate the arena, so it is spawned regardless.
	task_manager.spawn_handle().spawn(
		"midnight-ledger-sync-monitor",
		Some("midnight-ledger-sync"),
		// `BE` and `Network` only appear in bounds, so they must be named explicitly.
		crate::warp_ledger_sync::monitor::run_recovery_monitor::<
			Block,
			FullClient,
			FullBackend,
			dyn sc_network::service::traits::NetworkService,
		>(
			client.clone(),
			sync_service.clone(),
			network.clone(),
			warp_ledger_recovery_gate.clone(),
			ledger_sync_protocol_name.clone(),
		),
	);

	// Ledger storage GC (tagged-root release + arena sweep).
	crate::ledger_gc::try_spawn(
		&task_manager.spawn_handle(),
		client.clone(),
		backend.clone(),
		ledger_metrics_arc.clone(),
		crate::ledger_gc::GcConfig::from_env(
			&config.state_pruning,
			backend.requires_full_sync(),
			ledger_state_pruning,
			storage_format_current,
		)
		.map_err(|e| {
			// Logged as well: an error returned this late is lost in the shutdown of the
			// half-built service's essential tasks.
			log::error!(target: "midnight::ledger_gc", "🛑 {e}");
			ServiceError::Other(e)
		})?,
	);

	if config.offchain_worker.enabled {
		task_manager.spawn_handle().spawn(
			"offchain-workers-runner",
			"offchain-worker",
			sc_offchain::OffchainWorkers::new(sc_offchain::OffchainWorkerOptions {
				runtime_api_provider: client.clone(),
				is_validator: config.role.is_authority(),
				keystore: Some(AuraToBabeMigrationKeystore::new_arc(keystore_container.keystore())),
				offchain_db: backend.offchain_storage(),
				transaction_pool: Some(OffchainTransactionPoolFactory::new(
					transaction_pool.clone(),
				)),
				network_provider: Arc::new(network.clone()),
				enable_http_requests: true,
				custom_extensions: |_| vec![],
			})?
			.run(client.clone(), task_manager.spawn_handle())
			.boxed(),
		);
	}

	let is_offchain_indexing_enabled = config.offchain_worker.indexing_enabled;
	let role = config.role;
	let keystore_path = match &config.keystore {
		sc_service::config::KeystoreConfig::Path { path, .. } => Some(path.clone()),
		_ => None,
	};
	let force_authoring = config.force_authoring;
	// Backoff with some additional time before stall. Around 1 day plus 1 session
	let backoff_authoring_blocks: Option<BackoffAuthoringOnFinalizedHeadLagging<_>> =
		Some(BackoffAuthoringOnFinalizedHeadLagging {
			unfinalized_slack: 15_600_u32,
			..Default::default()
		});

	let name = config.network.node_name.clone();
	let enable_grandpa = !config.disable_grandpa;
	let prometheus_registry = config.prometheus_registry().cloned();
	let prometheus_registry_for_push = prometheus_registry.clone();
	let shared_voter_state = SharedVoterState::empty();

	#[cfg(target_os = "linux")]
	match prometheus_registry
		.as_ref()
		.map(crate::allocator_metrics::AllocatorMetrics::register)
	{
		Some(Ok(metrics)) => task_manager.spawn_handle().spawn(
			"allocator-metrics",
			None,
			metrics.run(crate::allocator_metrics::DEFAULT_INTERVAL),
		),
		Some(Err(err)) => log::error!(
			target: "prometheus",
			"Failed to register allocator metrics: {err}",
		),
		None => {},
	}

	let subscription_metrics =
		prometheus_registry.as_ref().and_then(|r| SubscriptionMetrics::register(r).ok());
	let subscription_tracker =
		SubscriptionTracker::new(max_finality_subscriptions, subscription_metrics);

	let rpc_extensions_builder = {
		let client = client.clone();
		let pool = transaction_pool.clone();
		let backend = backend.clone();
		let shared_voter_state = shared_voter_state.clone();
		let shared_authority_set = grandpa_link.shared_authority_set().clone();
		let justification_stream = grandpa_link.justification_stream();
		let main_chain_follower_data_sources = data_sources.clone();
		let epoch_config = epoch_config.clone();
		let network_for_rpc = network.clone();
		let system_rpc_tx_for_rpc = system_rpc_tx.clone();
		let subscription_tracker = subscription_tracker.clone();

		#[allow(clippy::result_large_err)]
		move |subscription_executor: SubscriptionTaskExecutor| {
			let grandpa = GrandpaDeps {
				shared_voter_state: shared_voter_state.clone(),
				shared_authority_set: shared_authority_set.clone(),
				justification_stream: justification_stream.clone(),
				subscription_executor: subscription_executor.clone(),
				finality_provider: sc_consensus_grandpa::FinalityProofProvider::new_for_service(
					backend.clone(),
					Some(shared_authority_set.clone()),
				),
			};

			let beefy = BeefyDeps {
				beefy_finality_proof_stream: beefy_rpc_links.from_voter_justif_stream.clone(),
				beefy_best_block_stream: beefy_rpc_links.from_voter_best_beefy_stream.clone(),
				subscription_executor,
			};

			let deps = crate::rpc::FullDeps {
				client: client.clone(),
				pool: pool.clone(),
				grandpa,
				beefy,
				main_chain_follower_data_sources: main_chain_follower_data_sources.clone(),
				time_source: Arc::new(SystemTimeSource),
				main_chain_epoch_config: epoch_config.clone(),
				backend: backend.clone(),
				network: network_for_rpc.clone(),
				system_rpc_tx: system_rpc_tx_for_rpc.clone(),
				subscription_tracker: subscription_tracker.clone(),
			};
			crate::rpc::create_full(deps).map_err(Into::into)
		}
	};

	let _rpc_handlers = sc_service::spawn_tasks(sc_service::SpawnTasksParams {
		network: network.clone(),
		client: client.clone(),
		keystore: AuraToBabeMigrationKeystore::new_arc(keystore_container.keystore()),
		task_manager: &mut task_manager,
		transaction_pool: transaction_pool.clone(),
		rpc_builder: Box::new(rpc_extensions_builder),
		backend: backend.clone(),
		system_rpc_tx,
		tx_handler_controller,
		sync_service: sync_service.clone(),
		config,
		telemetry: telemetry.as_mut(),
		tracing_execute_block: None,
	})?;

	if let Some(hwbench) = hwbench {
		sc_sysinfo::print_hwbench(&hwbench);
		match MIDNIGHT_REFERENCE_HARDWARE.check_hardware(&hwbench, false) {
			Err(err) if role.is_authority() => {
				log::warn!(
					"⚠️  The hardware does not meet the minimal requirements {} for role 'Authority'.",
					err
				);
			},
			_ => {},
		}

		if let Some(ref mut telemetry) = telemetry {
			let telemetry_handle = telemetry.handle();
			task_manager.spawn_handle().spawn(
				"telemetry_hwbench",
				None,
				sc_sysinfo::initialize_hwbench_telemetry(telemetry_handle, hwbench),
			);
		}
	}

	if role.is_authority() {
		crate::session_key_check::log_session_keys(
			&*keystore_container.keystore(),
			keystore_path.as_deref(),
		);

		let sc_slot_config = sidechain_slots::runtime_api_client::slot_config(&*client)
			.map_err(sp_blockchain::Error::from)?;
		let time_source = Arc::new(SystemTimeSource);
		let babe_key_readiness_epoch_config = epoch_config.clone();
		let inherent_config =
			CreateInherentDataConfig::new(epoch_config, sc_slot_config.clone(), time_source)
				.map_err(|e| {
					log::error!(target: "midnight", "Incoherent consensus timing configuration: {e}");
					ServiceError::Other(format!("incoherent consensus timing configuration: {e}"))
				})?;

		// A `ProposalCIDP` supplies the partner-chains inherents plus the slot/timestamp both slot
		// workers require. Each worker gets its own instance.
		let make_proposal_cidp = || {
			ProposalCIDP::new(
				inherent_config.clone(),
				client.clone(),
				data_sources.mc_hash.clone(),
				data_sources.authority_selection.clone(),
				data_sources.cnight_observation.clone(),
				data_sources.federated_authority_observation.clone(),
				data_sources.bridge.clone(),
			)
		};

		// --- AURA authoring worker (active before the consensus flip) ---
		let aura_proposer_factory = {
			let basic = sc_basic_authorship::ProposerFactory::new(
				task_manager.spawn_handle(),
				client.clone(),
				transaction_pool.clone(),
				prometheus_registry.as_ref(),
				telemetry.as_ref().map(|x| x.handle()),
			);
			let pc: PartnerChainsProposerFactory<_, _, McHashInherentDigest> =
				PartnerChainsProposerFactory::new(basic);
			// Attach a BABE `SecondaryPlain` pre-runtime digest to every AURA block this node
			// authors: `pallet-consensus-engine` requires it from the block that activates it.
			crate::babe_pre_digest_proposer::BabePreDigestProposerFactory::new(pc, client.clone())
		};

		let aura_worker = sc_consensus_aura::start_aura::<AuraPair, _, _, _, _, _, _, _, _, _, _>(
			StartAuraParams {
				slot_duration: sc_slot_config.slot_duration,
				client: client.clone(),
				select_chain: select_chain.clone(),
				// Own AURA blocks get the same zero BABE weight as imported ones.
				block_import: AuraWeightBlockImport::new(
					block_import,
					in_block_gap(client.clone()),
				),
				proposer_factory: aura_proposer_factory,
				create_inherent_data_providers: make_proposal_cidp(),
				force_authoring,
				backoff_authoring_blocks: backoff_authoring_blocks.clone(),
				keystore: AuraToBabeMigrationKeystore::new_arc(keystore_container.keystore()),
				// Wrapping oracles: no AURA authoring until the warp-recovered ledger is verified
				// (a no-op on full sync), nor while the best block's state selects BABE.
				sync_oracle: crate::babe_authoring::EngineGatedSyncOracle::new(
					crate::warp_ledger_sync::oracle::MidnightSyncOracle::new(
						sync_service.clone(),
						warp_ledger_recovery_gate.clone(),
					),
					crate::babe_authoring::aura_authoring_gate(client.clone()),
				),
				justification_sync_link: sync_service.clone(),
				block_proposal_slot_portion: SlotProportion::new(2f32 / 3f32),
				max_block_proposal_slot_portion: None,
				telemetry: telemetry.as_ref().map(|x| x.handle()),
				compatibility_mode: Default::default(),
			},
		)?;

		// --- BABE authoring worker (active after the consensus flip) ---
		// No pre-digest shim here: the BABE slot worker adds its own pre-runtime digest.
		let babe_proposer_factory: PartnerChainsProposerFactory<_, _, McHashInherentDigest> =
			PartnerChainsProposerFactory::new(sc_basic_authorship::ProposerFactory::new(
				task_manager.spawn_handle(),
				client.clone(),
				transaction_pool.clone(),
				prometheus_registry.as_ref(),
				telemetry.as_ref().map(|x| x.handle()),
			));

		let babe_worker = sc_consensus_babe::start_babe(sc_consensus_babe::BabeParams {
			keystore: AuraToBabeMigrationKeystore::new_arc(keystore_container.keystore()),
			client: client.clone(),
			select_chain,
			env: babe_proposer_factory,
			block_import: babe_authoring_block_import,
			// Same wrapping oracles as AURA, gated on the best block's state selecting BABE.
			sync_oracle: crate::babe_authoring::EngineGatedSyncOracle::new(
				crate::warp_ledger_sync::oracle::MidnightSyncOracle::new(
					sync_service.clone(),
					warp_ledger_recovery_gate.clone(),
				),
				crate::babe_authoring::babe_authoring_gate(client.clone(), babe_link.clone()),
			),
			justification_sync_link: sync_service.clone(),
			create_inherent_data_providers: make_proposal_cidp(),
			force_authoring,
			backoff_authoring_blocks,
			babe_link: babe_link.clone(),
			block_proposal_slot_portion: SlotProportion::new(2f32 / 3f32),
			max_block_proposal_slot_portion: None,
			telemetry: telemetry.as_ref().map(|x| x.handle()),
		})?;

		let authoring = crate::babe_authoring::run_authoring_workers(aura_worker, babe_worker);

		// Authoring is essential: if it stops, the service goes down with it.
		task_manager.spawn_essential_handle().spawn_blocking(
			"block-authoring",
			Some("block-authoring"),
			authoring,
		);

		task_manager.spawn_handle().spawn(
			"committee-membership-watch",
			None,
			crate::committee_membership::watch(client.clone(), keystore_container.keystore()),
		);

		// Report whether this validator holds a BABE key registered on Cardano, so
		// operators can fix their keystore before the switch to BABE consensus.
		// Remove after mainnet switch to BABE.
		match prometheus_registry.as_ref().map(BabeKeyMetrics::register) {
			Some(Ok(metrics)) => {
				let candidates = ProbeCandidatesDataSource::new(
					client.clone(),
					data_sources.authority_selection.clone(),
					babe_key_readiness_epoch_config,
					Arc::new(SystemTimeSource),
				);
				let probe = BabeKeyProbe::new(Arc::new(candidates), keystore_container.keystore());

				task_manager.spawn_handle().spawn(
					"babe-key-readiness",
					None,
					babe_key_readiness::reporter::run(
						probe,
						metrics,
						babe_key_readiness::reporter::DEFAULT_PROBE_INTERVAL,
					),
				);
			},
			Some(Err(err)) => log::error!(
				target: "prometheus",
				"Failed to register BABE key readiness metric: {err}",
			),
			None => log::debug!(
				target: "prometheus",
				"No Prometheus registry available; not reporting BABE key readiness",
			),
		}
	}
	// Non-authorities need no authoring gate: the epoch tree they need to *import* the first BABE
	// block is seeded on the import path by `BabeEpochSeeder` (see `EngineDispatchVerifier`).

	if enable_grandpa {
		// if the node isn't actively participating in consensus then it doesn't
		// need a keystore, regardless of which protocol we use below.
		let keystore = if role.is_authority() { Some(keystore_container.keystore()) } else { None };

		// beefy is enabled if its notification service exists
		let justifications_protocol_name = beefy_on_demand_justifications_handler.protocol_name();
		let network_params = sc_consensus_beefy::BeefyNetworkParams {
			network: Arc::new(network.clone()),
			sync: sync_service.clone(),
			gossip_protocol_name: beefy_gossip_proto_name,
			justifications_protocol_name,
			notification_service: beefy_notification_service,
			_phantom: core::marker::PhantomData::<Block>,
		};
		let payload_provider = crate::payload::MmrRootAndBeefyStakesProvder::new(client.clone());
		let beefy_params = sc_consensus_beefy::BeefyParams {
			client: client.clone(),
			backend: backend.clone(),
			payload_provider,
			runtime: client.clone(),
			key_store: keystore.clone(),
			network_params,
			min_block_delta: 8,
			prometheus_registry: prometheus_registry.clone(),
			links: beefy_voter_links,
			on_demand_justifications_handler: beefy_on_demand_justifications_handler,
			is_authority: role.is_authority(),
		};

		let gadget =
			sc_consensus_beefy::start_beefy_gadget::<_, _, _, _, _, _, _, BeefyId>(beefy_params);

		// BEEFY is part of consensus, if it fails we'll bring the node down with it to make
		// sure it is noticed.
		task_manager
			.spawn_essential_handle()
			.spawn_blocking("beefy-gadget", None, gadget);

		// When offchain indexing is enabled, MMR gadget should also run.
		if is_offchain_indexing_enabled {
			task_manager.spawn_essential_handle().spawn_blocking(
				"mmr-gadget",
				None,
				MmrGadget::start(
					client.clone(),
					backend.clone(),
					sp_mmr_primitives::INDEXING_PREFIX.to_vec(),
				),
			);
		}

		let grandpa_config = sc_consensus_grandpa::Config {
			// FIXME #1578 make this available through chainspec
			gossip_duration: Duration::from_millis(333),
			justification_generation_period: GRANDPA_JUSTIFICATION_PERIOD,
			name: Some(name.clone()),
			observer_enabled: false,
			keystore,
			local_role: role,
			telemetry: telemetry.as_ref().map(|x| x.handle()),
			protocol_name: grandpa_protocol_name,
		};

		// start the full GRANDPA voter
		// NOTE: non-authorities could run the GRANDPA observer protocol, but at
		// this point the full voter should provide better guarantees of block
		// and vote data availability than the observer. The observer has not
		// been tested extensively yet and having most nodes in a network run it
		// could lead to finality stalls.
		let grandpa_config = sc_consensus_grandpa::GrandpaParams {
			config: grandpa_config,
			link: grandpa_link,
			network,
			sync: Arc::new(sync_service),
			notification_service: grandpa_notification_service,
			voting_rule: sc_consensus_grandpa::VotingRulesBuilder::default().build(),
			prometheus_registry,
			shared_voter_state,
			telemetry: telemetry.as_ref().map(|x| x.handle()),
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(transaction_pool),
		};

		// the GRANDPA voter task is considered infallible, i.e.
		// if it fails we take down the service with it.
		task_manager.spawn_essential_handle().spawn_blocking(
			"grandpa-voter",
			None,
			sc_consensus_grandpa::run_grandpa_voter(grandpa_config)?,
		);
	}

	if let Some(database_path) = database_source.path() {
		sc_storage_monitor::StorageMonitorService::try_spawn(
			storage_monitor_params,
			database_path.to_path_buf(),
			&task_manager.spawn_essential_handle(),
		)
		.map_err(|e| ServiceError::Application(e.into()))?;
	}

	crate::memory_monitor::MemoryMonitorService::try_spawn(
		memory_monitor_params,
		&task_manager.spawn_essential_handle(),
	)
	.map_err(|e| ServiceError::Application(e.into()))?;

	// Spawn Prometheus metrics push task if configured
	if let Some(mut push_config) = metrics_push_config {
		if let Some(registry) = prometheus_registry_for_push {
			// Fill in node identity from the Configuration and network
			push_config.peer_id = peer_id.clone();
			push_config.node_name = name.clone();

			task_manager.spawn_handle().spawn(
				"prometheus-push",
				None,
				run_metrics_push_task(registry, push_config),
			);
		} else {
			log::warn!(
				"Prometheus push endpoint configured but no Prometheus registry available. \
				 Enable Prometheus with --prometheus-port to use push functionality."
			);
		}
	}

	Ok((task_manager, backend))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parse_genesis_extrinsics_valid_hex() {
		let values = vec![
			serde_json::Value::String("deadbeef".into()),
			serde_json::Value::String("cafebabe".into()),
		];
		let result = parse_genesis_extrinsic_values(&values).unwrap();
		assert_eq!(result, vec![vec![0xde, 0xad, 0xbe, 0xef], vec![0xca, 0xfe, 0xba, 0xbe]]);
	}

	#[test]
	fn parse_genesis_extrinsics_non_string_first_position() {
		let values = vec![serde_json::json!(42), serde_json::Value::String("deadbeef".into())];
		let result = parse_genesis_extrinsic_values(&values);
		assert!(result.is_err());
		let err = result.unwrap_err().to_string();
		assert!(err.contains("extrinsic not a string"), "unexpected error: {err}");
	}

	#[test]
	fn parse_genesis_extrinsics_non_string_middle_position() {
		let values = vec![
			serde_json::Value::String("deadbeef".into()),
			serde_json::Value::Null,
			serde_json::Value::String("cafebabe".into()),
		];
		let result = parse_genesis_extrinsic_values(&values);
		assert!(result.is_err());
		let err = result.unwrap_err().to_string();
		assert!(err.contains("extrinsic not a string"), "unexpected error: {err}");
	}

	#[test]
	fn parse_genesis_extrinsics_invalid_hex_last_position() {
		let values = vec![
			serde_json::Value::String("deadbeef".into()),
			serde_json::Value::String("cafebabe".into()),
			serde_json::Value::String("not_valid_hex".into()),
		];
		let result = parse_genesis_extrinsic_values(&values);
		assert!(result.is_err());
		let err = result.unwrap_err().to_string();
		assert!(err.contains("error decoding extrinsic as hex"), "unexpected error: {err}");
	}

	#[test]
	fn parse_genesis_extrinsics_empty_array() {
		let values: Vec<serde_json::Value> = vec![];
		let result = parse_genesis_extrinsic_values(&values).unwrap();
		assert!(result.is_empty());
	}
}
