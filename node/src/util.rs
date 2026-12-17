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

use std::fs;
use std::io;
use std::path::Path;

use midnight_node_runtime::Runtime;
use parity_scale_codec::Decode;
use sc_client_api::{Backend, StorageKey, StorageProvider};
use sp_runtime::traits::Block as BlockT;

pub fn remove_dir_contents<P: AsRef<Path>>(path: P) -> io::Result<()> {
	for entry in fs::read_dir(path)? {
		let path = entry?.path();
		if path.is_dir() {
			fs::remove_dir_all(path)?;
		} else {
			fs::remove_file(path)?;
		}
	}
	Ok(())
}

/// Read and decode the on-chain `pallet_midnight::StateKey` at `hash` — the tagged
/// `TypedArenaKey<Ledger>` bytes the ledger arena is keyed by. No runtime API exposes `StateKey` (it
/// has only a `#[pallet::getter]`), so callers read it by storage key. The stored
/// value is `SCALE(Vec<u8>)`; the inner bytes are the key. Returns `Ok(None)` if the pallet has no
/// `StateKey` at that block.
pub(crate) fn read_state_key<B, Client, BE>(
	client: &Client,
	hash: B::Hash,
) -> Result<Option<Vec<u8>>, sp_blockchain::Error>
where
	B: BlockT,
	BE: Backend<B>,
	Client: StorageProvider<B, BE>,
{
	let key = StorageKey(pallet_midnight::StateKey::<Runtime>::hashed_key().to_vec());
	let Some(raw) = client.storage(hash, &key)? else { return Ok(None) };

	let inner = Vec::<u8>::decode(&mut &raw.0[..]).map_err(|e| {
		sp_blockchain::Error::Backend(format!("failed to decode pallet StateKey: {e}"))
	})?;

	Ok(Some(inner))
}
