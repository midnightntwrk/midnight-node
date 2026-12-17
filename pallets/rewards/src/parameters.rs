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

//! The reward parameters: the native NIGHT block rewards MIP's `RewardParametersV1`
//! (Tokenomics parameters).

use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// One version of the reward parameters. Fields in the MIP's order; `version` leads, so it is
/// the encoding's version tag.
#[derive(
	Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct RewardParametersV1 {
	/// 1 for the first version, then one more for each.
	pub version: u32,
	/// The first slot the version applies to.
	pub activation_slot: u64,
	/// `pi`: the initial annual inflation of the circulating supply.
	pub initial_expansion_n: u128,
	pub initial_expansion_d: u128,
	/// `B`: the Reserve's share of the total supply when the token distribution ends.
	pub reserve_allocation_n: u128,
	pub reserve_allocation_d: u128,
	/// `T`: the Treasury's share of the total supply at the same point.
	pub treasury_allocation_n: u128,
	pub treasury_allocation_d: u128,
	/// `gamma`: expected blocks per year.
	pub expected_blocks_per_year: u64,
	/// `R = R_a / gamma`: the fraction of the outstanding reward Reserve an eligible block
	/// draws, exactly reduced.
	pub distribution_rate_n: u128,
	pub distribution_rate_d: u128,
	/// The producer's share of a draw before utilization.
	pub fixed_subsidy_n: u128,
	pub fixed_subsidy_d: u128,
	/// Identifies the form of the epoch reward split; fixed by the MIP's version.
	pub recipient_split_policy: [u8; 32],
	pub recipient_policy_hash: [u8; 32],
	/// Most settlement entries a block processes.
	pub max_updates_per_block: u32,
	/// The governing published source: for version 1, the approved edition of the tokenomics
	/// whitepaper.
	pub publication_hash: [u8; 32],
	/// The approved governance action; zero for the version a runtime upgrade wrote.
	pub governance_action_hash: [u8; 32],
}

/// Why a parameter version is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidParameters {
	/// A denominator, `expected_blocks_per_year` or `B` is 0.
	Zero,
	/// `B + T` is above one.
	AllocationAboveOne,
	/// `distribution_rate` is not the exactly reduced `pi × (1 − B − T) / B / gamma`.
	DistributionRateNotDerived,
	/// Bounds the arithmetic cannot check.
	Overflow,
}

impl RewardParametersV1 {
	/// `R` as the MIP derives it from `pi`, `B`, `T` and `gamma`, exactly reduced.
	pub fn derived_distribution_rate(&self) -> Result<(u128, u128), InvalidParameters> {
		let (p_n, p_d) = (self.initial_expansion_n, self.initial_expansion_d);
		let (b_n, b_d) = (self.reserve_allocation_n, self.reserve_allocation_d);
		let (t_n, t_d) = (self.treasury_allocation_n, self.treasury_allocation_d);
		let gamma = u128::from(self.expected_blocks_per_year);
		if p_d == 0 || b_n == 0 || b_d == 0 || t_d == 0 || gamma == 0 {
			return Err(InvalidParameters::Zero);
		}
		let mul = |a: u128, b: u128| a.checked_mul(b).ok_or(InvalidParameters::Overflow);
		// 1 − B − T over b_d × t_d.
		let whole = mul(b_d, t_d)?;
		let allocated =
			mul(b_n, t_d)?.checked_add(mul(t_n, b_d)?).ok_or(InvalidParameters::Overflow)?;
		let circulating =
			whole.checked_sub(allocated).ok_or(InvalidParameters::AllocationAboveOne)?;
		// R_a = pi × (1 − B − T) / B = p_n × circulating / (p_d × t_d × b_n), and R = R_a / gamma.
		let numerator = mul(p_n, circulating)?;
		let denominator = mul(mul(mul(p_d, t_d)?, b_n)?, gamma)?;
		Ok(reduce(numerator, denominator))
	}

	/// Checks the MIP's rules for one version on its own: non-zero denominators,
	/// `expected_blocks_per_year` and `B`, `B + T` at most one, and the distribution rate the
	/// exactly reduced derivation.
	pub fn validate(&self) -> Result<(), InvalidParameters> {
		if self.distribution_rate_d == 0 || self.fixed_subsidy_d == 0 {
			return Err(InvalidParameters::Zero);
		}
		if self.derived_distribution_rate()? != (self.distribution_rate_n, self.distribution_rate_d)
		{
			return Err(InvalidParameters::DistributionRateNotDerived);
		}
		Ok(())
	}

	/// Whether `other` has the same monetary parameters, `pi`, `B`, `T` and the subsidy ratio,
	/// each compared as a rational. No governance action changes them (MIP, Tokenomics
	/// parameters).
	pub fn same_monetary_parameters(&self, other: &Self) -> bool {
		let same = |a: (u128, u128), b: (u128, u128)| reduce(a.0, a.1) == reduce(b.0, b.1);
		same(
			(self.initial_expansion_n, self.initial_expansion_d),
			(other.initial_expansion_n, other.initial_expansion_d),
		) && same(
			(self.reserve_allocation_n, self.reserve_allocation_d),
			(other.reserve_allocation_n, other.reserve_allocation_d),
		) && same(
			(self.treasury_allocation_n, self.treasury_allocation_d),
			(other.treasury_allocation_n, other.treasury_allocation_d),
		) && same(
			(self.fixed_subsidy_n, self.fixed_subsidy_d),
			(other.fixed_subsidy_n, other.fixed_subsidy_d),
		)
	}

	/// `R`, numerator then denominator.
	pub fn distribution_rate(&self) -> (u128, u128) {
		(self.distribution_rate_n, self.distribution_rate_d)
	}

	/// The fixed subsidy ratio, numerator then denominator.
	pub fn fixed_subsidy(&self) -> (u128, u128) {
		(self.fixed_subsidy_n, self.fixed_subsidy_d)
	}
}

/// `n / d` in lowest terms; `(0, 1)` for zero.
fn reduce(n: u128, d: u128) -> (u128, u128) {
	if n == 0 {
		return (0, 1);
	}
	let g = gcd(n, d);
	(n / g, d / g)
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
	while b != 0 {
		(a, b) = (b, a % b);
	}
	a
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The MIP's recommended values.
	fn recommended() -> RewardParametersV1 {
		RewardParametersV1 {
			version: 1,
			activation_slot: 0,
			initial_expansion_n: 3,
			initial_expansion_d: 100,
			reserve_allocation_n: 1,
			reserve_allocation_d: 4,
			treasury_allocation_n: 1,
			treasury_allocation_d: 20,
			expected_blocks_per_year: 5_256_000,
			distribution_rate_n: 7,
			distribution_rate_d: 438_000_000,
			fixed_subsidy_n: 95,
			fixed_subsidy_d: 100,
			recipient_split_policy: [0; 32],
			recipient_policy_hash: [0; 32],
			max_updates_per_block: 500,
			publication_hash: [0; 32],
			governance_action_hash: [0; 32],
		}
	}

	#[test]
	fn the_recommended_values_derive_the_mips_rate() {
		assert_eq!(recommended().derived_distribution_rate(), Ok((7, 438_000_000)));
		assert_eq!(recommended().validate(), Ok(()));
	}

	#[test]
	fn the_rate_must_be_derived_and_exactly_reduced() {
		let mut p = recommended();
		(p.distribution_rate_n, p.distribution_rate_d) = (14, 876_000_000);
		assert_eq!(p.validate(), Err(InvalidParameters::DistributionRateNotDerived));
		// Twelve-second blocks halve gamma, so R doubles.
		let mut p = recommended();
		p.expected_blocks_per_year = 2_628_000;
		assert_eq!(p.validate(), Err(InvalidParameters::DistributionRateNotDerived));
		(p.distribution_rate_n, p.distribution_rate_d) = (7, 219_000_000);
		assert_eq!(p.validate(), Ok(()));
	}

	#[test]
	fn zeros_and_an_allocation_above_one_are_refused() {
		let mut p = recommended();
		p.reserve_allocation_n = 0;
		assert_eq!(p.validate(), Err(InvalidParameters::Zero));
		let mut p = recommended();
		p.fixed_subsidy_d = 0;
		assert_eq!(p.validate(), Err(InvalidParameters::Zero));
		let mut p = recommended();
		p.expected_blocks_per_year = 0;
		assert_eq!(p.validate(), Err(InvalidParameters::Zero));
		let mut p = recommended();
		(p.treasury_allocation_n, p.treasury_allocation_d) = (4, 5);
		assert_eq!(p.validate(), Err(InvalidParameters::AllocationAboveOne));
	}

	#[test]
	fn monetary_parameters_compare_as_rationals() {
		let mut p = recommended();
		(p.fixed_subsidy_n, p.fixed_subsidy_d) = (190, 200);
		p.expected_blocks_per_year = 2_628_000;
		p.max_updates_per_block = 1;
		assert!(recommended().same_monetary_parameters(&p));
		p.initial_expansion_n = 4;
		assert!(!recommended().same_monetary_parameters(&p));
	}
}
