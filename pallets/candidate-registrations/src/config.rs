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

//! Chain-spec shape for the pallet's genesis.

use alloc::string::String;
use midnight_primitives_candidate_registrations::CardanoTxPosition;
use serde::{Deserialize, Serialize};

/// Where on Cardano registrations live, and where observation starts.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CandidateRegistrationsGenesis {
	/// Bech32 enterprise script address of the candidates validator. Empty
	/// leaves observation off.
	///
	/// By design the validator and the Registration Token minting policy are
	/// one script, so this address also determines the policy id: the script
	/// hash in its payment credential.
	pub validator_address: String,

	/// First Cardano transaction to observe.
	pub next_cardano_position: CardanoTxPosition,
}
