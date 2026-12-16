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

//! A node on separate storage whose ledger DB is behind its block DB, as an unclean shutdown can
//! leave it, must restore the missing ledger state on start-up and keep producing blocks.

#![cfg(target_os = "linux")]

use std::{
	io::{BufRead, BufReader},
	os::unix::process::CommandExt,
	path::Path,
	process::{Child, Command, Stdio},
	sync::mpsc,
	time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(180);

#[test]
fn separate_storage_restores_ledger_state_missing_at_the_head() {
	let base_path = tempfile::tempdir().unwrap();
	let ledger = base_path.path().join("ledger_storage");
	let stale = tempfile::tempdir().unwrap();

	let first = run_until(base_path.path(), |log| imported_block(log) >= Some(2));
	let stale_at = imported_block(&first).unwrap();
	copy_dir(&ledger, stale.path());

	let second = run_until(base_path.path(), |log| imported_block(log) >= Some(stale_at + 3));
	let best = imported_block(&second).unwrap();

	std::fs::remove_dir_all(&ledger).unwrap();
	copy_dir(stale.path(), &ledger);

	let third = run_until(base_path.path(), |log| imported_block(log) > Some(best));
	let log = third.join("\n");
	assert!(
		log.contains(&format!("Restored the ledger state of block #{best}")),
		"block #{best} was not restored:\n{log}"
	);
	assert!(
		!log.contains("Could not restore missing ledger state")
			&& !log.contains("Could not check for missing ledger state"),
		"the repair failed:\n{log}"
	);
}

/// Runs the dev node on separate storage until `done` holds for its log, then stops it with SIGTERM.
fn run_until(base_path: &Path, done: impl Fn(&[String]) -> bool) -> Vec<String> {
	let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
	let mut command = Command::new(env!("CARGO_BIN_EXE_midnight-node"));
	command
		.current_dir(workspace_root)
		.env_clear()
		.env("PATH", std::env::var_os("PATH").unwrap_or_default())
		.env("CFG_PRESET", "dev")
		.env("STORAGE_SEPARATION", "separate")
		.env(
			"APPEND_ARGS",
			format!(
				"--base-path '{}' --port 0 --rpc-port 0 --prometheus-port 0",
				base_path.display()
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
	let deadline = Instant::now() + TIMEOUT;
	while !done(&log) {
		match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
			Ok(line) => log.push(line),
			Err(_) => panic!("node did not get there in {TIMEOUT:?}:\n{}", log.join("\n")),
		}
	}

	let pid = libc::pid_t::try_from(node.0.id()).unwrap();
	// SAFETY: plain syscall; the child has not been reaped yet, so the pid is still the node's.
	assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0, "failed to send SIGTERM");
	let deadline = Instant::now() + TIMEOUT;
	while node.0.try_wait().unwrap().is_none() {
		assert!(Instant::now() < deadline, "node did not exit:\n{}", log.join("\n"));
		std::thread::sleep(Duration::from_millis(50));
	}
	log.extend(lines.try_iter());
	log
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

fn copy_dir(from: &Path, to: &Path) {
	std::fs::create_dir_all(to).unwrap();
	for entry in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
		let target = to.join(entry.file_name());
		if entry.file_type().unwrap().is_dir() {
			copy_dir(&entry.path(), &target);
		} else {
			std::fs::copy(entry.path(), target).unwrap();
		}
	}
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
