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
//!     T::Api: TokenBridgeIDPRuntimeApi<Block> + Send + Sync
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
use sidechain_domain::{
	AssetId, AssetName, MainchainAddress, McBlockHash, McBlockNumber, McTxHash, PolicyId, UtxoId,
};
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
			TransferRecipient::Reserve { .. } => {
				BridgeDataCheckpoint::TxReserveTransfer(self.mc_tx_hash)
			},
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
	#[codec(index = 0)]
	Address {
		/// Address of the transfer recipient
		recipient: RecipientAddress,
	},
	/// Transfer to the reserve: NIGHT that left the Reserve, a Reserve release under Midnight's
	/// Reserve logic, or, under [ReserveClassification::Positive], any other spend of the Reserve
	/// that is not one of its permitted transitions, which [ReserveRelease::kind] marks
	#[codec(index = 1)]
	Reserve {
		/// What the transaction did to the Reserve's state
		release: ReserveRelease,
	},
	/// Invalid transfer. Amount was deposited but kind designation / recipient was not encoded properly
	#[codec(index = 2)]
	Invalid,
}

/// The Cardano side of a Reserve release, as Midnight's Reserve logic (`reserve_logic_v2`) records
/// it in the inline datum of the Reserve's state UTXO, the one holding the forever NFT
///
/// A field is `None` when the transaction does not have it in that form, which no transaction the
/// Reserve logic accepts does: the runtime decides what to make of such a transaction.
#[derive(
	Clone, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Eq, MaxEncodedLen,
)]
pub struct ReserveRelease {
	/// Hash of the Cardano block that holds the transaction
	pub cardano_block_hash: McBlockHash,
	/// Number of the Cardano block that holds the transaction
	pub cardano_block_number: u32,
	/// The Reserve state UTXO the transaction spent
	pub reserve_input: Option<UtxoId>,
	/// The Reserve state before the transaction
	pub state_before: Option<ReserveRewardState>,
	/// The Reserve state after the transaction
	pub state_after: Option<ReserveRewardState>,
	/// Whether the transaction is a release or an unexpected spend of the Reserve
	pub kind: ReserveSpendKind,
}

/// What a Cardano transaction that took NIGHT out of the Reserve, or spent it, was
#[derive(
	Clone,
	Copy,
	Debug,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	PartialEq,
	Eq,
	MaxEncodedLen,
	Default,
)]
pub enum ReserveSpendKind {
	/// A release: under [ReserveClassification::Positive], a transaction of the one shape the
	/// Reserve logic's `Release` permits; under [ReserveClassification::Netting], any transaction
	/// that took NIGHT out of the Reserve
	#[default]
	#[codec(index = 0)]
	Release,
	/// A spend of the Reserve that is neither a release nor a transition that leaves its NIGHT
	/// and its release state as they were (Init, the merge before it, Pause and Unpause). The
	/// transfer's amount is the NIGHT that left the Reserve address, 0 included.
	#[codec(index = 1)]
	Unexpected,
}

/// How the observability layer reads the Reserve, which the pallet version decides
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum ReserveClassification {
	/// Pallet version 1: only transactions that pay NIGHT to the ICS are read, and NIGHT that
	/// left the Reserve address is a reserve transfer, wherever it went. This must stay as it is,
	/// so that every node produces the same data for a runtime with pallet version 1.
	#[default]
	Netting,
	/// Pallet version 2: every transaction that spends an input at the Reserve address is read.
	/// A release is recognized by its shape, and any other spend that moves NIGHT out of the
	/// Reserve or changes its release state is a [ReserveSpendKind::Unexpected] reserve transfer.
	Positive,
}

/// The Reserve's release state: `reserve_logic_v2`'s `ReserveRewardState` datum
#[derive(
	Clone, Debug, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Eq, MaxEncodedLen,
)]
pub struct ReserveRewardState {
	/// NIGHT the release curve has not released yet, in STAR
	pub curve_remaining_star: u128,
	/// NIGHT released so far, in STAR
	pub cumulative_released_star: u128,
	/// POSIX time in milliseconds at which the next release interval starts
	pub next_interval_start_ms: u64,
	/// Whether releases are paused
	pub paused: bool,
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
	/// Version 1: for pallet version 1, whose reserve transfers carry no [ReserveRelease]
	///
	/// The data is encoded as [pallet_v1::TokenBridgeTransfers], which leaves out every
	/// [TransferRecipient::Reserve]'s `release`.
	ActiveV1 {
		/// Token bridge transfer data
		data: TokenBridgeTransfersV1<RecipientAddress>,
	},
	/// Version 2: for pallet version 2, whose reserve transfers carry a [ReserveRelease]
	ActiveV2 {
		/// Token bridge transfer data
		data: TokenBridgeTransfersV1<RecipientAddress>,
	},
}

/// The highest pallet version whose inherent data format [TokenBridgeInherentDataProvider] knows
#[cfg(feature = "std")]
pub const HIGHEST_SUPPORTED_PALLET_VERSION: u32 = 2;

/// Inherent data as pallet version 1 decodes it
///
/// Pallet version 1's [TransferRecipient::Reserve] has no fields. The types here borrow the
/// current ones and encode them in that format, so a node can still author and import blocks of a
/// runtime that has pallet version 1.
#[cfg(feature = "std")]
pub mod pallet_v1 {
	use super::*;

	/// Pallet version 1's [super::TransferRecipient]
	#[derive(Encode)]
	pub enum TransferRecipient<'a, RecipientAddress> {
		/// Transfer to the specified recipient address
		#[codec(index = 0)]
		Address {
			/// Address of the transfer recipient
			recipient: &'a RecipientAddress,
		},
		/// Transfer to the reserve
		#[codec(index = 1)]
		Reserve,
		/// Invalid transfer
		#[codec(index = 2)]
		Invalid,
	}

	/// Pallet version 1's [super::BridgeTransferV1]
	#[derive(Encode)]
	pub struct BridgeTransfer<'a, RecipientAddress> {
		/// Cardano transaction for this transfer
		pub mc_tx_hash: &'a McTxHash,
		/// Amount of tokens transferred
		pub amount: u64,
		/// Transfer recipient on the Partner Chain
		pub recipient: TransferRecipient<'a, RecipientAddress>,
	}

	/// Pallet version 1's [super::TokenBridgeTransfersV1]
	#[derive(Encode)]
	pub struct TokenBridgeTransfers<'a, RecipientAddress> {
		/// Transfers to be handled in one Partner Chain block
		pub transfers: Vec<BridgeTransfer<'a, RecipientAddress>>,
		/// Pointer to last data processed
		pub data_checkpoint: &'a BridgeDataCheckpoint,
	}

	impl<'a, RecipientAddress> From<&'a TokenBridgeTransfersV1<RecipientAddress>>
		for TokenBridgeTransfers<'a, RecipientAddress>
	{
		fn from(data: &'a TokenBridgeTransfersV1<RecipientAddress>) -> Self {
			let transfers = data
				.transfers
				.iter()
				.map(|transfer| BridgeTransfer {
					mc_tx_hash: &transfer.mc_tx_hash,
					amount: transfer.amount,
					recipient: match &transfer.recipient {
						super::TransferRecipient::Address { recipient } => {
							TransferRecipient::Address { recipient }
						},
						super::TransferRecipient::Reserve { .. } => TransferRecipient::Reserve,
						super::TransferRecipient::Invalid => TransferRecipient::Invalid,
					},
				})
				.collect();
			Self { transfers, data_checkpoint: &data.data_checkpoint }
		}
	}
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
	#[codec(index = 0)]
	Tx(McTxHash),
	/// Cardano block up to which data has been processed
	#[codec(index = 1)]
	Block(McBlockNumber),
	/// A transaction of which only the reserve transfer has been processed
	///
	/// The ICS transfer of that transaction is still to be processed, so the observability layer
	/// presents the transaction again, with its reserve transfer left out. A transaction that has
	/// no ICS transfer is then presented with no transfers at all, which is why this checkpoint is
	/// also a valid, if not the tightest, way to point at a fully processed transaction.
	#[codec(index = 2)]
	TxReserveTransfer(McTxHash),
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
	/// `classification` says how the Reserve is read, as the pallet version requires.
	async fn get_transfers(
		&self,
		main_chain_scripts: MainChainScripts,
		data_checkpoint: BridgeDataCheckpoint,
		max_transfers: u32,
		current_mc_block: McBlockHash,
		classification: ReserveClassification,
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
				inherent_data
					.put_data(INHERENT_IDENTIFIER, &pallet_v1::TokenBridgeTransfers::from(data))?;
			},
			Self::ActiveV2 { data } => {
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
}

#[cfg(feature = "std")]
impl<RecipientAddress: Encode + Send + Sync> TokenBridgeInherentDataProvider<RecipientAddress> {
	/// Creates new [TokenBridgeInherentDataProvider]
	///
	/// This function is version-aware and will create [TokenBridgeInherentDataProvider] based on
	/// the version reported by the pallet through [TokenBridgeIDPRuntimeApi::get_pallet_version].
	/// The runtime API version is only used to detect whether the pallet is present: it can stay
	/// unchanged while the inherent data format changes, so it must not select the format.
	pub async fn new<Block, T>(
		client: &T,
		parent_hash: Block::Hash,
		current_mc_hash: McBlockHash,
		data_source: &(dyn TokenBridgeDataSource<RecipientAddress> + Send + Sync),
	) -> Result<Self, InherentDataCreationError>
	where
		Block: BlockT,
		T: ProvideRuntimeApi<Block> + Send + Sync,
		T::Api: TokenBridgeIDPRuntimeApi<Block>,
	{
		let api = client.runtime_api();

		if !api.has_api::<dyn TokenBridgeIDPRuntimeApi<Block>>(parent_hash)? {
			log::debug!(
				"💤 Skipping token bridge transfer observation. Pallet not detected in the runtime."
			);
			return Ok(Self::Inert);
		}

		match api.get_pallet_version(parent_hash)? {
			1 => Self::new_v1(api, parent_hash, current_mc_hash, data_source).await,
			2 => Self::new_v2(api, parent_hash, current_mc_hash, data_source).await,
			unsupported_version => Err(InherentDataCreationError::UnsupportedPalletVersion(
				unsupported_version,
				HIGHEST_SUPPORTED_PALLET_VERSION,
			)),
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
		Api: TokenBridgeIDPRuntimeApi<Block>,
	{
		let data = Self::fetch_transfers(
			api,
			parent_hash,
			current_mc_hash,
			data_source,
			ReserveClassification::Netting,
		)
		.await?;
		Ok(data.map_or(Self::Inert, |data| Self::ActiveV1 { data }))
	}

	/// Creates new [TokenBridgeInherentDataProvider::ActiveV2]
	pub async fn new_v2<'a, Block, Api>(
		api: sp_api::ApiRef<'a, Api>,
		parent_hash: Block::Hash,
		current_mc_hash: McBlockHash,
		data_source: &dyn TokenBridgeDataSource<RecipientAddress>,
	) -> Result<Self, InherentDataCreationError>
	where
		Block: BlockT,
		Api: TokenBridgeIDPRuntimeApi<Block>,
	{
		let data = Self::fetch_transfers(
			api,
			parent_hash,
			current_mc_hash,
			data_source,
			ReserveClassification::Positive,
		)
		.await?;
		Ok(data.map_or(Self::Inert, |data| Self::ActiveV2 { data }))
	}

	/// Fetches the transfers after the pallet's checkpoint, or `None` if the pallet is not
	/// fully configured
	async fn fetch_transfers<'a, Block, Api>(
		api: sp_api::ApiRef<'a, Api>,
		parent_hash: Block::Hash,
		current_mc_hash: McBlockHash,
		data_source: &dyn TokenBridgeDataSource<RecipientAddress>,
		classification: ReserveClassification,
	) -> Result<Option<TokenBridgeTransfersV1<RecipientAddress>>, InherentDataCreationError>
	where
		Block: BlockT,
		Api: TokenBridgeIDPRuntimeApi<Block>,
	{
		let max_transfers = api.get_max_transfers_per_block(parent_hash)?;
		let Some(last_checkpoint) = api.get_last_data_checkpoint(parent_hash)? else {
			log::debug!(
				"💤 Skipping token bridge transfer observation. Pallet last data checkpoint not configured."
			);
			return Ok(None);
		};
		let Some(main_chain_scripts) = api.get_main_chain_scripts(parent_hash)? else {
			log::debug!(
				"💤 Skipping token bridge transfer observation. Pallet main chain addresses are not configured."
			);
			return Ok(None);
		};

		let (transfers, new_checkpoint) = data_source
			.get_transfers(
				main_chain_scripts,
				last_checkpoint,
				max_transfers,
				current_mc_hash,
				classification,
			)
			.await
			.map_err(InherentDataCreationError::DataSourceError)?;

		Ok(Some(TokenBridgeTransfersV1 { transfers, data_checkpoint: new_checkpoint }))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use sidechain_domain::{AssetName, MainchainAddress, McBlockNumber, PolicyId};

	type Block = sp_runtime::generic::Block<
		sp_runtime::generic::Header<u32, sp_runtime::traits::BlakeTwo256>,
		sp_runtime::OpaqueExtrinsic,
	>;

	#[derive(Clone)]
	struct TestApi {
		pallet_version: u32,
	}

	impl sp_api::ProvideRuntimeApi<Block> for TestApi {
		type Api = TestApi;

		fn runtime_api(&self) -> sp_api::ApiRef<'_, Self::Api> {
			self.clone().into()
		}
	}

	sp_api::mock_impl_runtime_apis! {
		impl TokenBridgeIDPRuntimeApi<Block> for TestApi {
			fn get_pallet_version() -> u32 {
				self.pallet_version
			}
			fn get_main_chain_scripts() -> Option<MainChainScripts> {
				Some(MainChainScripts {
					token_policy_id: PolicyId::default(),
					token_asset_name: AssetName::empty(),
					illiquid_circulation_supply_validator_address: MainchainAddress::default(),
					reserve_validator_address: MainchainAddress::default(),
				})
			}
			fn get_max_transfers_per_block() -> u32 {
				32
			}
			fn get_last_data_checkpoint() -> Option<BridgeDataCheckpoint> {
				Some(BridgeDataCheckpoint::Block(McBlockNumber(0)))
			}
		}
	}

	struct NoTransfers;

	#[async_trait::async_trait]
	impl TokenBridgeDataSource<u32> for NoTransfers {
		async fn get_transfers(
			&self,
			_main_chain_scripts: MainChainScripts,
			data_checkpoint: BridgeDataCheckpoint,
			_max_transfers: u32,
			_current_mc_block: McBlockHash,
			_classification: ReserveClassification,
		) -> Result<
			(Vec<BridgeTransferV1<u32>>, BridgeDataCheckpoint),
			Box<dyn std::error::Error + Send + Sync>,
		> {
			Ok((vec![], data_checkpoint))
		}
	}

	async fn create(
		pallet_version: u32,
	) -> Result<TokenBridgeInherentDataProvider<u32>, InherentDataCreationError> {
		TokenBridgeInherentDataProvider::new::<Block, _>(
			&TestApi { pallet_version },
			Default::default(),
			McBlockHash::default(),
			&NoTransfers,
		)
		.await
	}

	#[tokio::test]
	async fn creates_v1_provider_for_pallet_version_1() {
		assert!(matches!(create(1).await, Ok(TokenBridgeInherentDataProvider::ActiveV1 { .. })));
	}

	#[tokio::test]
	async fn creates_v2_provider_for_pallet_version_2() {
		assert!(matches!(create(2).await, Ok(TokenBridgeInherentDataProvider::ActiveV2 { .. })));
	}

	/// The runtime API version stays 1 here, so only the pallet version can reject the data.
	#[tokio::test]
	async fn rejects_pallet_version_unknown_to_the_node() {
		assert!(matches!(
			create(3).await,
			Err(InherentDataCreationError::UnsupportedPalletVersion(3, 2))
		));
	}

	/// Pallet version 1's types, as they were before [ReserveRelease] was added
	mod pallet_v1_types {
		use super::*;

		#[derive(Debug, Decode, PartialEq)]
		pub enum TransferRecipient<RecipientAddress> {
			#[codec(index = 0)]
			Address { recipient: RecipientAddress },
			#[codec(index = 1)]
			Reserve,
			#[codec(index = 2)]
			Invalid,
		}

		#[derive(Debug, Decode, PartialEq)]
		pub struct BridgeTransferV1<RecipientAddress> {
			pub mc_tx_hash: McTxHash,
			pub amount: u64,
			pub recipient: TransferRecipient<RecipientAddress>,
		}

		#[derive(Debug, Decode, PartialEq)]
		pub struct TokenBridgeTransfersV1<RecipientAddress> {
			pub transfers: Vec<BridgeTransferV1<RecipientAddress>>,
			pub data_checkpoint: BridgeDataCheckpoint,
		}
	}

	fn transfers() -> TokenBridgeTransfersV1<u32> {
		let release = ReserveRelease {
			cardano_block_hash: McBlockHash([7; 32]),
			cardano_block_number: 42,
			reserve_input: Some(UtxoId::new([8; 32], 1)),
			state_before: None,
			state_after: Some(ReserveRewardState {
				curve_remaining_star: 100,
				cumulative_released_star: 5,
				next_interval_start_ms: 1_000,
				paused: false,
			}),
			kind: ReserveSpendKind::Release,
		};
		TokenBridgeTransfersV1 {
			transfers: vec![
				BridgeTransferV1 {
					mc_tx_hash: McTxHash([1; 32]),
					amount: 5,
					recipient: TransferRecipient::Reserve { release },
				},
				BridgeTransferV1 {
					mc_tx_hash: McTxHash([1; 32]),
					amount: 3,
					recipient: TransferRecipient::Address { recipient: 9 },
				},
				BridgeTransferV1::new_invalid(McTxHash([2; 32]), 4),
			],
			data_checkpoint: BridgeDataCheckpoint::Tx(McTxHash([2; 32])),
		}
	}

	async fn provided(idp: TokenBridgeInherentDataProvider<u32>) -> InherentData {
		let mut inherent_data = InherentData::new();
		idp.provide_inherent_data(&mut inherent_data).await.unwrap();
		inherent_data
	}

	#[tokio::test]
	async fn v1_provider_encodes_reserve_transfers_without_release() {
		use pallet_v1_types as v1;
		let inherent_data =
			provided(TokenBridgeInherentDataProvider::ActiveV1 { data: transfers() }).await;
		let decoded: v1::TokenBridgeTransfersV1<u32> =
			inherent_data.get_data(&INHERENT_IDENTIFIER).unwrap().unwrap();
		assert_eq!(
			decoded,
			v1::TokenBridgeTransfersV1 {
				transfers: vec![
					v1::BridgeTransferV1 {
						mc_tx_hash: McTxHash([1; 32]),
						amount: 5,
						recipient: v1::TransferRecipient::Reserve,
					},
					v1::BridgeTransferV1 {
						mc_tx_hash: McTxHash([1; 32]),
						amount: 3,
						recipient: v1::TransferRecipient::Address { recipient: 9 },
					},
					v1::BridgeTransferV1 {
						mc_tx_hash: McTxHash([2; 32]),
						amount: 4,
						recipient: v1::TransferRecipient::Invalid,
					},
				],
				data_checkpoint: BridgeDataCheckpoint::Tx(McTxHash([2; 32])),
			}
		);
	}

	#[tokio::test]
	async fn v2_provider_encodes_reserve_transfers_with_release() {
		let inherent_data =
			provided(TokenBridgeInherentDataProvider::ActiveV2 { data: transfers() }).await;
		let decoded: TokenBridgeTransfersV1<u32> =
			inherent_data.get_data(&INHERENT_IDENTIFIER).unwrap().unwrap();
		assert_eq!(decoded, transfers());
	}
}
