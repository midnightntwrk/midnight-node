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

//! Start-up repair for blocks whose ledger state never reached the separate ledger DB.
//!
//! With separate storage the ledger arena and the block database are two ParityDb instances whose
//! commits are written to disk asynchronously and independently. A process killed just after a
//! block import can keep the block but lose its ledger state, leaving the node unable to import
//! anything on top of it ("Ledger state root ... not in storage"). Re-executing those blocks on
//! their parents' ledger state writes the missing state again. The block may already be finalized,
//! so it is re-executed in place; reverting is only the fallback, for unfinalized blocks.

use std::sync::Arc;

use midnight_node_runtime::opaque::Block;
use parity_scale_codec::Encode;
use sc_client_api::{Backend, BlockBackend, CallExecutor, ExecutorProvider};
use sp_blockchain::HeaderBackend;
use sp_core::traits::CallContext;
use sp_runtime::{
	DigestItem,
	traits::{Block as BlockT, Header},
};

use crate::service::{FullBackend, FullClient};

const LOG_TARGET: &str = "midnight-ledger-repair";

/// Bounds the walk back from the best block; a longer gap is not this failure.
const MAX_BLOCKS: usize = 64;

fn ledger_state_present(
	client: &FullClient,
	hash: <Block as BlockT>::Hash,
) -> Result<Option<bool>, sp_blockchain::Error> {
	let Some(key) = crate::warp_ledger_sync::read_state_key::<Block, _, FullBackend>(client, hash)?
	else {
		return Ok(None);
	};
	// Tags this binary cannot read are not evidence of missing state; the versions match
	// `has_ledger_state`'s dispatch.
	if !matches!(midnight_node_ledger::ledger_state_tag_version(&key), Some(13 | 16..=19)) {
		return Ok(None);
	}
	Ok(Some(midnight_node_ledger::has_ledger_state(false, &key)))
}

/// Repairs the head of the chain after an unclean shutdown on separate storage. Blocks whose ledger
/// state is missing are re-executed; if that fails and they are all unfinalized, they are reverted
/// so they are imported again from peers.
pub fn repair_missing_ledger_state(client: &Arc<FullClient>, backend: &Arc<FullBackend>) {
	let missing = match find_missing(client) {
		Ok(missing) if missing.is_empty() => return,
		Ok(missing) => missing,
		Err(e) => {
			log::error!(target: LOG_TARGET, "Could not check for missing ledger state: {e}");
			return;
		},
	};
	let Err(e) = reexecute(client, &missing) else { return };
	log::error!(target: LOG_TARGET, "Could not restore missing ledger state: {e}");

	let finalized = client.info().finalized_number;
	let lowest = missing.first().map(|(_, number)| *number).unwrap_or_default();
	if lowest <= finalized {
		log::error!(
			target: LOG_TARGET,
			"Block #{lowest} is finalized and cannot be reverted; restore the chain database from a snapshot"
		);
		return;
	}
	let blocks = missing.len() as u32;
	let reverted = sc_consensus_grandpa::revert(client.clone(), blocks)
		.and_then(|()| backend.revert(blocks, false));
	match reverted {
		Ok((count, _)) => log::warn!(
			target: LOG_TARGET,
			"Reverted {count} unfinalized block(s) from #{lowest}; they will be imported again from peers"
		),
		Err(e) => log::error!(target: LOG_TARGET, "Could not revert the blocks: {e}"),
	}
}

/// The blocks at the head of the chain whose ledger state is missing, oldest first.
fn find_missing(
	client: &FullClient,
) -> Result<Vec<(<Block as BlockT>::Hash, u32)>, sp_blockchain::Error> {
	let mut missing = Vec::new();
	let mut hash = client.info().best_hash;
	while ledger_state_present(client, hash)? == Some(false) {
		let header = client
			.header(hash)?
			.ok_or_else(|| sp_blockchain::Error::UnknownBlock(format!("{hash:?}")))?;
		if missing.len() == MAX_BLOCKS {
			return Err(sp_blockchain::Error::Backend(format!(
				"ledger state missing for more than {MAX_BLOCKS} blocks below #{}",
				header.number()
			)));
		}
		missing.push((hash, *header.number()));
		hash = *header.parent_hash();
	}
	missing.reverse();
	Ok(missing)
}

/// Re-executes `missing` in order, so each block runs on its parent's restored ledger state.
fn reexecute(
	client: &FullClient,
	missing: &[(<Block as BlockT>::Hash, u32)],
) -> Result<(), sp_blockchain::Error> {
	for &(hash, number) in missing {
		log::warn!(
			target: LOG_TARGET,
			"Ledger state of block #{number} ({hash:?}) is missing from the ledger DB; re-executing it"
		);
		let mut block = client
			.block(hash)?
			.ok_or_else(|| sp_blockchain::Error::UnknownBlock(format!("{hash:?}")))?
			.block;
		// Import executes the block without its consensus seal; the stored header still has it.
		block.header.digest.logs.retain(|item| !matches!(item, DigestItem::Seal(..)));
		let parent = *block.header().parent_hash();
		client.executor().call(
			parent,
			"Core_execute_block",
			&block.encode(),
			CallContext::Onchain { import: true },
		)?;
		if ledger_state_present(client, hash)? != Some(true) {
			return Err(sp_blockchain::Error::Backend(format!(
				"re-executing block #{number} did not restore its ledger state"
			)));
		}
		log::info!(target: LOG_TARGET, "Restored the ledger state of block #{number}");
	}
	Ok(())
}
