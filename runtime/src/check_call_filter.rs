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
	Bridge, CNightObservation, FederatedAuthorityObservation, Nonce, Runtime, RuntimeCall,
	RuntimeOrigin, SessionCommitteeManagement, Timestamp,
};
use alloc::vec::Vec;
use frame_support::{
	pallet_prelude::TransactionSource,
	traits::{Contains, PalletInfoAccess},
};
use pallet_tx_pause::RuntimeCallNameOf;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode};
use scale_info::TypeInfo;
use sp_runtime::{
	DispatchResult, Weight,
	generic::Era,
	impl_tx_ext_default,
	traits::{
		AsSystemOriginSigner, DispatchInfoOf, Implication, PostDispatchInfoOf,
		TransactionExtension, TransactionExtensionMetadata, ValidateResult,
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
/// `pallet_midnight::extensions::AuthorizeTransaction` validates later in the pipeline.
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

/// `TransactionExtension` that enforces the `CallFilter`` rules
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
		_inherited_implication: &impl Encode,
		_source: TransactionSource,
	) -> ValidateResult<Self::Val, RuntimeCall> {
		// `BaseCallFilter` is otherwise only applied at dispatch. A call it filters would be
		// included, fail, and cost its sender nothing, since no extension here charges a fee.
		if CallFilter::contains(call)
			&& <Runtime as frame_system::Config>::BaseCallFilter::contains(call)
		{
			let validity = ValidTransaction::default();
			Ok((validity, (), origin))
		} else {
			Err(TransactionValidityError::Invalid(InvalidTransaction::Call))
		}
	}

	impl_tx_ext_default!(RuntimeCall; weight prepare);
}

type EraAndNonce = (frame_system::CheckEra<Runtime>, frame_system::CheckNonce<Runtime>);

/// `CheckEra` and `CheckNonce`, restricted to one value each for an unsigned
/// `send_mn_transaction`.
///
/// Nothing signs a General extrinsic's extension data, so without this anyone relaying a
/// Midnight transaction could re-encode it under a different era or nonce, and so under a
/// different extrinsic hash. Encodes, and is described in metadata, exactly as the two
/// extensions it wraps.
#[derive(Encode, Decode, Debug, DecodeWithMemTracking, Clone, Eq, PartialEq, TypeInfo)]
pub struct CanonicalEraAndNonce(EraAndNonce);

impl CanonicalEraAndNonce {
	pub fn new(era: Era, nonce: Nonce) -> Self {
		Self((frame_system::CheckEra::from(era), frame_system::CheckNonce::from(nonce)))
	}
}

impl TransactionExtension<RuntimeCall> for CanonicalEraAndNonce {
	const IDENTIFIER: &'static str = "Use `metadata()`!";
	type Implicit = <EraAndNonce as TransactionExtension<RuntimeCall>>::Implicit;
	type Val = <EraAndNonce as TransactionExtension<RuntimeCall>>::Val;
	type Pre = <EraAndNonce as TransactionExtension<RuntimeCall>>::Pre;

	fn implicit(&self) -> Result<Self::Implicit, TransactionValidityError> {
		self.0.implicit()
	}

	fn metadata() -> Vec<TransactionExtensionMetadata> {
		EraAndNonce::metadata()
	}

	fn weight(&self, call: &RuntimeCall) -> Weight {
		self.0.weight(call)
	}

	fn validate(
		&self,
		origin: RuntimeOrigin,
		call: &RuntimeCall,
		info: &DispatchInfoOf<RuntimeCall>,
		len: usize,
		self_implicit: Self::Implicit,
		inherited_implication: &impl Implication,
		source: TransactionSource,
	) -> ValidateResult<Self::Val, RuntimeCall> {
		let (era, nonce) = &self.0;
		let is_midnight_tx = matches!(
			call,
			RuntimeCall::Midnight(pallet_midnight::Call::send_mn_transaction { .. })
		);
		// A signed extrinsic's signature already covers these fields.
		if is_midnight_tx
			&& origin.as_system_origin_signer().is_none()
			&& (era.0 != Era::Immortal || nonce.0 != 0)
		{
			return Err(InvalidTransaction::Call.into());
		}
		self.0
			.validate(origin, call, info, len, self_implicit, inherited_implication, source)
	}

	fn prepare(
		self,
		val: Self::Val,
		origin: &RuntimeOrigin,
		call: &RuntimeCall,
		info: &DispatchInfoOf<RuntimeCall>,
		len: usize,
	) -> Result<Self::Pre, TransactionValidityError> {
		self.0.prepare(val, origin, call, info, len)
	}

	fn post_dispatch_details(
		pre: Self::Pre,
		info: &DispatchInfoOf<RuntimeCall>,
		post_info: &PostDispatchInfoOf<RuntimeCall>,
		len: usize,
		result: &DispatchResult,
	) -> Result<Weight, TransactionValidityError> {
		EraAndNonce::post_dispatch_details(pre, info, post_info, len, result)
	}
}
