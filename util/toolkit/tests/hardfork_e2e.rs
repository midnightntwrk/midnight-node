// This file is part of midnight-node.
// Copyright (C) 2025-2026 Midnight Foundation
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

//! Fork-boundary e2e: build a chain-spec from the previous release, run the
//! current node on it, upgrade the runtime, and check the boundary.
//!
//! Set `NODE_BINARY=target/release/midnight-node` to run the node under test as a
//! local process instead of the `midnight-node` docker image, which skips the image
//! build while iterating. The *fork-from* chain-spec still comes from a docker
//! image — that runtime is a past release. The runtime WASM to upgrade to is then
//! taken from next to the binary; `RUNTIME_WASM` overrides where to look.

mod common;

use clap::Parser;
use common::{test_image, wait_for_node::wait_for_finalized_block};
use midnight_node_toolkit::{
	cli::{Cli, Commands, run_command},
	client::MidnightNodeClientConfig,
	commands::{show_address, show_wallet},
};
use std::{
	net::TcpListener,
	path::{Path, PathBuf},
	process::{Child, Command},
	time::Duration,
};
use subxt::{
	OnlineClient,
	ext::scale_value::{At, Composite},
	rpcs::{RpcClient, rpc_params},
};
use testcontainers::{
	ContainerAsync, GenericImage, ImageExt,
	core::{ContainerPort, WaitFor},
	runners::AsyncRunner,
};

/// Lets the node under test take ledger-8 transactions off-chain, as steps 3 and 3b of
/// `hardfork_single_tx` need: it runs a ledger-8 runtime live until step 4. Remove with the
/// node's switch once that test starts from ledger 9.
const LEDGER_8_OFFCHAIN_TRANSACTIONS: &str = "MIDNIGHT_LEDGER_8_OFFCHAIN_TRANSACTIONS";

/// Genesis-funded dev wallet the test transacts from.
const SOURCE_SEED: &str = "0000000000000000000000000000000000000000000000000000000000000001";

/// ECDSA identity exercised across the fork: funded on ledger 8 (step 3b), spent on ledger 9
/// (step 7).
const ECDSA_SEED: &str = "1000000000000000000000000000000000000000000000000000000000000001";

/// NIGHT sent to the ECDSA address before the fork. Distinctive, so step 7 can find these outputs.
const PREFORK_NIGHT: u128 = 500;

/// Shielded amount sent before the fork. The shielded address does not depend on the scheme.
const PREFORK_SHIELDED: u128 = 777;

/// One address kind (`--shielded`, `--unshielded`, …) for a seed on `undeployed`.
fn address_of(seed: &str, kind: &str) -> String {
	let cli = Cli::parse_from([
		"midnight-node-toolkit",
		"show-address",
		"--network",
		"undeployed",
		"--seed",
		seed,
		kind,
	]);
	match cli.command {
		Commands::ShowAddress(args) => match show_address::execute(args) {
			show_address::ShowAddress::SingleAddress(addr) => addr,
			show_address::ShowAddress::Addresses(_) => panic!("expected a single address"),
		},
		_ => unreachable!(),
	}
}

/// `show-wallet` as structured data, so balances can be asserted.
async fn wallet_state(seed: &str, url: &str) -> show_wallet::WalletInfoJson {
	let cli = Cli::parse_from([
		"midnight-node-toolkit",
		"show-wallet",
		"--fetch-cache",
		"inmemory",
		"--seed",
		seed,
		"-s",
		url,
	]);
	match cli.command {
		Commands::ShowWallet(args) => {
			match show_wallet::execute(args).await.expect("show-wallet failed") {
				show_wallet::ShowWalletResult::Json(info) => info,
				other => panic!("expected JSON wallet info, got {other:?}"),
			}
		},
		_ => unreachable!(),
	}
}

/// The compiled `contract-simple` artifacts, needed for a contract deploy.
fn contract_artifacts_ready() -> bool {
	std::env::var("MIDNIGHT_LEDGER_TEST_STATIC_DIR")
		.map(|dir| Path::new(&dir).exists())
		.unwrap_or(false)
}

/// The compiled runtime blob, under whichever directory holds it.
const RUNTIME_WASM_FILE: &str = "midnight_node_runtime.compact.compressed.wasm";

/// The repo root. The test's own CWD is the toolkit crate, but `dev`'s preset
/// resolves its `res/…` paths against the CWD, and `NODE_BINARY` is documented
/// relative to the root — so both the node's working directory and the binary
/// path hang off this.
const REPO_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// `NODE_BINARY` as an absolute path, so the binary and the runtime WASM beside
/// it resolve the same way no matter what the test's CWD is.
fn node_binary_path(binary: &str) -> PathBuf {
	let path = Path::new(binary);
	if path.is_absolute() { path.to_owned() } else { Path::new(REPO_ROOT).join(path) }
}

/// Generate a chain-spec JSON string by running `build-spec` in the fork-from node container.
fn generate_chainspec(image: &str, tag: &str) -> String {
	let output = Command::new("docker")
		.args(["run", "--rm", "-e", "CFG_PRESET=dev", &format!("{image}:{tag}"), "build-spec"])
		.output()
		.expect("docker run build-spec failed");
	assert!(
		output.status.success(),
		"build-spec failed: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	String::from_utf8(output.stdout).expect("invalid utf8 chain-spec")
}

/// The running node under test. Held for the duration of the test — dropping it
/// stops the node either way.
enum NodeUnderTest {
	Container { _container: ContainerAsync<GenericImage> },
	Local(Child),
}

impl Drop for NodeUnderTest {
	fn drop(&mut self) {
		if let NodeUnderTest::Local(child) = self {
			let _ = child.kill();
			let _ = child.wait();
		}
	}
}

/// In-process CLI calls leave websocket connections open, so the node's default cap of 100 runs
/// out during the post-fork steps (HTTP 429).
const RPC_MAX_CONNECTIONS_ARG: &str = "--rpc-max-connections 1000";

/// An unused localhost port, so a local node does not collide with whatever else
/// the developer has running.
fn free_port() -> u16 {
	TcpListener::bind("127.0.0.1:0")
		.expect("failed to bind an ephemeral port")
		.local_addr()
		.expect("ephemeral socket has no local address")
		.port()
}

/// Start the node under test on `chainspec` and return it with its RPC url.
async fn start_node(
	binary: Option<&str>,
	chainspec: String,
	tempdir: &Path,
	ledger_8_offchain_transactions: bool,
) -> (NodeUnderTest, String) {
	let switch = ledger_8_offchain_transactions.then_some((LEDGER_8_OFFCHAIN_TRANSACTIONS, "1"));
	let Some(binary) = binary else {
		let (name, tag) = test_image("midnight-node");
		let image = GenericImage::new(name, tag)
			.with_wait_for(WaitFor::message_on_stderr("Running JSON-RPC server"))
			.with_exposed_port(ContainerPort::Tcp(9944))
			.with_env_var("CFG_PRESET", "dev")
			.with_env_var("CHAIN", "/chainspec/chainspec.json")
			.with_env_var("APPEND_ARGS", RPC_MAX_CONNECTIONS_ARG)
			.with_copy_to("/chainspec/chainspec.json", chainspec.into_bytes());
		let image = match switch {
			Some((name, value)) => image.with_env_var(name, value),
			None => image,
		};
		let container = image.start().await.expect("failed to start midnight-node container");
		let port = container.get_host_port_ipv4(9944).await.expect("failed to get node RPC port");
		return (
			NodeUnderTest::Container { _container: container },
			format!("ws://127.0.0.1:{port}"),
		);
	};

	// The node takes its run arguments from the cfg rather than from argv — passing
	// any argument would *replace* the preset's `args` — so the ports go through
	// `APPEND_ARGS`. `dev`'s preset resolves its `res/…` paths against the CWD,
	// hence the repo root.
	let chainspec_path = tempdir.join("chainspec.json");
	std::fs::write(&chainspec_path, chainspec).expect("failed to write chainspec");
	let rpc_port = free_port();
	let child = Command::new(node_binary_path(binary))
		.current_dir(REPO_ROOT)
		.env("CFG_PRESET", "dev")
		.envs(switch)
		.env("CHAIN", &chainspec_path)
		.env("BASE_PATH", tempdir.join("chain"))
		.env(
			"APPEND_ARGS",
			format!("--rpc-port {rpc_port} --port 0 --no-prometheus {RPC_MAX_CONNECTIONS_ARG}"),
		)
		.spawn()
		.unwrap_or_else(|e| panic!("failed to spawn NODE_BINARY {binary}: {e}"));
	eprintln!(
		"[hardfork_e2e] started local node {binary} (pid {}) with RPC on {rpc_port}",
		child.id()
	);
	(NodeUnderTest::Local(child), format!("ws://127.0.0.1:{rpc_port}"))
}

/// The runtime WASM the upgrade applies: built alongside `NODE_BINARY` when
/// running locally, otherwise copied out of the node image.
fn runtime_wasm(binary: Option<&str>) -> Vec<u8> {
	let Some(binary) = binary else {
		let (name, tag) = test_image("midnight-node");
		let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
		let path_in_image = format!("/artifacts-{arch}/{RUNTIME_WASM_FILE}");
		let output = Command::new("docker")
			.args(["run", "--rm", "--entrypoint", "cat", &format!("{name}:{tag}"), &path_in_image])
			.output()
			.expect("docker run cat wasm failed");
		assert!(
			output.status.success(),
			"failed to extract wasm: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		return output.stdout;
	};

	let resolved = node_binary_path(binary);
	let dir = resolved.parent().expect("NODE_BINARY has no parent directory");
	// `cargo build`'s layout first, then the flat one of CI's binaries artifact.
	let candidates = [
		dir.join("wbuild/midnight-node-runtime").join(RUNTIME_WASM_FILE),
		dir.join(RUNTIME_WASM_FILE),
	];
	let path = match std::env::var("RUNTIME_WASM") {
		Ok(explicit) => PathBuf::from(explicit),
		Err(_) => candidates.iter().find(|p| p.exists()).cloned().unwrap_or_else(|| {
			panic!("no runtime WASM next to {binary} (tried {candidates:?}); set RUNTIME_WASM")
		}),
	};
	eprintln!("[hardfork_e2e] upgrading to runtime WASM at {}", path.display());
	std::fs::read(&path)
		.unwrap_or_else(|e| panic!("failed to read runtime WASM {}: {e}", path.display()))
}

/// Run a toolkit CLI command.
async fn run_cli(args: &[&str]) {
	let full_args: Vec<&str> =
		std::iter::once("midnight-node-toolkit").chain(args.iter().copied()).collect();
	eprintln!("[hardfork_e2e] running CLI: {full_args:?}");
	let cli = Cli::parse_from(full_args);
	if let Err(e) = run_command(cli.command).await {
		eprintln!("[hardfork_e2e] CLI command failed: {e}");
		eprintln!("[hardfork_e2e] error debug: {e:?}");
		panic!("CLI command failed: {e}");
	}
	eprintln!("[hardfork_e2e] CLI command succeeded");
}

/// Hash of the block at `height`, hex-encoded.
async fn block_hash_at(rpc: &RpcClient, height: u64) -> String {
	let hash: serde_json::Value = rpc
		.request("chain_getBlockHash", rpc_params![height])
		.await
		.unwrap_or_else(|e| panic!("chain_getBlockHash({height}) failed: {e}"));
	hash.as_str()
		.unwrap_or_else(|| panic!("no block at height {height}"))
		.to_owned()
}

/// The runtime `specVersion` *stored at* `hash`.
///
/// Raw `state_getRuntimeVersion` rather than subxt's typed metadata on purpose:
/// across a runtime upgrade the client's metadata follows the new runtime, so
/// anything the old runtime encoded decodes unreliably. See
/// `midnight_node_toolkit::commands::runtime_upgrade`.
async fn spec_version_at(rpc: &RpcClient, hash: &str) -> u64 {
	let version: serde_json::Value = rpc
		.request("state_getRuntimeVersion", rpc_params![hash])
		.await
		.unwrap_or_else(|e| panic!("state_getRuntimeVersion({hash}) failed: {e}"));
	version
		.get("specVersion")
		.and_then(|v| v.as_u64())
		.unwrap_or_else(|| panic!("no specVersion in runtime version at {hash}"))
}

async fn finalized_height(rpc: &RpcClient) -> u64 {
	let hash: serde_json::Value = rpc
		.request("chain_getFinalizedHead", rpc_params![])
		.await
		.expect("chain_getFinalizedHead failed");
	let header: serde_json::Value = rpc
		.request("chain_getHeader", rpc_params![hash])
		.await
		.expect("chain_getHeader failed");
	header
		.get("number")
		.and_then(|n| n.as_str())
		.and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
		.expect("no number in finalized header")
}

/// Locate the block that applied the new runtime code — the one whose committed
/// state pairs the *new* `:code` with the *old* ledger version's `StateKey`.
///
/// `frame_system` overwrites `:code` inside that block (the pre-fork runtime ships
/// `system_version: 1`, so the code is not staged in `:pending_code`), while
/// pallet-midnight's v8->v9 state translation only runs in the next block's
/// `initialize_block`. Executing a read at that hash therefore runs ledger-9 WASM
/// against a ledger-8 arena root, which is what GH #1959 reports.
///
/// `state_getRuntimeVersion` reports the code stored at a block, so the first
/// height reporting the new spec is exactly that block. spec_version is monotonic
/// along the chain, so binary-search for it.
async fn find_code_applied_block(rpc: &RpcClient, head: u64, old_spec: u64) -> u64 {
	let (mut lo, mut hi) = (1u64, head);
	while lo < hi {
		let mid = lo + (hi - lo) / 2;
		let hash = block_hash_at(rpc, mid).await;
		if spec_version_at(rpc, &hash).await > old_spec {
			hi = mid;
		} else {
			lo = mid + 1;
		}
	}
	lo
}

/// A plain (non-map) storage value at `hash`, or `None` if unset.
async fn storage_at(rpc: &RpcClient, pallet: &[u8], item: &[u8], hash: &str) -> Option<Vec<u8>> {
	let key = format!(
		"0x{}{}",
		hex::encode(sp_crypto_hashing::twox_128(pallet)),
		hex::encode(sp_crypto_hashing::twox_128(item)),
	);
	let value: Option<String> = rpc
		.request("state_getStorage", rpc_params![&key, hash])
		.await
		.unwrap_or_else(|e| panic!("state_getStorage({key}) failed at {hash}: {e}"));
	value.map(|v| hex::decode(v.trim_start_matches("0x")).expect("hex-encoded storage value"))
}

/// Every `CNightObservation::DustReapply*` event between `from` and `to`, as
/// `(height, event name, fields)`.
///
/// Decoded rather than inferred from storage, because the payload is the point:
/// a replay that self-cancelled or restored nothing winds up exactly like one
/// that worked, so `PreForkStateKey` being cleared says nothing about the
/// outcome. Unlike `spec_version_at`, decoding with the client's own metadata is
/// safe here — every block in this window already runs the new runtime.
async fn dust_replay_events(url: &str, from: u64, to: u64) -> Vec<(u64, String, Composite<()>)> {
	let api = OnlineClient::<MidnightNodeClientConfig>::from_insecure_url(url)
		.await
		.expect("failed to open subxt client");

	let mut found = Vec::new();
	for height in from..=to {
		let at = api
			.at_block(height)
			.await
			.unwrap_or_else(|e| panic!("failed to read block #{height}: {e}"));
		let events = at
			.events()
			.fetch()
			.await
			.unwrap_or_else(|e| panic!("failed to fetch events at #{height}: {e}"));

		for event in events.iter().filter_map(Result::ok) {
			if event.pallet_name() != "CNightObservation"
				|| !event.event_name().starts_with("DustReapply")
			{
				continue;
			}
			let fields = event.decode_fields_unchecked_as::<Composite<()>>().unwrap_or_else(|e| {
				panic!("failed to decode {} at #{height}: {e}", event.event_name())
			});
			found.push((height, event.event_name().to_owned(), fields));
		}
	}
	found
}

/// Every way of reading the ledger state must answer at `height`.
///
/// Both the `midnight_*` RPCs and a raw `state_call`: the fix lives in the ledger-9
/// host function, so the runtime API has to work at the skew block too — that is
/// the path subxt-based tooling (`chain-indexer`, GH #1969) takes, and it does not
/// go anywhere near the node's own RPC layer.
async fn assert_ledger_state_readable(rpc: &RpcClient, height: u64, label: &str) {
	let hash = block_hash_at(rpc, height).await;

	for method in ["midnight_zswapStateRoot", "midnight_ledgerStateRoot"] {
		let root: Vec<u8> = rpc
			.request(method, rpc_params![&hash])
			.await
			.unwrap_or_else(|e| panic!("{method} failed at {label} (#{height}, {hash}): {e}"));
		assert!(!root.is_empty(), "{method} returned an empty root at {label} (#{height})");
	}

	// `Result<Vec<u8>, LedgerApiError>` SCALE-encoded: a leading 0x00 is `Ok`, and
	// anything else is the pallet reporting a ledger error (0x01 plus the variant).
	for api in
		["MidnightRuntimeApi_get_ledger_state_root", "MidnightRuntimeApi_get_ledger_parameters"]
	{
		let encoded: String = rpc
			.request("state_call", rpc_params![api, "0x", &hash])
			.await
			.unwrap_or_else(|e| panic!("{api} failed at {label} (#{height}, {hash}): {e}"));
		assert!(
			encoded.starts_with("0x00"),
			"{api} returned an error at {label} (#{height}): {encoded}"
		);
	}

	eprintln!("[hardfork_e2e] ledger state readable at {label} (#{height})");
}

/// SCALE `Vec<u8>` of four bytes that are not a transaction.
const NOT_A_TRANSACTION: &str = "0x10deadbeef";

/// `Err(LedgerApiError::HostApiError)`, SCALE-encoded: the host declined the call.
const HOST_REFUSED: &str = "0x0109";

/// `Err(LedgerApiError::Deserialization(Transaction))`: a ledger parsed the bytes.
const NOT_DECODABLE: &str = "0x010001";

async fn transaction_call(rpc: &RpcClient, api: &str, height: u64) -> String {
	let hash = block_hash_at(rpc, height).await;
	rpc.request("state_call", rpc_params![api, NOT_A_TRANSACTION, &hash])
		.await
		.unwrap_or_else(|e| panic!("{api} failed at #{height} ({hash}): {e}"))
}

/// The old ledger takes no transaction from a caller: such a call at a pre-fork block is
/// refused by the host, while at a block the new ledger owns it is served.
///
/// The block that applied the new code is not probed: there the new runtime rejects bytes
/// that are not a transaction before any host call, so this cannot tell which ledger would
/// have parsed them.
async fn assert_old_ledger_takes_no_transactions(rpc: &RpcClient, applied: u64) {
	for api in
		["MidnightRuntimeApi_get_transaction_cost", "MidnightRuntimeApi_get_decoded_transaction"]
	{
		let pre_fork = transaction_call(rpc, api, applied - 1).await;
		assert_eq!(pre_fork, HOST_REFUSED, "{api} ran at the pre-fork block #{}", applied - 1);

		let post_migration = transaction_call(rpc, api, applied + 1).await;
		assert_eq!(post_migration, NOT_DECODABLE, "{api} was not served at #{}", applied + 1);
	}

	eprintln!("[hardfork_e2e] old ledger takes no transactions before #{applied}");
}

/// Apply the node under test's own runtime to the chain at `url`, and return a raw RPC client
/// with the height of the block that applied the new code, once the block after it is final.
async fn upgrade_runtime(node_binary: Option<&str>, tempdir: &Path, url: &str) -> (RpcClient, u64) {
	let wasm_path = tempdir.join("runtime.wasm");
	std::fs::write(&wasm_path, runtime_wasm(node_binary)).expect("write wasm");

	run_cli(&[
		"runtime-upgrade",
		"--wasm-file",
		wasm_path.to_str().unwrap(),
		"-c",
		"//Dave",
		"-c",
		"//Eve",
		"-t",
		"//Alice",
		"-t",
		"//Bob",
		"--rpc-url",
		url,
		"--signer-key",
		"//Alice",
	])
	.await;

	let rpc = RpcClient::from_insecure_url(url).await.expect("failed to open raw RPC client");
	let pre_fork_spec = {
		let hash = block_hash_at(&rpc, 1).await;
		spec_version_at(&rpc, &hash).await
	};
	let head = finalized_height(&rpc).await;
	let applied = find_code_applied_block(&rpc, head, pre_fork_spec).await;
	eprintln!(
		"[hardfork_e2e] new runtime code applied at #{applied} \
		 (pre-fork spec {pre_fork_spec}, finalized head #{head})"
	);
	assert!(applied > 1, "expected the code-applying block to be past #1, got #{applied}");
	assert!(applied < head, "expected the code-applying block to be below the finalized head");

	// `runtime-upgrade` already waits for finality to pass `applied`, but the
	// assertion below needs `applied + 1` to exist regardless.
	wait_for_finalized_block(url, applied + 1, Duration::from_secs(60)).await;

	(rpc, applied)
}

/// A node that has not been told otherwise gives ledger 8 no transaction off-chain, at any
/// block around the fork, while the upgrade itself (no ledger transaction) goes through.
#[test_log::test(tokio::test)]
async fn hardfork_old_ledger_takes_no_transactions() {
	let (old_name, old_tag) = test_image("midnight-node-fork-from");
	let chainspec_json = generate_chainspec(&old_name, &old_tag);
	let tempdir = tempfile::tempdir().expect("failed to create tempdir");
	let node_binary = std::env::var("NODE_BINARY").ok();
	let (_node, url) =
		start_node(node_binary.as_deref(), chainspec_json, tempdir.path(), false).await;
	wait_for_finalized_block(&url, 1, Duration::from_secs(60)).await;

	let (rpc, applied) = upgrade_runtime(node_binary.as_deref(), tempdir.path(), &url).await;
	assert_ledger_state_readable(&rpc, applied - 1, "pre-fork").await;
	assert_old_ledger_takes_no_transactions(&rpc, applied).await;
}

#[test_log::test(tokio::test)]
async fn hardfork_single_tx() {
	// 1. Generate chain-spec from fork-from node
	let (old_name, old_tag) = test_image("midnight-node-fork-from");
	let chainspec_json = generate_chainspec(&old_name, &old_tag);

	let tempdir = tempfile::tempdir().expect("failed to create tempdir");

	// 2. Start new node with fork-from chain-spec
	let node_binary = std::env::var("NODE_BINARY").ok();
	let (_node, url) =
		start_node(node_binary.as_deref(), chainspec_json, tempdir.path(), true).await;

	// Wait for finality. The toolkit CLI calls get_block_one_hash on
	// transaction-generating commands, which fails with OnlyGenesisFinalized
	// until finalized height >= 1.
	wait_for_finalized_block(&url, 1, Duration::from_secs(60)).await;

	// 3. Pre-fork: run single-tx to verify the new node works with the fork-from chain-spec
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		SOURCE_SEED,
		"--unshielded-amount",
		"10",
		"--destination-address",
		"mn_addr_undeployed1gkasr3z3vwyscy2jpp53nzr37v7n4r3lsfgj6v5g584dakjzt0xqun4d4r",
		"--destination-address",
		"mn_addr_undeployed1g9nr3mvjcey7ca8shcs5d4yjndcnmczf90rhv4nju7qqqlfg4ygs0t4ngm",
		"--destination-address",
		"mn_addr_undeployed12vv6yst6exn50pkjjq54tkmtjpyggmr2p07jwpk6pxd088resqzqszfgak",
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// 3b. GH #2180: fund the `ecdsa:` identity on both sides while still on ledger 8. Ledger 8 can
	//     hold NIGHT at the ECDSA address but not spend it, and the shielded coin is only visible
	//     later if the wallet replayed the ledger-8 leg. Step 7 checks both.
	let ecdsa_seed = format!("ecdsa:{ECDSA_SEED}");
	let ecdsa_address = address_of(&ecdsa_seed, "--unshielded");
	let ecdsa_shielded_address = address_of(&ecdsa_seed, "--shielded");

	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		SOURCE_SEED,
		"--unshielded-amount",
		&PREFORK_NIGHT.to_string(),
		"--destination-address",
		&ecdsa_address,
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		SOURCE_SEED,
		"--shielded-amount",
		&PREFORK_SHIELDED.to_string(),
		"--destination-address",
		&ecdsa_shielded_address,
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// Nothing to assert yet: `show-wallet --seed ecdsa:…` is refused while the tip is on ledger 8.
	eprintln!(
		"[hardfork_e2e] ecdsa identity funded pre-fork: {PREFORK_NIGHT} NIGHT + {PREFORK_SHIELDED} shielded"
	);

	// 4. Runtime upgrade: take the new WASM from the node under test and apply it
	// 5. GH #1959: the whole fork boundary must stay readable. The block that
	//    applied the new code carries a ledger-8 `StateKey` under ledger-9 `:code`,
	//    so the ledger-9 host API has to detect that and serve the read from the
	//    ledger-8 bridge; the block after it is already translated to v9 and must
	//    keep taking the ordinary ledger-9 path.
	let (rpc, applied) = upgrade_runtime(node_binary.as_deref(), tempdir.path(), &url).await;

	assert_ledger_state_readable(&rpc, applied - 1, "pre-fork").await;
	assert_ledger_state_readable(&rpc, applied, "code-applied block").await;
	assert_ledger_state_readable(&rpc, applied + 1, "post-migration").await;

	// 5b. The cNIGHT dust generation replay (pallet-cnight-observation v1 -> v2)
	//     arms itself in the code-applying block and then runs as a multi-block
	//     migration. It must wind up: while it is in flight `process_tokens`
	//     ignores every Cardano observation, so a replay that never finishes
	//     silently strands the observer. Storage version 2 with the pre-fork key
	//     cleared is exactly "wound up", by either the restore or the
	//     self-cancel path.
	//
	//     Winding up is necessary but not sufficient, so the events say which
	//     path it took. The fork-from chain-spec ships cNIGHT `UtxoOwners` with
	//     matching ledger-8 dust generation entries, so the replay here is the
	//     real restore — a `DustReapplySkipped`, or a `DustReapplyCompleted` that
	//     applied nothing, means it fell short (both carry `applied`, so the log
	//     line below says how far it got).
	wait_for_finalized_block(&url, applied + 3, Duration::from_secs(60)).await;
	let head_hash = block_hash_at(&rpc, applied + 3).await;
	assert_eq!(
		storage_at(&rpc, b"CNightObservation", b":__STORAGE_VERSION__:", &head_hash).await,
		Some(vec![2, 0]),
		"cnight-observation must reach storage version 2 (dust replay wound up) by #{}",
		applied + 3,
	);
	assert_eq!(
		storage_at(&rpc, b"CNightObservation", b"PreForkStateKey", &head_hash).await,
		None,
		"the pre-fork ledger state key must be cleared once the dust replay winds up",
	);

	let replay = dust_replay_events(&url, applied, applied + 3).await;
	for (height, name, fields) in &replay {
		eprintln!("[hardfork_e2e] #{height} CNightObservation::{name} {fields:?}");
	}
	let completed = replay
		.iter()
		.find(|(_, name, _)| name == "DustReapplyCompleted")
		.unwrap_or_else(|| {
			panic!("the dust replay must complete by #{}, saw {replay:?}", applied + 3)
		});
	let restored = completed
		.2
		.at("applied")
		.and_then(|v| v.as_u128())
		.expect("DustReapplyCompleted must carry an `applied` count");
	assert!(
		restored > 0,
		"the dust replay restored nothing; the fork-from chain-spec's cNIGHT UtxoOwners \
		 should have given it work to do ({completed:?})",
	);
	eprintln!(
		"[hardfork_e2e] dust generation replay restored {restored} entries by #{}",
		completed.0
	);

	// 5c. The fork wipes dust state, and the replay above only restores cNIGHT's
	//     slice of it. The genesis wallets hold *native* NIGHT, so they cross the
	//     fork still holding NIGHT but generating no DUST — and with no DUST they
	//     cannot pay a fee. Re-register the source wallet's dust address to start
	//     generation again. The registration funds itself from the retroactive DUST its
	//     now-generationless NIGHT accrued, which is exactly the path a real
	//     holder takes after the wipe.
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"register-dust-address",
		"--wallet-seed",
		SOURCE_SEED,
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// The sender only returns once the registration is finalized, but the NIGHT it
	// re-registered starts generating from *that* block's time — at the tip there
	// is still nothing accrued to spend. Give it a couple of blocks.
	let registered_at = finalized_height(&rpc).await;
	wait_for_finalized_block(&url, registered_at + 2, Duration::from_secs(60)).await;
	eprintln!("[hardfork_e2e] dust address re-registered by #{registered_at}");

	// 6. Post-fork: run single-tx again to verify the node still works after the (future) upgrade
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		SOURCE_SEED,
		"--unshielded-amount",
		"10",
		"--destination-address",
		"mn_addr_undeployed1gkasr3z3vwyscy2jpp53nzr37v7n4r3lsfgj6v5g584dakjzt0xqun4d4r",
		"--destination-address",
		"mn_addr_undeployed1g9nr3mvjcey7ca8shcs5d4yjndcnmczf90rhv4nju7qqqlfg4ygs0t4ngm",
		"--destination-address",
		"mn_addr_undeployed12vv6yst6exn50pkjjq54tkmtjpyggmr2p07jwpk6pxd088resqzqszfgak",
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// 7. GH #2180: `ecdsa:` seeds on a chain with ledger-8 history, funded pre-fork in step 3b.

	// 7a. Both pre-fork funds must have crossed the fork. The shielded coin is the regression: it
	//     lives in replayed wallet state, so a wallet built at the fork reports zero.
	let post_fork = wallet_state(&ecdsa_seed, &url).await;
	assert!(
		post_fork.coins.values().any(|c| c.value == PREFORK_SHIELDED),
		"the shielded coin received before the fork must survive it; got {:?}",
		post_fork.coins,
	);
	assert!(
		post_fork.utxos.iter().any(|u| u.value == PREFORK_NIGHT),
		"the NIGHT sent to the ECDSA address before the fork must survive it; got {:?}",
		post_fork.utxos,
	);
	eprintln!("[hardfork_e2e] pre-fork NIGHT and shielded coin both survived the fork");

	// 7b. Spend the pre-fork NIGHT before any post-fork funding exists. The ECDSA wallet has no
	//     DUST after the fork, so the Schnorr wallet pays the fee.
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		&ecdsa_seed,
		"--funding-seed",
		SOURCE_SEED,
		"--unshielded-amount",
		&(PREFORK_NIGHT / 2).to_string(),
		"--destination-address",
		"mn_addr_undeployed1gkasr3z3vwyscy2jpp53nzr37v7n4r3lsfgj6v5g584dakjzt0xqun4d4r",
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// 7c. Spend the pre-fork shielded coin. A zswap input is proved, not signed, so only the
	//     replayed state matters.
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		&ecdsa_seed,
		"--funding-seed",
		SOURCE_SEED,
		"--shielded-amount",
		&(PREFORK_SHIELDED / 2).to_string(),
		"--destination-address",
		"mn_shield-addr_undeployed1tdu4jzhm7xn9qhzwweleyszxmhtt7fnzfhql42g87aay2jdjvau3fljgum7nqky8cj5mmm697rd33uyh6dnw42thuucjp7da74nje0sggh42d",
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// 7d. Fund it again post-fork, from the Schnorr genesis wallet.
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		SOURCE_SEED,
		"--unshielded-amount",
		"1000",
		"--destination-address",
		&ecdsa_address,
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// 7e. Spend that post-fork funding too.
	run_cli(&[
		"generate-txs",
		"--fetch-cache",
		"inmemory",
		"single-tx",
		"--source-seed",
		&ecdsa_seed,
		"--funding-seed",
		SOURCE_SEED,
		"--unshielded-amount",
		"1",
		"--destination-address",
		"mn_addr_undeployed1gkasr3z3vwyscy2jpp53nzr37v7n4r3lsfgj6v5g584dakjzt0xqun4d4r",
		"-s",
		&url,
		"-d",
		&url,
	])
	.await;

	// 7f. The read path resolves the identity too.
	run_cli(&["show-wallet", "--fetch-cache", "inmemory", "--seed", &ecdsa_seed, "-s", &url]).await;

	// 7g. A contract with an ECDSA maintenance committee.
	if contract_artifacts_ready() {
		run_cli(&[
			"generate-txs",
			"--fetch-cache",
			"inmemory",
			"contract-simple",
			"deploy",
			"--authority-seed",
			&ecdsa_seed,
			"-s",
			&url,
			"-d",
			&url,
		])
		.await;
	} else {
		eprintln!(
			"[hardfork_e2e] MIDNIGHT_LEDGER_TEST_STATIC_DIR unset; skipping ECDSA committee deploy"
		);
	}
}
