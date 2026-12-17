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

use frame_support::{construct_runtime, derive_impl, traits::ConstU32};
use frame_system::EnsureRoot;
use midnight_node_ledger::types::Hash;
use midnight_primitives::MidnightSystemTransactionBridgeExecutor;
use sp_io::TestExternalities;
use sp_runtime::{AccountId32, BuildStorage};

pub type Block = frame_system::mocking::MockBlock<Test>;
pub type AccountId = AccountId32;
pub type MaxTxLength = ConstU32<1024>;

pub const TEST_MINIMAL_TRANSFER_CSTARS: u128 = 99;

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod mock_pallet {
	use super::*;
	use crate::MinBridgeAmountProvider;
	use frame_support::pallet_prelude::*;
	use midnight_node_ledger::latest::api::LedgerApiError;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config {}

	#[pallet::storage]
	#[pallet::unbounded]
	pub type Transfers<T: Config> = StorageValue<_, Vec<BoundedVec<u8, MaxTxLength>>, ValueQuery>;

	#[pallet::storage]
	pub type TransfersCount<T: Config> = StorageValue<_, u8, ValueQuery>;

	/// When set, the executor rejects every system transaction, simulating a ledger that
	/// can't apply it (e.g. because the block is already full).
	#[pallet::storage]
	pub type ExecutorFails<T: Config> = StorageValue<_, bool, ValueQuery>;

	impl<T> MidnightSystemTransactionBridgeExecutor for Pallet<T> {
		fn execute_system_transaction(tx: Vec<u8>) -> Result<Hash, DispatchError> {
			if ExecutorFails::<Test>::get() {
				return Err(DispatchError::Other("ledger rejected the system transaction"));
			}
			let bounded_vec: BoundedVec<u8, MaxTxLength> = tx
				.clone()
				.try_into()
				.map_err(|_| DispatchError::Other("system transaction too long"))?;
			Transfers::<Test>::append(bounded_vec);
			let count = TransfersCount::<Test>::get();
			TransfersCount::<Test>::put(count + 1);
			Ok([count; 32])
		}

		fn is_block_limit_exceeded(_err: &DispatchError) -> bool {
			// This mock records rather than applies, so it never fails at all.
			false
		}
	}

	impl<T> MinBridgeAmountProvider for Pallet<T> {
		// Returns value in STARS, pallet denominates it to cNIGHT
		fn get_c_to_m_bridge_min_amount() -> Result<u128, LedgerApiError> {
			Ok(TEST_MINIMAL_TRANSFER_CSTARS)
		}
	}
}

construct_runtime! {
	pub enum Test {
		System: frame_system,
		C2MBridge: crate::pallet,
		Mock: crate::mock::mock_pallet
	}
}

impl mock_pallet::Config for Test {}

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = Block;
}

impl crate::Config for Test {
	type GovernanceOrigin = EnsureRoot<AccountId>;
	type MidnightSystemTransactionExecutor = Mock;
	type MinBridgeAmountProvider = Mock;
	type WeightInfo = ();
	#[cfg(feature = "decentralization")]
	type SettlementHalt = MockHalt;
}

#[cfg(feature = "decentralization")]
std::thread_local! {
	/// Every halt the bridge reported, in order.
	pub static HALTS: core::cell::RefCell<Vec<(pallet_rewards::HaltReason, Option<sidechain_domain::McTxHash>)>> =
		const { core::cell::RefCell::new(Vec::new()) };
}

/// Records the halts the bridge reports.
#[cfg(feature = "decentralization")]
pub struct MockHalt;

#[cfg(feature = "decentralization")]
impl pallet_rewards::SettlementHalt for MockHalt {
	fn halt(reason: pallet_rewards::HaltReason, cardano_tx: Option<sidechain_domain::McTxHash>) {
		HALTS.with(|h| h.borrow_mut().push((reason, cardano_tx)));
	}
}

/// The halts reported so far.
#[cfg(feature = "decentralization")]
pub fn halts() -> Vec<(pallet_rewards::HaltReason, Option<sidechain_domain::McTxHash>)> {
	HALTS.with(|h| h.borrow().clone())
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	#[cfg(feature = "decentralization")]
	HALTS.with(|h| h.borrow_mut().clear());
	let mut t: TestExternalities =
		frame_system::GenesisConfig::<Test>::default().build_storage().unwrap().into();
	// Frame system drops events from block 0
	t.execute_with(|| {
		frame_system::Pallet::<Test>::set_block_number(1);
		// A fifth of the curve left each six hours, so the test amounts stay small.
		#[cfg(feature = "decentralization")]
		crate::ReserveReleaseSchedule::<Test>::put(crate::ReleaseSchedule {
			release_factor_n: 1,
			release_factor_d: 5,
			release_interval_ms: 21_600_000,
		});
	});
	t
}
