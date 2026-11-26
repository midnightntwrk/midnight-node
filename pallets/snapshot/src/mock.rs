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

//! Test runtime.

use crate as pallet_snapshot;
use crate::SnapshotCandidates;
use frame_support::{construct_runtime, derive_impl, parameter_types};
use sidechain_domain::{MainchainKeyHash, McEpochNumber};
use sp_runtime::BuildStorage;
use std::cell::RefCell;

construct_runtime! {
	pub enum Test {
		System: frame_system,
		Snapshot: pallet_snapshot,
	}
}

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = frame_system::mocking::MockBlock<Test>;
}

parameter_types! {
	pub const MaxPoolsPerSnapshot: u32 = 3;
	pub const MaxOwnersPerPool: u32 = 2;
	pub const MaxStakeRowsPerBlock: u32 = 3;
}

thread_local! {
	/// The epoch registrations are complete through, and the candidates of every snapshot.
	static REGISTRATIONS: RefCell<(Option<u32>, Vec<MainchainKeyHash>)> =
		const { RefCell::new((None, Vec::new())) };
}

/// Registrations complete through snapshot `through`, each with `pools` as candidates.
pub fn set_registrations(through: Option<u32>, pools: &[u8]) {
	REGISTRATIONS.with(|r| {
		*r.borrow_mut() = (through, pools.iter().map(|p| MainchainKeyHash([*p; 28])).collect())
	});
}

pub struct MockCandidates;
impl SnapshotCandidates for MockCandidates {
	fn candidates(snapshot: McEpochNumber) -> Option<Vec<MainchainKeyHash>> {
		REGISTRATIONS.with(|r| {
			let (through, pools) = &*r.borrow();
			through.is_some_and(|t| snapshot.0 <= t).then(|| pools.clone())
		})
	}

	fn latest_complete() -> Option<McEpochNumber> {
		REGISTRATIONS.with(|r| r.borrow().0.map(McEpochNumber))
	}
}

impl pallet_snapshot::Config for Test {
	type Candidates = MockCandidates;
	type MaxPoolsPerSnapshot = MaxPoolsPerSnapshot;
	type MaxOwnersPerPool = MaxOwnersPerPool;
	type MaxStakeRowsPerBlock = MaxStakeRowsPerBlock;
	type WeightInfo = ();
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	set_registrations(None, &[]);
	let storage = RuntimeGenesisConfig::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(storage);
	ext.execute_with(|| System::set_block_number(1));
	ext
}
