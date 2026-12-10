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

use crate::ledger_10::BlockContext;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use std::str::FromStr;
use strum::{AsRefStr, EnumString};

/// Hex for human-readable formats (JSON), raw bytes for binary (postcard).
mod hex_or_bytes {
	use serde::{Deserializer, Serializer};

	pub fn serialize<S: Serializer>(bytes: &Vec<u8>, s: S) -> Result<S::Ok, S::Error> {
		if s.is_human_readable() {
			hex::serde::serialize(bytes, s)
		} else {
			serde_bytes::serialize(bytes, s)
		}
	}

	pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
		if d.is_human_readable() { hex::serde::deserialize(d) } else { serde_bytes::deserialize(d) }
	}
}

/// Same as `hex_or_bytes` but for fixed-size `[u8; 32]`.
mod hex_or_bytes_32 {
	use serde::{Deserializer, Serializer, de::Error};

	pub fn serialize<S: Serializer>(bytes: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
		if s.is_human_readable() {
			hex::serde::serialize(bytes, s)
		} else {
			serde_bytes::serialize(bytes.as_slice(), s)
		}
	}

	pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
		if d.is_human_readable() {
			hex::serde::deserialize(d)
		} else {
			let bytes: &[u8] = serde_bytes::deserialize(d)?;
			bytes.try_into().map_err(|_| D::Error::custom("expected 32 bytes"))
		}
	}
}

/// Which ledger version a block was produced under.
///
/// The discriminants are wire format: they are what lands in the `raw_block_data_v4`
/// block cache (redb and PostgreSQL both postcard-encode `RawBlockData` into it).
/// Never renumber or reuse one - 0 stays burnt on the removed Ledger7 so a cache
/// written before its removal decodes as itself, or fails, rather than silently
/// shifting every block up a ledger version.
///
/// serde's derive numbers variants by declaration order and ignores the `= N` below,
/// hence the hand-written impls. Both directions of both mappings are derived from the
/// declaration (`num_enum` for the u8, `strum` for the name), so no hand-written table
/// can drift from it.
#[derive(
	Debug,
	Default,
	Clone,
	Copy,
	PartialEq,
	Eq,
	IntoPrimitive,
	TryFromPrimitive,
	AsRefStr,
	EnumString,
)]
#[repr(u8)]
pub enum LedgerVersion {
	Ledger8 = 1,
	Ledger9 = 2,
	#[default]
	Ledger10 = 3,
}

/// Discriminant burnt on the retired Ledger7, kept only so it can be rejected by name.
const RETIRED_LEDGER_7: u8 = 0;

impl Serialize for LedgerVersion {
	fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
		if s.is_human_readable() {
			s.serialize_str(self.as_ref())
		} else {
			s.serialize_u8((*self).into())
		}
	}
}

impl<'de> Deserialize<'de> for LedgerVersion {
	fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
		let retired = |found: &str| {
			D::Error::custom(format!(
				"ledger version {found} is no longer supported: this block cache was written by a \
				 toolkit that still had Ledger7; ledger 7 history is not replayable - delete the \
				 cache (or drop the `raw_block_data_v4` rows) and re-fetch"
			))
		};

		if d.is_human_readable() {
			let s = String::deserialize(d)?;
			if s == "Ledger7" {
				return Err(retired("Ledger7"));
			}
			Self::from_str(&s).map_err(|_| {
				D::Error::custom(format!(
					"unknown ledger version {s:?}, expected `Ledger8`, `Ledger9` or `Ledger10`"
				))
			})
		} else {
			let n = u8::deserialize(d)?;
			Self::try_from(n).map_err(|_| {
				if n == RETIRED_LEDGER_7 {
					retired("0 (Ledger7)")
				} else {
					D::Error::custom(format!(
						"unknown ledger version discriminant {n}, expected 1 (Ledger8), 2 \
						 (Ledger9) or 3 (Ledger10)"
					))
				}
			})
		}
	}
}

/// A transaction stored as raw bytes, before version-specific deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RawTransaction {
	/// Raw bytes from `send_mn_transaction` extrinsic
	Midnight(#[serde(with = "hex_or_bytes")] Vec<u8>),
	/// Raw bytes from system transaction events / extrinsics
	System(#[serde(with = "hex_or_bytes")] Vec<u8>),
}

impl RawTransaction {
	pub fn as_bytes(&self) -> &[u8] {
		match self {
			RawTransaction::Midnight(tx) => tx,
			RawTransaction::System(tx) => tx,
		}
	}
}

/// Version-agnostic block data that stores transactions as raw serialized bytes.
///
/// Deserialization into version-specific ledger types happens lazily in
/// `apply_block_8` / `apply_block_9` / `apply_block_10`, which use the correct types for
/// the respective ledger version.
///
/// The `spec_version` field stores the raw runtime spec version number.
/// Use `LedgerVersion::from_spec_version()` to convert at point of use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawBlockData {
	pub hash: [u8; 32],
	pub parent_hash: [u8; 32],
	pub number: u64,
	pub ledger_version: LedgerVersion,
	pub transactions: Vec<RawTransaction>,
	/// Block timestamp in seconds
	pub tblock_secs: u64,
	/// Timestamp error margin (always 30)
	pub tblock_err: u32,
	/// Parent block hash (from block header)
	/// TODO: Remove this?! Duplicate of parent_hash
	pub parent_block_hash: [u8; 32],
	/// Previous block's timestamp in seconds (fixed up after fetch)
	pub last_block_time_secs: u64,
	/// Spec version of the runtime that was on-chain at this height. Zero for blocks built
	/// locally rather than fetched from a chain.
	pub spec_version: u32,
	/// `Midnight.StateKey` at the end of this block, used to verify the replay.
	pub state_root: Option<Vec<u8>>,
	/// Genesis state bytes (only present for block 0)
	pub state: Option<Vec<u8>>,
}

impl LedgerVersion {
	/// Convert a raw spec version to a `LedgerVersion`.
	///
	/// Versions 0.22.0..=1.x.y use Ledger8, 2.x.y uses Ledger9, 3.0.0+ uses Ledger10. Versions
	/// below 0.22.0 (pre-ledger-8) are no longer supported.
	pub fn from_spec_version(spec_version: u32) -> Option<Self> {
		match spec_version {
			#[allow(clippy::zero_prefixed_literal)]
			000_022_000..=001_999_999 => Some(LedgerVersion::Ledger8),
			#[allow(clippy::zero_prefixed_literal)]
			002_000_000..=002_999_999 => Some(LedgerVersion::Ledger9),
			#[allow(clippy::zero_prefixed_literal)]
			003_000_000.. => Some(LedgerVersion::Ledger10),
			_ => None,
		}
	}
}

impl RawBlockData {
	/// Construct a new block with a timestamp
	pub fn new_from_timestamp(
		timestamp_s: u64,
		ledger_version: LedgerVersion,
		transactions: Vec<RawTransaction>,
	) -> RawBlockData {
		RawBlockData {
			hash: [0u8; 32],
			parent_hash: [0u8; 32],
			number: 0,
			ledger_version,
			transactions,
			tblock_secs: timestamp_s,
			tblock_err: 30,
			parent_block_hash: [0u8; 32],
			last_block_time_secs: 0,
			spec_version: 0,
			state_root: None,
			state: None,
		}
	}

	/// Get the ledger version for this block.
	pub fn ledger_version(&self) -> LedgerVersion {
		self.ledger_version
	}
}

/// A single serialized transaction ready for sending or file output.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SerializedTx {
	/// Serialized `Transaction` — the payload for `send_mn_transaction`.
	pub tx: RawTransaction,
	/// Serialized `BlockContext`
	pub context: BlockContext,
	/// Transaction hash for logging.
	#[serde(with = "hex_or_bytes_32")]
	pub tx_hash: [u8; 32],
}

impl SerializedTx {
	pub fn tx_byte_len(&self) -> usize {
		match &self.tx {
			RawTransaction::Midnight(tx) => tx.len(),
			RawTransaction::System(tx) => tx.len(),
		}
	}
}

/// Output of a builder — serialized transactions ready for sending.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SerializedTxBatches {
	pub batches: Vec<Vec<SerializedTx>>,
}

impl SerializedTxBatches {
	pub fn get_context(batch: &[SerializedTx]) -> Result<BlockContext, String> {
		let mut context: Option<BlockContext> = None;
		for tx in batch {
			if let Some(ref context) = context {
				if context.tblock != tx.context.tblock {
					return Err(format!(
						"Internal error: Txs in the same batch have mismatched context: {context:?} != {:?}",
						tx.context
					));
				}
			} else {
				context = Some(tx.context.clone());
			}
		}

		context.ok_or("batch is empty, block context not found".to_string())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Postcard encoding of `LedgerVersion` IS the on-disk cache format
	/// (`raw_block_data_v4`, redb and PostgreSQL alike). These bytes are frozen: a
	/// renumbering silently reinterprets every cached block as a different ledger.
	#[test]
	fn postcard_discriminants_are_pinned() {
		assert_eq!(postcard::to_allocvec(&LedgerVersion::Ledger8).unwrap(), [1]);
		assert_eq!(postcard::to_allocvec(&LedgerVersion::Ledger9).unwrap(), [2]);
		assert_eq!(postcard::to_allocvec(&LedgerVersion::Ledger10).unwrap(), [3]);

		assert_eq!(postcard::from_bytes::<LedgerVersion>(&[1]).unwrap(), LedgerVersion::Ledger8);
		assert_eq!(postcard::from_bytes::<LedgerVersion>(&[2]).unwrap(), LedgerVersion::Ledger9);
		assert_eq!(postcard::from_bytes::<LedgerVersion>(&[3]).unwrap(), LedgerVersion::Ledger10);
	}

	/// Discriminant 0 is burnt on the retired Ledger7. A cache written before its
	/// removal must fail loudly rather than decode as Ledger8.
	#[test]
	fn postcard_rejects_retired_ledger_7() {
		assert!(postcard::from_bytes::<LedgerVersion>(&[RETIRED_LEDGER_7]).is_err());
	}

	#[test]
	fn postcard_rejects_unknown_discriminant() {
		assert!(postcard::from_bytes::<LedgerVersion>(&[4]).is_err());
	}

	/// Human-readable formats keep the variant names the derive used, so existing
	/// `show-block --json` output and any hand-written fixtures still parse.
	#[test]
	fn json_uses_variant_names() {
		assert_eq!(serde_json::to_string(&LedgerVersion::Ledger8).unwrap(), "\"Ledger8\"");
		assert_eq!(serde_json::to_string(&LedgerVersion::Ledger9).unwrap(), "\"Ledger9\"");
		assert_eq!(serde_json::to_string(&LedgerVersion::Ledger10).unwrap(), "\"Ledger10\"");

		assert_eq!(
			serde_json::from_str::<LedgerVersion>("\"Ledger8\"").unwrap(),
			LedgerVersion::Ledger8
		);
		assert!(serde_json::from_str::<LedgerVersion>("\"Ledger7\"").is_err());
	}

	#[test]
	#[allow(clippy::zero_prefixed_literal)]
	fn spec_version_boundaries() {
		use LedgerVersion::*;
		assert_eq!(LedgerVersion::from_spec_version(000_021_999), None);
		assert_eq!(LedgerVersion::from_spec_version(000_022_000), Some(Ledger8));
		assert_eq!(LedgerVersion::from_spec_version(001_999_999), Some(Ledger8));
		assert_eq!(LedgerVersion::from_spec_version(002_000_000), Some(Ledger9));
		assert_eq!(LedgerVersion::from_spec_version(002_999_999), Some(Ledger9));
		assert_eq!(LedgerVersion::from_spec_version(003_000_000), Some(Ledger10));
	}
}
