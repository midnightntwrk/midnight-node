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

//! The two things the pallet needs from the runtime assembling it.

use core::fmt::Debug;
use parity_scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_runtime::traits::OpaqueKeys;

use crate::types::{
	CandidateKeys, CrossChainPublicKeyBytes, KeyTypeIdBytes, RegistrationInvalidReason,
};

/// Derives a candidate's `AccountId` from the cross-chain key in their
/// registration.
///
/// The derivation is the runtime's, not the pallet's: the same key has to map
/// to the same account here and wherever the committee is applied.
pub trait CrossChainAccount<AccountId> {
	/// The account this key controls.
	fn account_id(cross_chain_pub_key: &CrossChainPublicKeyBytes) -> AccountId;
}

/// Verifies a registration's session keys, and says who `pallet_session`
/// holds a key for.
///
/// Verification and assembly are one step on purpose. The runtime is the only
/// place that knows what `SessionKeys` is made of, so it is also the place
/// that checks each key's proof — the expression that verifies the Aura proof
/// is the expression that fills `SessionKeys.aura`. There is no second pass
/// that could fail for a reason the first did not already name, and adding a
/// key type to `SessionKeys` without handling it here is a missing-field
/// compile error rather than a runtime surprise.
///
pub trait SessionKeyAuthority<AccountId> {
	/// The runtime's `SessionKeys`.
	///
	/// Bounded for storage, not just for use: the keys a registration proved
	/// are kept on its record rather than rebuilt later from the datum's
	/// bytes. `impl_opaque_keys!` supplies everything here but `MaxEncodedLen`,
	/// which a runtime adds with `#[derive(MaxEncodedLen)]` on the macro
	/// invocation — this one already does, because
	/// `pallet_session_validator_management` stores `SessionKeys` too.
	type Keys: OpaqueKeys
		+ Clone
		+ Eq
		+ Debug
		+ Encode
		+ Decode
		+ DecodeWithMemTracking
		+ TypeInfo
		+ MaxEncodedLen;

	/// Checks every session key's proof of possession, each over its own
	/// [`SessionKeyMessage`](crate::SessionKeyMessage) in the node of
	/// `cross_chain_pub_key`, and assembles them.
	///
	/// Reports [`RegistrationInvalidReason::MissingKeyProof`] for a session
	/// key type `keys` does not carry and
	/// [`RegistrationInvalidReason::InvalidKeyProof`] for one whose proof does
	/// not verify. Keys of types that are not session keys are the pallet's
	/// business, not this function's; it may ignore them.
	fn verify_and_assemble(
		keys: &CandidateKeys,
		cross_chain_pub_key: &CrossChainPublicKeyBytes,
	) -> Result<Self::Keys, RegistrationInvalidReason>;

	/// The account `pallet_session` holds a session key for, if any.
	///
	/// Only the committee hand-off sets keys there, permissioned candidates'
	/// included. Admission refuses a key held for another account, because the
	/// hand-off would refuse it too.
	fn key_owner(id: KeyTypeIdBytes, bytes: &[u8]) -> Option<AccountId>;
}
