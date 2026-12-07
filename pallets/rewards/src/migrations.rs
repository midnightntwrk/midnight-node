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

//! Storage migrations of the rewards pallet.

use crate::RewardParametersV1;
use crate::pallet::{Config, LatestParametersVersion, Pallet};
use frame_support::{pallet_prelude::*, traits::OnRuntimeUpgrade};

#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;

/// Writes version 1 of the reward parameters, from [`Config::InitialParameters`], active from
/// the slot of the upgrade, on a chain that has no version yet.
///
/// Keyed on the storage itself, as the system parameters pallet's `InitializeCnightWeight`
/// is: once a version exists, by genesis or by an earlier run, every run is a no-op.
pub struct InitializeRewardParameters<T>(core::marker::PhantomData<T>);

impl<T: Config> OnRuntimeUpgrade for InitializeRewardParameters<T> {
	fn on_runtime_upgrade() -> Weight {
		if LatestParametersVersion::<T>::exists() {
			return T::DbWeight::get().reads(1);
		}
		let parameters = RewardParametersV1 {
			version: 1,
			activation_slot: T::CurrentSlot::get(),
			..T::InitialParameters::get()
		};
		if let Err(invalid) = parameters.validate() {
			log::error!(
				target: "rewards",
				"The initial reward parameters are invalid ({invalid:?}); none are written, so \
				 no block draws a reward.",
			);
			return T::DbWeight::get().reads(2);
		}
		Pallet::<T>::store_parameters(parameters);
		// The version, the latest version and the event.
		T::DbWeight::get().reads_writes(2, 3)
	}

	#[cfg(feature = "try-runtime")]
	fn post_upgrade(_state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		let parameters =
			Pallet::<T>::active_parameters().ok_or("reward parameters must be active")?;
		ensure!(parameters.validate().is_ok(), "reward parameters must be valid");
		Ok(())
	}
}
