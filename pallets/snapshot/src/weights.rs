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

//! Weights for `pallet_snapshot`
//!
//! THIS FILE IS A PLACEHOLDER. Run benchmarks to generate production weights.

#![cfg_attr(rustfmt, rustfmt_skip)]
#![allow(unused_parens)]
#![allow(unused_imports)]
#![allow(missing_docs)]

use frame_support::{traits::Get, weights::Weight};
use core::marker::PhantomData;

/// Weight functions needed for `pallet_snapshot`.
pub trait WeightInfo {
	fn set_pool_stake(n: u32) -> Weight;
	fn set_stake_rows(n: u32, p: u32) -> Weight;
	fn lock_pass_page(s: u32, a: u32, k: u32) -> Weight;
}

/// Weights for `pallet_snapshot` using the Substrate node and recommended hardware.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// One write per pool, and the candidates read to check them.
	fn set_pool_stake(n: u32) -> Weight {
		Weight::from_parts(10_000_000, 1500)
			.saturating_add(Weight::from_parts(3_000_000, 400).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(3_u64))
			.saturating_add(T::DbWeight::get().reads(1_u64.saturating_mul(n.into())))
			.saturating_add(T::DbWeight::get().writes(3_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64.saturating_mul(n.into())))
	}

	/// `n` rows over `p` pools. Measured with `benchmark pallet` (50 steps, 20 repeats,
	/// compiled Wasm) on a development workstation, not reference hardware. Hand-fitted:
	/// the benchmark caps `p` at `n`, which confounds the generated model. Execution is
	/// 2.6 µs per row and 10.3 µs per pool; storage is 8 + 3p reads and 5 + 4p writes,
	/// a row's header read being cached after its pool's first.
	fn set_stake_rows(n: u32, p: u32) -> Weight {
		Weight::from_parts(30_000_000, 420)
			.saturating_add(Weight::from_parts(2_600_000, 0).saturating_mul(n.into()))
			.saturating_add(Weight::from_parts(10_300_000, 110).saturating_mul(p.into()))
			.saturating_add(T::DbWeight::get().reads(8_u64))
			.saturating_add(T::DbWeight::get().reads(3_u64.saturating_mul(p.into())))
			.saturating_add(T::DbWeight::get().writes(5_u64))
			.saturating_add(T::DbWeight::get().writes(4_u64.saturating_mul(p.into())))
	}

	/// One lock pass page: `s` staking and `a` address locks counted, `k` entries visited
	/// but not counted. Measured with `benchmark pallet` (50 steps, 20 repeats, compiled
	/// Wasm) on a development workstation, not reference hardware, one benchmark per kind
	/// of entry: 4.6 µs, a read and a write per staking lock; 9.8 µs, three reads and three
	/// writes per address lock, its copy and its two address maps; 2.2 µs and a read per
	/// entry skipped.
	fn lock_pass_page(s: u32, a: u32, k: u32) -> Weight {
		Weight::from_parts(35_000_000, 260)
			.saturating_add(Weight::from_parts(4_600_000, 119).saturating_mul(s.into()))
			.saturating_add(Weight::from_parts(9_800_000, 119).saturating_mul(a.into()))
			.saturating_add(Weight::from_parts(2_200_000, 119).saturating_mul(k.into()))
			.saturating_add(T::DbWeight::get().reads(11_u64))
			.saturating_add(T::DbWeight::get().reads((s + 3 * a + k).into()))
			.saturating_add(T::DbWeight::get().writes(7_u64))
			.saturating_add(T::DbWeight::get().writes((s + 3 * a).into()))
	}
}

// For backwards compatibility and tests.
impl WeightInfo for () {
	fn set_pool_stake(_n: u32) -> Weight {
		Weight::zero()
	}
	fn set_stake_rows(_n: u32, _p: u32) -> Weight {
		Weight::zero()
	}
	fn lock_pass_page(_s: u32, _a: u32, _k: u32) -> Weight {
		Weight::zero()
	}
}
