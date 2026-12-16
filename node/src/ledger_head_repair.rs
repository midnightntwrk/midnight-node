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

//! Start-up repair for a best block whose ledger state never reached the separate ledger DB.
//!
//! With separate storage the ledger arena and the block database are two ParityDb instances whose
//! commits are written to disk asynchronously and independently. A process killed just after a
//! block import can keep the block but lose its ledger state, leaving the node unable to import
//! anything on top of it ("Ledger state root ... not in storage"). Reverting the unfinalized blocks
//! that point at missing ledger state lets the node re-import them from peers.

use std::sync::Arc;

use midnight_node_runtime::opaque::Block;
use sc_client_api::Backend;
use sp_blockchain::HeaderBackend;
use sp_runtime::traits::{Header, One, Zero};

use crate::service::{FullBackend, FullClient};

const LOG_TARGET: &str = "midnight-ledger-repair";

/// Reverts the unfinalized blocks at the head of the chain whose ledger state is missing from the
/// separate ledger DB. Finalized blocks are never reverted; a missing finalized state is left to the
/// warp ledger-sync recovery monitor.
pub fn revert_blocks_missing_ledger_state(
	client: &Arc<FullClient>,
	backend: &Arc<FullBackend>,
) -> Result<(), sp_blockchain::Error> {
	let info = client.info();
	let mut hash = info.best_hash;
	let mut number = info.best_number;
	let mut missing: u32 = 0;

	while number > info.finalized_number {
		let Some(state_key) =
			crate::warp_ledger_sync::read_state_key::<Block, _, FullBackend>(&**client, hash)?
		else {
			break;
		};
		if midnight_node_ledger::has_ledger_state(false, &state_key) {
			break;
		}
		log::warn!(
			target: LOG_TARGET,
			"Ledger state of unfinalized block #{number} ({hash:?}) is missing from the ledger DB"
		);
		missing += 1;
		let header = client
			.header(hash)?
			.ok_or_else(|| sp_blockchain::Error::UnknownBlock(format!("{hash:?}")))?;
		hash = *header.parent_hash();
		number -= One::one();
	}

	if missing.is_zero() {
		return Ok(());
	}

	sc_consensus_grandpa::revert(client.clone(), missing.into())?;
	let (reverted, _) = backend.revert(missing.into(), false)?;
	log::warn!(
		target: LOG_TARGET,
		"Reverted {reverted} block(s) to #{number}; they will be re-imported from peers"
	);
	Ok(())
}
