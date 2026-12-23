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

use crate::ledger_9::{
	ArenaKey, BlockContext, ContractAddress, CostDuration, DB, Deserializable, HashOutput, Loader,
	ProofKind, PureGeneratorPedersen, Serializable, SignatureKind, StandardTransaction, Storable,
	SyntheticCost, SystemTransaction, Tagged, Timestamp, Transaction, TransactionHash, Transcript,
	deserialize, mn_ledger_serialize as serialize, mn_ledger_storage as storage,
};
use bip39::Mnemonic;
use derive_where::derive_where;
use rand::RngCore;
use std::str::FromStr;
use std::{
	collections::HashMap,
	fmt,
	marker::PhantomData,
	time::{SystemTime, UNIX_EPOCH},
};
use subxt_signer::{SecretUri, SecretUriError, sr25519};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Wallet seed for HD key derivation (BIP-32/44). Holds 16, 32, or 64 bytes
/// of seed material from which all wallet keys are derived.
///
/// # Security: no `Default` implementation
///
/// `WalletSeed` intentionally does not implement [`Default`]. A previous
/// implementation returned `Medium([0; 32])` — an all-zero seed that would
/// produce predictable wallet keys. Removed per Least Authority audit
/// finding A2-D (Feb 2026, PR #804).
///
/// ```compile_fail,E0599
/// // WalletSeed must not implement Default — this must fail to compile.
/// let _ = midnight_node_ledger_helpers::WalletSeed::default();
/// ```
#[derive(Clone, PartialEq, Eq, Hash, Zeroize, ZeroizeOnDrop, Storable, Serializable)]
#[storable(base)]
pub enum WalletSeed {
	Short([u8; 16]),
	Medium([u8; 32]),
	Long([u8; 64]),
}

impl fmt::Debug for WalletSeed {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Short(_) => write!(f, "WalletSeed::Short(REDACTED)"),
			Self::Medium(_) => write!(f, "WalletSeed::Medium(REDACTED)"),
			Self::Long(_) => write!(f, "WalletSeed::Long(REDACTED)"),
		}
	}
}

impl fmt::Display for WalletSeed {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "REDACTED")
	}
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum WalletSeedError {
	#[error("{0}")]
	InvalidHex(#[from] hex::FromHexError),
	#[error("expected 16, 32, or 64 bytes; got {0}")]
	InvalidLength(usize),
	#[error("{0}")]
	InvalidMnemonic(#[from] bip39::Error),
	#[error("lazy hex must only contain one '..'")]
	LazyHexTwoPartsOnly,
	#[error("lazy hex length too long")]
	LazyHexLengthTooLong(usize),
}

/// Longest accepted seed encoding, in hex characters: the 64-byte `Long` variant.
const MAX_SEED_HEX_LEN: usize = 128;

/// Strip an optional `0x`/`0X` prefix.
fn strip_hex_prefix(value: &str) -> &str {
	value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value)
}

/// Decode `2 * N` hex characters straight into an `N`-byte array. Callers check the length first,
/// so untrusted input never sizes a buffer, and the seed bytes never land in a heap `Vec` that
/// would outlive [`Zeroize`].
fn decode_hex_exact<const N: usize>(hex_str: &str) -> Result<[u8; N], WalletSeedError> {
	let mut out = [0u8; N];
	hex::decode_to_slice(hex_str, &mut out)?;
	Ok(out)
}

/// Decode a lazy-hex `head..tail` pair into an `N`-byte array, zero-filling the gap. Both halves
/// must be even-length and together at most `2 * N` characters.
fn decode_lazy_hex<const N: usize>(head: &str, tail: &str) -> Result<[u8; N], WalletSeedError> {
	let mut out = [0u8; N];
	hex::decode_to_slice(head, &mut out[..head.len() / 2])?;
	hex::decode_to_slice(tail, &mut out[N - tail.len() / 2..])?;
	Ok(out)
}

impl WalletSeed {
	/// Decode a full hex seed - 32, 64 or 128 hex characters, with an optional `0x` prefix.
	///
	/// The length is validated before any decoding, so a hostile string is rejected on its size
	/// alone; a valid one is decoded in place with no intermediate allocation.
	pub fn try_from_hex_str(value: &str) -> Result<Self, WalletSeedError> {
		let value = strip_hex_prefix(value);
		if !value.len().is_multiple_of(2) {
			return Err(WalletSeedError::InvalidHex(hex::FromHexError::OddLength));
		}
		match value.len() {
			32 => Ok(Self::Short(decode_hex_exact(value)?)),
			64 => Ok(Self::Medium(decode_hex_exact(value)?)),
			MAX_SEED_HEX_LEN => Ok(Self::Long(decode_hex_exact(value)?)),
			len => Err(WalletSeedError::InvalidLength(len / 2)),
		}
	}

	/// Allow decoding from seeds in the form e.g. `00..01`, with an optional `0x` prefix: head and
	/// tail sit at the seed's edges and the gap between them is zero-filled.
	/// Works for Medium and Long seeds only.
	///
	/// Length is checked in hex characters up front, so an oversized seed costs no allocation.
	pub fn try_from_lazy_hex(value: &str) -> Result<Self, WalletSeedError> {
		let value = strip_hex_prefix(value);
		let (head, tail) = value.split_once("..").ok_or(WalletSeedError::LazyHexTwoPartsOnly)?;
		if tail.contains("..") {
			return Err(WalletSeedError::LazyHexTwoPartsOnly);
		}

		let hex_len = head.len() + tail.len();
		if hex_len > MAX_SEED_HEX_LEN {
			return Err(WalletSeedError::LazyHexLengthTooLong(hex_len / 2));
		}
		if !head.len().is_multiple_of(2) || !tail.len().is_multiple_of(2) {
			return Err(WalletSeedError::InvalidHex(hex::FromHexError::OddLength));
		}

		if hex_len <= 64 {
			Ok(Self::Medium(decode_lazy_hex(head, tail)?))
		} else {
			Ok(Self::Long(decode_lazy_hex(head, tail)?))
		}
	}

	pub fn try_from_mnemonic(value: &str) -> Result<Self, WalletSeedError> {
		let mnemonic = Mnemonic::parse(value)?;
		Ok(Self::Long(mnemonic.to_seed("")))
	}

	pub fn as_bytes(&self) -> &[u8] {
		match self {
			Self::Short(bytes) => bytes,
			Self::Medium(bytes) => bytes,
			Self::Long(bytes) => bytes,
		}
	}
}

impl From<[u8; 32]> for WalletSeed {
	fn from(value: [u8; 32]) -> Self {
		Self::Medium(value)
	}
}

impl TryFrom<&[u8]> for WalletSeed {
	type Error = WalletSeedError;

	fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
		let len = value.len();
		match len {
			16 => value.try_into().map(Self::Short),
			32 => value.try_into().map(Self::Medium),
			64 => value.try_into().map(Self::Long),
			_ => return Err(WalletSeedError::InvalidLength(len)),
		}
		.map_err(|_| WalletSeedError::InvalidLength(len))
	}
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum WalletSeedParseError {
	#[error("failed to parse as any type: hex: {0}, lazy_hex: {1}, mnemonic: {2}")]
	FailedToParseAny(WalletSeedError, WalletSeedError, WalletSeedError),
}

impl FromStr for WalletSeed {
	type Err = WalletSeedParseError;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		let s = s.trim();

		let hex_err = match Self::try_from_hex_str(s) {
			Ok(seed) => return Ok(seed),
			Err(e) => e,
		};
		let lazy_err = match Self::try_from_lazy_hex(s) {
			Ok(seed) => return Ok(seed),
			Err(e) => e,
		};
		let mnemonic_err = match Self::try_from_mnemonic(s) {
			Ok(seed) => return Ok(seed),
			Err(e) => e,
		};

		Err(WalletSeedParseError::FailedToParseAny(hex_err, lazy_err, mnemonic_err))
	}
}

pub struct Keypair(pub sr25519::Keypair);

#[derive(Debug, thiserror::Error)]
pub enum KeypairParseError {
	#[error("Falied to decode secret as hex")]
	HexParseFailed(#[from] hex::FromHexError),
	#[error("Secret key bytes length != 32")]
	LengthCheckFailed,
	#[error("Secret URI parse error: {0}")]
	UriParseFailed(#[from] SecretUriError),
	#[error("Subxt signer error: {0}")]
	SubxtSignerError(#[from] sr25519::Error),
	#[error("Subxt error: {0}")]
	SubxtError(#[from] subxt::Error),
	#[error("BIP error: {0}")]
	BipError(#[from] bip39::Error),
}

impl From<sr25519::Keypair> for Keypair {
	fn from(val: sr25519::Keypair) -> Self {
		Keypair(val)
	}
}

impl FromStr for Keypair {
	type Err = KeypairParseError;
	fn from_str(key_str: &str) -> Result<Self, Self::Err> {
		let key_str = key_str.trim();
		// Supports seed phrases
		if key_str.contains('/') {
			let uri = SecretUri::from_str(key_str)?;
			Ok(sr25519::Keypair::from_uri(&uri)?.into())
		} else if key_str.contains(' ') {
			let phrase = Mnemonic::parse(key_str)?;
			Ok(sr25519::Keypair::from_phrase(&phrase, None)?.into())
		} else {
			// Parse hex-encoded private key (32-byte sr25519 mini secret key)
			let hex_str = key_str.strip_prefix("0x").unwrap_or(key_str);
			let seed_bytes = hex::decode(hex_str)?;
			let secret_key: [u8; 32] =
				seed_bytes.try_into().map_err(|_| KeypairParseError::LengthCheckFailed)?;
			Ok(Keypair(sr25519::Keypair::from_secret_key(secret_key)?))
		}
	}
}

pub type MaintenanceCounter = u32;

/// Raised when [`MaintenanceUpdateBuilder::add_addresses`] is handed slices of differing length.
/// Previously the `zip` silently dropped the tail of the longer one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MaintenanceUpdateError {
	#[error("address/counter length mismatch: {addresses} addresses, {counters} counters")]
	LengthMismatch { addresses: usize, counters: usize },
}

#[derive(Default, Clone)]
pub struct MaintenanceUpdateBuilder {
	pub num_contract_replace_auth: u32,
	pub num_contract_key_remove: u32,
	pub num_contract_key_insert: u32,
	pub addresses_map: HashMap<ContractAddress, MaintenanceCounter>,
	pub addresses_vec: Vec<ContractAddress>,
}

impl MaintenanceUpdateBuilder {
	pub fn new(
		num_contract_replace_auth: u32,
		num_contract_key_remove: u32,
		num_contract_key_insert: u32,
	) -> Self {
		MaintenanceUpdateBuilder {
			num_contract_replace_auth,
			num_contract_key_remove,
			num_contract_key_insert,
			..Default::default()
		}
	}

	pub fn add_address(&mut self, addr: &ContractAddress, counter: MaintenanceCounter) {
		self.addresses_map.insert(*addr, counter);
		self.addresses_vec.push(*addr);
	}

	/// Add each address with its counter. The slices must be the same length: a mismatch is
	/// reported rather than truncated, and nothing is applied.
	pub fn add_addresses(
		&mut self,
		addrs: &[ContractAddress],
		counters: &[MaintenanceCounter],
	) -> Result<(), MaintenanceUpdateError> {
		if addrs.len() != counters.len() {
			return Err(MaintenanceUpdateError::LengthMismatch {
				addresses: addrs.len(),
				counters: counters.len(),
			});
		}
		for (addr, &counter) in addrs.iter().zip(counters) {
			self.add_address(addr, counter);
		}
		Ok(())
	}

	pub fn increase_counter(&mut self, addr: ContractAddress) {
		if let Some(counter) = self.addresses_map.get_mut(&addr) {
			*counter = counter.saturating_add(1);
		}
	}
}

#[derive(Debug, Clone)]
pub enum WalletUpdate {
	Yes,
	No,
}

#[derive(Debug, Clone)]
pub enum ContractType {
	MerkleTree,
	// MicroDao,
}

#[derive(Debug, Clone)]
pub struct ZswapContractAddresses {
	pub outputs: Option<Vec<ContractAddress>>,
	pub transients: Option<Vec<ContractAddress>>,
}

pub enum WalletKind {
	Legacy,
	NoLegacy,
}

pub type Transcripts<D> = (Option<Transcript<D>>, Option<Transcript<D>>);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Segment {
	Guaranteed = 0,
	Fallible = 1,
}

impl From<Segment> for u16 {
	fn from(val: Segment) -> Self {
		match val {
			Segment::Guaranteed => 0,
			Segment::Fallible => 1,
		}
	}
}

impl From<Segment> for Option<u16> {
	fn from(val: Segment) -> Self {
		Some(val.into())
	}
}

/// Stored inside the node's `Ledger` wrapper, so changing its layout changes `pallet_midnight::StateKey`.
#[derive(Debug, Storable)]
#[derive_where(Clone)]
#[storable(db = D)]
pub struct StorableSyntheticCost<D: DB> {
	read_time: u64,
	compute_time: u64,
	block_usage: u64,
	bytes_written: u64,
	bytes_churned: u64,
	_marker: PhantomData<D>,
}

impl<D: DB> StorableSyntheticCost<D> {
	pub fn zero() -> Self {
		Self {
			read_time: 0,
			compute_time: 0,
			block_usage: 0,
			bytes_written: 0,
			bytes_churned: 0,
			_marker: PhantomData,
		}
	}

	/// True when every cost component is zero, i.e. this is [`Self::zero`].
	pub fn is_zero(&self) -> bool {
		self.read_time == 0
			&& self.compute_time == 0
			&& self.block_usage == 0
			&& self.bytes_written == 0
			&& self.bytes_churned == 0
	}
}

impl<D: DB> From<SyntheticCost> for StorableSyntheticCost<D> {
	fn from(value: SyntheticCost) -> Self {
		Self {
			read_time: value.read_time.into_picoseconds(),
			compute_time: value.compute_time.into_picoseconds(),
			block_usage: value.block_usage,
			bytes_written: value.bytes_written,
			bytes_churned: value.bytes_churned,
			_marker: PhantomData,
		}
	}
}
impl<D: DB> From<StorableSyntheticCost<D>> for SyntheticCost {
	fn from(value: StorableSyntheticCost<D>) -> Self {
		Self {
			read_time: CostDuration::from_picoseconds(value.read_time),
			compute_time: CostDuration::from_picoseconds(value.compute_time),
			block_usage: value.block_usage,
			bytes_written: value.bytes_written,
			bytes_churned: value.bytes_churned,
		}
	}
}

/// Mirror of the node's `Ledger`: fields and tag must match it.
#[derive(Storable)]
#[derive_where(Clone)]
#[storable(db = D)]
struct BlockEndLedger<D: DB> {
	state: crate::ledger_9::LedgerState<D>,
	block_fullness: StorableSyntheticCost<D>,
}

impl<D: DB> Tagged for BlockEndLedger<D> {
	fn tag() -> std::borrow::Cow<'static, str> {
		<crate::ledger_9::LedgerState<D> as Tagged>::tag()
	}

	fn tag_unique_factor() -> String {
		<crate::ledger_9::LedgerState<D> as Tagged>::tag_unique_factor()
	}
}

/// The `StateKey` the node stores at the end of a block with ledger state `state`.
pub fn block_end_state_key<D: DB>(
	state: &crate::ledger_9::LedgerState<D>,
) -> Result<Vec<u8>, std::io::Error> {
	let ledger =
		BlockEndLedger { state: state.clone(), block_fullness: StorableSyntheticCost::zero() };
	let sp = crate::ledger_9::default_storage::<D>().arena.alloc(ledger);
	crate::ledger_9::serialize(&sp.as_typed_key())
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TransactionWithContext<S: SignatureKind<D>, P: ProofKind<D>, D: DB>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	#[serde(bound = "")]
	pub tx: SerdeTransaction<S, P, D>,
	pub block_context: BlockContext,
}

/// Generates a default `BlockContext` with the current timestamp and a random parent block hash.
/// Used by the toolkit when no explicit block context is provided.
pub(crate) fn default_block_context() -> BlockContext {
	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.expect("Time went backwards")
		.as_secs();
	let delay: u64 = 0;
	let ttl = now + delay;
	let timestamp = Timestamp::from_secs(ttl);

	let mut parent_hash_bytes = [0u8; 32];
	rand::rngs::OsRng.fill_bytes(&mut parent_hash_bytes);
	crate::ledger_9::make_block_context(timestamp, HashOutput(parent_hash_bytes), timestamp)
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> TransactionWithContext<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	pub fn new(
		tx: Transaction<S, P, PureGeneratorPedersen, D>,
		block_context: Option<BlockContext>,
	) -> Self {
		let block_context = block_context.unwrap_or_else(default_block_context);

		Self { tx: SerdeTransaction::Midnight(tx), block_context }
	}

	pub fn block_context(&self) -> BlockContext {
		self.block_context.clone()
	}
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> Deserializable for TransactionWithContext<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn deserialize(
		reader: &mut impl std::io::Read,
		recursion_depth: u32,
	) -> Result<Self, std::io::Error> {
		Ok(TransactionWithContext {
			tx: Deserializable::deserialize(reader, recursion_depth)?,
			block_context: Deserializable::deserialize(reader, recursion_depth)?,
		})
	}
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> Serializable for TransactionWithContext<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn serialize(&self, writer: &mut impl std::io::Write) -> Result<(), std::io::Error> {
		Serializable::serialize(&self.tx, writer)?;
		Serializable::serialize(&self.block_context, writer)?;
		Ok(())
	}

	fn serialized_size(&self) -> usize {
		Serializable::serialized_size(&self.tx) + Serializable::serialized_size(&self.block_context)
	}
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> Tagged for TransactionWithContext<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn tag() -> std::borrow::Cow<'static, str> {
		std::borrow::Cow::Borrowed("transaction-with-context[v1]")
	}

	fn tag_unique_factor() -> String {
		format!(
			"({},{})",
			Transaction::<S, P, PureGeneratorPedersen, D>::tag(),
			BlockContext::tag()
		)
	}
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // Transaction has the same thing internally
pub enum SerdeTransaction<S: SignatureKind<D>, P: ProofKind<D>, D: DB>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	Midnight(Transaction<S, P, PureGeneratorPedersen, D>),
	System(SystemTransaction),
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> SerdeTransaction<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	pub fn as_midnight(&self) -> Option<&Transaction<S, P, PureGeneratorPedersen, D>> {
		match &self {
			Self::Midnight(tx) => Some(tx),
			_ => None,
		}
	}

	pub fn network_id(&self) -> Option<&str> {
		match &self {
			Self::Midnight(Transaction::Standard(StandardTransaction { network_id, .. })) => {
				Some(network_id)
			},
			_ => None,
		}
	}

	pub fn serialize_inner(&self) -> Result<Vec<u8>, std::io::Error> {
		match &self {
			Self::Midnight(tx) => crate::ledger_9::serialize(tx),
			Self::System(tx) => crate::ledger_9::serialize(tx),
		}
	}

	pub fn transaction_hash(&self) -> TransactionHash {
		match self {
			SerdeTransaction::Midnight(transaction) => transaction.transaction_hash(),
			SerdeTransaction::System(system_transaction) => system_transaction.transaction_hash(),
		}
	}
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> Serializable for SerdeTransaction<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn serialize(&self, writer: &mut impl std::io::Write) -> std::io::Result<()> {
		match self {
			Self::Midnight(tx) => {
				<u8 as Serializable>::serialize(&0, writer)?;
				Transaction::serialize(tx, writer)?;
			},
			Self::System(tx) => {
				<u8 as Serializable>::serialize(&1, writer)?;
				SystemTransaction::serialize(tx, writer)?;
			},
		}
		Ok(())
	}

	fn serialized_size(&self) -> usize {
		match self {
			Self::Midnight(tx) => 1 + Transaction::serialized_size(tx),
			Self::System(tx) => 1 + SystemTransaction::serialized_size(tx),
		}
	}
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> Deserializable for SerdeTransaction<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn deserialize(reader: &mut impl std::io::Read, recursion_depth: u32) -> std::io::Result<Self> {
		let discriminant = <u8 as Deserializable>::deserialize(reader, recursion_depth)?;
		match discriminant {
			0 => Ok(Self::Midnight(Transaction::deserialize(reader, recursion_depth)?)),
			1 => Ok(Self::System(SystemTransaction::deserialize(reader, recursion_depth)?)),
			_ => Err(::std::io::Error::new(
				::std::io::ErrorKind::InvalidData,
				"unrecognised discriminant for SerdeTransaction",
			)),
		}
	}
}

impl<S: SignatureKind<D>, P: ProofKind<D>, D: DB> serde::Serialize for SerdeTransaction<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn serialize<SE: serde::Serializer>(&self, serializer: SE) -> Result<SE::Ok, SE::Error> {
		let serialized_bytes = match self {
			Self::Midnight(tx) => crate::ledger_9::serialize(tx),
			Self::System(tx) => crate::ledger_9::serialize(tx),
		}
		.map_err(serde::ser::Error::custom)?;

		serde::Serialize::serialize(&serialized_bytes, serializer)
	}
}

impl<'a, S: SignatureKind<D>, P: ProofKind<D>, D: DB> serde::Deserialize<'a>
	for SerdeTransaction<S, P, D>
where
	Transaction<S, P, PureGeneratorPedersen, D>: Tagged,
{
	fn deserialize<DE: serde::Deserializer<'a>>(deserializer: DE) -> Result<Self, DE::Error> {
		let bytes = <Vec<u8> as serde::Deserialize>::deserialize(deserializer)?;
		if !bytes.starts_with(serialize::GLOBAL_TAG.as_bytes()) {
			return Err(serde::de::Error::custom("missing global tag"));
		}

		macro_rules! try_deserialize_as {
			($ty:ident, $ctor:ident) => {
				if bytes[serialize::GLOBAL_TAG.as_bytes().len()..]
					.starts_with($ty::tag().as_bytes())
				{
					return Ok(Self::$ctor(
						deserialize(bytes.as_slice()).map_err(serde::de::Error::custom)?,
					));
				}
			};
		}

		try_deserialize_as!(Transaction, Midnight);
		try_deserialize_as!(SystemTransaction, System);

		Err(serde::de::Error::custom("unrecognized tag"))
	}
}

#[cfg(test)]
mod tests {
	use super::{ContractAddress, HashOutput, MaintenanceUpdateBuilder, MaintenanceUpdateError};
	use crate::{WalletSeed, WalletSeedError, WalletSeedParseError};
	use std::collections::HashMap;

	#[test]
	fn should_decode_wallet_seeds_in_different_formats() {
		let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon diesel";
		let mnemonic_seed: WalletSeed = mnemonic.parse().unwrap();
		let hex = "a51c86de32d0791f7cffc3bdff1abd9bb54987f0ed5effc30c936dddbb9afd9d530c8db445e4f2d3ea42a321b260e022aadf05987c9a67ec7b6b6ca1d0593ec9";
		let hex_seed: WalletSeed = hex.parse().unwrap();
		assert_eq!(mnemonic_seed, hex_seed);
	}

	#[test]
	fn try_from_lazy_hex() {
		let lazy_hex = "0002..1101";
		let lazy_seed: WalletSeed = lazy_hex.parse().unwrap();
		let hex = "0002000000000000000000000000000000000000000000000000000000001101";
		let hex_seed: WalletSeed = hex.parse().unwrap();
		assert_eq!(lazy_seed, hex_seed);
	}

	#[test]
	fn lazy_hex_invalid() {
		let lazy_hex = "000..01";
		assert!(matches!(
			lazy_hex.parse::<WalletSeed>(),
			Err(WalletSeedParseError::FailedToParseAny(_, WalletSeedError::InvalidHex(_), _))
		));
	}

	#[test]
	fn debug_output_does_not_contain_seed_bytes() {
		let seed = WalletSeed::Medium([0xAB; 32]);
		let debug_str = format!("{:?}", seed);
		assert!(debug_str.contains("REDACTED"), "Debug output should contain redaction marker");
		assert!(!debug_str.contains("ab"), "Debug output must not contain hex-encoded seed bytes");
		assert!(debug_str.contains("Medium"), "Debug output should identify the variant");
	}

	#[test]
	fn debug_output_redacts_all_variants() {
		let short = format!("{:?}", WalletSeed::Short([0xFF; 16]));
		let medium = format!("{:?}", WalletSeed::Medium([0xFF; 32]));
		let long = format!("{:?}", WalletSeed::Long([0xFF; 64]));
		assert!(short.contains("Short(REDACTED)"));
		assert!(medium.contains("Medium(REDACTED)"));
		assert!(long.contains("Long(REDACTED)"));
		for s in [&short, &medium, &long] {
			assert!(!s.contains("255"), "Debug must not leak byte values");
		}
	}

	#[test]
	fn lazy_hex_rejects_oversized_input_before_allocation() {
		let long_hex = "aa".repeat(70);
		let oversized = format!("{}..{}", long_hex, "bb".repeat(10));
		let result = WalletSeed::try_from_lazy_hex(&oversized);
		assert!(
			matches!(result, Err(WalletSeedError::LazyHexLengthTooLong(_))),
			"oversized input should be rejected"
		);
	}

	#[test]
	fn lazy_hex_accepts_boundary_128_hex_chars() {
		let head = "00".repeat(30);
		let tail = "01".repeat(2);
		let input = format!("{}..{}", head, tail);
		assert!(WalletSeed::try_from_lazy_hex(&input).is_ok());
	}

	#[test]
	fn hex_str_accepts_optional_0x_prefix() {
		let bare = "a51c86de32d0791f7cffc3bdff1abd9bb54987f0ed5effc30c936dddbb9afd9d";
		let prefixed = format!("0x{bare}");
		assert_eq!(
			WalletSeed::try_from_hex_str(bare).unwrap(),
			WalletSeed::try_from_hex_str(&prefixed).unwrap(),
			"a 0x prefix must decode to the same seed"
		);
		assert_eq!(
			prefixed.parse::<WalletSeed>().unwrap(),
			WalletSeed::try_from_hex_str(bare).unwrap()
		);
	}

	#[test]
	fn lazy_hex_accepts_optional_0x_prefix() {
		assert_eq!(
			WalletSeed::try_from_lazy_hex("0x0002..1101").unwrap(),
			WalletSeed::try_from_lazy_hex("0002..1101").unwrap()
		);
	}

	#[test]
	fn hex_str_rejects_wrong_length_before_decoding() {
		// 40 hex chars is 20 bytes: not a valid seed size, and every char is valid hex,
		// so only a length pre-check can reject it.
		let input = "ab".repeat(20);
		assert!(
			matches!(WalletSeed::try_from_hex_str(&input), Err(WalletSeedError::InvalidLength(20))),
			"a 20-byte hex string must be rejected on length"
		);
	}

	#[test]
	fn hex_str_rejects_oversized_input() {
		let input = "ab".repeat(200);
		assert!(matches!(
			WalletSeed::try_from_hex_str(&input),
			Err(WalletSeedError::InvalidLength(200))
		));
	}

	#[test]
	fn hex_str_reports_odd_length_as_a_hex_error() {
		assert!(matches!(
			WalletSeed::try_from_hex_str("abc"),
			Err(WalletSeedError::InvalidHex(hex::FromHexError::OddLength))
		));
	}

	#[test]
	fn hex_str_round_trips_every_seed_size() {
		for (bytes, expected) in [
			(16, WalletSeed::Short([0xAB; 16])),
			(32, WalletSeed::Medium([0xAB; 32])),
			(64, WalletSeed::Long([0xAB; 64])),
		] {
			let hex_str = "ab".repeat(bytes);
			assert_eq!(WalletSeed::try_from_hex_str(&hex_str).unwrap(), expected);
		}
	}

	#[test]
	fn lazy_hex_rejects_more_than_one_ellipsis() {
		assert!(matches!(
			WalletSeed::try_from_lazy_hex("00..11..22"),
			Err(WalletSeedError::LazyHexTwoPartsOnly)
		));
	}

	#[test]
	fn lazy_hex_places_head_and_tail_at_the_seed_edges() {
		let seed = WalletSeed::try_from_lazy_hex("0102..0304").unwrap();
		let bytes = seed.as_bytes();
		assert_eq!(bytes.len(), 32);
		assert_eq!(&bytes[..2], &[0x01, 0x02]);
		assert_eq!(&bytes[30..], &[0x03, 0x04]);
		assert!(bytes[2..30].iter().all(|b| *b == 0), "the gap must be zero-filled");
	}

	#[test]
	fn add_addresses_rejects_length_mismatch() {
		let mut builder = MaintenanceUpdateBuilder::new(0, 0, 0);
		let addrs = vec![
			ContractAddress(HashOutput([1u8; 32])),
			ContractAddress(HashOutput([2u8; 32])),
			ContractAddress(HashOutput([3u8; 32])),
		];
		let counters = vec![10u32, 20u32];
		assert_eq!(
			builder.add_addresses(&addrs, &counters),
			Err(MaintenanceUpdateError::LengthMismatch { addresses: 3, counters: 2 }),
			"a short counter slice must be reported, not silently truncated"
		);
		assert!(builder.addresses_map.is_empty(), "a rejected call must not partially apply");
		assert!(builder.addresses_vec.is_empty());
	}

	#[test]
	fn add_addresses_applies_matched_slices() {
		let mut builder = MaintenanceUpdateBuilder::new(0, 0, 0);
		let addrs =
			vec![ContractAddress(HashOutput([1u8; 32])), ContractAddress(HashOutput([2u8; 32]))];
		let counters = vec![10u32, 20u32];
		assert_eq!(builder.add_addresses(&addrs, &counters), Ok(()));
		assert_eq!(builder.addresses_map.get(&addrs[1]), Some(&20));
		assert_eq!(builder.addresses_vec, addrs);
	}

	#[test]
	fn add_addresses_empty_inputs() {
		let mut builder = MaintenanceUpdateBuilder::new(0, 0, 0);
		assert_eq!(builder.add_addresses(&[], &[]), Ok(()));
		assert!(builder.addresses_map.is_empty());
		assert!(builder.addresses_vec.is_empty());
	}

	#[test]
	fn wallet_seed_works_as_hashmap_key() {
		let seed1 = WalletSeed::Medium([1u8; 32]);
		let seed2 = WalletSeed::Medium([2u8; 32]);
		let mut map = HashMap::new();
		map.insert(seed1.clone(), "wallet1");
		map.insert(seed2.clone(), "wallet2");
		assert_eq!(map.get(&seed1), Some(&"wallet1"));
		assert_eq!(map.get(&seed2), Some(&"wallet2"));
		assert_eq!(map.len(), 2);
	}

	#[test]
	fn default_block_context_has_non_zero_parent_hash() {
		let ctx = super::default_block_context();
		let default_hash: super::HashOutput = Default::default();
		assert_ne!(
			ctx.parent_block_hash, default_hash,
			"parent_block_hash should not be all zeros"
		);
	}

	#[test]
	fn default_block_context_produces_unique_parent_hashes() {
		let ctx1 = super::default_block_context();
		let ctx2 = super::default_block_context();
		assert_ne!(
			ctx1.parent_block_hash, ctx2.parent_block_hash,
			"successive calls should produce different parent hashes"
		);
	}
}
