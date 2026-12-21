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

//! The halt of settlement: the native NIGHT block rewards MIP's Halt and reconciliation.

use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sidechain_domain::McTxHash;

/// Why settlement halted.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum HaltReason {
	/// A Reserve release without the Reserve state before and after it.
	ReleaseWithoutState,
	/// A Reserve release while the Reserve state says releases are paused.
	ReleaseWhilePaused,
	/// A Reserve release that does not continue the last one Midnight mirrored: its state
	/// before is not that release's state after, or, for the first, its cumulative release is
	/// not Midnight's `L`. A release repeated, missed, out of order, or of a Cardano history
	/// rolled back after it was stable.
	ReleaseNotContinuous,
	/// A Reserve release whose amount is not what its states before and after say it released.
	ReleaseAmountMismatch,
	/// A Reserve release whose amount or next interval is not what the Reserve's release
	/// schedule gives for the state before it.
	ReleaseNotScheduled,
	/// A Reserve release after one left unmirrored, which it cannot continue until the
	/// reconciliation mirrors or drops that one.
	ReleaseAfterUnmirrored,
	/// A spend of the Reserve that is neither a release nor a transition that leaves its NIGHT
	/// and its release state as they were: NIGHT left the Reserve another way, or its state
	/// changed without a release (Reserve MIP, Release destination and classification).
	UnexpectedReserveSpend,
}

/// A halt in force.
#[derive(
	Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct HaltRecord {
	/// The first condition found.
	pub reason: HaltReason,
	/// The Cardano transaction it was found in, if any.
	pub cardano_tx: Option<McTxHash>,
	/// The Midnight block that halted.
	pub block: u64,
}

/// Halts settlement. What detects a halt condition outside this pallet calls it.
pub trait SettlementHalt {
	/// Halts settlement for `reason`, or, when it is halted already, records `reason` too.
	fn halt(reason: HaltReason, cardano_tx: Option<McTxHash>);
}

/// Conditions that keep settlement halted until the reconciliation clears them, whoever
/// holds them: a halt is not resumed while one remains.
pub trait OutstandingFaults {
	/// The first outstanding condition, if any.
	fn outstanding() -> Option<HaltReason>;
}

impl OutstandingFaults for () {
	fn outstanding() -> Option<HaltReason> {
		None
	}
}
