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

//! Panic guard for node-side reads of the ledger arena.
//!
//! The storage crates panic on a missing node. In the runtime executor that is a runtime API
//! error; in node code (RPC, warp ledger-sync) the panic hook would exit the process.
//! [`guard_arena_read`] turns such a panic into an error, for a read whose state is released
//! and swept while it runs (`gc::state_retained` is checked when it starts).

use std::{
	any::Any,
	panic::{AssertUnwindSafe, catch_unwind},
};

const LOG_TARGET: &str = "midnight::ledger";

fn panic_message(payload: &(dyn Any + Send)) -> String {
	payload
		.downcast_ref::<&str>()
		.map(|s| (*s).to_string())
		.or_else(|| payload.downcast_ref::<String>().cloned())
		.unwrap_or_else(|| "non-string panic payload".to_string())
}

/// Run `f`, a read of the ledger state at `state_key`, converting a panic into an error logged
/// at `warn`. Holds `AbortGuard::force_unwind()` on this thread,
/// so the panic hook unwinds instead of exiting. The arena's locks do not poison and a read
/// stages no writes, so the arena stays usable.
pub fn guard_arena_read<R>(
	what: &str,
	state_key: &[u8],
	f: impl FnOnce() -> R,
) -> Result<R, String> {
	let _unwind = sp_panic_handler::AbortGuard::force_unwind();
	catch_unwind(AssertUnwindSafe(f)).map_err(|payload| {
		let error = format!("ledger arena read panicked: {}", panic_message(&*payload));
		log::warn!(
			target: LOG_TARGET,
			"⚠️  {what} at StateKey {}: {error}; returning an error",
			hex::encode(state_key)
		);
		error
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn maps_a_panic_to_an_error_and_passes_values_through() {
		assert_eq!(guard_arena_read("test", b"key", || 7), Ok(7));
		let err = guard_arena_read("test", b"key", || -> u32 { panic!("missing node") });
		assert_eq!(err, Err("ledger arena read panicked: missing node".to_string()));
		let err = guard_arena_read("test", b"key", || -> u32 { panic!("{}", String::from("x")) });
		assert_eq!(err, Err("ledger arena read panicked: x".to_string()));
	}
}
