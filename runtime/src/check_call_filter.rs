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

use super::{
	Bridge, CNightObservation, FederatedAuthorityObservation, Runtime, RuntimeCall, RuntimeOrigin,
	SessionCommitteeManagement, Timestamp,
};
use frame_support::{
	pallet_prelude::TransactionSource,
	traits::{Contains, PalletInfoAccess},
};
use pallet_tx_pause::RuntimeCallNameOf;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode};
use scale_info::TypeInfo;
use sp_runtime::{
	impl_tx_ext_default,
	traits::{
		AsSystemOriginSigner, DispatchInfoOf, Implication, TransactionExtension, ValidateResult,
	},
	transaction_validity::{InvalidTransaction, TransactionValidityError, ValidTransaction},
};

/// Filter that whitelists Governance calls
pub struct GovernanceAuthorityCallFilter;
impl Contains<RuntimeCall> for GovernanceAuthorityCallFilter {
	fn contains(call: &RuntimeCall) -> bool {
		matches!(
			call,
			RuntimeCall::Council(_)
				| RuntimeCall::TechnicalCommittee(_)
				| RuntimeCall::FederatedAuthority(
					pallet_federated_authority::Call::motion_close { .. }
				)
				| RuntimeCall::System(frame_system::Call::apply_authorized_upgrade { .. })
		)
	}
}

/// The runtime's inherent calls, whitelisted in safe mode and exempt from `TxPause`.
///
/// `BaseCallFilter` (safe mode and `TxPause`) filters every non-Root origin, including the
/// None origin inherents dispatch with. A filtered Mandatory inherent means `BadMandatory`,
/// i.e. no valid blocks can be built, and a paused inherent could never be unpaused, since
/// `unpause` needs a block too. `Midnight::send_mn_transaction` (the unsigned
/// user-transaction entry point) is deliberately NOT listed: filtering user traffic is the
/// point of safe mode.
pub struct InherentCalls;
impl Contains<RuntimeCall> for InherentCalls {
	fn contains(call: &RuntimeCall) -> bool {
		matches!(
			call,
			RuntimeCall::Timestamp(pallet_timestamp::Call::set { .. })
				| RuntimeCall::SessionCommitteeManagement(
					pallet_session_validator_management::Call::set { .. }
				)
				| RuntimeCall::CNightObservation(
					pallet_cnight_observation::Call::process_tokens { .. }
				)
				| RuntimeCall::Bridge(pallet_partner_chains_bridge::Call::handle_transfers { .. })
				| RuntimeCall::FederatedAuthorityObservation(
					pallet_federated_authority_observation::Call::reset_members { .. }
				)
		)
	}
}

/// The same calls by name, for `TxPause::WhitelistedCalls`. Must match the `matches!` above.
impl Contains<RuntimeCallNameOf<Runtime>> for InherentCalls {
	fn contains((pallet, call): &RuntimeCallNameOf<Runtime>) -> bool {
		[
			(Timestamp::name(), "set"),
			(SessionCommitteeManagement::name(), "set"),
			(CNightObservation::name(), "process_tokens"),
			(Bridge::name(), "handle_transfers"),
			(FederatedAuthorityObservation::name(), "reset_members"),
		]
		.iter()
		.any(|(p, c)| p.as_bytes() == pallet.as_slice() && c.as_bytes() == call.as_slice())
	}
}

/// Calls the collectives dispatch internally (with their `Members` origin) when one of
/// their proposals passes, whitelisted in safe mode.
///
/// `pallet_collective` dispatches an approved proposal through the origin's call filter,
/// and its `Members` origin is not Root, so `BaseCallFilter` applies. Without these the
/// safe-mode recovery flow dead-ends: neither body could record a
/// `FederatedAuthority::motion_approve`, so no motion could ever be `motion_close`d to
/// dispatch a fix as Root. Both calls are origin-gated to the collective proportion
/// origins, so whitelisting them adds no exposure for signed or unsigned traffic.
pub struct FederatedMotionCalls;
impl Contains<RuntimeCall> for FederatedMotionCalls {
	fn contains(call: &RuntimeCall) -> bool {
		matches!(
			call,
			RuntimeCall::FederatedAuthority(
				pallet_federated_authority::Call::motion_approve { .. }
					| pallet_federated_authority::Call::motion_revoke { .. }
			)
		)
	}
}

/// Governance calls, plus the user-transaction entry point, which
/// `pallet_midnight::extensions::AuthorizeMidnightTx` validates later in the pipeline.
pub struct CallFilter;
impl Contains<RuntimeCall> for CallFilter {
	fn contains(call: &RuntimeCall) -> bool {
		GovernanceAuthorityCallFilter::contains(call)
			|| matches!(
				call,
				RuntimeCall::Midnight(pallet_midnight::Call::send_mn_transaction { .. })
			)
	}
}

/// Enforces `CallFilter`, and admits `send_mn_transaction` in one encoding only: unsigned,
/// immortal era, nonce 0. Its proofs cover nothing around it, so otherwise a relayer could
/// re-wrap it under another era, nonce or signer, and so another extrinsic hash.
///
/// Must precede `CheckEra` and `CheckNonce`: the implication only holds later extensions.
#[derive(Encode, Decode, Debug, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
pub struct CheckCallFilter;

impl TransactionExtension<RuntimeCall> for CheckCallFilter {
	const IDENTIFIER: &'static str = "CheckCallFilter";
	type Implicit = ();
	type Val = ();
	type Pre = ();

	fn validate(
		&self,
		origin: RuntimeOrigin,
		call: &RuntimeCall,
		_info: &DispatchInfoOf<RuntimeCall>,
		_len: usize,
		_self_implicit: Self::Implicit,
		inherited_implication: &impl Implication,
		_source: TransactionSource,
	) -> ValidateResult<Self::Val, RuntimeCall> {
		let is_midnight_tx = matches!(
			call,
			RuntimeCall::Midnight(pallet_midnight::Call::send_mn_transaction { .. })
		);
		// Checks Era is immortal and Nonce is 0 using the inherited_implication bytes; only those
		// two extensions add data in the remaining extension pipeline
		let is_canonical = || {
			origin.as_system_origin_signer().is_none()
				&& inherited_implication.parts().explicit.encode() == [0u8, 0]
		};
		// `BaseCallFilter` is otherwise only applied at dispatch. A call it filters would be
		// included, fail, and cost its sender nothing, since no extension here charges a fee.
		if CallFilter::contains(call)
			&& <Runtime as frame_system::Config>::BaseCallFilter::contains(call)
			&& (!is_midnight_tx || is_canonical())
		{
			let validity = ValidTransaction::default();
			Ok((validity, (), origin))
		} else {
			Err(TransactionValidityError::Invalid(InvalidTransaction::Call))
		}
	}

	impl_tx_ext_default!(RuntimeCall; weight prepare);
}
