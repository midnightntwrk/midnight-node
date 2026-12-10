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

//! BABE session handler that weights each authority by its committee seat count.
//!
//! The committee lists a candidate once per seat, and pallet-babe gives every entry weight 1.
//! A candidate's entries share one key, so they produce one VRF output per slot. BABE checks that
//! output against the threshold of whichever entry the author claims, so a key's primary-slot
//! chance is set by its heaviest entry: `theta = max entry weight / total weight`.
//!
//! The first entry of a key with `s` seats gets weight `s * PRIMARY_WEIGHT_SCALE` and its other
//! entries weight 1, since BABE rejects weight 0. With `N` seats and `K` distinct keys,
//! `theta = s * M / (M * N + N - K)`, which is within about 2.4e-10 (relative) of the seat share
//! `s / N` for up to 300 seats. The duplicates stay because secondary slots pick an entry by index
//! and ignore weights, so they keep following seats.
//!
//! GRANDPA and BEEFY build their own sets from the session validators and are unaffected.

use alloc::{
	collections::{BTreeMap, BTreeSet},
	vec::Vec,
};
use core::marker::PhantomData;
use frame_support::{WeakBoundedVec, traits::OneSessionHandler};
use sp_consensus_babe::{AuthorityId, BabeAuthorityWeight};

/// Replacement for `pallet_babe::Pallet<T>` in the runtime's session keys.
pub struct SeatWeightedBabe<T>(PhantomData<T>);

/// Weight multiplier `M` for a key's first entry. The total weight, at most `M * N + N` for `N`
/// seats, fits a `u64` for any realistic committee.
pub const PRIMARY_WEIGHT_SCALE: BabeAuthorityWeight = u32::MAX as BabeAuthorityWeight;

/// Weights `keys`, preserving order and duplicates: a key's first entry gets its seat count times
/// [`PRIMARY_WEIGHT_SCALE`], every later entry of it gets 1.
/// [A, A, B, C, A] becomes [(A, 3*5), (A, 1), (B, 1*5), (C, 1*5), (A, 1)].
pub fn seat_weighted(keys: Vec<AuthorityId>) -> Vec<(AuthorityId, BabeAuthorityWeight)> {
	let mut seats = BTreeMap::<AuthorityId, BabeAuthorityWeight>::new();
	for key in &keys {
		*seats.entry(key.clone()).or_default() += 1;
	}
	let mut weighted = BTreeSet::new();
	keys.into_iter()
		.map(|key| {
			let weight = if weighted.insert(key.clone()) {
				seats[&key].saturating_mul(PRIMARY_WEIGHT_SCALE)
			} else {
				1
			};
			(key, weight)
		})
		.collect()
}

impl<T: pallet_babe::Config> sp_runtime::BoundToRuntimeAppPublic for SeatWeightedBabe<T> {
	type Public = AuthorityId;
}

impl<T> OneSessionHandler<T::AccountId> for SeatWeightedBabe<T>
where
	T: pallet_babe::Config + pallet_session::Config,
{
	type Key = AuthorityId;

	fn on_genesis_session<'a, I: 'a>(validators: I)
	where
		I: Iterator<Item = (&'a T::AccountId, AuthorityId)>,
	{
		// Mirrors pallet-babe's private `initialize_genesis_authorities`.
		let authorities = seat_weighted(validators.map(|(_, k)| k).collect());
		if authorities.is_empty() {
			return;
		}
		assert!(
			pallet_babe::Authorities::<T>::get().is_empty(),
			"Authorities are already initialized!"
		);
		let bounded = WeakBoundedVec::<_, T::MaxAuthorities>::try_from(authorities)
			.expect("Initial number of authorities should be lower than T::MaxAuthorities");
		pallet_babe::Authorities::<T>::put(&bounded);
		pallet_babe::NextAuthorities::<T>::put(&bounded);
	}

	fn on_new_session<'a, I: 'a>(_changed: bool, validators: I, queued_validators: I)
	where
		I: Iterator<Item = (&'a T::AccountId, AuthorityId)>,
	{
		let authorities = WeakBoundedVec::<_, T::MaxAuthorities>::force_from(
			seat_weighted(validators.map(|(_, k)| k).collect()),
			Some("Warning: The session has more validators than expected."),
		);
		let next_authorities = WeakBoundedVec::<_, T::MaxAuthorities>::force_from(
			seat_weighted(queued_validators.map(|(_, k)| k).collect()),
			Some("Warning: The session has more queued validators than expected."),
		);
		let session_index = pallet_session::Pallet::<T>::current_index();
		pallet_babe::Pallet::<T>::enact_epoch_change(
			authorities,
			next_authorities,
			Some(session_index),
		)
	}

	fn on_disabled(i: u32) {
		<pallet_babe::Pallet<T> as OneSessionHandler<T::AccountId>>::on_disabled(i)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::mock::{Test, new_test_ext};
	use sp_core::{crypto::AccountId32, sr25519};

	fn key(seed: u8) -> AuthorityId {
		sr25519::Public::from_raw([seed; 32]).into()
	}

	const M: BabeAuthorityWeight = PRIMARY_WEIGHT_SCALE;

	#[test]
	fn first_entry_carries_the_seats_and_order_is_kept() {
		let (c1, c2) = (key(1), key(2));
		let keys = vec![c1.clone(), c2.clone(), c1.clone(), c1.clone(), c2.clone()];
		assert_eq!(
			seat_weighted(keys),
			vec![(c1.clone(), 3 * M), (c2.clone(), 2 * M), (c1.clone(), 1), (c1, 1), (c2, 1)]
		);
	}

	#[test]
	fn single_seat_keys_get_the_scale() {
		assert_eq!(seat_weighted(vec![key(1), key(2)]), vec![(key(1), M), (key(2), M)]);
	}

	/// A key's primary-slot theta as BABE computes it: the claimant may name any of the key's
	/// entries, so its heaviest entry over the total weight.
	fn effective_theta(authorities: &[(AuthorityId, BabeAuthorityWeight)], k: &AuthorityId) -> f64 {
		let total: BabeAuthorityWeight = authorities.iter().map(|(_, w)| w).sum();
		let heaviest = authorities.iter().filter(|(a, _)| a == k).map(|(_, w)| *w).max().unwrap();
		heaviest as f64 / total as f64
	}

	/// Each case is (seats per key); the effective theta must match the seat share `s / N`.
	///
	/// | seats                        | N   | K   | key   | ideal s/N   | effective theta   | rel. error |
	/// |------------------------------|-----|-----|-------|-------------|-------------------|------------|
	/// | [3, 2]                       | 5   | 2   | s=3   | 0.6         | 0.599999999916181 | 1.4e-10    |
	/// |                              |     |     | s=2   | 0.4         | 0.399999999944121 | 1.4e-10    |
	/// | [3, 1, 1]                    | 5   | 3   | s=3   | 0.6         | 0.599999999944121 | 9.3e-11    |
	/// |                              |     |     | s=1   | 0.2         | 0.199999999981374 | 9.3e-11    |
	/// | [7, 3]                       | 10  | 2   | s=7   | 0.7         | 0.699999999869615 | 1.9e-10    |
	/// |                              |     |     | s=3   | 0.3         | 0.299999999944121 | 1.9e-10    |
	/// | [300]                        | 300 | 1   | s=300 | 1.0         | 0.999999999767946 | 2.3e-10    |
	/// | [150, 1 × 150]               | 300 | 151 | s=150 | 0.5         | 0.499999999942180 | 1.2e-10    |
	/// |                              |     |     | s=1   | 0.003333333 | 0.003333333332948 | 1.2e-10    |
	///
	/// The error is `(N - K) / (M * N + N - K)`, largest when one key holds every seat. Before this
	/// scheme (every entry weighted `s`) the [3, 1, 1] case gave thetas 3/11 and 1/11, summing to
	/// 5/11 instead of 1.
	#[test]
	fn effective_theta_matches_seat_share() {
		let cases: [&[u32]; 5] =
			[&[3, 2], &[3, 1, 1], &[7, 3], &[300], &[&[150], &[1; 150][..]].concat()];
		for seats in cases {
			let n: u32 = seats.iter().sum();
			let key_of = |i: usize| key(u8::try_from(i + 1).unwrap());
			let keys: Vec<_> = seats
				.iter()
				.enumerate()
				.flat_map(|(i, s)| core::iter::repeat_n(key_of(i), *s as usize))
				.collect();
			let authorities = seat_weighted(keys);
			for (i, s) in seats.iter().enumerate() {
				let ideal = *s as f64 / n as f64;
				let effective = effective_theta(&authorities, &key_of(i));
				assert!(
					((ideal - effective) / ideal).abs() < 3e-10,
					"seats {seats:?}, key {i}: ideal {ideal}, effective {effective}"
				);
			}
		}
	}

	#[test]
	fn new_session_stores_seat_weighted_babe_sets() {
		new_test_ext().execute_with(|| {
			// `enact_epoch_change` requires BABE's per-block initialisation to have run.
			pallet_babe::Initialized::<Test>::put(None::<sp_consensus_babe::digests::PreDigest>);
			let account = AccountId32::new([0; 32]);
			let (c1, c2) = (key(1), key(2));
			let current: Vec<_> =
				[&c1, &c1, &c2].into_iter().map(|k| (&account, k.clone())).collect();
			let queued: Vec<_> = core::iter::repeat_n(&c1, 7)
				.chain(core::iter::repeat_n(&c2, 3))
				.map(|k| (&account, k.clone()))
				.collect();

			SeatWeightedBabe::<Test>::on_new_session(true, current.into_iter(), queued.into_iter());

			assert_eq!(
				pallet_babe::Authorities::<Test>::get().into_inner(),
				vec![(c1.clone(), 2 * M), (c1.clone(), 1), (c2.clone(), M)]
			);
			let next = pallet_babe::NextAuthorities::<Test>::get().into_inner();
			let expected: Vec<_> = core::iter::once((c1.clone(), 7 * M))
				.chain(core::iter::repeat_n((c1, 1), 6))
				.chain(core::iter::once((c2.clone(), 3 * M)))
				.chain(core::iter::repeat_n((c2, 1), 2))
				.collect();
			assert_eq!(next, expected);
		});
	}
}
