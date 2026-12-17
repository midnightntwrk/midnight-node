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

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};
use sp_api::decl_runtime_apis;

use frame_support::{storage::bounded_vec::BoundedVec, traits::ConstU32};
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sidechain_domain::{McBlockHash, McTxHash};

#[cfg(feature = "std")]
use sqlx::types::chrono::{DateTime, Utc};

/// Addresses are in Bech32 repr. The max length is:
/// max(len('addr'), len('addr_test')) + 1 byte separator + len(bech32_encode(<shelly_address_max = 57 bytes>))
/// = 9 + 1 + 98 = 108
pub const CARDANO_BECH32_ADDRESS_MAX_LENGTH: u32 = 108;
pub const CARDANO_REWARD_ADDRESS_LENGTH: usize = 29;

/// Cardano native-asset policy ID length in bytes (fixed-width per Cardano protocol).
pub const CNIGHT_POLICY_ID_LENGTH: u32 = 28;

/// Cardano native-asset name maximum length in bytes.
pub const CARDANO_ASSET_NAME_MAX_LENGTH: u32 = 32;

#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
	Copy,
	Clone,
	Eq,
	PartialEq,
	Debug,
	Default,
	Serialize,
	Deserialize,
	PartialOrd,
	Ord,
)]
pub struct CardanoRewardAddressBytes(
	#[serde(with = "hex")] pub [u8; CARDANO_REWARD_ADDRESS_LENGTH],
);

impl TryFrom<Vec<u8>> for CardanoRewardAddressBytes {
	type Error = <[u8; CARDANO_REWARD_ADDRESS_LENGTH] as TryFrom<Vec<u8>>>::Error;

	fn try_from(value: Vec<u8>) -> Result<Self, Self::Error> {
		Ok(Self(value.try_into()?))
	}
}

#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
	Clone,
	Eq,
	PartialEq,
	Debug,
	Serialize,
	Deserialize,
	PartialOrd,
	Ord,
)]
pub struct DustPublicKeyBytes(pub BoundedVec<u8, ConstU32<33>>);

impl Default for DustPublicKeyBytes {
	fn default() -> Self {
		Self(BoundedVec::new())
	}
}

impl TryFrom<Vec<u8>> for DustPublicKeyBytes {
	type Error = <BoundedVec<u8, ConstU32<33>> as TryFrom<Vec<u8>>>::Error;

	fn try_from(value: Vec<u8>) -> Result<Self, Self::Error> {
		Ok(Self(value.try_into()?))
	}
}

impl TryFrom<&[u8]> for DustPublicKeyBytes {
	type Error = <DustPublicKeyBytes as TryFrom<Vec<u8>>>::Error;

	fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
		value.to_vec().try_into()
	}
}

#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
	Copy,
	Clone,
	Eq,
	PartialEq,
	Debug,
	Default,
	Serialize,
	Deserialize,
)]
pub struct TimestampUnixMillis(pub i64);

#[cfg(feature = "std")]
impl From<DateTime<Utc>> for TimestampUnixMillis {
	fn from(value: DateTime<Utc>) -> Self {
		Self(value.timestamp_millis())
	}
}

/// Values for tracking position of a sync on Cardano
/// Block hash here is mostly informational for debugging purposes
#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
	Clone,
	Eq,
	PartialEq,
	Debug,
	Default,
	Serialize,
	Deserialize,
)]
pub struct CardanoPosition {
	/// Hash of the last processed block
	pub block_hash: McBlockHash,
	/// Block number of the last processed block
	pub block_number: u32,
	/// Block timestamp (seconds since unix epoch) of the last processed block
	pub block_timestamp: TimestampUnixMillis,
	/// The index of the next transaction to process in the block
	pub tx_index_in_block: u32,
}

/// Where cNIGHT observation resumes: the Cardano transaction at `position`, after
/// its first `utxo_offset` UTXOs in the order of [`cmp_observed_utxos_by_data`].
#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
	Clone,
	Eq,
	PartialEq,
	Debug,
	Default,
)]
pub struct CardanoCursor {
	pub position: CardanoPosition,
	/// How many UTXOs of the transaction at `position` are already observed, which
	/// is also the index of the next one to observe. Non-zero only when a batch
	/// ended inside that transaction.
	pub utxo_offset: u32,
}

impl core::fmt::Display for CardanoPosition {
	fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
		write!(
			f,
			"{{ block_number: {}, block_hash: {}, block_index: {} }}",
			self.block_number, self.block_hash, self.tx_index_in_block
		)
	}
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "std", derive(serde_valid::Validate))]
pub struct CNightAddresses {
	/// Address of the cNight mapping validator. Shelley address, Bech32
	#[cfg_attr(feature = "std", validate(pattern = r"^(addr|addr_test)1[0-9a-z]{1,108}$"))]
	pub mapping_validator_address: String,

	/// Asset name of the auth token. Max length: 32 bytes
	/// [Cardano Source](https://github.com/IntersectMBO/cardano-ledger/blob/683bef2e40cbd10339452c9f2009867c855baf1a/shelley-ma/shelley-ma-test/cddl-files/shelley-ma.cddl#L252)
	#[cfg_attr(feature = "std", validate(max_length = 32))]
	#[cfg_attr(feature = "std", validate(pattern = r"^[\x00-\x7F]*$"))] // Ascii only
	pub auth_token_asset_name: String,

	/// Policy ID of the currency token (i.e. cNIGHT)
	#[serde(with = "hex")]
	pub cnight_policy_id: [u8; 28],

	/// Asset name of the currency token. Max length: 32 bytes
	/// [Cardano Source](https://github.com/IntersectMBO/cardano-ledger/blob/683bef2e40cbd10339452c9f2009867c855baf1a/shelley-ma/shelley-ma-test/cddl-files/shelley-ma.cddl#L252)
	#[cfg_attr(feature = "std", validate(max_length = 32))]
	#[cfg_attr(feature = "std", validate(pattern = r"^[\x00-\x7F]*$"))] // Ascii only
	pub cnight_asset_name: String,
}

impl CardanoPosition {
	/// Increment CardanoPosition to the next tx index.
	/// Useful for pointing to the next-block position
	pub fn increment(mut self) -> Self {
		self.tx_index_in_block += 1;
		self
	}
}

impl PartialOrd for CardanoPosition {
	fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
		match self.block_number.partial_cmp(&other.block_number) {
			Some(core::cmp::Ordering::Equal) => {},
			ord => return ord,
		}
		self.tx_index_in_block.partial_cmp(&other.tx_index_in_block)
	}
}

pub const INHERENT_IDENTIFIER: sp_inherents::InherentIdentifier = *b"ntobsrve";

#[derive(Encode, Debug, PartialEq)]
#[cfg_attr(feature = "std", derive(Decode, DecodeWithMemTracking, thiserror::Error))]
pub enum InherentError {
	#[cfg_attr(feature = "std", error("Unexpected error"))]
	UnexpectedTokenObserveInherent(Option<Vec<Vec<u8>>>, Option<Vec<Vec<u8>>>),
	#[cfg_attr(feature = "std", error("Inherent data missing"))]
	Missing,
	#[cfg_attr(feature = "std", error("Other unexpected inherent error"))]
	Other,
	#[cfg_attr(feature = "std", error("Inherent data decode failed"))]
	DecodeFailed,
}

impl sp_inherents::IsFatalError for InherentError {
	fn is_fatal_error(&self) -> bool {
		true
	}
}

#[derive(Decode, DecodeWithMemTracking, Debug, Encode, Clone)]
pub struct MidnightObservationTokenMovement {
	pub utxos: ObservationBatch,
	pub next_cardano_position: CardanoPosition,
}

#[derive(
	Debug, Clone, Encode, Decode, DecodeWithMemTracking, PartialEq, TypeInfo, Serialize, Deserialize,
)]
pub struct ObservedUtxo {
	pub header: ObservedUtxoHeader,
	pub data: ObservedUtxoData,
}

impl PartialOrd for ObservedUtxo {
	fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
		Some(self.cmp(other))
	}
}

impl Eq for ObservedUtxo {}

impl Ord for ObservedUtxo {
	fn cmp(&self, other: &Self) -> core::cmp::Ordering {
		self.header.partial_cmp(&other.header).unwrap()
	}
}

/// A struct to contain all UTXOs in a given range
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ObservedUtxos {
	// Start position (inclusive)
	pub start: CardanoPosition,
	// End position (inclusive)
	pub end: CardanoPosition,
	pub utxos: ObservationBatch,
}

#[derive(
	Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, Serialize, Deserialize,
)]
pub enum ObservedUtxoData {
	#[codec(index = 2)]
	Registration(RegistrationData),
	#[codec(index = 3)]
	Deregistration(DeregistrationData),
	#[codec(index = 4)]
	AssetCreate(CreateData),
	#[codec(index = 5)]
	AssetSpend(SpendData),
}

#[derive(
	Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, Serialize, Deserialize,
)]
pub struct RegistrationData {
	pub cardano_reward_address: CardanoRewardAddressBytes,
	pub dust_public_key: DustPublicKeyBytes,
}

#[derive(
	Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, Serialize, Deserialize,
)]
pub struct DeregistrationData {
	pub cardano_reward_address: CardanoRewardAddressBytes,
	pub dust_public_key: DustPublicKeyBytes,
}

#[derive(
	Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, Serialize, Deserialize,
)]
pub struct CreateData {
	pub value: u128,
	pub owner: CardanoRewardAddressBytes,
	pub utxo_tx_hash: McTxHash,
	pub utxo_tx_index: u16,
}

#[derive(
	Debug, Clone, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo, Serialize, Deserialize,
)]
pub struct SpendData {
	pub value: u128,
	pub owner: CardanoRewardAddressBytes,
	pub utxo_tx_hash: McTxHash,
	pub utxo_tx_index: u16,
	pub spending_tx_hash: McTxHash,
}

/// Header for an observed UTXO
/// This header can be used for both create and spend events for UTXOs.
/// One Cardano output can yield two UTXOs with equal headers; [`cmp_observed_utxos_by_data`]
/// separates them by kind.
#[derive(
	Debug, Clone, Encode, Decode, DecodeWithMemTracking, TypeInfo, PartialEq, Serialize, Deserialize,
)]
pub struct ObservedUtxoHeader {
	/// The position of the observed TX on-chain.
	pub tx_position: CardanoPosition,
	/// The hash of the observed TX.
	pub tx_hash: McTxHash,
	/// The hash of the TX which created the UTXO.
	pub utxo_tx_hash: McTxHash,
	/// The index of the UTXO within the TX which created it.
	pub utxo_index: UtxoIndexInTx,
}
impl ObservedUtxoHeader {
	fn is_create(&self) -> bool {
		self.tx_hash == self.utxo_tx_hash
	}
}

impl core::fmt::Display for ObservedUtxoHeader {
	fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
		write!(
			f,
			"{{ tx_position: {}, tx_hash: {}, utxo: {}#{} }}",
			self.tx_position,
			hex::encode(self.tx_hash.0),
			hex::encode(self.utxo_tx_hash.0),
			self.utxo_index.0
		)
	}
}

#[derive(
	Debug,
	Copy,
	Clone,
	PartialEq,
	PartialOrd,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	Serialize,
	Deserialize,
)]
pub struct UtxoIndexInTx(pub u16);

/// Legacy observed-UTXO ordering, used by nodes when runtime is below
/// [`DATA_ORDERED_UTXOS_SPEC_VERSION`]. Orders by `tx_position`, then puts
/// created UTXOs ahead of spent ones, then breaks ties on `utxo_tx_hash` and
/// `utxo_index`. Needed for historical blocks verification.
impl PartialOrd for ObservedUtxoHeader {
	fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
		match self.tx_position.partial_cmp(&other.tx_position) {
			Some(core::cmp::Ordering::Equal) => {},
			ord => return ord,
		}
		if self.is_create() && !other.is_create() {
			return Some(core::cmp::Ordering::Less);
		}
		if !self.is_create() && other.is_create() {
			return Some(core::cmp::Ordering::Greater);
		}
		// We need an ordering which is consistent between validators,
		// not necessarily the real ordering on-chain.
		// Ordering by hash then index is good enough.
		match self.utxo_tx_hash.0.partial_cmp(&other.utxo_tx_hash.0) {
			Some(core::cmp::Ordering::Equal) => {},
			ord => return ord,
		}
		self.utxo_index.0.partial_cmp(&other.utxo_index.0)
	}
}

/// First runtime `spec_version` whose `process_tokens` expects observed UTXOs
/// ordered tx_position and then by variant rank.
pub const DATA_ORDERED_UTXOS_SPEC_VERSION: u32 = 2_000_000;

impl ObservedUtxoData {
	/// Mapping mutations run before asset events so an `AssetCreate` always
	/// observes the final registration state, and removals run before
	/// additions.
	pub fn ordering_rank(&self) -> u8 {
		match self {
			Self::Deregistration(_) => 0,
			Self::Registration(_) => 1,
			Self::AssetSpend(_) => 2,
			Self::AssetCreate(_) => 3,
		}
	}
}

/// Total order over observed UTXOs, and from `CNightObservationApi` version 2 the
/// order [`CardanoCursor::utxo_offset`] counts UTXOs of one Cardano transaction in:
/// it must not change without a new API version that takes effect at offset 0.
/// Strict, unlike the legacy `Ord for ObservedUtxo`.
///
/// `tx_position` stays the primary key and the variant rank must never be
/// promoted above it: a single inherent's batch spans a whole observation
/// window, so a UTXO's `AssetCreate` and the `AssetSpend` that consumes it can
/// both land in one batch, and only the real on-chain Cardano order keeps the
/// create ahead of the spend.
///
/// The trailing `utxo_tx_hash`/`utxo_index` tie-break is not semantically
/// meaningful — order within one variant is irrelevant to processing — but it
/// must stay deterministic across validators.
pub fn cmp_observed_utxos_by_data(a: &ObservedUtxo, b: &ObservedUtxo) -> core::cmp::Ordering {
	a.header
		.tx_position
		.block_number
		.cmp(&b.header.tx_position.block_number)
		.then_with(|| {
			a.header
				.tx_position
				.tx_index_in_block
				.cmp(&b.header.tx_position.tx_index_in_block)
		})
		.then_with(|| a.data.ordering_rank().cmp(&b.data.ordering_rank()))
		.then_with(|| a.header.utxo_tx_hash.0.cmp(&b.header.utxo_tx_hash.0))
		.then_with(|| a.header.utxo_index.0.cmp(&b.header.utxo_index.0))
}

pub fn sort_observed_utxos(utxos: &mut [ObservedUtxo], spec_version: u32) {
	if spec_version >= DATA_ORDERED_UTXOS_SPEC_VERSION {
		utxos.sort_by(cmp_observed_utxos_by_data);
	} else {
		utxos.sort();
	}
}

/// Observed UTXOs in the order `process_tokens` of the runtime they are built for
/// processes them. Encodes, and appears in metadata, as a plain `Vec<ObservedUtxo>`;
/// decoding and deserializing do not check the order.
#[derive(
	Debug,
	Clone,
	Default,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	Serialize,
	Deserialize,
)]
#[serde(transparent)]
pub struct ObservationBatch(Vec<ObservedUtxo>);

impl ObservationBatch {
	pub fn new(mut utxos: Vec<ObservedUtxo>, spec_version: u32) -> Self {
		sort_observed_utxos(&mut utxos, spec_version);
		Self(utxos)
	}

	pub fn truncate(&mut self, len: usize) {
		self.0.truncate(len);
	}

	pub fn remove_prefix(&mut self, len: usize) {
		self.0.drain(..len);
	}
}

impl core::ops::Deref for ObservationBatch {
	type Target = [ObservedUtxo];

	fn deref(&self) -> &[ObservedUtxo] {
		&self.0
	}
}

impl IntoIterator for ObservationBatch {
	type Item = ObservedUtxo;
	type IntoIter = alloc::vec::IntoIter<ObservedUtxo>;

	fn into_iter(self) -> Self::IntoIter {
		self.0.into_iter()
	}
}

impl TypeInfo for ObservationBatch {
	type Identity = <Vec<ObservedUtxo> as TypeInfo>::Identity;

	fn type_info() -> scale_info::Type {
		Vec::<ObservedUtxo>::type_info()
	}
}

/// Prices for bounding one block's cNIGHT observation batch, in the
/// `max_block.ref_time` gas units `get_transaction_cost` returns.
///
/// A batch is priced at `utxo_gas` per UTXO plus `create_gas` per `AssetCreate` and
/// `destroy_gas` per `AssetSpend`, registered or not: the pallet's weight plus the
/// cNIGHT-generates-DUST update's ledger price, which depends only on the event
/// counts. Summing the two resources is pessimistic and safe.
///
/// `budget_bytes` also bounds the encoded UTXOs: registrations and deregistrations
/// carry no ledger gas, so cost alone admits a batch too big for the block, which
/// proposers then drop.
#[derive(Encode, Decode, TypeInfo, Clone, Debug, PartialEq, Eq)]
pub struct ObservationCostModel {
	/// Pallet weight (`ref_time`) of processing one observed UTXO of any kind.
	pub utxo_gas: u64,
	/// Ledger gas of a cNIGHT-generates-DUST update carrying one `Create` event.
	pub create_gas: u64,
	/// Ledger gas of a cNIGHT-generates-DUST update carrying one `Destroy` event.
	pub destroy_gas: u64,
	/// Share of the block the observation batch may consume.
	pub budget_gas: u64,
	/// The whole block.
	pub full_gas: u64,
	/// Share of the block's encoded length the batch's UTXOs may consume.
	pub budget_bytes: u32,
}

/// First [`CNightObservationApi`] version under which a cost-bounded batch that admits
/// every fetched UTXO still stops at the page frontier, rather than reaching the
/// Cardano tip past rows a full page never fetched. Validators must agree on the cut,
/// so it changes with the runtime, not the node binary.
pub const FRONTIER_HOLDS_API_VERSION: u32 = 3;

decl_runtime_apis! {
	/// Version 3 adds no methods: it marks runtimes whose observation batches hold the
	/// page frontier ([`FRONTIER_HOLDS_API_VERSION`]).
	#[api_version(3)]
	pub trait CNightObservationApi {
		/// Get the contract address on Cardano which emits registration mappings in utxo datums
		fn get_mapping_validator_address() -> Vec<u8>;
		/// Get the Cardano Auth token asset name
		fn get_auth_token_asset_name() -> Vec<u8>;

		/// Get the Cardano CNight token identifier
		fn get_cnight_token_identifier() -> (Vec<u8>, Vec<u8>);

		/// Prices for cutting the observation batch by cost. `None` when the runtime
		/// could not price a cNIGHT-generates-DUST update; callers then halt
		/// observation. Since version 2.
		fn get_observation_cost_model() -> Option<ObservationCostModel>;

		/// Where the next batch starts. Since version 2; version 1 exported only the
		/// position, as `get_next_cardano_position`.
		fn get_next_cardano_cursor() -> CardanoCursor;
	}
}
