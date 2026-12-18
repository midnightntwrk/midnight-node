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

//! The node must close every parity-db cleanly before it exits: on SIGTERM, and after a subcommand
//! that opens the databases. A database that is not dropped before the process exits keeps its
//! write-ahead log files (`log0`, `log1`, ...); queued commits that never reached them are lost,
//! and the node restarts behind the tip it had.

#![cfg(target_os = "linux")]

use std::{
	io::{BufRead, BufReader},
	os::unix::process::CommandExt,
	path::{Path, PathBuf},
	process::{Child, Command, Stdio},
	sync::mpsc,
	time::{Duration, Instant},
};

const BLOCKS_BEFORE_SHUTDOWN: u32 = 3;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(180);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(90);

#[test]
fn sigterm_closes_unified_storage_cleanly() {
	sigterm_closes_databases_cleanly("unified", 1);
}

// Delete together with `storage_separation = "separate"`.
#[test]
fn sigterm_closes_separate_storage_cleanly() {
	sigterm_closes_databases_cleanly("separate", 2);
}

/// `expected_dbs`: how many parity-dbs the node opens in this mode, so a mode the node ignored fails.
fn sigterm_closes_databases_cleanly(storage_separation: &str, expected_dbs: usize) {
	let base_path = tempfile::tempdir().unwrap();
	let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();

	let mut command = Command::new(env!("CARGO_BIN_EXE_midnight-node"));
	command
		.current_dir(workspace_root)
		// The node reads its configuration from environment variables; keep the caller's out.
		.env_clear()
		.env("PATH", std::env::var_os("PATH").unwrap_or_default())
		.env("CFG_PRESET", "dev")
		.env("STORAGE_SEPARATION", storage_separation)
		.env(
			"APPEND_ARGS",
			format!(
				"--base-path '{}' --port 0 --rpc-port 0 --prometheus-port 0",
				base_path.path().display()
			),
		)
		.stdout(Stdio::null())
		.stderr(Stdio::piped());
	// SAFETY: `prctl` is async-signal-safe. Kills the node if the spawning test thread dies first.
	unsafe {
		command.pre_exec(|| {
			if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
				return Err(std::io::Error::last_os_error());
			}
			Ok(())
		});
	}
	let mut node = NodeProcess(command.spawn().unwrap());

	let (tx, lines) = mpsc::channel();
	let stderr = node.0.stderr.take().unwrap();
	std::thread::spawn(move || {
		for line in BufReader::new(stderr).lines().map_while(Result::ok) {
			if tx.send(line).is_err() {
				break;
			}
		}
	});

	let mut log = Vec::new();
	let deadline = Instant::now() + STARTUP_TIMEOUT;
	while imported_block(&log) < Some(BLOCKS_BEFORE_SHUTDOWN) {
		let remaining = deadline.saturating_duration_since(Instant::now());
		match lines.recv_timeout(remaining) {
			Ok(line) => log.push(line),
			Err(_) => panic!(
				"node did not import block {BLOCKS_BEFORE_SHUTDOWN} in {STARTUP_TIMEOUT:?}:\n{}",
				log.join("\n")
			),
		}
	}

	let pid = libc::pid_t::try_from(node.0.id()).unwrap();
	// SAFETY: plain syscall; the child has not been reaped yet, so the pid is still the node's.
	assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0, "failed to send SIGTERM");

	let exit = wait_with_timeout(&mut node.0, SHUTDOWN_TIMEOUT);
	log.extend(lines.try_iter());
	let exit = exit.unwrap_or_else(|| {
		panic!("node did not exit within {SHUTDOWN_TIMEOUT:?} of SIGTERM:\n{}", log.join("\n"))
	});
	assert!(exit.success(), "node exited with {exit} after SIGTERM:\n{}", log.join("\n"));

	assert_closed_cleanly(base_path.path(), expected_dbs, &log.join("\n"));
}

#[test]
fn revert_closes_unified_storage_cleanly() {
	subcommand_closes_databases_cleanly("unified", 1);
}

// Delete together with `storage_separation = "separate"`.
#[test]
fn revert_closes_separate_storage_cleanly() {
	subcommand_closes_databases_cleanly("separate", 2);
}

/// Building the node writes the genesis block, so `revert` on a fresh chain has commits to flush.
fn subcommand_closes_databases_cleanly(storage_separation: &str, expected_dbs: usize) {
	let base_path = tempfile::tempdir().unwrap();
	let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();

	let mut command = Command::new(env!("CARGO_BIN_EXE_midnight-node"));
	command
		.current_dir(workspace_root)
		.env_clear()
		.env("PATH", std::env::var_os("PATH").unwrap_or_default())
		.env("CFG_PRESET", "dev")
		.env("STORAGE_SEPARATION", storage_separation)
		.arg("revert")
		.arg("--base-path")
		.arg(base_path.path())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	let output = command.output().unwrap();
	let log = format!(
		"{}{}",
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	);
	assert!(output.status.success(), "revert exited with {}:\n{log}", output.status);

	assert_closed_cleanly(base_path.path(), expected_dbs, &log);
}

fn assert_closed_cleanly(base_path: &Path, expected_dbs: usize, log: &str) {
	let db_dirs = parity_db_dirs(base_path);
	assert_eq!(db_dirs.len(), expected_dbs, "parity-dbs found: {db_dirs:?}");
	for dir in db_dirs {
		let wal: Vec<_> = std::fs::read_dir(&dir)
			.unwrap()
			.filter_map(|e| e.ok())
			.map(|e| e.file_name().to_string_lossy().into_owned())
			.filter(|name| is_wal_file(name))
			.collect();
		assert!(
			wal.is_empty(),
			"parity-db at {} was not closed: write-ahead log files {wal:?} left behind:\n{log}",
			dir.display(),
		);
	}
}

/// Highest block number from `Imported #N` log lines.
fn imported_block(log: &[String]) -> Option<u32> {
	log.iter()
		.filter_map(|line| {
			let rest = &line[line.find("Imported #")? + "Imported #".len()..];
			let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
			digits.parse().ok()
		})
		.max()
}

/// Every directory under `root` that holds a parity-db, recognised by its `metadata` file.
fn parity_db_dirs(root: &Path) -> Vec<PathBuf> {
	let mut found = Vec::new();
	let mut pending = vec![root.to_path_buf()];
	while let Some(dir) = pending.pop() {
		let Ok(entries) = std::fs::read_dir(&dir) else { continue };
		for entry in entries.filter_map(|e| e.ok()) {
			let path = entry.path();
			if path.is_dir() {
				pending.push(path);
			} else if entry.file_name() == "metadata" {
				found.push(dir.clone());
			}
		}
	}
	found
}

/// parity-db names its write-ahead log files `log0`, `log1`, ...
fn is_wal_file(name: &str) -> bool {
	name.strip_prefix("log")
		.is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
	let deadline = Instant::now() + timeout;
	while Instant::now() < deadline {
		if let Some(status) = child.try_wait().unwrap() {
			return Some(status);
		}
		std::thread::sleep(Duration::from_millis(50));
	}
	None
}

/// Kills the node if the test panics before it exits.
struct NodeProcess(Child);

impl Drop for NodeProcess {
	fn drop(&mut self) {
		if let Ok(None) = self.0.try_wait() {
			let _ = self.0.kill();
			let _ = self.0.wait();
		}
	}
}
