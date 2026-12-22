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

//! Override of the `sp_io` logging host function that re-levels cNIGHT observation noise from
//! older runtimes to what current runtimes log. Runtime code is executed from chain state, so
//! these logs reappear whenever pre-upgrade blocks are imported, regardless of the node version.

use frame_system::LastRuntimeUpgradeInfo;
use parity_scale_codec::Decode;
use sp_core::RuntimeInterfaceLogLevel;
use sp_runtime_interface::{
	pass_by::{PassAs, PassFatPointerAndRead},
	runtime_interface,
};

/// `spec_version` of the newest released runtime that emits the legacy messages (node 1.0.400).
const LAST_LEGACY_SPEC_VERSION: u32 = 1_000_300;

fn legacy_level(message: &str) -> Option<log::Level> {
	use log::Level::*;
	if message.starts_with("No valid dust registration for ")
		|| message.starts_with("No create event for UTXO: ")
	{
		Some(Trace)
	} else if let Some(err) =
		message.strip_prefix("Fatal: Unable to construct CNightGeneratesDustEvent: ")
	{
		// Out-of-range keys come from user-controlled Cardano datums. 0.22.x runtimes derive
		// `RuntimeDebug`, which hides the variant, so those are assumed to be the same case.
		Some(if err == "Deserialization(DustPublicKey)" || err == "<wasm:stripped>" {
			Debug
		} else {
			Warn
		})
	} else {
		None
	}
}

/// The host function cannot see which runtime called it, so this reads the version the
/// executing state records. `None` outside runtime execution.
fn running_spec_version() -> Option<u32> {
	let key = frame_support::storage::storage_prefix(b"System", b"LastRuntimeUpgrade");
	let raw = sp_externalities::with_externalities(|ext| ext.storage(&key)).flatten()?;
	LastRuntimeUpgradeInfo::decode(&mut &raw[..])
		.ok()
		.map(|info| info.spec_version.0)
}

fn effective_level(level: log::Level, message: &str) -> log::Level {
	legacy_level(message)
		.filter(|_| running_spec_version().is_some_and(|v| v <= LAST_LEGACY_SPEC_VERSION))
		.unwrap_or(level)
}

/// Must keep the `Logging` name and `log` signature of `sp_io::logging` so that it registers as
/// `ext_logging_log_version_1` and replaces the stock host function.
#[runtime_interface]
pub trait Logging {
	fn log(
		level: PassAs<RuntimeInterfaceLogLevel, u8>,
		target: PassFatPointerAndRead<&str>,
		message: PassFatPointerAndRead<&[u8]>,
	) {
		if let Ok(message) = core::str::from_utf8(message) {
			log::log!(target: target, effective_level(level.into(), message), "{}", message)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use parity_scale_codec::Encode;
	use sc_executor::sp_wasm_interface::{Function, HostFunctions as _};

	const DUST_KEY: &str =
		"Fatal: Unable to construct CNightGeneratesDustEvent: Deserialization(DustPublicKey)";

	#[test]
	fn matches_only_legacy_cnight_noise() {
		use log::Level::*;
		let cases = [
			("No valid dust registration for CardanoRewardAddressBytes([225])", Some(Trace)),
			("No create event for UTXO: a77f#1", Some(Trace)),
			(DUST_KEY, Some(Debug)),
			("Fatal: Unable to construct CNightGeneratesDustEvent: <wasm:stripped>", Some(Debug)),
			(
				"Fatal: Unable to construct CNightGeneratesDustEvent: Deserialization(NetworkId)",
				Some(Warn),
			),
			("Registration for foo is invalid", None),
			("error: registration UTXO 0xab#0 for x observed twice", None),
		];
		for (message, expected) in cases {
			assert_eq!(legacy_level(message), expected, "{message}");
		}
	}

	fn level_under_spec(spec_version: Option<u32>) -> log::Level {
		let mut ext = sp_io::TestExternalities::default();
		if let Some(v) = spec_version {
			ext.insert(
				frame_support::storage::storage_prefix(b"System", b"LastRuntimeUpgrade").to_vec(),
				LastRuntimeUpgradeInfo { spec_version: v.into(), spec_name: "midnight".into() }
					.encode(),
			);
		}
		ext.execute_with(|| effective_level(log::Level::Error, DUST_KEY))
	}

	#[test]
	fn relevels_only_under_legacy_runtimes() {
		use log::Level::*;
		assert_eq!(level_under_spec(Some(1_000_000)), Debug);
		assert_eq!(level_under_spec(Some(LAST_LEGACY_SPEC_VERSION)), Debug);
		assert_eq!(level_under_spec(Some(2_001_100)), Error);
		assert_eq!(level_under_spec(None), Error);
		assert_eq!(effective_level(Error, DUST_KEY), Error);
	}

	#[test]
	fn overrides_stock_log_host_function() {
		let names =
			|fs: Vec<&'static dyn Function>| fs.iter().map(|f| f.name()).collect::<Vec<_>>();
		assert_eq!(names(logging::HostFunctions::host_functions()), ["ext_logging_log_version_1"]);
		assert!(
			names(sp_io::SubstrateHostFunctions::host_functions())
				.contains(&"ext_logging_log_version_1")
		);
	}
}
