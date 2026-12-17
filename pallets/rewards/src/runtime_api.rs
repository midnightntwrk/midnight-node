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

//! Runtime API: block rewards, their split and their settlement.

use crate::{HaltRecord, PoolSplit, RewardParametersV1};
use alloc::vec::Vec;
use parity_scale_codec::{Decode, Encode};
use scale_info::TypeInfo;
use sidechain_domain::{MainchainKeyHash, McEpochNumber};

/// The reward Reserve and settlement, at a block.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, TypeInfo)]
pub struct RewardsState {
	/// `B_o`: the reward Reserve not drawn yet, in STAR.
	pub reserve_outstanding: u128,
	/// `D`: every draw so far, in STAR.
	pub cumulative_base_draw: u128,
	/// STAR paid to the treasury by settlement.
	pub treasury_paid: u128,
	/// The Cardano epoch whose rewards are being added up.
	pub open_epoch: Option<McEpochNumber>,
	/// Closed epochs not settled yet, oldest first: the first is being settled.
	pub closed_epochs: Vec<McEpochNumber>,
}

/// One Cardano epoch's rewards.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, TypeInfo)]
pub struct EpochRewards {
	/// The treasury's total.
	pub treasury: u128,
	/// Each pool's producer total and, once split, its split, ascending by pool.
	pub pools: Vec<(MainchainKeyHash, u128, Option<PoolSplit>)>,
}

sp_api::decl_runtime_apis! {
	/// Block rewards, their split and their settlement.
	pub trait RewardsApi {
		/// The reward Reserve and settlement.
		fn rewards_state() -> RewardsState;
		/// Cardano epoch `epoch`'s rewards.
		fn epoch_rewards(epoch: McEpochNumber) -> EpochRewards;
		/// STAR credited to each reward address by settlement.
		fn credited_rewards() -> Vec<([u8; 32], u128)>;
		/// Every version of the reward parameters, oldest first.
		fn reward_parameters() -> Vec<RewardParametersV1>;
		/// The version that applies at the block's slot: the newest whose `activation_slot`
		/// is not after it.
		fn active_reward_parameters() -> Option<RewardParametersV1>;
		/// The halt in force, if settlement is halted.
		fn halt() -> Option<HaltRecord>;
	}
}
