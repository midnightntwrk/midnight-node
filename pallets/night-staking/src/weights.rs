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

//! Weights for `pallet_night_staking`
//!
//! THIS FILE IS A PLACEHOLDER. Run benchmarks to generate production weights.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]

use frame_support::{traits::Get, weights::Weight};
use core::marker::PhantomData;

/// Weight functions needed for `pallet_night_staking`.
pub trait WeightInfo {
	fn apply_lock_events(n: u32) -> Weight;
	fn prune_spent(n: u32) -> Weight;
}

/// Weights for `pallet_night_staking` using the Substrate node and recommended hardware.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// Per event: the spent entry (1R + 1W), its spent index (1W), the created entry
	/// (1R + 1W). Placeholder until benchmarks are run.
	fn apply_lock_events(n: u32) -> Weight {
		// Fixed cost: InherentExecutedThisBlock, NextCardanoPosition, ReadThroughEpoch.
		Weight::from_parts(10_000_000, 1500)
			.saturating_add(Weight::from_parts(5_000_000, 300).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(3_u64))
			.saturating_add(T::DbWeight::get().reads(2_u64.saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(3_u64))
			.saturating_add(T::DbWeight::get().writes(3_u64.saturating_mul(n.into())))
	}

	/// Per pruned lock: the index entry and the lock entry.
	fn prune_spent(n: u32) -> Weight {
		Weight::from_parts(2_000_000, 300)
			.saturating_mul(n.into())
			.saturating_add(T::DbWeight::get().reads(1_u64.saturating_add(n.into())))
			.saturating_add(T::DbWeight::get().writes(2_u64.saturating_mul(n.into())))
	}
}

// For backwards compatibility and tests.
impl WeightInfo for () {
	fn apply_lock_events(_n: u32) -> Weight {
		Weight::zero()
	}
	fn prune_spent(_n: u32) -> Weight {
		Weight::zero()
	}
}
