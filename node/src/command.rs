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

#![allow(clippy::result_large_err)]

use crate::{
	cfg::{Cfg, midnight_cfg::StorageSeparation},
	cli::{Cli, RunMidnight, Subcommand},
	filtering_pool::TxFilterConfig,
	genesis::{
		creation::{
			cnight_genesis::generate_cnight_genesis,
			federated_authority_genesis::generate_federated_authority_genesis,
			ics_genesis::{IcsAddresses, generate_ics_genesis},
			permissioned_candidates_genesis::{
				PcChainConfig, PermissionedCandidatesAddresses,
				generate_permissioned_candidates_genesis,
			},
			reserve_genesis::{ReserveAddresses, generate_reserve_genesis},
		},
		verification::{
			verify_auth_script_common, verify_federated_authority_auth_script,
			verify_genesis_message, verify_genesis_timestamp, verify_ics_auth_script,
			verify_ledger_state_genesis, verify_permissioned_candidates_auth_script,
			verify_reserve_auth_script,
		},
	},
	reference_hardware::MIDNIGHT_REFERENCE_HARDWARE,
	service::{self, StorageInit},
};
use clap::Parser;
use midnight_node_runtime::Block;
use midnight_primitives_cnight_observation::CNightAddresses;
use midnight_primitives_federated_authority_observation::FederatedAuthorityAddresses;
use sc_cli::{CliConfiguration, LoggerBuilder, RunCmd, SubstrateCli};
use sc_keystore::LocalKeystore;
use sc_service::{BasePath, PartialComponents, config::KeystoreConfig};
use sidechain_domain::mainchain_epoch::MainchainEpochConfig;
use sp_core::{
	ByteArray, Pair,
	crypto::key_types::{
		AURA as AURA_KEY_TYPE, BABE as BABE_KEY_TYPE, BEEFY as BEEFY_KEY_TYPE,
		GRANDPA as GRANDPA_KEY_TYPE,
	},
	offchain::KeyTypeId,
};
use sp_keystore::KeystorePtr;

#[cfg(feature = "runtime-benchmarks")]
use {
	crate::benchmarking::{RemarkBuilder, inherent_benchmark_data},
	frame_benchmarking_cli::*,
	sp_runtime::traits::HashingFor,
};

pub(crate) fn safe_exit(code: i32) -> ! {
	use std::io::Write;
	let _ = std::io::stdout().lock().flush();
	let _ = std::io::stderr().lock().flush();
	std::process::exit(code)
}

/// Refuse to run chain-affecting operations when the binary was built with
/// `--features runtime-benchmarks`. The benchmarking runtime relaxes origin
/// checks and exposes helper extrinsics, so it must never be used against a
/// real chain. The `benchmark` subcommand bypasses this guard.
fn bail_if_runtime_benchmarks(context: &str) {
	if cfg!(feature = "runtime-benchmarks") {
		eprintln!(
			"error: this binary was built with `--features runtime-benchmarks` and must not be used for {context}. \
			 Rebuild without that feature, or use the `benchmark` subcommand."
		);
		safe_exit(1);
	}
}

/// Parse and run command line arguments
pub fn run() -> sc_cli::Result<()> {
	let first_arg_char = std::env::args().nth(1).map(|arg| arg.chars().next());
	let subcommand_used = first_arg_char.is_some() && first_arg_char != Some(Some('-'));

	match Cli::try_parse() {
		Ok(cli) => {
			// Needs no node config, so it skips `get_cfg`.
			#[cfg(feature = "try-runtime")]
			if let Subcommand::TryRuntime(ref cmd) = cli.subcommand {
				sc_cli::LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("info".to_string()))
					.init()?;
				return cmd.run();
			}
			let cfg = get_cfg(false)?;
			run_subcommand(cli.subcommand, cfg)
		},
		Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => {
			// Only show current config settings for main command. `RunMidnight` (not bare
			// `RunCmd`) so Midnight-specific run flags show up in the help text.
			if !subcommand_used {
				if std::env::args().any(|a| a == "--help") {
					let _ = RunMidnight::try_parse_from(["midnight-node", "--help"])
						.unwrap_err()
						.print();
					Cfg::help();
				} else {
					let _ =
						RunMidnight::try_parse_from(["midnight-node", "-h"]).unwrap_err().print();
				}
			}
			let _ = e.print();
			safe_exit(e.exit_code())
		},
		Err(e) if e.kind() == clap::error::ErrorKind::DisplayVersion => e.exit(),
		Err(e) => {
			// Only show current config settings for main command.
			if !subcommand_used {
				let cfg = get_cfg(true)?;
				match run_node(cfg) {
					res @ Ok(_) => res,
					Err(e) => {
						eprintln!("error: {e:?}");
						safe_exit(1)
					},
				}
			} else {
				eprintln!("{e}");
				safe_exit(2)
			}
		},
	}
}

fn get_cfg(validate: bool) -> sc_cli::Result<Cfg> {
	let cfg = if validate { Cfg::new() } else { Cfg::new_no_validation() };
	let cfg = cfg.map_err(|e| {
		let msg = format!("configuration error: {e}");
		eprintln!("{}", msg);
		Cfg::help();
		sc_cli::Error::Input(msg)
	})?;

	if cfg.meta_cfg.show_config {
		Cfg::help();
	}

	Ok(cfg)
}

const MAX_GENESIS_STATE_BYTES: usize = 256 * 1024 * 1024; // 256 MiB

fn decode_genesis_state(
	properties: &serde_json::Map<String, serde_json::Value>,
) -> sc_cli::Result<Vec<u8>> {
	let genesis_value = properties.get("genesis_state").ok_or_else(|| {
		sc_cli::Error::Input("chain spec properties missing required 'genesis_state' key".into())
	})?;

	let genesis_state_hex = genesis_value
		.as_str()
		.ok_or_else(|| sc_cli::Error::Input("'genesis_state' property must be a string".into()))?;

	let genesis_state = hex::decode(genesis_state_hex)
		.map_err(|e| sc_cli::Error::Input(format!("'genesis_state' contains invalid hex: {e}")))?;

	if genesis_state.len() > MAX_GENESIS_STATE_BYTES {
		return Err(sc_cli::Error::Input(format!(
			"genesis state size ({} bytes) exceeds maximum allowed ({} bytes)",
			genesis_state.len(),
			MAX_GENESIS_STATE_BYTES,
		)));
	}

	Ok(genesis_state)
}

fn run_node(cfg: Cfg) -> sc_cli::Result<()> {
	bail_if_runtime_benchmarks("running a node");
	let run_midnight = RunMidnight::try_parse_from(cfg.substrate_cfg.clone().argv())
		.map_err(|e| sc_cli::Error::Input(format!("invalid node run arguments: {e}")))?;
	let run_cmd: RunCmd = cfg.substrate_cfg.clone().apply_overrides_to_run_cmd(
		run_midnight.run.clone(),
		&Cfg::safe_read_opts().map_err(|e| sc_cli::Error::Input(e.to_string()))?,
	)?;
	let tx_filter_config = if run_midnight.filter_deploy_txs {
		TxFilterConfig::enabled()
	} else {
		TxFilterConfig::disabled()
	};

	if cfg.midnight_cfg.wipe_chain_state
		&& let Some(base_path) = run_cmd.base_path()?
	{
		crate::util::remove_dir_contents(base_path.path())
			.map_err(|e| sc_cli::Error::Application(Box::new(e)))?;
	}

	let base_path = run_cmd
		.shared_params()
		.base_path()?
		.unwrap_or_else(|| BasePath::from_project("", "", "midnight-node"));

	#[cfg(target_os = "linux")]
	let landlock_writable: Option<Vec<std::path::PathBuf>> = cfg
		.midnight_cfg
		.landlock
		.then(|| {
			let keystore = run_cmd.keystore_params.keystore_path.clone();
			let node_key_dir = (run_cmd.network_params.node_key_params.node_key_file.as_deref())
				.and_then(|f| f.parent().map(|p| p.to_path_buf()));
			// Landlock skips missing paths, so create the ones the node would create later.
			for dir in std::iter::once(base_path.path()).chain(keystore.as_deref()) {
				std::fs::create_dir_all(dir)?;
			}
			Ok::<_, std::io::Error>(
				[base_path.path().to_path_buf(), std::env::temp_dir(), "/dev/null".into()]
					.into_iter()
					.chain(keystore)
					.chain(node_key_dir)
					.collect(),
			)
		})
		.transpose()?;
	#[cfg(target_os = "linux")]
	let landlock_status = landlock_writable
		.as_deref()
		.map(crate::landlock::restrict)
		.transpose()
		.map_err(|e| sc_cli::Error::Input(format!("landlock: {e}")))?;
	#[cfg(target_os = "linux")]
	let landlock_readable: Vec<std::path::PathBuf> =
		cfg.midnight_cfg.ssl_root_cert.iter().map(Into::into).collect();

	let runner = cfg.create_runner(&run_cmd)?;

	#[cfg(target_os = "linux")]
	match landlock_status {
		Some(landlock::RulesetStatus::NotEnforced) => {
			log::warn!("Landlock is not supported by this kernel; the node runs unsandboxed")
		},
		Some(status) => log::info!("Landlock filesystem sandbox: {status:?}"),
		None => log::warn!("Landlock sandbox disabled by config"),
	}
	let chain_id = run_cmd.shared_params().chain_id(run_cmd.shared_params().is_dev());
	let chain_spec = cfg.load_spec(&chain_id)?;
	let config_dir = base_path.config_dir(chain_spec.id());

	let properties = chain_spec.properties();
	let genesis_state = decode_genesis_state(&properties)?;
	let ledger_db_path = base_path.path().join("ledger_storage");
	let mut db_paths: Vec<std::path::PathBuf> = Vec::new();
	if matches!(cfg.midnight_cfg.storage_separation, StorageSeparation::Separate) {
		db_paths.push(ledger_db_path.clone());
	}
	let storage_config = StorageInit {
		separation: cfg.midnight_cfg.storage_separation,
		db_path: ledger_db_path,
		genesis_state,
		cache_size: cfg.midnight_cfg.storage_cache_size,
	};

	let keystore: KeystorePtr = {
		let res = run_cmd.keystore_params().unwrap().keystore_config(&config_dir)?;
		if let KeystoreConfig::Path { path, password } = res {
			LocalKeystore::open(path, password)?.into()
		} else {
			panic!("InMemory Keystore not supported")
		}
	};

	if let Some(seed_file) = &cfg.midnight_cfg.aura_seed_file {
		let seed = std::fs::read_to_string(seed_file).map_err(|e| {
			sc_cli::Error::Input(format!(
				"error when reading AURA seed file at {seed_file}. Error: {e}"
			))
		})?;
		let seed = seed.trim();
		let (keypair, _) = sp_core::sr25519::Pair::from_string_with_seed(seed, None)
			.map_err(|e| sc_cli::Error::Input(format!("Invalid AURA seed: {e}")))?;
		keystore
			.insert(AURA_KEY_TYPE, seed, &keypair.public().to_raw_vec())
			.map_err(|_| {
				sc_cli::Error::Application(
					format!("failed to insert AURA key from {seed_file} into the keystore").into(),
				)
			})?;
		log::info!("AURA pubkey: {}", keypair.public())
	}

	if let Some(seed_file) = &cfg.midnight_cfg.babe_seed_file {
		let seed = std::fs::read_to_string(seed_file).map_err(|e| {
			sc_cli::Error::Input(format!(
				"error when reading BABE seed file at {seed_file}. Error: {e}"
			))
		})?;
		let seed = seed.trim();
		let (keypair, _) = sp_core::sr25519::Pair::from_string_with_seed(seed, None)
			.map_err(|e| sc_cli::Error::Input(format!("Invalid BABE seed: {e}")))?;
		keystore
			.insert(BABE_KEY_TYPE, seed, &keypair.public().to_raw_vec())
			.map_err(|_| {
				sc_cli::Error::Application(
					format!("failed to insert BABE key from {seed_file} into the keystore").into(),
				)
			})?;
		log::info!("BABE pubkey: {}", keypair.public())
	}

	if let Some(seed_file) = &cfg.midnight_cfg.grandpa_seed_file {
		let seed = std::fs::read_to_string(seed_file).map_err(|e| {
			sc_cli::Error::Input(format!(
				"error when reading GRANDPA seed file at {seed_file}. Error: {e}"
			))
		})?;
		let seed = seed.trim();
		let (keypair, _) = sp_core::ed25519::Pair::from_string_with_seed(seed, None)
			.map_err(|e| sc_cli::Error::Input(format!("Invalid GRANDPA seed: {e}")))?;
		keystore
			.insert(GRANDPA_KEY_TYPE, seed, &keypair.public().to_raw_vec())
			.map_err(|_| {
				sc_cli::Error::Application(
					format!("failed to insert GRANDPA key from {seed_file} into the keystore")
						.into(),
				)
			})?;
		log::info!("GRANDPA pubkey: {}", keypair.public())
	}

	if let Some(seed_file) = &cfg.midnight_cfg.cross_chain_seed_file {
		let seed = std::fs::read_to_string(seed_file).map_err(|e| {
			sc_cli::Error::Input(format!(
				"error when reading CROSS_CHAIN seed file at {seed_file}. Error: {e}"
			))
		})?;
		let seed = seed.trim();
		let (keypair, _) = sp_core::ecdsa::Pair::from_string_with_seed(seed, None)
			.map_err(|e| sc_cli::Error::Input(format!("Invalid CROSS_CHAIN seed: {e}")))?;
		keystore
			.insert(KeyTypeId(*b"crch"), seed, &keypair.public().to_raw_vec())
			.map_err(|_| {
				sc_cli::Error::Application(
					format!("failed to insert CROSS_CHAIN key from {seed_file} into the keystore")
						.into(),
				)
			})?;
		log::info!("CROSS_CHAIN pubkey: {}", keypair.public())
	}

	if let Some(seed_file) = &cfg.midnight_cfg.beefy_seed_file {
		let seed = std::fs::read_to_string(seed_file).map_err(|e| {
			sc_cli::Error::Input(format!(
				"error when reading BEEFY seed file at {seed_file}. Error: {e}"
			))
		})?;
		let seed = seed.trim();
		let (keypair, _) = sp_core::ecdsa::Pair::from_string_with_seed(seed, None)
			.map_err(|e| sc_cli::Error::Input(format!("Invalid BEEFY seed: {e}")))?;
		keystore
			.insert(BEEFY_KEY_TYPE, seed, &keypair.public().to_raw_vec())
			.map_err(|_| {
				sc_cli::Error::Application(
					format!("failed to insert BEEFY key from {seed_file} into the keystore").into(),
				)
			})?;
		log::info!("BEEFY pubkey: {}", keypair.public())
	}

	db_paths.extend(runner.config().database.path().map(std::path::Path::to_path_buf));

	let run_result = runner.run_node_until_exit(|config| async move {
		let epoch_config: MainchainEpochConfig = cfg.midnight_cfg.clone().into();
		let midnight_cfg = cfg.midnight_cfg.clone();
		let hwbench = (!run_midnight.no_hardware_benchmarks)
			.then(|| {
				config.database.path().map(|database_path| {
					let _ = std::fs::create_dir_all(database_path);
					sc_sysinfo::gather_hwbench(Some(database_path), &MIDNIGHT_REFERENCE_HARDWARE)
				})
			})
			.flatten();

		// Build Prometheus push config if endpoint is configured
		log::debug!(
			"Prometheus push endpoint config: {:?}",
			cfg.midnight_cfg.prometheus_push_endpoint
		);
		let metrics_push_config =
			cfg.midnight_cfg.prometheus_push_endpoint.as_ref().map(|endpoint| {
				crate::metrics_push::MetricsPushConfig {
					endpoint: endpoint.clone(),
					interval: std::time::Duration::from_secs(
						cfg.midnight_cfg.prometheus_push_interval_secs.unwrap_or(15),
					),
					job_name: cfg
						.midnight_cfg
						.prometheus_push_job_name
						.clone()
						.unwrap_or_else(|| "midnight-node".to_string()),
					// Filled in by service::new_full from the Configuration
					peer_id: String::new(),
					node_name: String::new(),
				}
			});

		//For litep2p use `sc_network::Litep2pNetworkBackend<_, _>``
		let task_manager = service::new_full::<sc_network::NetworkWorker<_, _>>(
			config,
			epoch_config,
			midnight_cfg,
			cfg.storage_monitor_params_cfg.into(),
			cfg.memory_monitor_cfg.into(),
			storage_config,
			metrics_push_config,
			hwbench,
			tx_filter_config,
			run_midnight.rpc_max_finality_subscriptions,
			run_midnight.serve_warp_ledger_sync,
		)
		.await
		.map_err(sc_cli::Error::Service)?;

		#[cfg(target_os = "linux")]
		if let Some(writable) = &landlock_writable {
			match crate::landlock::restrict_reads(landlock_readable, writable) {
				Ok(status) => log::info!("Landlock read sandbox: {status:?}"),
				Err(e) => {
					log::warn!("Landlock read sandbox not applied, reads stay unrestricted: {e}")
				},
			}
		}

		Ok(task_manager)
	});

	// Explicitly release global ledger storage on shutdown.
	midnight_node_ledger::shutdown_default_storage();

	let deadline = std::time::Instant::now() + DB_CLOSE_TIMEOUT;
	for db_path in &db_paths {
		wait_for_db_close(db_path, deadline);
	}

	run_result
}

/// Leaves the node 5 s to stop within the 30 s that Kubernetes allows between SIGTERM and SIGKILL
/// by default (`terminationGracePeriodSeconds`).
const DB_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);
const DB_CLOSE_REPORT_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// Blocks until parity-db at `db_path` has finished closing, or `deadline` passes.
///
/// The last reference to the database can be dropped on another thread after
/// `run_node_until_exit` returns: the RPC server shuts its dedicated runtime down with
/// `shutdown_background`, and its tasks hold the client. If the process exits while that
/// `Drop` is still flushing queued commits, they are lost. parity-db releases its `flock` on
/// the lock file only once the flush is done, and a second `flock` on the same file conflicts
/// even within one process, so acquiring it means the database is closed. On filesystems that
/// emulate `flock` with POSIX locks (e.g. NFS) the lock is granted at once and this does not wait.
fn wait_for_db_close(db_path: &std::path::Path, deadline: std::time::Instant) {
	let lock_file = match std::fs::File::open(db_path.join("lock")) {
		Ok(file) => file,
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
		Err(e) => {
			log::warn!("Cannot check whether database at {} is closed: {e}", db_path.display());
			return;
		},
	};
	let started = std::time::Instant::now();
	let mut reported = false;
	loop {
		match lock_file.try_lock() {
			Ok(()) => return,
			Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
				if !reported && started.elapsed() >= DB_CLOSE_REPORT_AFTER {
					log::info!("Waiting for database at {} to close", db_path.display());
					reported = true;
				}
				std::thread::sleep(std::time::Duration::from_millis(10));
			},
			Err(std::fs::TryLockError::WouldBlock) => {
				log::warn!(
					"Database at {} still open after {:?}; exiting without waiting for it to close",
					db_path.display(),
					started.elapsed()
				);
				return;
			},
			Err(std::fs::TryLockError::Error(e)) => {
				log::warn!("Cannot check whether database at {} is closed: {e}", db_path.display());
				return;
			},
		}
	}
}

/// The parity-dbs a subcommand opens through `service::new_partial` with `config`.
fn subcommand_db_paths(
	config: &sc_service::Configuration,
	separation: StorageSeparation,
) -> Vec<std::path::PathBuf> {
	let mut db_paths: Vec<_> =
		config.database.path().map(std::path::Path::to_path_buf).into_iter().collect();
	if matches!(separation, StorageSeparation::Separate) {
		db_paths.push(config.base_path.path().join("ledger_storage"));
	}
	db_paths
}

/// Drops the process-global ledger storage, which keeps the ledger database (and with unified
/// storage the chain database) open, then waits for `db_paths` to close.
fn close_subcommand_dbs(
	result: sc_cli::Result<()>,
	db_paths: &[std::path::PathBuf],
) -> sc_cli::Result<()> {
	midnight_node_ledger::drop_all_default_storage();
	let deadline = std::time::Instant::now() + DB_CLOSE_TIMEOUT;
	for db_path in db_paths {
		wait_for_db_close(db_path, deadline);
	}
	result
}

/// Returns the CFG_PRESET from environment, defaulting to "dev"
fn get_cfg_preset() -> String {
	std::env::var("CFG_PRESET").unwrap_or_else(|_| "dev".to_string())
}

/// Returns the res/<cfg_preset> directory path
fn get_res_preset_dir() -> std::path::PathBuf {
	std::path::PathBuf::from("res").join(get_cfg_preset())
}

/// Extracts and hex-decodes the `genesis_state` value from chain spec properties.
fn genesis_state_from_properties(
	properties: &serde_json::Map<String, serde_json::Value>,
) -> sc_cli::Result<Vec<u8>> {
	let hex_str = properties
		.get("genesis_state")
		.ok_or_else(|| sc_cli::Error::Input("chain spec missing 'genesis_state' property".into()))?
		.as_str()
		.ok_or_else(|| sc_cli::Error::Input("'genesis_state' property is not a string".into()))?;
	hex::decode(hex_str)
		.map_err(|e| sc_cli::Error::Input(format!("invalid hex in 'genesis_state': {e}")))
}

/// Returns the genesis state from a chain spec's properties.
fn genesis_state_from_chain_spec(
	chain_spec: &dyn sc_service::ChainSpec,
) -> sc_cli::Result<Vec<u8>> {
	genesis_state_from_properties(&chain_spec.properties())
}

/// Builds a `StorageInit` from the chain spec's genesis state.
fn storage_init_from_chain_spec(
	config: &sc_service::Configuration,
	cache_size: usize,
	separation: StorageSeparation,
) -> sc_cli::Result<StorageInit> {
	let db_path = config.base_path.path().join("ledger_storage");
	Ok(StorageInit {
		separation,
		cache_size,
		genesis_state: genesis_state_from_chain_spec(&*config.chain_spec)?,
		db_path,
	})
}

fn run_subcommand(subcommand: Subcommand, cfg: Cfg) -> sc_cli::Result<()> {
	let epoch_config: MainchainEpochConfig = cfg.midnight_cfg.clone().into();
	let cache_size = cfg.midnight_cfg.storage_cache_size;
	let separation = cfg.midnight_cfg.storage_separation;
	let tx_filter_config = TxFilterConfig::disabled();

	match subcommand {
		Subcommand::Key(ref cmd) => cmd.run(&cfg),
		Subcommand::PartnerChains(cmd) => {
			bail_if_runtime_benchmarks("the partner-chains subcommand");
			let midnight_cfg = cfg.midnight_cfg.clone();
			// Stays empty for the subcommands that do not build the node.
			let db_paths = std::cell::RefCell::new(Vec::new());
			let make_dependencies = |config: sc_service::Configuration| {
				*db_paths.borrow_mut() = subcommand_db_paths(&config, separation);
				let storage_config = storage_init_from_chain_spec(&config, cache_size, separation)
					.map_err(|e| e.to_string())?;
				let PartialComponents { client, task_manager, other, .. } = service::new_partial(
					&config,
					epoch_config,
					midnight_cfg,
					storage_config,
					tx_filter_config,
				)?;
				Ok((client, task_manager, other.5.authority_selection))
			};

			let result = partner_chains_node_commands::run::<_, _, _, _>(
				&cfg,
				make_dependencies,
				cmd.clone(),
			);
			close_subcommand_dbs(result, &db_paths.borrow())
		},
		Subcommand::ExportChainSpec(ref cmd) => {
			let chain_spec = cfg.load_spec(&cmd.chain)?;
			cmd.run(chain_spec)
		},
		Subcommand::CheckBlock(ref cmd) => {
			let runner = cfg.create_runner(cmd)?;
			let db_paths = subcommand_db_paths(runner.config(), separation);
			let result = runner.async_run(|config| {
				let storage_config = storage_init_from_chain_spec(&config, cache_size, separation)?;
				let PartialComponents { client, task_manager, import_queue, .. } =
					service::new_partial(
						&config,
						epoch_config,
						cfg.midnight_cfg.clone(),
						storage_config,
						tx_filter_config,
					)?;
				Ok((cmd.run(client, import_queue), task_manager))
			});
			close_subcommand_dbs(result, &db_paths)
		},
		Subcommand::ExportBlocks(ref cmd) => {
			bail_if_runtime_benchmarks("exporting blocks");
			let runner = cfg.create_runner(cmd)?;
			let db_paths = subcommand_db_paths(runner.config(), separation);
			let result = runner.async_run(|config| {
				let storage_config = storage_init_from_chain_spec(&config, cache_size, separation)?;
				let PartialComponents { client, task_manager, .. } = service::new_partial(
					&config,
					epoch_config,
					cfg.midnight_cfg.clone(),
					storage_config,
					tx_filter_config,
				)?;
				Ok((cmd.run(client, config.database), task_manager))
			});
			close_subcommand_dbs(result, &db_paths)
		},
		Subcommand::ExportState(ref cmd) => {
			let runner = cfg.create_runner(cmd)?;
			let db_paths = subcommand_db_paths(runner.config(), separation);
			let result = runner.async_run(|config| {
				let storage_config = storage_init_from_chain_spec(&config, cache_size, separation)?;
				let PartialComponents { client, task_manager, .. } = service::new_partial(
					&config,
					epoch_config,
					cfg.midnight_cfg.clone(),
					storage_config,
					tx_filter_config,
				)?;
				Ok((cmd.run(client, config.chain_spec), task_manager))
			});
			close_subcommand_dbs(result, &db_paths)
		},
		Subcommand::ImportBlocks(ref cmd) => {
			bail_if_runtime_benchmarks("importing blocks");
			let runner = cfg.create_runner(cmd)?;
			let db_paths = subcommand_db_paths(runner.config(), separation);
			let result = runner.async_run(|config| {
				let storage_config = storage_init_from_chain_spec(&config, cache_size, separation)?;
				let PartialComponents { client, task_manager, import_queue, .. } =
					service::new_partial(
						&config,
						epoch_config,
						cfg.midnight_cfg.clone(),
						storage_config,
						tx_filter_config,
					)?;
				Ok((cmd.run(client, import_queue), task_manager))
			});
			close_subcommand_dbs(result, &db_paths)
		},
		Subcommand::PurgeChain(ref cmd) => {
			let runner = cfg.create_runner(cmd)?;
			runner.sync_run(|config| cmd.run(config.database))
		},
		Subcommand::Revert(ref cmd) => {
			bail_if_runtime_benchmarks("reverting blocks");
			let runner = cfg.create_runner(cmd)?;
			let db_paths = subcommand_db_paths(runner.config(), separation);
			let result = runner.async_run(|config| {
				let storage_config = storage_init_from_chain_spec(&config, cache_size, separation)?;
				let PartialComponents { client, task_manager, backend, .. } = service::new_partial(
					&config,
					epoch_config,
					cfg.midnight_cfg.clone(),
					storage_config,
					tx_filter_config,
				)?;
				let aux_revert = Box::new(|client, _, blocks| {
					sc_consensus_grandpa::revert(client, blocks)?;
					Ok(())
				});
				Ok((cmd.run(client, backend, Some(aux_revert)), task_manager))
			});
			close_subcommand_dbs(result, &db_paths)
		},
		#[cfg(feature = "runtime-benchmarks")]
		Subcommand::Benchmark(ref cmd) => {
			log::warn!("Runtime benchmarking will be replaced by frame-omni-bencher.");
			let runner = cfg.create_runner(cmd)?;
			let db_paths = subcommand_db_paths(runner.config(), separation);

			let result = runner.sync_run(|config| {
				// This switch needs to be in the client, since the client decides
				// which sub-commands it wants to support.
				match cmd {
					BenchmarkCmd::Pallet(cmd) => {
						if !cfg!(feature = "runtime-benchmarks") {
							return Err(
								"Runtime benchmarking wasn't enabled when building the node. \
							You can enable it with `--features runtime-benchmarks`."
									.into(),
							);
						}

						cmd.run_with_spec::<HashingFor<Block>, service::HostFunctions>(Some(
							config.chain_spec,
						))
					},
					BenchmarkCmd::Block(cmd) => {
						let storage_config =
							storage_init_from_chain_spec(&config, cache_size, separation)?;

						let partial = service::new_partial(
							&config,
							epoch_config,
							cfg.midnight_cfg.clone(),
							storage_config,
							tx_filter_config,
						)?;

						cmd.run(partial.client)
					},
					#[cfg(not(feature = "runtime-benchmarks"))]
					BenchmarkCmd::Storage(_) => Err(
						"Storage benchmarking can be enabled with `--features runtime-benchmarks`."
							.into(),
					),
					#[cfg(feature = "runtime-benchmarks")]
					BenchmarkCmd::Storage(cmd) => {
						let storage_config =
							storage_init_from_chain_spec(&config, cache_size, separation)?;

						let partial = service::new_partial(
							&config,
							epoch_config,
							cfg.midnight_cfg.clone(),
							storage_config,
							tx_filter_config,
						)?;
						let db = partial.backend.expose_db();
						let storage = partial.backend.expose_storage();

						cmd.run(config, partial.client, db, storage, None)
					},
					BenchmarkCmd::Overhead(cmd) => {
						let storage_config =
							storage_init_from_chain_spec(&config, cache_size, separation)?;

						let partial = service::new_partial(
							&config,
							epoch_config,
							cfg.midnight_cfg.clone(),
							storage_config,
							tx_filter_config,
						)?;
						let ext_builder = RemarkBuilder::new(partial.client.clone());

						cmd.run(
							config.chain_spec.name().to_string(),
							partial.client,
							inherent_benchmark_data()?,
							Vec::new(),
							&ext_builder,
							false,
						)
					},
					BenchmarkCmd::Extrinsic(cmd) => {
						let storage_config =
							storage_init_from_chain_spec(&config, cache_size, separation)?;

						let partial = service::new_partial(
							&config,
							epoch_config,
							cfg.midnight_cfg.clone(),
							storage_config,
							tx_filter_config,
						)?;
						// Register the *Remark* and *TKA* builders.
						let ext_factory = ExtrinsicFactory(vec![Box::new(RemarkBuilder::new(
							partial.client.clone(),
						))]);

						cmd.run(
							partial.client,
							inherent_benchmark_data()?,
							Vec::new(),
							&ext_factory,
						)
					},
					BenchmarkCmd::Machine(cmd) => {
						cmd.run(&config, MIDNIGHT_REFERENCE_HARDWARE.clone())
					},
				}
			});
			close_subcommand_dbs(result, &db_paths)
		},
		Subcommand::ChainInfo(ref cmd) => {
			let runner = cfg.create_runner(cmd)?;
			runner.sync_run(|config| cmd.run::<Block>(&config))
		},
		#[cfg(feature = "try-runtime")]
		Subcommand::TryRuntime(_) => unreachable!("handled in `run`"),
		Subcommand::GenerateCNightGenesis(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let cnight_addresses = cmd
				.cnight_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("cnight-addresses.json"));
			let output = cmd.output.clone().unwrap_or_else(|| res_dir.join("cnight-config.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let data_sources =
					crate::main_chain_follower::create_cnight_observation_data_source(
						cfg.midnight_cfg.clone(),
						None,
					)
					.await?;

				let cnight_addresses_str = std::fs::read_to_string(&cnight_addresses)?;
				let addresses: CNightAddresses = serde_json::from_str(&cnight_addresses_str)
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read cnight addresses file as json: {e:?}"
						))
					})?;
				generate_cnight_genesis(addresses, data_sources, cmd.cardano_tip.clone(), &output)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!("cNGD genesis generation failed: {e}"))
					})?;

				Ok(())
			})
		},
		Subcommand::GenerateIcsGenesis(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let ics_addresses =
				cmd.ics_addresses.clone().unwrap_or_else(|| res_dir.join("ics-addresses.json"));
			let output = cmd.output.clone().unwrap_or_else(|| res_dir.join("ics-config.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let ics_addresses_str = std::fs::read_to_string(&ics_addresses)?;
				let addresses: IcsAddresses =
					serde_json::from_str(&ics_addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read ICS addresses file as json: {e:?}"
						))
					})?;
				generate_ics_genesis(addresses, &pool, cmd.cardano_tip.clone(), &output)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!("ICS genesis generation failed: {e}"))
					})?;

				Ok(())
			})
		},
		Subcommand::GenerateReserveGenesis(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let reserve_addresses = cmd
				.reserve_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("reserve-addresses.json"));
			let output = cmd.output.clone().unwrap_or_else(|| res_dir.join("reserve-config.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let reserve_addresses_str = std::fs::read_to_string(&reserve_addresses)?;
				let addresses: ReserveAddresses = serde_json::from_str(&reserve_addresses_str)
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read reserve addresses file as json: {e:?}"
						))
					})?;
				generate_reserve_genesis(addresses, &pool, cmd.cardano_tip.clone(), &output)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!("Reserve genesis generation failed: {e}"))
					})?;

				Ok(())
			})
		},
		Subcommand::GenerateFederatedAuthorityGenesis(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let federated_authority_addresses = cmd
				.federated_authority_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("federated-authority-addresses.json"));
			let output = cmd
				.output
				.clone()
				.unwrap_or_else(|| res_dir.join("federated-authority-config.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let data_sources =
					crate::main_chain_follower::create_federated_authority_observation_data_source(
						cfg.midnight_cfg.clone(),
						None,
					)
					.await?;

				let fed_auth_addresses_str =
					std::fs::read_to_string(&federated_authority_addresses)?;
				let federated_authority_addresses: FederatedAuthorityAddresses =
					serde_json::from_str(&fed_auth_addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read federated authority addresses file as json: {e}"
						))
					})?;

				generate_federated_authority_genesis(
					federated_authority_addresses,
					data_sources,
					cmd.cardano_tip.clone(),
					&output,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!(
						"federated authority genesis generation failed: {e}"
					))
				})?;

				Ok(())
			})
		},
		Subcommand::GeneratePermissionedCandidatesGenesis(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let permissioned_candidates_addresses = cmd
				.permissioned_candidates_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("permissioned-candidates-addresses.json"));
			let pc_config_path =
				cmd.pc_config.clone().unwrap_or_else(|| res_dir.join("pc-chain-config.json"));
			let output = cmd
				.output
				.clone()
				.unwrap_or_else(|| res_dir.join("permissioned-candidates-config.json"));

			// Read security_parameter from pc-chain-config.json if env var is not set
			let mut midnight_cfg = cfg.midnight_cfg.clone();
			if midnight_cfg.cardano_security_parameter.is_none() {
				let pc_config_str = std::fs::read_to_string(&pc_config_path).map_err(|e| {
					sc_cli::Error::Input(format!(
						"failed to read pc-chain-config.json at {}: {e}",
						pc_config_path.display()
					))
				})?;
				let pc_config: PcChainConfig =
					serde_json::from_str(&pc_config_str).map_err(|e| {
						sc_cli::Error::Input(format!("failed to parse pc-chain-config.json: {e}"))
					})?;
				midnight_cfg.cardano_security_parameter =
					Some(pc_config.cardano.security_parameter);
				log::info!(
					"Using security_parameter={} from {}",
					pc_config.cardano.security_parameter,
					pc_config_path.display()
				);
			}

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let (data_source, pool) =
					crate::main_chain_follower::create_authority_selection_data_source_with_pool(
						midnight_cfg,
						None,
					)
					.await?;

				// Get the epoch number for the given cardano tip
				let epoch = midnight_primitives_mainchain_follower::get_epoch_for_block_hash(
					&pool,
					&cmd.cardano_tip,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("failed to get epoch for block hash: {e}"))
				})?
				.ok_or_else(|| {
					sc_cli::Error::Input(format!(
						"block hash {} not found in db-sync",
						cmd.cardano_tip
					))
				})?;

				log::info!("Resolved cardano tip {} to epoch {}", cmd.cardano_tip, epoch.0);

				let addresses_str = std::fs::read_to_string(&permissioned_candidates_addresses)?;
				let addresses: PermissionedCandidatesAddresses =
					serde_json::from_str(&addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read permissioned candidates addresses file as json: {e}"
						))
					})?;

				generate_permissioned_candidates_genesis(addresses, data_source, epoch, &output)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"permissioned candidates genesis generation failed: {e}"
						))
					})?;

				Ok(())
			})
		},
		Subcommand::GenerateGenesisConfig(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();

			// cNight paths
			let cnight_addresses = cmd
				.cnight_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("cnight-addresses.json"));
			let cnight_output =
				cmd.cnight_output.clone().unwrap_or_else(|| res_dir.join("cnight-config.json"));

			// Federated authority paths
			let federated_authority_addresses = cmd
				.federated_authority_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("federated-authority-addresses.json"));
			let federated_authority_output = cmd
				.federated_authority_output
				.clone()
				.unwrap_or_else(|| res_dir.join("federated-authority-config.json"));

			// Permissioned candidates paths
			let permissioned_candidates_addresses = cmd
				.permissioned_candidates_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("permissioned-candidates-addresses.json"));
			let pc_config_path =
				cmd.pc_config.clone().unwrap_or_else(|| res_dir.join("pc-chain-config.json"));
			let permissioned_candidates_output = cmd
				.permissioned_candidates_output
				.clone()
				.unwrap_or_else(|| res_dir.join("permissioned-candidates-config.json"));

			// Read security_parameter from pc-chain-config.json if env var is not set
			let mut midnight_cfg_for_perm_cand = cfg.midnight_cfg.clone();
			if midnight_cfg_for_perm_cand.cardano_security_parameter.is_none() {
				let pc_config_str = std::fs::read_to_string(&pc_config_path).map_err(|e| {
					sc_cli::Error::Input(format!(
						"failed to read pc-chain-config.json at {}: {e}",
						pc_config_path.display()
					))
				})?;
				let pc_config: PcChainConfig =
					serde_json::from_str(&pc_config_str).map_err(|e| {
						sc_cli::Error::Input(format!("failed to parse pc-chain-config.json: {e}"))
					})?;
				midnight_cfg_for_perm_cand.cardano_security_parameter =
					Some(pc_config.cardano.security_parameter);
				log::info!(
					"Using security_parameter={} from {}",
					pc_config.cardano.security_parameter,
					pc_config_path.display()
				);
			}

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				// 1. Generate cNight genesis
				log::info!("Generating cNight genesis config...");
				let cnight_data_source =
					crate::main_chain_follower::create_cnight_observation_data_source(
						cfg.midnight_cfg.clone(),
						None,
					)
					.await?;

				let cnight_addresses_str = std::fs::read_to_string(&cnight_addresses)?;
				let cnight_addresses_parsed: CNightAddresses =
					serde_json::from_str(&cnight_addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read cnight addresses file as json: {e:?}"
						))
					})?;

				generate_cnight_genesis(
					cnight_addresses_parsed,
					cnight_data_source,
					cmd.cardano_tip.clone(),
					&cnight_output,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("cNight genesis generation failed: {e}"))
				})?;

				// 2. Generate federated authority genesis
				log::info!("Generating federated authority genesis config...");
				let fed_auth_data_source =
					crate::main_chain_follower::create_federated_authority_observation_data_source(
						cfg.midnight_cfg.clone(),
						None,
					)
					.await?;

				let fed_auth_addresses_str =
					std::fs::read_to_string(&federated_authority_addresses)?;
				let fed_auth_addresses_parsed: FederatedAuthorityAddresses =
					serde_json::from_str(&fed_auth_addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read federated authority addresses file as json: {e}"
						))
					})?;

				generate_federated_authority_genesis(
					fed_auth_addresses_parsed,
					fed_auth_data_source,
					cmd.cardano_tip.clone(),
					&federated_authority_output,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!(
						"federated authority genesis generation failed: {e}"
					))
				})?;

				// 3. Generate permissioned candidates genesis
				log::info!("Generating permissioned candidates genesis config...");
				let (perm_cand_data_source, pool) =
					crate::main_chain_follower::create_authority_selection_data_source_with_pool(
						midnight_cfg_for_perm_cand,
						None,
					)
					.await?;

				// Get the epoch number for the given cardano tip
				let epoch = midnight_primitives_mainchain_follower::get_epoch_for_block_hash(
					&pool,
					&cmd.cardano_tip,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("failed to get epoch for block hash: {e}"))
				})?
				.ok_or_else(|| {
					sc_cli::Error::Input(format!(
						"block hash {} not found in db-sync",
						cmd.cardano_tip
					))
				})?;

				log::info!("Resolved cardano tip {} to epoch {}", cmd.cardano_tip, epoch.0);

				let perm_cand_addresses_str =
					std::fs::read_to_string(&permissioned_candidates_addresses)?;
				let perm_cand_addresses_parsed: PermissionedCandidatesAddresses =
					serde_json::from_str(&perm_cand_addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read permissioned candidates addresses file as json: {e}"
						))
					})?;

				generate_permissioned_candidates_genesis(
					perm_cand_addresses_parsed,
					perm_cand_data_source,
					epoch,
					&permissioned_candidates_output,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!(
						"permissioned candidates genesis generation failed: {e}"
					))
				})?;

				// 4. Generate reserve genesis
				log::info!("Generating reserve genesis config...");
				let reserve_addresses = cmd
					.reserve_addresses
					.clone()
					.unwrap_or_else(|| res_dir.join("reserve-addresses.json"));
				let reserve_output = cmd
					.reserve_output
					.clone()
					.unwrap_or_else(|| res_dir.join("reserve-config.json"));

				let reserve_pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let reserve_addresses_str = std::fs::read_to_string(&reserve_addresses)?;
				let reserve_addresses_parsed: ReserveAddresses =
					serde_json::from_str(&reserve_addresses_str).map_err(|e| {
						sc_cli::Error::Input(format!(
							"failed to read reserve addresses file as json: {e:?}"
						))
					})?;

				generate_reserve_genesis(
					reserve_addresses_parsed,
					&reserve_pool,
					cmd.cardano_tip.clone(),
					&reserve_output,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("reserve genesis generation failed: {e}"))
				})?;

				log::info!("All genesis config files generated successfully!");
				Ok(())
			})
		},
		Subcommand::VerifyLedgerStateGenesis(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Parse genesis timestamp from cardano-tip.json
			let genesis_timestamp: u64 = {
				let path = cmd.cardano_tip_config.as_ref().ok_or_else(|| {
					sc_cli::Error::Input(
						"--cardano-tip-config is required for genesis timestamp verification"
							.to_string(),
					)
				})?;
				use crate::genesis::CardanoTipConfig;
				let json_str = std::fs::read_to_string(path).map_err(|e| {
					sc_cli::Error::Input(format!(
						"Failed to read cardano-tip config {:?}: {}",
						path, e
					))
				})?;
				let config: CardanoTipConfig = serde_json::from_str(&json_str).map_err(|e| {
					sc_cli::Error::Input(format!("Failed to parse cardano-tip config: {}", e))
				})?;
				config.timestamp.parse::<u64>().map_err(|e| {
					sc_cli::Error::Input(format!("Invalid timestamp in cardano-tip config: {}", e))
				})?
			};

			let result = verify_ledger_state_genesis::verify_ledger_state_genesis(
				&cmd.chain_spec,
				cmd.cnight_config.as_deref(),
				cmd.ledger_parameters_config.as_deref(),
				cmd.network.as_deref(),
				genesis_timestamp,
			)
			.map_err(|e| sc_cli::Error::Input(format!("Genesis verification failed: {e}")))?;

			result.print_summary();

			if result.all_passed() {
				Ok(())
			} else {
				Err(sc_cli::Error::Input("Some verification checks failed".to_string()))
			}
		},
		Subcommand::VerifyCardanoTipFinalized(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let pc_config_path =
				cmd.pc_config.clone().unwrap_or_else(|| res_dir.join("pc-chain-config.json"));

			// Load security_parameter from pc-chain-config.json
			let pc_config_content = std::fs::read_to_string(&pc_config_path).map_err(|e| {
				sc_cli::Error::Input(format!("Failed to read {}: {}", pc_config_path.display(), e))
			})?;
			let pc_config: PcChainConfig =
				serde_json::from_str(&pc_config_content).map_err(|e| {
					sc_cli::Error::Input(format!(
						"Failed to parse {}: {}",
						pc_config_path.display(),
						e
					))
				})?;
			let security_parameter = pc_config.cardano.security_parameter;
			log::info!(
				"Using security_parameter={} from {}",
				security_parameter,
				pc_config_path.display()
			);

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				// Get the block number for the provided tip
				let tip_block_number =
					verify_auth_script_common::get_block_number(&pool, &cmd.cardano_tip)
						.await
						.map_err(|e| {
							sc_cli::Error::Input(format!(
								"Failed to get block number for tip {}: {}",
								cmd.cardano_tip, e
							))
						})?;

				// Get the latest block number from db-sync
				let latest_block_number: (i32,) = sqlx::query_as(
					r#"
					SELECT block_no
					FROM block
					WHERE block_no IS NOT NULL
					ORDER BY block_no DESC
					LIMIT 1
					"#,
				)
				.fetch_one(&pool)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("Failed to get latest block number: {}", e))
				})?;

				let confirmations = latest_block_number.0 as u32 - tip_block_number;
				let is_finalized = confirmations >= security_parameter;

				println!("\n=== Cardano Tip Finalization Check ===\n");
				println!("Cardano tip:          {}", cmd.cardano_tip);
				println!("Tip block number:     {}", tip_block_number);
				println!("Latest block number:  {}", latest_block_number.0);
				println!("Confirmations:        {}", confirmations);
				println!("Security parameter:   {}", security_parameter);
				println!();

				if is_finalized {
					println!(
						"RESULT: FINALIZED (confirmations {} >= security_parameter {})",
						confirmations, security_parameter
					);
					Ok(())
				} else {
					println!(
						"RESULT: NOT FINALIZED (confirmations {} < security_parameter {})",
						confirmations, security_parameter
					);
					Err(sc_cli::Error::Input(format!(
						"Block is not finalized: {} confirmations < {} security_parameter",
						confirmations, security_parameter
					)))
				}
			})
		},
		Subcommand::VerifyAuthScript(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let federated_authority_addresses = cmd
				.federated_authority_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("federated-authority-addresses.json"));
			let ics_addresses =
				cmd.ics_addresses.clone().unwrap_or_else(|| res_dir.join("ics-addresses.json"));
			let permissioned_candidates_addresses = cmd
				.permissioned_candidates_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("permissioned-candidates-addresses.json"));
			let reserve_addresses = cmd
				.reserve_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("reserve-addresses.json"));
			let authorization_addresses = cmd
				.authorization_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("authorization-addresses.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let mut all_passed = true;

				// 1. Verify Federated Authority
				let fa_result =
					verify_federated_authority_auth_script::verify_federated_authority_auth_script(
						&federated_authority_addresses,
						Some(&authorization_addresses),
						&pool,
						&cmd.cardano_tip,
					)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"Federated authority auth script verification failed: {e}"
						))
					})?;
				fa_result.print_summary();
				if !fa_result.all_passed() {
					all_passed = false;
				}

				// 2. Verify ICS
				let ics_result = verify_ics_auth_script::verify_ics_auth_script(
					&ics_addresses,
					Some(&authorization_addresses),
					&pool,
					&cmd.cardano_tip,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("ICS auth script verification failed: {e}"))
				})?;
				ics_result.print_summary();
				if !ics_result.all_passed() {
					all_passed = false;
				}

				// 3. Verify Permissioned Candidates
				let pc_result =
					verify_permissioned_candidates_auth_script::verify_permissioned_candidates_auth_script(
						&permissioned_candidates_addresses,
						Some(&authorization_addresses),
						&pool,
						&cmd.cardano_tip,
					)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"Permissioned candidates auth script verification failed: {e}"
						))
					})?;
				pc_result.print_summary();
				if !pc_result.all_passed() {
					all_passed = false;
				}

				// 4. Verify Reserve
				let reserve_result = verify_reserve_auth_script::verify_reserve_auth_script(
					&reserve_addresses,
					Some(&authorization_addresses),
					&pool,
					&cmd.cardano_tip,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("Reserve auth script verification failed: {e}"))
				})?;
				reserve_result.print_summary();
				if !reserve_result.all_passed() {
					all_passed = false;
				}

				println!("\n=== Overall Auth Script Verification ===\n");
				if all_passed {
					println!("RESULT: ALL CHECKS PASSED");
					Ok(())
				} else {
					println!("RESULT: SOME CHECKS FAILED");
					Err(sc_cli::Error::Input("Some verification checks failed".to_string()))
				}
			})
		},
		Subcommand::VerifyFederatedAuthorityAuthScript(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let federated_authority_addresses = cmd
				.federated_authority_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("federated-authority-addresses.json"));
			let authorization_addresses = cmd
				.authorization_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("authorization-addresses.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let result =
					verify_federated_authority_auth_script::verify_federated_authority_auth_script(
						&federated_authority_addresses,
						Some(&authorization_addresses),
						&pool,
						&cmd.cardano_tip,
					)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"Federated authority auth script verification failed: {e}"
						))
					})?;

				result.print_summary();

				if result.all_passed() {
					Ok(())
				} else {
					Err(sc_cli::Error::Input("Some verification checks failed".to_string()))
				}
			})
		},
		Subcommand::VerifyIcsAuthScript(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let ics_addresses =
				cmd.ics_addresses.clone().unwrap_or_else(|| res_dir.join("ics-addresses.json"));
			let authorization_addresses = cmd
				.authorization_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("authorization-addresses.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let result = verify_ics_auth_script::verify_ics_auth_script(
					&ics_addresses,
					Some(&authorization_addresses),
					&pool,
					&cmd.cardano_tip,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("ICS auth script verification failed: {e}"))
				})?;

				result.print_summary();

				if result.all_passed() {
					Ok(())
				} else {
					Err(sc_cli::Error::Input("Some verification checks failed".to_string()))
				}
			})
		},
		Subcommand::VerifyPermissionedCandidatesAuthScript(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let permissioned_candidates_addresses = cmd
				.permissioned_candidates_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("permissioned-candidates-addresses.json"));
			let authorization_addresses = cmd
				.authorization_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("authorization-addresses.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let result =
					verify_permissioned_candidates_auth_script::verify_permissioned_candidates_auth_script(
						&permissioned_candidates_addresses,
						Some(&authorization_addresses),
						&pool,
						&cmd.cardano_tip,
					)
					.await
					.map_err(|e| {
						sc_cli::Error::Input(format!(
							"Permissioned candidates auth script verification failed: {e}"
						))
					})?;

				result.print_summary();

				if result.all_passed() {
					Ok(())
				} else {
					Err(sc_cli::Error::Input("Some verification checks failed".to_string()))
				}
			})
		},
		Subcommand::VerifyReserveAuthScript(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default paths based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let reserve_addresses = cmd
				.reserve_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("reserve-addresses.json"));
			let authorization_addresses = cmd
				.authorization_addresses
				.clone()
				.unwrap_or_else(|| res_dir.join("authorization-addresses.json"));

			// Init tokio runtime
			let tokio_handle = sc_cli::build_runtime()?;
			tokio_handle.block_on(async {
				let pool =
					crate::main_chain_follower::create_ics_genesis_pool(cfg.midnight_cfg.clone())
						.await?;

				let result = verify_reserve_auth_script::verify_reserve_auth_script(
					&reserve_addresses,
					Some(&authorization_addresses),
					&pool,
					&cmd.cardano_tip,
				)
				.await
				.map_err(|e| {
					sc_cli::Error::Input(format!("Reserve auth script verification failed: {e}"))
				})?;

				result.print_summary();

				if result.all_passed() {
					Ok(())
				} else {
					Err(sc_cli::Error::Input("Some verification checks failed".to_string()))
				}
			})
		},
		Subcommand::VerifyGenesisMessage(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default message-config path based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let message_config = cmd
				.message_config
				.clone()
				.unwrap_or_else(|| res_dir.join("message-config.json"));

			let result =
				verify_genesis_message::verify_genesis_message(&cmd.chain_spec, &message_config)
					.map_err(|e| {
						sc_cli::Error::Input(format!("Genesis message verification failed: {e}"))
					})?;

			result.print_summary();

			if result.all_passed() {
				Ok(())
			} else {
				Err(sc_cli::Error::Input("Genesis message verification failed".to_string()))
			}
		},
		Subcommand::VerifyGenesisTimestamp(ref cmd) => {
			// Init logging
			LoggerBuilder::new(std::env::var("RUST_LOG").unwrap_or("".to_string())).init()?;

			// Resolve default cardano-tip-config path based on CFG_PRESET
			let res_dir = get_res_preset_dir();
			let cardano_tip_config = cmd
				.cardano_tip_config
				.clone()
				.unwrap_or_else(|| res_dir.join("cardano-tip.json"));

			let result = verify_genesis_timestamp::verify_genesis_timestamp(
				&cmd.chain_spec,
				&cardano_tip_config,
			)
			.map_err(|e| {
				sc_cli::Error::Input(format!("Genesis timestamp verification failed: {e}"))
			})?;

			result.print_summary();

			if result.all_passed() {
				Ok(())
			} else {
				Err(sc_cli::Error::Input("Genesis timestamp verification failed".to_string()))
			}
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Compares two genesis blobs by blake2_256 hash; returns an error on mismatch.
	fn verify_genesis_consistency(
		chain_spec_genesis: &[u8],
		compiled_genesis: &[u8],
	) -> sc_cli::Result<()> {
		let spec_hash = sp_crypto_hashing::blake2_256(chain_spec_genesis);
		let compiled_hash = sp_crypto_hashing::blake2_256(compiled_genesis);
		if spec_hash != compiled_hash {
			return Err(sc_cli::Error::Input(format!(
				"genesis state mismatch: chain spec genesis hash {} differs from compiled default {}",
				hex::encode(spec_hash),
				hex::encode(compiled_hash),
			)));
		}
		Ok(())
	}

	fn make_properties(
		entries: Vec<(&str, serde_json::Value)>,
	) -> serde_json::Map<String, serde_json::Value> {
		entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
	}

	#[test]
	fn decode_genesis_state_valid_hex() {
		let data = vec![0xde, 0xad, 0xbe, 0xef];
		let props =
			make_properties(vec![("genesis_state", serde_json::Value::String(hex::encode(&data)))]);
		let result = decode_genesis_state(&props).expect("should decode valid hex");
		assert_eq!(result, data);
	}

	#[test]
	fn decode_genesis_state_empty_hex() {
		let props =
			make_properties(vec![("genesis_state", serde_json::Value::String(String::new()))]);
		let result = decode_genesis_state(&props).expect("should decode empty hex");
		assert!(result.is_empty());
	}

	#[test]
	fn decode_genesis_state_missing_key() {
		let props = make_properties(vec![]);
		let err = decode_genesis_state(&props).unwrap_err();
		let msg = err.to_string();
		assert!(msg.contains("missing required 'genesis_state' key"), "unexpected error: {msg}",);
	}

	#[test]
	fn decode_genesis_state_non_string_value() {
		let props = make_properties(vec![("genesis_state", serde_json::json!(12345))]);
		let err = decode_genesis_state(&props).unwrap_err();
		let msg = err.to_string();
		assert!(msg.contains("must be a string"), "unexpected error: {msg}",);
	}

	#[test]
	fn decode_genesis_state_invalid_hex() {
		let props = make_properties(vec![(
			"genesis_state",
			serde_json::Value::String("not_valid_hex!".into()),
		)]);
		let err = decode_genesis_state(&props).unwrap_err();
		let msg = err.to_string();
		assert!(msg.contains("invalid hex"), "unexpected error: {msg}",);
	}

	#[test]
	fn verify_genesis_consistency_matching() {
		let data = vec![0x01, 0x02, 0x03];
		assert!(verify_genesis_consistency(&data, &data).is_ok());
	}

	#[test]
	fn verify_genesis_consistency_mismatch() {
		let a = vec![0x01, 0x02];
		let b = vec![0x03, 0x04];
		let err = verify_genesis_consistency(&a, &b).unwrap_err();
		let msg = err.to_string();
		assert!(msg.contains("mismatch"), "expected 'mismatch' in error: {msg}",);
	}

	fn open_test_db(path: &std::path::Path) -> parity_db::Db {
		parity_db::Db::open_or_create(&parity_db::Options::with_columns(path, 1)).unwrap()
	}

	#[test]
	fn wait_for_db_close_waits_for_a_drop_on_another_thread() {
		let dir = tempfile::tempdir().unwrap();
		let db = open_test_db(dir.path());
		let dropping = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
		let start = std::time::Instant::now();
		let dropper = std::thread::spawn({
			let dropping = dropping.clone();
			move || {
				std::thread::sleep(std::time::Duration::from_millis(200));
				dropping.store(true, std::sync::atomic::Ordering::SeqCst);
				drop(db);
			}
		});

		wait_for_db_close(dir.path(), start + std::time::Duration::from_secs(10));

		assert!(start.elapsed() >= std::time::Duration::from_millis(200));
		assert!(
			dropping.load(std::sync::atomic::Ordering::SeqCst),
			"returned before the drop began"
		);
		dropper.join().unwrap();
		// Reopening succeeds only if the lock was released.
		drop(open_test_db(dir.path()));
	}

	#[test]
	fn wait_for_db_close_gives_up_at_the_deadline() {
		let dir = tempfile::tempdir().unwrap();
		let db = open_test_db(dir.path());
		let start = std::time::Instant::now();

		wait_for_db_close(dir.path(), start + std::time::Duration::from_millis(200));

		let elapsed = start.elapsed();
		assert!(elapsed >= std::time::Duration::from_millis(200));
		assert!(elapsed < std::time::Duration::from_secs(5));
		drop(db);
	}

	#[test]
	fn wait_for_db_close_returns_at_once_without_a_database() {
		let dir = tempfile::tempdir().unwrap();
		let start = std::time::Instant::now();

		wait_for_db_close(dir.path(), start + std::time::Duration::from_secs(10));

		assert!(start.elapsed() < std::time::Duration::from_secs(1));
	}
}
