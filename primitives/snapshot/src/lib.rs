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

//! # NIGHT stake snapshot primitives
//!
//! Types shared by the node and the runtime for building the stake snapshot of a Cardano
//! epoch, as the NIGHT Staking on Cardano MIP specifies it:
//! <https://github.com/midnightntwrk/midnight-improvement-proposals/blob/774a0503298c2c89be1a1accdf061f50d090abe7/mips/mip-xxxx-night-staking-on-cardano.md>.
//! Rule numbers refer to that revision.
//!
//! Snapshot `S` enters the runtime in phases, each an inherent that every node checks
//! against its own db-sync. Phase 1, this crate so far, carries one [`PoolStakeHeader`]
//! per registered candidate of the snapshot: the pool's ADA stake and delegator count in
//! the stake distribution Ariadne reads for `S`, and the pool's Cardano certificate at the
//! snapshot point. It is sent once the registration point is final, which decides the
//! candidates. Phase 2, the delegators' rows, is checked against these headers.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode};
use scale_info::TypeInfo;
use sidechain_domain::{MainchainKeyHash, McEpochNumber};
use sp_api::decl_runtime_apis;

/// Inherent carrying a snapshot's pool stake headers (Phase 1).
pub const INHERENT_IDENTIFIER: sp_inherents::InherentIdentifier = *b"mnsnaph1";

/// How many Cardano epochs before snapshot `S` lies the epoch whose stake distribution
/// Ariadne reads for it: the `epoch_stake` of `S - 2` (`DATA_MC_EPOCH_OFFSET`, MIP rule 16).
pub const STAKE_EPOCH_OFFSET: u32 = 2;

/// Default bound on the candidates of one snapshot: above Cardano's pool count, so it
/// never binds in practice. Phase 1 carries them all in one inherent.
pub const DEFAULT_MAX_POOLS_PER_SNAPSHOT: u32 = 4_000;

/// Default bound on a certificate's owners. The ledger sets none; this one is far above
/// what pools declare.
pub const DEFAULT_MAX_OWNERS_PER_POOL: u32 = 64;

/// A registered candidate of a snapshot, as Cardano states it (MIP rules 18, 19 and 23).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct PoolStakeHeader {
	/// The pool's id: blake2b-224 of its cold key.
	pub pool_id: MainchainKeyHash,
	/// `ada(O)`: the pool's stake in lovelace in the stake distribution Ariadne reads for
	/// the snapshot, 0 when it has no entry there.
	pub ada: u64,
	/// How many stake credentials that distribution delegates to the pool: how many rows
	/// Phase 2 carries for it.
	pub delegator_count: u32,
	/// Whether Cardano no longer held the pool as registered at the snapshot point: a
	/// retirement certificate announced by then took effect by the start of `S - 3`.
	pub retired: bool,
	/// The margin of the pool's certificate at the snapshot point, as a reduced fraction,
	/// numerator then denominator.
	pub margin: (u64, u64),
	/// The owners of that certificate, stake key hashes, ascending.
	pub owners: Vec<[u8; 28]>,
}

/// Everything Phase 1 hands to the runtime for one snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct PoolStakeHeaders {
	/// The snapshot: the Cardano epoch whose committees and rewards it serves.
	pub snapshot: McEpochNumber,
	/// One header per registered candidate, ascending by `pool_id`.
	pub pools: Vec<PoolStakeHeader>,
}

/// What can go wrong between the node's observation and the runtime's view of it.
#[derive(Encode, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "std", derive(Decode, DecodeWithMemTracking, thiserror::Error))]
pub enum InherentError {
	/// The block carries no Phase 1 inherent although the observation produced one.
	#[cfg_attr(feature = "std", error("Snapshot pool stake inherent data is missing"))]
	Missing,
	/// The inherent data could not be decoded.
	#[cfg_attr(feature = "std", error("Snapshot pool stake inherent data failed to decode"))]
	DecodeFailed,
	/// The proposer's inherent does not match what this node observed.
	#[cfg_attr(
		feature = "std",
		error("Snapshot pool stake inherent does not match the local observation")
	)]
	Mismatch,
	/// The block carries a Phase 1 inherent although the observation produced none.
	#[cfg_attr(feature = "std", error("Unexpected snapshot pool stake inherent"))]
	Unexpected,
}

impl sp_inherents::IsFatalError for InherentError {
	fn is_fatal_error(&self) -> bool {
		true
	}
}

decl_runtime_apis! {
	/// What the node needs from the runtime to build a snapshot's inherents, and what
	/// committee selection and rewards read back.
	pub trait SnapshotApi {
		/// The snapshot whose pool stake headers the runtime takes next, with its
		/// registered candidates ascending, or `None` while there is none to take: the
		/// next snapshot's registration point is not final yet.
		fn next_pool_stake() -> Option<(McEpochNumber, Vec<MainchainKeyHash>)>;

		/// How many pools Phase 1 may carry, and how many owners each.
		fn pool_stake_bounds() -> (u32, u32);

		/// The pool stake headers of `snapshot`, ascending by pool, or `None` while the
		/// runtime does not have them.
		fn pool_stake(snapshot: McEpochNumber) -> Option<Vec<PoolStakeHeader>>;
	}
}
