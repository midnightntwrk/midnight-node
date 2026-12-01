//! # Partner Chain Token Bridge
//!
//! This crate defines common primitive types, the inherent data provider and data source API
//! for the token bridge feature of Partner Chains Toolkit.
//!
//! ## Overview
//!
//! The bridge feature of the Partner Chains Toolkit allows sending the native token from
//! Cardano to its Partner Chain in a trustless manner, making use of direct observation by
//! the Partner Chain nodes of the Cardano ledger.
//!
//! Each token *transfer* is made by creating a UTXO on a specific *illiquid circulating
//! supply* (ICS) address in which the tokens are locked so they can be released on the
//! Partner Chain. The feature distinguishes two types of a transfer:
//!
//! 1. *User transfers*, which are sent by ordinary users and addressed to a recipient that
//!    is indicated in the datum attached to the transfer's UTXO.
//! 2. *Reserve transfers*, which are sent as part of the Partner Chain's operation, and
//!    allow the chain to gradually move its token reserve (ie. the reserve of tokens used
//!    to pay block producer rewards) from Cardano to its own ledger.
//!
//! Newly made transfers are picked up by the observability layer once their blocks become
//! stable, and are made available to the runtime as inherent data. The bridge pallet in turn
//! makes this data available to the Partner Chains ledger by passing it to the transfer handler,
//! which is left for each Partner Chain's builders to implement according to their particular
//! requirements.
//!
//! ## Usage
//!
//! ### Prerequisites
//!
//! #### Pallet and runtime API
//!
//! Consult the documentation of `pallet_partner_chains_bridge` for instructions on how to add
//! the bridge pallet to the runtime and implement runtime APIs. The inherent data provider
//! defined in this crate requires [TokenBridgeIDPRuntimeApi] to be implemented in the runtime.
//!
//! #### Data source
//!
//! A data source implementing [TokenBridgeDataSource] is required to be present in the node.
//! The `partner_chains_db_sync_data_sources` crate provides a production ready Db-Sync-based
//! implementation, and a mocked implementation is provided by `partner-chains-mock-data-sources`.
//! See the documentation of those crates for instructions on how to add these data sources to
//! your node.
//!
//! #### Recipient type
//!
//! All user transfers sent through the bridge are addressed to some recipient identified by a
//! chain-specific type, usually an address or public key. Because the toolkit makes no assumptions
//! about the ledger structure, this type must be provided in various places as a type parameter.
//! This type can be arbitrary, as long as it conforms to the trait bounds required by the
//! inherent data provider, data source and the pallet. For simple Substrate chains, the account ID
//! type used by their ledgers is a good choice.
//!
//! ### Adding the inherent data provider
//!
//! Include [TokenBridgeInherentDataProvider] in the list of `InherentDataProviders` of your
//! implementation of [CreateInherentDataProviders]:
//!
//! ```rust
//! use sp_partner_chains_bridge::TokenBridgeInherentDataProvider;
//! struct AccountId;
//! type InherentDataProviders = (
//! 	// sp_timestamp::InherentDataProvider,
//!     // ...
//! 	TokenBridgeInherentDataProvider<AccountId>,
//! );
//! ```
//!
//! The IDP is created the same way when proposing and validating a block:
//! ```rust
//! # use sp_partner_chains_bridge::*;
//! # use sidechain_domain::*;
//! # #[derive(sp_core::Encode)]
//! # struct AccountId;
//! type InherentDataProviders = ( /* other IDPs */ TokenBridgeInherentDataProvider<AccountId>);
//!
//! async fn create_inherent_data_providers<T, Block>(
//!     client: &T,
//!     bridge_data_source: &(impl TokenBridgeDataSource<AccountId> + Send + Sync),
//!     parent_hash: Block::Hash,
//! ) -> Result<InherentDataProviders, Box<dyn std::error::Error + Send + Sync>>
//! where
//!     Block: sp_runtime::traits::Block,
//!     T: sp_api::ProvideRuntimeApi<Block> + Send + Sync,
//!     T::Api: TokenBridgeIDPRuntimeApi<Block> + TokenBridgeCheckpointAheadApi<Block> + Send + Sync
//! {
//!     /*
//!      Create other IDPs
//!      */
//!     let mc_hash: McBlockHash = todo!("provided by the MC Hash IDP from `sidechain_mc_hash` crate");
//!
//!     let bridge = TokenBridgeInherentDataProvider::new(
//!     	client,
//!     	parent_hash,
//!     	mc_hash,
//!     	bridge_data_source,
//!     )
//!     .await?;
//!
//!     Ok((/* other IDPs */ bridge))
//! }
//! ```
//!
//! ### Adding to a running chain
//!
//! [TokenBridgeInherentDataProvider] is version-aware and will stay inactive until the pallet
//! is added and fully configured along with [TokenBridgeIDPRuntimeApi]. Thus, the correct order
//! of steps when adding the feature to an already running chain will be:
//!
//! 0. Initialize the bridge smart contracts on Cardano. This step can be performed independently
//!    from the order of other steps.
//! 1. Release a new version of the chain's node, with added data source and inhrent data provider.
//! 2. Distribute the new version and wait until most of the network's nodes have been updated.
//! 3. Perform a runtime upgrade to a runtime version containing the pallet.
//! 4. Complete the configuration of the pallet by setting the correct main chain script and data
//!    checkpoint via an extrinsic. This step requires the governance authority to know the main
//!    chain script values.
//!
#![cfg_attr(not(feature = "std"), no_std)]
#![deny(missing_docs)]

extern crate alloc;

use alloc::vec::*;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use serde::{Deserialize, Serialize};
#[cfg(feature = "std")]
use sidechain_domain::McBlockHash;
use sidechain_domain::{AssetId, AssetName, MainchainAddress, McBlockNumber, McTxHash, PolicyId};
use sp_inherents::*;

#[cfg(feature = "std")]
use {sp_api::ApiExt, sp_api::ProvideRuntimeApi, sp_runtime::traits::Block as BlockT};

/// Smart contract hashes and addresses used by the token bridge on Cardano.
#[derive(
	Default,
	Debug,
	Clone,
	PartialEq,
	Eq,
	TypeInfo,
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	Serialize,
	Deserialize,
)]
pub struct MainChainScripts {
	/// Minting policy ID of the native token
	pub token_policy_id: PolicyId,
	/// Asset name of the native token
	pub token_asset_name: AssetName,
	/// Address of the illiquid supply validator.
	///
	/// All tokens sent to that address are effectively locked and considered "sent" to the Partner Chain.
	pub illiquid_circulation_supply_validator_address: MainchainAddress,
	/// Address of the reserve validator.
	pub reserve_validator_address: MainchainAddress,
}

impl MainChainScripts {
	/// Return full asset ID fo the bridged token (minting policy ID and asset name)
	pub fn asset_id(&self) -> AssetId {
		AssetId {
			policy_id: self.token_policy_id.clone(),
			asset_name: self.token_asset_name.clone(),
		}
	}
}

#[cfg(feature = "std")]
impl MainChainScripts {
	/// Reads the main chain script values from environment
	///
	/// It expects the following variables to be set:
	/// - `BRIDGE_TOKEN_POLICY_ID`
	/// - `BRIDGE_TOKEN_ASSET_NAME`
	/// - `ILLIQUID_CIRCULATION_SUPPLY_VALIDATOR_ADDRESS`
	/// - `RESERVE_VALIDATOR_ADDRESS`
	pub fn read_from_env() -> Result<Self, envy::Error> {
		#[derive(serde::Serialize, serde::Deserialize)]
		pub struct MainChainScriptsEnvConfig {
			pub bridge_token_policy_id: PolicyId,
			pub bridge_token_asset_name: AssetName,
			pub illiquid_circulation_supply_validator_address: MainchainAddress,
			pub reserve_validator_address: MainchainAddress,
		}

		let MainChainScriptsEnvConfig {
			bridge_token_policy_id,
			bridge_token_asset_name,
			illiquid_circulation_supply_validator_address,
			reserve_validator_address,
		} = envy::from_env::<MainChainScriptsEnvConfig>()?;

		Ok(Self {
			token_policy_id: bridge_token_policy_id,
			token_asset_name: bridge_token_asset_name,
			illiquid_circulation_supply_validator_address,
			reserve_validator_address,
		})
	}
}

/// Configuration of subminimal transfer stashing and flushing.
#[derive(
	Default,
	Debug,
	Clone,
	PartialEq,
	Eq,
	TypeInfo,
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	Serialize,
	Deserialize,
)]
pub struct SubminimalTransfersConfig {
	/// Threshold of stashed transfers flush
	pub subminimal_transfers_flush_threshold: u64,
}

/// Type containing all information needed to process a single transfer incoming from
/// main chain, corresponding to a single UTXO on Cardano
#[derive(
	Clone, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Eq, MaxEncodedLen,
)]
pub struct BridgeTransferV1<RecipientAddress> {
	/// Cardano transaction for this transfer
	pub mc_tx_hash: McTxHash,
	/// Amount of tokens tranfered
	pub amount: u64,
	/// Transfer recipient on the Partner Chain
	pub recipient: TransferRecipient<RecipientAddress>,
}

impl<RecipientAddress> BridgeTransferV1<RecipientAddress> {
	/// Creates a transfer with Invalid recipient
	pub fn new_invalid(mc_tx_hash: McTxHash, amount: u64) -> Self {
		Self { mc_tx_hash, amount, recipient: TransferRecipient::Invalid }
	}

	/// Checkpoint that is reached once this transfer has been processed
	///
	/// If there is a Cardano Tx that carries *reserve transfer* and *ICS transfer* then
	/// it is important that node presents *reserve transfer* first.
	///
	/// For a transaction that has *only* a reserve transfer this returns the looser
	/// [BridgeDataCheckpoint::TxReserveTransfer] instead of [BridgeDataCheckpoint::Tx]. That is
	/// safe, because such a transaction is presented again with its reserve transfer left out,
	/// which leaves nothing of it to process. It only costs reading one Cardano transaction again.
	/// This is a conscious trade-off in favor of code simplicity over marginal performance gain.
	pub fn checkpoint(&self) -> BridgeDataCheckpoint {
		match self.recipient {
			TransferRecipient::Reserve => BridgeDataCheckpoint::TxReserveTransfer(self.mc_tx_hash),
			TransferRecipient::Address { .. } | TransferRecipient::Invalid => {
				BridgeDataCheckpoint::Tx(self.mc_tx_hash)
			},
		}
	}
}

/// Details of bridge transfer recipient
#[derive(
	Clone, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Eq, MaxEncodedLen,
)]
pub enum TransferRecipient<RecipientAddress> {
	/// Transfer to the specified recipient address
	Address {
		/// Address of the transfer recipient
		recipient: RecipientAddress,
	},
	/// Transfer to the reserve
	Reserve,
	/// Invalid transfer. Amount was deposited but kind designation / recipient was not encoded properly
	Invalid,
}

/// Structure representing all token bridge transfers incoming from Cardano that are to be
/// handled in one Partner Chain block.
#[derive(Clone, Debug, Encode, Decode, TypeInfo, PartialEq)]
pub struct TokenBridgeTransfersV1<RecipientAddress> {
	/// Transfers to be handled in one Partner Chain block
	pub transfers: Vec<BridgeTransferV1<RecipientAddress>>,
	/// Pointer to last data processed, used as an idempotency key by the data layer
	pub data_checkpoint: BridgeDataCheckpoint,
}

/// Inherent identifier used by the Partner Chains token bridge
pub const INHERENT_IDENTIFIER: InherentIdentifier = *b"pctokbrg";

/// Error type returned by failing calls of the bridge inherent
#[derive(Debug, Encode, Decode, thiserror::Error, PartialEq)]
pub enum InherentError {
	/// Inherent was not produced when expected
	#[error("Bridge inherent data was present but an inherent was not provided")]
	InherentRequired,
	/// Inherent produced when inherent data not present
	#[error("Bridge inherent produced when no data present")]
	InherentNotExpected,
	/// Inherent produced does not match inherent data
	#[error("Inherent produced does not match inherent data")]
	IncorrectInherent,
}

impl IsFatalError for InherentError {
	fn is_fatal_error(&self) -> bool {
		true
	}
}

/// Inherent data provider that provides data on token bridge transfers and special token transfers
#[cfg(feature = "std")]
#[derive(Debug)]
pub enum TokenBridgeInherentDataProvider<RecipientAddress> {
	/// Inert IDP. Will not provide inherent data and will never fail.
	Inert,
	/// Version 1
	ActiveV1 {
		/// Token bridge transfer data
		data: TokenBridgeTransfersV1<RecipientAddress>,
	},
}

/// Value specifying the point in time up to which bridge transfers have been processed
///
/// A Cardano transaction yields at most two transfers — a reserve transfer followed by an ICS
/// transfer, see [BridgeTransferV1::checkpoint] — so processing can stop either between
/// transactions or between those two transfers of one transaction. The variants of this type
/// identify the last transfer that has been processed at the granularity needed for each of these
/// cases, or the last Cardano block whose transfers are all processed.
#[derive(
	Clone, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Eq, MaxEncodedLen,
)]
pub enum BridgeDataCheckpoint {
	/// The last transaction that has been processed
	Tx(McTxHash),
	/// Cardano block up to which data has been processed
	Block(McBlockNumber),
	/// A transaction of which only the reserve transfer has been processed
	///
	/// The ICS transfer of that transaction is still to be processed, so the observability layer
	/// presents the transaction again, with its reserve transfer left out. A transaction that has
	/// no ICS transfer is then presented with no transfers at all, which is why this checkpoint is
	/// also a valid, if not the tightest, way to point at a fully processed transaction.
	TxReserveTransfer(McTxHash),
}

/// Data checkpoint a data source returns, with no transfers, when the checkpoint it is given is
/// ahead of the observed Cardano block
#[cfg(feature = "std")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointAhead {
	/// The given checkpoint, unchanged
	Keep,
	/// The observed Cardano block, which moves the checkpoint back so that the transfers it had
	/// passed are observed again
	///
	/// Blocks of runtimes without [TokenBridgeCheckpointAheadApi] were authored this way, so
	/// verifying them needs it.
	MoveBack,
}

/// Interface for data sources that can be used by [TokenBridgeInherentDataProvider]
#[cfg(feature = "std")]
#[async_trait::async_trait]
pub trait TokenBridgeDataSource<RecipientAddress>: Send + Sync {
	/// Fetches at most `max_transfers` of token bridge transfers after `data_checkpoint` up to `current_mc_block`
	///
	/// A [BridgeDataCheckpoint::TxReserveTransfer] checkpoint includes the transaction it points
	/// at, minus its reserve transfer, which has already been processed.
	///
	/// Transfers are returned in the order they were made and can be cut off at any point, also
	/// between the two transfers of one Cardano transaction, so any `max_transfers` limit of at
	/// least one allows processing to progress.
	///
	/// A `data_checkpoint` ahead of `current_mc_block` yields no transfers and the checkpoint
	/// selected by `checkpoint_ahead`.
	async fn get_transfers(
		&self,
		main_chain_scripts: MainChainScripts,
		data_checkpoint: BridgeDataCheckpoint,
		max_transfers: u32,
		current_mc_block: McBlockHash,
		checkpoint_ahead: CheckpointAhead,
	) -> Result<
		(Vec<BridgeTransferV1<RecipientAddress>>, BridgeDataCheckpoint),
		Box<dyn std::error::Error + Send + Sync>,
	>;
}

/// Error type returned when creating [TokenBridgeInherentDataProvider] fails
#[cfg(feature = "std")]
#[derive(Debug, thiserror::Error)]
pub enum InherentDataCreationError {
	/// Signals that a runtime API call failed
	#[error("Runtime API call failed: {0}")]
	ApiError(#[from] sp_api::ApiError),
	/// Signals that the data source returned an error
	#[error("Data source call failed: {0}")]
	DataSourceError(Box<dyn std::error::Error + Send + Sync>),
	/// Signals that the current pallet version on the chain is higher than supported by the node's IDP
	#[error("Unsupported pallet version {0} (highest supported version: {1})")]
	UnsupportedPalletVersion(u32, u32),
	/// Signals that the runtime's [TokenBridgeCheckpointAheadApi] version is higher than supported
	/// by the node's IDP
	#[error(
		"Unsupported TokenBridgeCheckpointAheadApi version {0} (highest supported version: {1})"
	)]
	UnsupportedCheckpointAheadApiVersion(u32, u32),
}

#[cfg(feature = "std")]
#[async_trait::async_trait]
impl<RecipientAddress: Encode + Send + Sync> sp_inherents::InherentDataProvider
	for TokenBridgeInherentDataProvider<RecipientAddress>
{
	async fn provide_inherent_data(
		&self,
		inherent_data: &mut InherentData,
	) -> Result<(), sp_inherents::Error> {
		match self {
			Self::Inert => {},
			Self::ActiveV1 { data } => {
				inherent_data.put_data(INHERENT_IDENTIFIER, data)?;
			},
		}
		Ok(())
	}

	async fn try_handle_error(
		&self,
		identifier: &InherentIdentifier,
		mut error: &[u8],
	) -> Option<Result<(), sp_inherents::Error>> {
		if identifier == &INHERENT_IDENTIFIER {
			let error = InherentError::decode(&mut error).ok()?;
			Some(Err(sp_inherents::Error::Application(Box::from(error))))
		} else {
			None
		}
	}
}

sp_api::decl_runtime_apis! {
	/// Runtime API used by [TokenBridgeInherentDataProvider]
	#[api_version(1)]
	pub trait TokenBridgeIDPRuntimeApi {
		/// Returns the current version of the pallet, 1-based.
		fn get_pallet_version() -> u32;
		/// Returns the currently configured main chain scripts
		fn get_main_chain_scripts() -> Option<MainChainScripts>;
		/// Returns the currently configured transfer number limit
		fn get_max_transfers_per_block() -> u32;
		/// Returns last data checkpoint saved in the pallet
		fn get_last_data_checkpoint() -> Option<BridgeDataCheckpoint>;
	}

	/// Runtime API telling [TokenBridgeInherentDataProvider] what to do with a data checkpoint that
	/// is ahead of the observed Cardano block, see [CheckpointAhead]
	///
	/// This is a separate API rather than a version of [TokenBridgeIDPRuntimeApi] because nodes
	/// reject versions of that API they do not know, which would halt them at the runtime upgrade.
	pub trait TokenBridgeCheckpointAheadApi {
		/// Returns whether such a checkpoint is kept rather than moved back to the observed block
		fn keeps_checkpoint_ahead() -> bool;
	}
}

#[cfg(feature = "std")]
impl<RecipientAddress: Encode + Send + Sync> TokenBridgeInherentDataProvider<RecipientAddress> {
	/// Creates new [TokenBridgeInherentDataProvider]
	///
	/// This function is version-aware and will create [TokenBridgeInherentDataProvider] based on
	/// the version reported by the pallet through [TokenBridgeIDPRuntimeApi].
	pub async fn new<Block, T>(
		client: &T,
		parent_hash: Block::Hash,
		current_mc_hash: McBlockHash,
		data_source: &(dyn TokenBridgeDataSource<RecipientAddress> + Send + Sync),
	) -> Result<Self, InherentDataCreationError>
	where
		Block: BlockT,
		T: ProvideRuntimeApi<Block> + Send + Sync,
		T::Api: TokenBridgeIDPRuntimeApi<Block> + TokenBridgeCheckpointAheadApi<Block>,
	{
		let api = client.runtime_api();

		let Some(pallet_version) =
			api.api_version::<dyn TokenBridgeIDPRuntimeApi<Block>>(parent_hash)?
		else {
			log::debug!(
				"💤 Skipping token bridge transfer observation. Pallet not detected in the runtime."
			);
			return Ok(Self::Inert);
		};

		match pallet_version {
			1 => Self::new_v1(api, parent_hash, current_mc_hash, data_source).await,
			unsupported_version => {
				Err(InherentDataCreationError::UnsupportedPalletVersion(unsupported_version, 1))
			},
		}
	}

	/// Creates new [TokenBridgeInherentDataProvider::ActiveV1]
	pub async fn new_v1<'a, Block, Api>(
		api: sp_api::ApiRef<'a, Api>,
		parent_hash: Block::Hash,
		current_mc_hash: McBlockHash,
		data_source: &dyn TokenBridgeDataSource<RecipientAddress>,
	) -> Result<Self, InherentDataCreationError>
	where
		Block: BlockT,
		Api: TokenBridgeIDPRuntimeApi<Block>
			+ TokenBridgeCheckpointAheadApi<Block>
			+ sp_api::ApiExt<Block>,
	{
		let max_transfers = api.get_max_transfers_per_block(parent_hash)?;
		let Some(last_checkpoint) = api.get_last_data_checkpoint(parent_hash)? else {
			log::debug!(
				"💤 Skipping token bridge transfer observation. Pallet last data checkpoint not configured."
			);
			return Ok(Self::Inert);
		};
		let Some(main_chain_scripts) = api.get_main_chain_scripts(parent_hash)? else {
			log::debug!(
				"💤 Skipping token bridge transfer observation. Pallet main chain addresses are not configured."
			);
			return Ok(Self::Inert);
		};

		let checkpoint_ahead = checkpoint_ahead_for(
			api.api_version::<dyn TokenBridgeCheckpointAheadApi<Block>>(parent_hash)?,
			|| api.keeps_checkpoint_ahead(parent_hash),
		)?;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(
				main_chain_scripts,
				last_checkpoint,
				max_transfers,
				current_mc_hash,
				checkpoint_ahead,
			)
			.await
			.map_err(InherentDataCreationError::DataSourceError)?;

		Ok(Self::ActiveV1 {
			data: TokenBridgeTransfersV1 { transfers, data_checkpoint: new_checkpoint },
		})
	}
}

/// Highest version of [TokenBridgeCheckpointAheadApi] that [TokenBridgeInherentDataProvider] knows
#[cfg(feature = "std")]
const CHECKPOINT_AHEAD_API_VERSION: u32 = 1;

/// Selects the [CheckpointAhead] for a runtime from its [TokenBridgeCheckpointAheadApi] version,
/// which is `None` when the runtime does not implement the API
///
/// A version this node does not know is an error, because either choice could disagree with the
/// nodes that do know it.
#[cfg(feature = "std")]
fn checkpoint_ahead_for(
	api_version: Option<u32>,
	keeps_checkpoint_ahead: impl FnOnce() -> Result<bool, sp_api::ApiError>,
) -> Result<CheckpointAhead, InherentDataCreationError> {
	match api_version {
		None => Ok(CheckpointAhead::MoveBack),
		Some(CHECKPOINT_AHEAD_API_VERSION) => Ok(if keeps_checkpoint_ahead()? {
			CheckpointAhead::Keep
		} else {
			CheckpointAhead::MoveBack
		}),
		Some(unsupported) => Err(InherentDataCreationError::UnsupportedCheckpointAheadApiVersion(
			unsupported,
			CHECKPOINT_AHEAD_API_VERSION,
		)),
	}
}

#[cfg(all(test, feature = "std"))]
mod tests {
	use super::*;

	fn runtime_says(keeps: bool) -> impl FnOnce() -> Result<bool, sp_api::ApiError> {
		move || Ok(keeps)
	}

	// Blocks of runtimes without the API were authored with the checkpoint moved back, so nothing
	// else verifies them. The runtime must not be asked for a function it does not have.
	#[test]
	fn moves_checkpoint_back_for_a_runtime_without_the_api() {
		let asking_fails = || panic!("runtime without the API was asked");

		let checkpoint_ahead = checkpoint_ahead_for(None, asking_fails).unwrap();

		assert_eq!(checkpoint_ahead, CheckpointAhead::MoveBack);
	}

	#[test]
	fn follows_the_runtime_that_has_the_api() {
		assert_eq!(
			checkpoint_ahead_for(Some(1), runtime_says(true)).unwrap(),
			CheckpointAhead::Keep
		);
		assert_eq!(
			checkpoint_ahead_for(Some(1), runtime_says(false)).unwrap(),
			CheckpointAhead::MoveBack
		);
	}

	#[test]
	fn rejects_an_api_version_it_does_not_know() {
		let result = checkpoint_ahead_for(Some(2), runtime_says(true));

		assert!(matches!(
			result,
			Err(InherentDataCreationError::UnsupportedCheckpointAheadApiVersion(2, 1))
		));
	}

	#[test]
	fn passes_on_a_failing_runtime_call() {
		let failing = || Err(sp_api::ApiError::UsingSameInstanceForDifferentBlocks);

		let result = checkpoint_ahead_for(Some(1), failing);

		assert!(matches!(result, Err(InherentDataCreationError::ApiError(_))));
	}
}
