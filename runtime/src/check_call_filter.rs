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
	Bridge, CNightObservation, CouncilCollectiveInstance, FederatedAuthorityObservation, Runtime,
	RuntimeCall, RuntimeOrigin, SessionCommitteeManagement, TechnicalCommitteeCollectiveInstance,
	Timestamp,
};
#[cfg(feature = "decentralization")]
use super::{CandidateRegistrations, NightStaking, Snapshot};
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
	transaction_validity::{
		InvalidTransaction, TransactionValidity, TransactionValidityError, ValidTransaction,
	},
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
		) || is_decentralization_inherent(call)
	}
}

/// The inherents of the `decentralization` pallets, which a runtime without
/// them does not have.
fn is_decentralization_inherent(call: &RuntimeCall) -> bool {
	#[cfg(feature = "decentralization")]
	return matches!(
		call,
		RuntimeCall::CandidateRegistrations(
			pallet_candidate_registrations::Call::apply_registrations { .. }
		) | RuntimeCall::NightStaking(pallet_night_staking::Call::apply_lock_events { .. })
			| RuntimeCall::Snapshot(pallet_snapshot::Call::apply_snapshot { .. })
	);
	#[cfg(not(feature = "decentralization"))]
	return {
		let _ = call;
		false
	};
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
			#[cfg(feature = "decentralization")]
			(CandidateRegistrations::name(), "apply_registrations"),
			#[cfg(feature = "decentralization")]
			(NightStaking::name(), "apply_lock_events"),
			#[cfg(feature = "decentralization")]
			(Snapshot::name(), "apply_snapshot"),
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
/// `frame_system::AuthorizeCall` authorizes later in the pipeline.
pub struct CallFilter;
impl Contains<RuntimeCall> for CallFilter {
	fn contains(call: &RuntimeCall) -> bool {
		GovernanceAuthorityCallFilter::contains(call) || is_midnight_tx(call)
	}
}

fn is_midnight_tx(call: &RuntimeCall) -> bool {
	matches!(call, RuntimeCall::Midnight(pallet_midnight::Call::send_mn_transaction { .. }))
}

/// A collective's calls are accepted only from its current members.
fn signer_may_submit(origin: &RuntimeOrigin, call: &RuntimeCall) -> bool {
	let Some(who) = origin.as_system_origin_signer() else {
		return true;
	};
	match call {
		RuntimeCall::Council(_) => {
			pallet_collective::Pallet::<Runtime, CouncilCollectiveInstance>::is_member(who)
		},
		RuntimeCall::TechnicalCommittee(_) => pallet_collective::Pallet::<
			Runtime,
			TechnicalCommitteeCollectiveInstance,
		>::is_member(who),
		_ => true,
	}
}

/// Enforces `CallFilter`, accepts a collective's calls only from its current members, and
/// admits `send_mn_transaction` in one encoding only: unsigned, immortal era, nonce 0. Its
/// proofs cover nothing around it, so otherwise a relayer could re-wrap it under another era,
/// nonce or signer, and so another extrinsic hash.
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
		// Era and nonce are the only explicit bytes of the later extensions: immortal era, nonce 0.
		let is_canonical = || {
			origin.as_system_origin_signer().is_none()
				&& inherited_implication.parts().explicit.encode() == [0u8, 0]
		};
		// `BaseCallFilter` is otherwise only applied at dispatch. A call it filters would be
		// included, fail, and cost its sender nothing, since no extension here charges a fee.
		if !CallFilter::contains(call)
			|| !<Runtime as frame_system::Config>::BaseCallFilter::contains(call)
			|| (is_midnight_tx(call) && !is_canonical())
			|| !signer_may_submit(&origin, call)
		{
			return Err(TransactionValidityError::Invalid(InvalidTransaction::Call));
		}
		Ok((ValidTransaction::default(), (), origin))
	}

	fn bare_validate(
		call: &RuntimeCall,
		info: &DispatchInfoOf<RuntimeCall>,
		len: usize,
	) -> TransactionValidity {
		Self::bare_validate_and_prepare(call, info, len).map(|()| ValidTransaction::default())
	}

	/// Bare extrinsics skip `AuthorizeCall`, so a bare `send_mn_transaction` could only fail at
	/// dispatch. Refusing it here makes block authors skip it instead: the pool can still hand
	/// them one the previous runtime accepted, in the first block after the upgrade.
	fn bare_validate_and_prepare(
		call: &RuntimeCall,
		_info: &DispatchInfoOf<RuntimeCall>,
		_len: usize,
	) -> Result<(), TransactionValidityError> {
		if is_midnight_tx(call) {
			return Err(InvalidTransaction::Call.into());
		}
		Ok(())
	}

	impl_tx_ext_default!(RuntimeCall; weight prepare);
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::AccountId;
	use frame_support::dispatch::GetDispatchInfo;
	use pallet_membership::{Instance1, Instance2};
	use sp_runtime::BuildStorage;

	fn account(b: u8) -> AccountId {
		AccountId::from([b; 32])
	}

	/// Council members 1 and 2; Technical Committee member 3.
	fn new_test_ext() -> sp_io::TestExternalities {
		let mut t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
		pallet_membership::GenesisConfig::<Runtime, Instance1> {
			members: vec![account(1), account(2)].try_into().unwrap(),
			..Default::default()
		}
		.assimilate_storage(&mut t)
		.unwrap();
		pallet_membership::GenesisConfig::<Runtime, Instance2> {
			members: vec![account(3)].try_into().unwrap(),
			..Default::default()
		}
		.assimilate_storage(&mut t)
		.unwrap();
		t.into()
	}

	fn validate(who: u8, call: RuntimeCall) -> Result<(), TransactionValidityError> {
		CheckCallFilter
			.validate(
				RuntimeOrigin::signed(account(who)),
				&call,
				&call.get_dispatch_info(),
				0,
				(),
				&sp_runtime::traits::TxBaseImplication(()),
				TransactionSource::External,
			)
			.map(|_| ())
	}

	fn council_vote() -> RuntimeCall {
		RuntimeCall::Council(pallet_collective::Call::vote {
			proposal: Default::default(),
			index: 0,
			approve: true,
		})
	}

	fn technical_committee_vote() -> RuntimeCall {
		RuntimeCall::TechnicalCommittee(pallet_collective::Call::vote {
			proposal: Default::default(),
			index: 0,
			approve: true,
		})
	}

	const REJECTED: Result<(), TransactionValidityError> =
		Err(TransactionValidityError::Invalid(InvalidTransaction::Call));

	#[test]
	fn collective_calls_are_accepted_only_from_members_of_that_collective() {
		new_test_ext().execute_with(|| {
			assert_eq!(validate(1, council_vote()), Ok(()));
			assert_eq!(validate(3, council_vote()), REJECTED);
			assert_eq!(validate(9, council_vote()), REJECTED);

			assert_eq!(validate(3, technical_committee_vote()), Ok(()));
			assert_eq!(validate(1, technical_committee_vote()), REJECTED);
			assert_eq!(validate(9, technical_committee_vote()), REJECTED);
		});
	}

	#[test]
	fn collective_close_is_accepted_only_from_members() {
		new_test_ext().execute_with(|| {
			let close = RuntimeCall::Council(pallet_collective::Call::close {
				proposal_hash: Default::default(),
				index: 0,
				proposal_weight_bound: Default::default(),
				length_bound: 0,
			});
			assert_eq!(validate(1, close.clone()), Ok(()));
			assert_eq!(validate(9, close), REJECTED);
		});
	}

	#[test]
	fn unsigned_origin_is_left_to_the_other_checks() {
		new_test_ext().execute_with(|| {
			let call = council_vote();
			let result = CheckCallFilter.validate(
				RuntimeOrigin::none(),
				&call,
				&call.get_dispatch_info(),
				0,
				(),
				&sp_runtime::traits::TxBaseImplication(()),
				TransactionSource::External,
			);
			assert!(result.is_ok());
		});
	}

	#[test]
	fn authorized_upgrade_is_accepted_from_any_signer() {
		new_test_ext().execute_with(|| {
			let call =
				RuntimeCall::System(frame_system::Call::apply_authorized_upgrade { code: vec![] });
			assert_eq!(validate(9, call), Ok(()));
		});
	}

	#[test]
	fn motion_close_is_accepted_from_any_signer() {
		new_test_ext().execute_with(|| {
			let call =
				RuntimeCall::FederatedAuthority(pallet_federated_authority::Call::motion_close {
					motion_hash: Default::default(),
					proposal_weight_bound: Default::default(),
				});
			assert_eq!(validate(9, call), Ok(()));
		});
	}

	#[test]
	fn other_calls_stay_filtered() {
		new_test_ext().execute_with(|| {
			let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
			assert_eq!(
				validate(1, call),
				Err(TransactionValidityError::Invalid(InvalidTransaction::Call))
			);
		});
	}
}
