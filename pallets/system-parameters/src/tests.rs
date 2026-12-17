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

//! Tests for system-parameters pallet

use crate::{
	Error, Event,
	mock::*,
	pallet::{DEFAULT_TERMS_AND_CONDITIONS_HASH_BYTES, DEFAULT_TERMS_AND_CONDITIONS_URL},
};
use frame_support::{assert_noop, assert_ok};
use sidechain_domain::DParameter;
use sp_core::H256;

const DEFAULT_TERMS_AND_CONDITIONS_HASH: H256 = H256(DEFAULT_TERMS_AND_CONDITIONS_HASH_BYTES);

#[test]
fn update_terms_and_conditions_works_with_root() {
	new_test_ext().execute_with(|| {
		// Set block number to 1 so events are registered
		System::set_block_number(1);

		let hash = H256::from_low_u64_be(123);
		let url = b"https://example.com/terms".to_vec();

		assert_ok!(SystemParameters::update_terms_and_conditions(
			RuntimeOrigin::root(),
			hash,
			url.clone()
		));

		let stored = SystemParameters::terms_and_conditions().expect("Should have terms");
		assert_eq!(stored.hash, hash);
		assert_eq!(stored.url.to_vec(), url);

		// Check event
		System::assert_last_event(
			Event::<Test>::TermsAndConditionsUpdated { hash, url: url.try_into().unwrap() }.into(),
		);
	});
}

#[test]
fn update_terms_and_conditions_fails_with_non_root() {
	new_test_ext().execute_with(|| {
		let hash = H256::from_low_u64_be(123);
		let url = b"https://example.com/terms".to_vec();

		assert_noop!(
			SystemParameters::update_terms_and_conditions(RuntimeOrigin::signed(1), hash, url),
			sp_runtime::DispatchError::BadOrigin
		);
	});
}

#[test]
fn update_terms_and_conditions_fails_with_url_too_long() {
	new_test_ext().execute_with(|| {
		let hash = H256::from_low_u64_be(123);
		// Create a URL longer than MAX_URL_SIZE (256 bytes)
		let url = vec![b'a'; 300];

		assert_noop!(
			SystemParameters::update_terms_and_conditions(RuntimeOrigin::root(), hash, url),
			Error::<Test>::UrlTooLong
		);
	});
}

#[test]
fn update_d_parameter_works_with_root() {
	new_test_ext().execute_with(|| {
		// Set block number to 1 so events are registered
		System::set_block_number(1);

		let num_permissioned = 10u16;
		let num_registered = 5u16;

		assert_ok!(SystemParameters::update_d_parameter(
			RuntimeOrigin::root(),
			num_permissioned,
			num_registered
		));

		let stored = SystemParameters::get_d_parameter();
		assert_eq!(stored.num_permissioned_candidates, num_permissioned);
		assert_eq!(stored.num_registered_candidates, num_registered);

		// Check event
		System::assert_last_event(
			Event::<Test>::DParameterUpdated {
				num_permissioned_candidates: num_permissioned,
				num_registered_candidates: num_registered,
			}
			.into(),
		);
	});
}

#[test]
fn update_d_parameter_fails_with_non_root() {
	new_test_ext().execute_with(|| {
		assert_noop!(
			SystemParameters::update_d_parameter(RuntimeOrigin::signed(1), 10, 5),
			sp_runtime::DispatchError::BadOrigin
		);
	});
}

#[test]
fn genesis_config_initializes_terms_and_conditions() {
	let hash = H256::from_low_u64_be(456);
	let url = "https://example.com/genesis-terms".to_string();

	new_test_ext_with_genesis(Some(hash), Some(url.clone()), None).execute_with(|| {
		let stored = SystemParameters::terms_and_conditions().expect("Should have terms");
		assert_eq!(stored.hash, hash);
		assert_eq!(stored.url.to_vec(), url.as_bytes().to_vec());
	});
}

#[test]
fn update_d_parameter_rejects_zero_seats() {
	new_test_ext().execute_with(|| {
		assert_noop!(
			SystemParameters::update_d_parameter(RuntimeOrigin::root(), 0, 0),
			Error::<Test>::DParameterEmpty
		);
	});
}

#[test]
fn update_d_parameter_rejects_total_above_max_committee_size() {
	new_test_ext().execute_with(|| {
		// The u16 sum overflows here; validation must use the mathematical total.
		assert_noop!(
			SystemParameters::update_d_parameter(RuntimeOrigin::root(), 1, u16::MAX),
			Error::<Test>::DParameterTooLarge
		);
		assert_noop!(
			SystemParameters::update_d_parameter(RuntimeOrigin::root(), 250, 251),
			Error::<Test>::DParameterTooLarge
		);
	});
}

#[test]
fn update_d_parameter_accepts_total_equal_to_max_committee_size() {
	new_test_ext().execute_with(|| {
		assert_ok!(SystemParameters::update_d_parameter(RuntimeOrigin::root(), 250, 250));
		assert_ok!(SystemParameters::update_d_parameter(RuntimeOrigin::root(), 1, 0));
		assert_ok!(SystemParameters::update_d_parameter(RuntimeOrigin::root(), 0, 1));
	});
}

#[test]
#[should_panic(expected = "Genesis D-Parameter is invalid")]
fn genesis_panics_with_overflowing_d_parameter() {
	new_test_ext_with_genesis(
		Some(DEFAULT_TERMS_AND_CONDITIONS_HASH),
		Some(DEFAULT_TERMS_AND_CONDITIONS_URL.to_string()),
		Some(DParameter::new(1, u16::MAX)),
	);
}

#[test]
#[should_panic(expected = "Genesis D-Parameter is invalid")]
fn genesis_panics_with_zero_seat_d_parameter() {
	new_test_ext_with_genesis(
		Some(DEFAULT_TERMS_AND_CONDITIONS_HASH),
		Some(DEFAULT_TERMS_AND_CONDITIONS_URL.to_string()),
		Some(DParameter::new(0, 0)),
	);
}

#[test]
fn genesis_config_initializes_d_parameter() {
	let d_param = DParameter::new(15, 10);

	new_test_ext_with_genesis(
		Some(DEFAULT_TERMS_AND_CONDITIONS_HASH),
		Some(DEFAULT_TERMS_AND_CONDITIONS_URL.to_string()),
		Some(d_param.clone()),
	)
	.execute_with(|| {
		let stored = SystemParameters::get_d_parameter();
		assert_eq!(stored.num_permissioned_candidates, 15);
		assert_eq!(stored.num_registered_candidates, 10);
	});
}

#[test]
fn genesis_config_initializes_both_parameters() {
	let hash = H256::from_low_u64_be(789);
	let url = "https://example.com/both".to_string();
	let d_param = DParameter::new(20, 15);

	new_test_ext_with_genesis(Some(hash), Some(url.clone()), Some(d_param.clone())).execute_with(
		|| {
			let terms = SystemParameters::terms_and_conditions().expect("Should have terms");
			assert_eq!(terms.hash, hash);
			assert_eq!(terms.url.to_vec(), url.as_bytes().to_vec());

			let d = SystemParameters::get_d_parameter();
			assert_eq!(d.num_permissioned_candidates, 20);
			assert_eq!(d.num_registered_candidates, 15);
		},
	);
}

#[test]
fn d_parameter_has_default_values_without_genesis() {
	new_test_ext().execute_with(|| {
		let stored = SystemParameters::get_d_parameter();
		// Default DParameter should have 0 values
		assert_eq!(stored.num_permissioned_candidates, 0);
		assert_eq!(stored.num_registered_candidates, 0);
	});
}

#[test]
fn terms_and_conditions_is_none_without_genesis() {
	new_test_ext().execute_with(|| {
		assert!(SystemParameters::terms_and_conditions().is_none());
	});
}

#[test]
fn can_update_terms_multiple_times() {
	new_test_ext().execute_with(|| {
		let hash1 = H256::from_low_u64_be(1);
		let url1 = b"https://example.com/v1".to_vec();
		let hash2 = H256::from_low_u64_be(2);
		let url2 = b"https://example.com/v2".to_vec();

		assert_ok!(SystemParameters::update_terms_and_conditions(
			RuntimeOrigin::root(),
			hash1,
			url1
		));

		assert_ok!(SystemParameters::update_terms_and_conditions(
			RuntimeOrigin::root(),
			hash2,
			url2.clone()
		));

		let stored = SystemParameters::terms_and_conditions().expect("Should have terms");
		assert_eq!(stored.hash, hash2);
		assert_eq!(stored.url.to_vec(), url2);
	});
}

#[test]
fn can_update_d_parameter_multiple_times() {
	new_test_ext().execute_with(|| {
		assert_ok!(SystemParameters::update_d_parameter(RuntimeOrigin::root(), 5, 3));
		assert_ok!(SystemParameters::update_d_parameter(RuntimeOrigin::root(), 10, 8));

		let stored = SystemParameters::get_d_parameter();
		assert_eq!(stored.num_permissioned_candidates, 10);
		assert_eq!(stored.num_registered_candidates, 8);
	});
}

#[test]
fn get_terms_and_conditions_helper_works() {
	new_test_ext().execute_with(|| {
		let hash = H256::from_low_u64_be(999);
		let url = b"https://example.com/helper".to_vec();

		assert_ok!(SystemParameters::update_terms_and_conditions(
			RuntimeOrigin::root(),
			hash,
			url.clone()
		));

		let stored = SystemParameters::get_terms_and_conditions().expect("Should have terms");
		assert_eq!(stored.hash, hash);
		assert_eq!(stored.url.to_vec(), url);
	});
}

#[test]
fn get_d_parameter_helper_works() {
	new_test_ext().execute_with(|| {
		assert_ok!(SystemParameters::update_d_parameter(RuntimeOrigin::root(), 7, 4));

		let stored = SystemParameters::get_d_parameter();
		assert_eq!(stored.num_permissioned_candidates, 7);
		assert_eq!(stored.num_registered_candidates, 4);
	});
}

#[test]
#[should_panic(expected = "Genesis terms and conditions URL must be set")]
fn genesis_panics_with_hash_only() {
	let hash = H256::from_low_u64_be(123);
	// Providing hash without URL should panic during genesis build
	new_test_ext_with_genesis(Some(hash), None, None);
}

#[test]
#[should_panic(expected = "Genesis terms and conditions hash must be set")]
fn genesis_panics_with_url_only() {
	let url = "https://example.com/terms".to_string();
	// Providing URL without hash should panic during genesis build
	new_test_ext_with_genesis(None, Some(url), None);
}

#[test]
fn genesis_succeeds_with_terms_and_conditions_without_d_parameter() {
	let hash = H256::from_low_u64_be(123);
	let url = "https://example.com/terms".to_string();
	new_test_ext_with_genesis(Some(hash), Some(url.clone()), None).execute_with(|| {
		let stored = SystemParameters::terms_and_conditions().expect("Should have terms");
		assert_eq!(stored.hash, hash);
		assert_eq!(stored.url.to_vec(), url.as_bytes().to_vec());
	});
}

#[cfg(feature = "decentralization")]
mod cnight_weight {
	use super::*;
	use crate::{
		CnightWeightStorage, Error, Event, INITIAL_CNIGHT_WEIGHT,
		migrations::InitializeCnightWeight,
	};
	use frame_support::traits::OnRuntimeUpgrade;

	/// A chain built from this pallet's genesis.
	fn genesis_ext() -> sp_io::TestExternalities {
		new_test_ext_with_genesis(
			Some(DEFAULT_TERMS_AND_CONDITIONS_HASH),
			Some(DEFAULT_TERMS_AND_CONDITIONS_URL.into()),
			None,
		)
	}

	#[test]
	fn genesis_sets_the_initial_value() {
		genesis_ext().execute_with(|| {
			assert_eq!(SystemParameters::get_cnight_weight(), INITIAL_CNIGHT_WEIGHT);
		});
	}

	#[test]
	fn the_migration_sets_the_initial_value_once_and_says_so() {
		// A chain from before the feature: no cnight_weight.
		new_test_ext().execute_with(|| {
			System::set_block_number(1);
			assert!(!CnightWeightStorage::<Test>::exists());

			InitializeCnightWeight::<Test>::on_runtime_upgrade();
			assert_eq!(CnightWeightStorage::<Test>::get(), INITIAL_CNIGHT_WEIGHT);
			System::assert_last_event(
				Event::CnightWeightUpdated { numerator: 1, denominator: 1_000 }.into(),
			);

			// A value governance set later survives a second run, which does nothing.
			assert_ok!(SystemParameters::update_cnight_weight(RuntimeOrigin::root(), 3, 1_000));
			let events = System::events().len();
			InitializeCnightWeight::<Test>::on_runtime_upgrade();
			assert_eq!(CnightWeightStorage::<Test>::get(), (3, 1_000));
			assert_eq!(System::events().len(), events);
		});
	}

	#[test]
	fn the_migration_leaves_a_genesis_value_alone() {
		genesis_ext().execute_with(|| {
			System::set_block_number(1);
			InitializeCnightWeight::<Test>::on_runtime_upgrade();
			assert_eq!(CnightWeightStorage::<Test>::get(), INITIAL_CNIGHT_WEIGHT);
			assert!(System::events().is_empty());
		});
	}

	#[test]
	fn the_system_origin_sets_it() {
		genesis_ext().execute_with(|| {
			System::set_block_number(1);
			assert_ok!(SystemParameters::update_cnight_weight(RuntimeOrigin::root(), 3, 1_000));
			assert_eq!(CnightWeightStorage::<Test>::get(), (3, 1_000));
			System::assert_last_event(
				Event::CnightWeightUpdated { numerator: 3, denominator: 1_000 }.into(),
			);
		});
	}

	#[test]
	fn a_zero_numerator_is_allowed_and_a_zero_denominator_is_not() {
		genesis_ext().execute_with(|| {
			assert_ok!(SystemParameters::update_cnight_weight(RuntimeOrigin::root(), 0, 1));
			assert_noop!(
				SystemParameters::update_cnight_weight(RuntimeOrigin::root(), 1, 0),
				Error::<Test>::CnightWeightZeroDenominator
			);
			assert_eq!(SystemParameters::get_cnight_weight(), (0, 1));
		});
	}

	#[test]
	fn other_origins_cannot_set_it() {
		genesis_ext().execute_with(|| {
			assert_noop!(
				SystemParameters::update_cnight_weight(RuntimeOrigin::signed(1), 2, 1),
				sp_runtime::DispatchError::BadOrigin
			);
			assert_eq!(SystemParameters::get_cnight_weight(), INITIAL_CNIGHT_WEIGHT);
		});
	}
}

#[cfg(feature = "decentralization")]
mod ada_weight {
	use super::*;
	use crate::{
		AdaWeightStorage, Error, Event, INITIAL_ADA_WEIGHT, migrations::InitializeAdaWeight,
	};
	use frame_support::traits::OnRuntimeUpgrade;
	use sp_runtime::BuildStorage;

	/// A chain built from this pallet's genesis, with `ada_weight` as given there.
	fn genesis_ext(ada_weight: Option<(u64, u64)>) -> sp_io::TestExternalities {
		let mut t = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();
		crate::GenesisConfig::<Test> {
			terms_and_conditions: crate::TermsAndConditionsGenesisConfig {
				hash: Some(DEFAULT_TERMS_AND_CONDITIONS_HASH),
				url: Some(DEFAULT_TERMS_AND_CONDITIONS_URL.into()),
			},
			d_parameter: crate::DParameterGenesisConfig {
				num_permissioned_candidates: None,
				num_registered_candidates: None,
			},
			ada_weight,
			_marker: Default::default(),
		}
		.assimilate_storage(&mut t)
		.unwrap();
		t.into()
	}

	#[test]
	fn genesis_sets_the_initial_value_of_1_unless_given_another() {
		genesis_ext(None).execute_with(|| {
			assert_eq!(INITIAL_ADA_WEIGHT, (1, 1));
			assert_eq!(SystemParameters::get_ada_weight(), (1, 1));
		});
		genesis_ext(Some((1, 2))).execute_with(|| {
			assert_eq!(SystemParameters::get_ada_weight(), (1, 2));
		});
	}

	#[test]
	#[should_panic(expected = "ada_weight's denominator must not be 0")]
	fn genesis_refuses_a_zero_denominator() {
		genesis_ext(Some((1, 0)));
	}

	#[test]
	fn the_migration_sets_the_initial_value_once_and_says_so() {
		// A chain from before the feature: no ada_weight.
		new_test_ext().execute_with(|| {
			System::set_block_number(1);
			assert!(!AdaWeightStorage::<Test>::exists());

			InitializeAdaWeight::<Test>::on_runtime_upgrade();
			assert_eq!(AdaWeightStorage::<Test>::get(), INITIAL_ADA_WEIGHT);
			System::assert_last_event(
				Event::AdaWeightUpdated { numerator: 1, denominator: 1 }.into(),
			);

			// A value governance set later survives a second run, which does nothing.
			assert_ok!(SystemParameters::update_ada_weight(RuntimeOrigin::root(), 1, 2));
			let events = System::events().len();
			InitializeAdaWeight::<Test>::on_runtime_upgrade();
			assert_eq!(AdaWeightStorage::<Test>::get(), (1, 2));
			assert_eq!(System::events().len(), events);
		});
	}

	#[test]
	fn the_migration_leaves_a_genesis_value_alone() {
		genesis_ext(Some((3, 4))).execute_with(|| {
			System::set_block_number(1);
			InitializeAdaWeight::<Test>::on_runtime_upgrade();
			assert_eq!(AdaWeightStorage::<Test>::get(), (3, 4));
			assert!(System::events().is_empty());
		});
	}

	#[test]
	fn the_system_origin_sets_it_and_not_cnight_weight() {
		genesis_ext(None).execute_with(|| {
			System::set_block_number(1);
			let cnight_weight = SystemParameters::get_cnight_weight();
			assert_ok!(SystemParameters::update_ada_weight(RuntimeOrigin::root(), 0, 1));
			assert_eq!(SystemParameters::get_ada_weight(), (0, 1));
			assert_eq!(SystemParameters::get_cnight_weight(), cnight_weight);
			System::assert_last_event(
				Event::AdaWeightUpdated { numerator: 0, denominator: 1 }.into(),
			);
		});
	}

	#[test]
	fn a_zero_denominator_is_refused() {
		genesis_ext(None).execute_with(|| {
			assert_noop!(
				SystemParameters::update_ada_weight(RuntimeOrigin::root(), 1, 0),
				Error::<Test>::AdaWeightZeroDenominator
			);
			assert_eq!(SystemParameters::get_ada_weight(), INITIAL_ADA_WEIGHT);
		});
	}

	#[test]
	fn other_origins_cannot_set_it() {
		genesis_ext(None).execute_with(|| {
			assert_noop!(
				SystemParameters::update_ada_weight(RuntimeOrigin::signed(1), 2, 1),
				sp_runtime::DispatchError::BadOrigin
			);
			assert_eq!(SystemParameters::get_ada_weight(), INITIAL_ADA_WEIGHT);
		});
	}
}

#[cfg(feature = "decentralization")]
mod reward_weights {
	use super::*;
	use crate::{
		AdaRewardWeightStorage, CnightRewardWeightStorage, Error, Event, INITIAL_ADA_REWARD_WEIGHT,
		INITIAL_CNIGHT_REWARD_WEIGHT,
		migrations::{InitializeAdaRewardWeight, InitializeCnightRewardWeight},
	};
	use frame_support::traits::OnRuntimeUpgrade;

	fn genesis_ext() -> sp_io::TestExternalities {
		new_test_ext_with_genesis(
			Some(DEFAULT_TERMS_AND_CONDITIONS_HASH),
			Some(DEFAULT_TERMS_AND_CONDITIONS_URL.into()),
			None,
		)
	}

	#[test]
	fn genesis_sets_the_initial_values_those_of_the_stake_weights() {
		genesis_ext().execute_with(|| {
			assert_eq!(SystemParameters::get_ada_reward_weight(), INITIAL_ADA_REWARD_WEIGHT);
			assert_eq!(SystemParameters::get_cnight_reward_weight(), INITIAL_CNIGHT_REWARD_WEIGHT);
			assert_eq!(INITIAL_ADA_REWARD_WEIGHT, (1, 1));
			assert_eq!(INITIAL_CNIGHT_REWARD_WEIGHT, (1, 1_000));
		});
	}

	#[test]
	fn the_migrations_set_the_initial_values_once_and_say_so() {
		new_test_ext().execute_with(|| {
			System::set_block_number(1);
			assert!(!AdaRewardWeightStorage::<Test>::exists());
			assert!(!CnightRewardWeightStorage::<Test>::exists());

			InitializeAdaRewardWeight::<Test>::on_runtime_upgrade();
			System::assert_last_event(
				Event::AdaRewardWeightUpdated { numerator: 1, denominator: 1 }.into(),
			);
			InitializeCnightRewardWeight::<Test>::on_runtime_upgrade();
			System::assert_last_event(
				Event::CnightRewardWeightUpdated { numerator: 1, denominator: 1_000 }.into(),
			);

			assert_ok!(SystemParameters::update_ada_reward_weight(RuntimeOrigin::root(), 2, 1));
			assert_ok!(SystemParameters::update_cnight_reward_weight(RuntimeOrigin::root(), 3, 1));
			let events = System::events().len();
			InitializeAdaRewardWeight::<Test>::on_runtime_upgrade();
			InitializeCnightRewardWeight::<Test>::on_runtime_upgrade();
			assert_eq!(AdaRewardWeightStorage::<Test>::get(), (2, 1));
			assert_eq!(CnightRewardWeightStorage::<Test>::get(), (3, 1));
			assert_eq!(System::events().len(), events);
		});
	}

	#[test]
	fn the_system_origin_sets_each_and_leaves_the_stake_weights_alone() {
		genesis_ext().execute_with(|| {
			System::set_block_number(1);
			let stake_weights =
				(SystemParameters::get_ada_weight(), SystemParameters::get_cnight_weight());
			assert_ok!(SystemParameters::update_ada_reward_weight(RuntimeOrigin::root(), 0, 1));
			System::assert_last_event(
				Event::AdaRewardWeightUpdated { numerator: 0, denominator: 1 }.into(),
			);
			assert_ok!(SystemParameters::update_cnight_reward_weight(RuntimeOrigin::root(), 2, 1));
			System::assert_last_event(
				Event::CnightRewardWeightUpdated { numerator: 2, denominator: 1 }.into(),
			);
			assert_eq!(SystemParameters::get_ada_reward_weight(), (0, 1));
			assert_eq!(SystemParameters::get_cnight_reward_weight(), (2, 1));
			assert_eq!(
				(SystemParameters::get_ada_weight(), SystemParameters::get_cnight_weight()),
				stake_weights
			);
		});
	}

	#[test]
	fn a_zero_denominator_and_other_origins_are_refused() {
		genesis_ext().execute_with(|| {
			assert_noop!(
				SystemParameters::update_ada_reward_weight(RuntimeOrigin::root(), 1, 0),
				Error::<Test>::AdaRewardWeightZeroDenominator
			);
			assert_noop!(
				SystemParameters::update_cnight_reward_weight(RuntimeOrigin::root(), 1, 0),
				Error::<Test>::CnightRewardWeightZeroDenominator
			);
			assert_noop!(
				SystemParameters::update_ada_reward_weight(RuntimeOrigin::signed(1), 2, 1),
				sp_runtime::DispatchError::BadOrigin
			);
			assert_noop!(
				SystemParameters::update_cnight_reward_weight(RuntimeOrigin::signed(1), 2, 1),
				sp_runtime::DispatchError::BadOrigin
			);
		});
	}
}
