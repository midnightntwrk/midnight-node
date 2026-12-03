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

//! Ledger-9 dry-run validation of the guaranteed transaction segment.
//!
//! Uses ledger 10's split-phase `apply_guaranteed_only` API so validation does not
//! execute the fallible segment, and hands back the post-guaranteed state so the
//! caller can check its UTXO integrity before accepting the transaction.

#![cfg(feature = "std")]

use crate::ledger_10::{
	ledger_storage_local::db::DB,
	mn_ledger_local::{
		error::TransactionInvalid,
		semantics::{GuaranteedApplyResult, TransactionContext},
		structure::{LedgerState, VerifiedTransaction},
	},
};

/// The [`GuaranteedApplyResult`] derefs to the post-guaranteed state, which the
/// caller checks for UTXO integrity.
pub fn validate_guaranteed_execution<D: DB>(
	state: &LedgerState<D>,
	verified_tx: VerifiedTransaction<D>,
	ctx: &TransactionContext<D>,
) -> Result<GuaranteedApplyResult<D>, TransactionInvalid<D>> {
	state.apply_guaranteed_only(verified_tx, ctx)
}
