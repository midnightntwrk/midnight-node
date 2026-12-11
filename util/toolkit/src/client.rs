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

use std::{
	collections::HashMap,
	sync::{Arc, RwLock},
	time::Duration,
};

use backoff::ExponentialBackoff;
use backoff::future::retry;
use midnight_ledger_unsafe_helpers::{LedgerParameters, deserialize};
use midnight_node_metadata::midnight_metadata_latest as mn_meta;
use parity_scale_codec::DecodeAll;
use subxt::config::HashFor;
use subxt::rpcs::methods::legacy::{BlockNumber, SystemProperties};
use subxt::utils::{AccountId32, MultiAddress, MultiSignature};
use subxt::{
	Config, OnlineClient,
	config::substrate::{BlakeTwo256, SubstrateExtrinsicParams, SubstrateHeader},
	rpcs::{LegacyRpcMethods, RpcClient},
};
use thiserror::Error;

use crate::fetcher::runtimes::RuntimeVersionError;

/// Maximum time to wait for a client connection before giving up.
/// Set generously to handle rate-limiting (429) during concurrent connection attempts.
const CLIENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// subxt asks the config for metadata each time an at-block handle is created
/// and, when the config has none, downloads the full metadata (~130KB) from the
/// node for that block. Without this cache a chain sync fetched it once per
/// block, which dominated the fetch time.
///
/// The cache lives in the config instance, so it is scoped to the client (and
/// therefore the chain) it was created for: spec versions are not unique across
/// chains, and one process may talk to several.
#[derive(Clone, Debug, Default)]
pub struct MidnightNodeClientConfig {
	metadata: Arc<RwLock<HashMap<u32, subxt::metadata::ArcMetadata>>>,
}

impl Config for MidnightNodeClientConfig {
	type AccountId = AccountId32;
	type Address = MultiAddress<Self::AccountId, ()>;
	type Signature = MultiSignature;
	type Hasher = BlakeTwo256;
	type Header = SubstrateHeader<<Self::Hasher as subxt::config::Hasher>::Hash>;
	type TransactionExtensions = SubstrateExtrinsicParams<Self>;
	type AssetId = u32;

	fn metadata_for_spec_version(&self, spec_version: u32) -> Option<subxt::metadata::ArcMetadata> {
		self.metadata.read().ok()?.get(&spec_version).cloned()
	}

	fn set_metadata_for_spec_version(
		&self,
		spec_version: u32,
		metadata: subxt::metadata::ArcMetadata,
	) {
		if let Ok(mut cache) = self.metadata.write() {
			cache.insert(spec_version, metadata);
		}
	}
}

impl subxt::rpcs::RpcConfig for MidnightNodeClientConfig {
	type Header = SubstrateHeader<<BlakeTwo256 as subxt::config::Hasher>::Hash>;
	type Hash = <BlakeTwo256 as subxt::config::Hasher>::Hash;
	type AccountId = AccountId32;
}

pub struct MidnightNodeClient {
	pub api: OnlineClient<MidnightNodeClientConfig>,
	pub rpc: LegacyRpcMethods<MidnightNodeClientConfig>,
	pub rpc_client: RpcClient,
}

impl MidnightNodeClient {
	pub async fn new(rpc_url: &str, timeout: Option<Duration>) -> Result<Self, ClientError> {
		let backoff = ExponentialBackoff {
			max_elapsed_time: Some(timeout.unwrap_or(CLIENT_CONNECT_TIMEOUT)),
			..ExponentialBackoff::default()
		};

		retry(backoff, || async {
			MidnightNodeClient::new_without_timeout(rpc_url).await.map_err(|e| {
				log::warn!("rpc connection attempt failed, retrying: {e}");
				backoff::Error::transient(e)
			})
		})
		.await
	}

	pub async fn new_without_timeout(rpc_url: &str) -> Result<Self, ClientError> {
		let rpc_client = RpcClient::from_insecure_url(rpc_url).await?;
		let rpc = LegacyRpcMethods::<MidnightNodeClientConfig>::new(rpc_client.clone());
		let api =
			OnlineClient::<MidnightNodeClientConfig>::from_rpc_client(rpc_client.clone()).await?;
		Ok(MidnightNodeClient { rpc, api, rpc_client })
	}

	pub async fn get_network_id(&self) -> Result<String, ClientError> {
		// let storage_query = mn_meta::storage().midnight().network_id();
		// let network_id = self.api.storage().at_latest().await?.fetch(&storage_query).await??;
		let network_id_call =
			mn_meta::runtime_apis::RuntimeApi.midnight_runtime_api().get_network_id();
		// Submit the call and get back a result.
		let network_id =
			self.api.at_current_block().await?.runtime_apis().call(network_id_call).await?;

		Ok(network_id)
	}

	/// Read `Midnight.StateKey` at `at_block`. A Substrate storage read, so it works after the
	/// ledger GC has released the block's ledger state. A missing or invalid value is an error,
	/// never a skipped check.
	pub async fn state_key_from(
		at_block: &subxt::client::OnlineClientAtBlock<MidnightNodeClientConfig>,
	) -> Result<Vec<u8>, ClientError> {
		let block = at_block.block_ref().hash();
		let key =
			[sp_crypto_hashing::twox_128(b"Midnight"), sp_crypto_hashing::twox_128(b"StateKey")]
				.concat();
		let raw = match at_block.storage().fetch_raw(key).await {
			Ok(raw) => raw,
			Err(subxt::error::StorageError::NoValueFound) => {
				return Err(ClientError::StateKeyMissing(block));
			},
			Err(e) => return Err(e.into()),
		};
		let state_key = Vec::<u8>::decode_all(&mut &raw[..]).map_err(|e| {
			ClientError::InvalidStateKey(block, format!("{e} (raw: 0x{})", hex::encode(&raw)))
		})?;
		if state_key.is_empty() {
			return Err(ClientError::StateKeyMissing(block));
		}
		Ok(state_key)
	}

	pub async fn get_block_one_hash(
		&self,
	) -> Result<HashFor<MidnightNodeClientConfig>, ClientError> {
		if self.get_finalized_height().await? < 1 {
			return Err(ClientError::OnlyGenesisFinalized);
		}
		let hash = self.rpc.chain_get_block_hash(Some(BlockNumber::Number(1))).await?;
		hash.ok_or_else(|| ClientError::BlockHashNotFound(1))
	}

	pub async fn get_system_properties(&self) -> Result<SystemProperties, ClientError> {
		let system_properties = self.rpc.system_properties().await?;
		Ok(system_properties)
	}

	pub async fn get_finalized_height(&self) -> Result<u64, ClientError> {
		let latest_block = self.api.at_current_block().await?;
		Ok(latest_block.block_number())
	}

	/// Best (head-of-chain) block height. May be ahead of finality; can also reorg.
	/// Use this when you only need "the node is producing"; use
	/// [`Self::get_finalized_height`] when you need a stable, GRANDPA-finalized number.
	pub async fn get_best_height(&self) -> Result<u64, ClientError> {
		let header = self.rpc.chain_get_header(None).await?.ok_or(ClientError::NoBestHeader)?;
		Ok(header.number)
	}

	/// Whether `hash` is on the finalized chain: at or below the finalized head
	/// and canonical at its height.
	pub async fn is_block_finalized(
		&self,
		hash: HashFor<MidnightNodeClientConfig>,
	) -> Result<bool, ClientError> {
		let Some(header) = self.rpc.chain_get_header(Some(hash)).await? else {
			// The node no longer knows the block: pruned or reorged away.
			return Ok(false);
		};
		if header.number > self.get_finalized_height().await? {
			return Ok(false);
		}
		let canonical =
			self.rpc.chain_get_block_hash(Some(BlockNumber::Number(header.number))).await?;
		Ok(canonical == Some(hash))
	}

	pub async fn get_ledger_parameters(&self) -> Result<LedgerParameters, ClientError> {
		// Unvalidated: the call's hash covers every `LedgerApiError` variant, so runtimes whose error
		// enums differ from `mn_meta`'s would refuse it although the `Vec<u8>` payload is the same.
		let call = mn_meta::runtime_apis::RuntimeApi
			.midnight_runtime_api()
			.get_ledger_parameters()
			.unvalidated();
		let response = self.api.at_current_block().await?.runtime_apis().call(call).await?;
		let bytes = response.expect("Unable to retrieve ledger parameters from RPC server");
		let parameters: LedgerParameters = deserialize(&mut &bytes[..])
			.map_err(|e| ClientError::DeserializeLedgerParameters(e.into()))?;
		Ok(parameters)
	}
}

#[derive(Error, Debug)]
pub enum ClientError {
	#[error("subxt error: {0}")]
	SubxtError(#[from] subxt::Error),
	#[error("subxt_rpc error: {0}")]
	RpcClientError(#[from] subxt::rpcs::Error),
	#[error("online client error: {0}")]
	OnlineClientError(#[from] subxt::error::OnlineClientError),
	#[error("online client at block error: {0}")]
	OnlineClientAtBlockError(#[from] subxt::error::OnlineClientAtBlockError),
	#[error("runtime api error: {0}")]
	RuntimeApiError(#[from] subxt::error::RuntimeApiError),
	#[error("storage error: {0}")]
	StorageError(#[from] subxt::error::StorageError),
	#[error("block error: {0}")]
	BlockError(#[from] subxt::error::BlockError),
	#[error("runtime version error: {0}")]
	RuntimeVersion(#[from] RuntimeVersionError),
	#[error("node has no Midnight.StateKey at block {0:?}")]
	StateKeyMissing(HashFor<MidnightNodeClientConfig>),
	#[error("node returned an undecodable Midnight.StateKey at block {0:?}: {1}")]
	InvalidStateKey(HashFor<MidnightNodeClientConfig>, String),
	#[error("midnight node client received an unsupported network id")]
	UnsupportedNetworkId(Vec<u8>),
	#[error("failed to get block hash for block {0}")]
	BlockHashNotFound(u32),
	#[error("chain not yet started - only genesis is finalized")]
	OnlyGenesisFinalized,
	#[error("node returned no best block header (rpc returned null)")]
	NoBestHeader,
	#[error("Failed to deserialize ledger parameters: {0}")]
	DeserializeLedgerParameters(Box<dyn std::error::Error + Send + Sync>),
}

impl ClientError {
	/// The node's answer is final: retrying cannot change it.
	pub fn is_definitive(&self) -> bool {
		matches!(self, Self::StateKeyMissing(_) | Self::InvalidStateKey(..))
	}
}
