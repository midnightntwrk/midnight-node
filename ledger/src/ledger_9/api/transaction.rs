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

use std::collections::{BTreeMap, HashSet};
use std::num::TryFromIntError;

use crate::ledger_9::{
	base_crypto_local, coin_structure_local, ledger_storage_local, midnight_serialize_local,
	mn_ledger_local, transient_crypto_local,
};

use base_crypto_local::hash::HashOutput;
use ledger_storage_local::db::DB;
use midnight_serialize_local::{Deserializable, Tagged};
use transient_crypto_local::commitment::PureGeneratorPedersen;

use coin_structure_local::coin::{NIGHT, UnshieldedTokenType, UserAddress};
use mn_ledger_local::{
	error::MalformedTransaction,
	structure::{
		ClaimKind, ClaimRewardsTransaction, ContractAction, IntentHash, LedgerState,
		OutputInstructionUnshielded, ProofKind, ProofMarker, SignatureKind, StandardTransaction,
		Transaction as Tx, Utxo, UtxoOutput, UtxoSpend,
	},
};
use std::borrow::Borrow;

use super::{
	ContractAddress, DeserializableError, LOG_TARGET, LedgerParameters, SerializableError,
	TransactionIdentifier, TransactionInvalid,
	types::{DeserializationError, LedgerApiError, SerializationError, TransactionError},
};
use crate::{
	boundary::types::{Hash, SegmentId, UtxoInfo},
	types::PERSISTENT_HASH_BYTES,
};

pub type InnerTx<S, D> = Tx<S, ProofMarker, PureGeneratorPedersen, D>;

#[derive(Clone, Debug)]
pub(crate) struct Transaction<S: SignatureKind<D>, D: DB>(pub InnerTx<S, D>);

impl<S: SignatureKind<D>, D: DB> Deserializable for Transaction<S, D> {
	fn deserialize(reader: &mut impl std::io::Read, recursion_level: u32) -> std::io::Result<Self> {
		let tx = InnerTx::deserialize(reader, recursion_level)?;
		Ok(Transaction(tx))
	}
}

impl<S: SignatureKind<D>, D: DB> DeserializableError for Transaction<S, D> {
	fn error() -> DeserializationError {
		DeserializationError::Transaction
	}
}

impl<S: SignatureKind<D>, D: DB> Borrow<InnerTx<S, D>> for Transaction<S, D> {
	fn borrow(&self) -> &InnerTx<S, D> {
		&self.0
	}
}

impl<S: SignatureKind<D>, D: DB> SerializableError for InnerTx<S, D> {
	fn error() -> SerializationError {
		SerializationError::UnknownType
	}
}

impl<S: SignatureKind<D>, D: DB> Tagged for Transaction<S, D>
where
	InnerTx<S, D>: Tagged,
{
	fn tag() -> std::borrow::Cow<'static, str> {
		InnerTx::tag()
	}

	fn tag_unique_factor() -> String {
		InnerTx::tag_unique_factor()
	}
}
enum ContractActionExt<P: ProofKind<D>, D: DB> {
	ContractAction(Box<ContractAction<P, D>>),
	ClaimRewards { value: u128 },
	ClaimBridgeTransfer { value: u128 },
}

struct UtxoOutputInfo {
	output: UtxoOutput,
	intent_hash: Hash,
	output_no: u32,
}

impl From<UtxoOutputInfo> for UtxoInfo {
	fn from(info: UtxoOutputInfo) -> Self {
		Self {
			address: info.output.owner.0.0,
			token_type: info.output.type_.0.0,
			intent_hash: info.intent_hash,
			value: info.output.value,
			output_no: info.output_no,
		}
	}
}

fn from_utxo_spend(spend: UtxoSpend) -> UtxoInfo {
	let utxo = Utxo::from(spend.clone());

	UtxoInfo {
		address: utxo.owner.0.0,
		token_type: utxo.type_.0.0,
		intent_hash: utxo.intent_hash.0.0,
		value: utxo.value,
		output_no: utxo.output_no,
	}
}

#[derive(Default, Debug)]
pub struct UnshieldedUtxos {
	pub outputs: BTreeMap<SegmentId, Vec<UtxoInfo>>,
	pub inputs: BTreeMap<SegmentId, Vec<UtxoInfo>>,
}

impl UnshieldedUtxos {
	pub fn remove_failed_segments<D: DB>(
		&mut self,
		segments: &BTreeMap<SegmentId, Result<(), TransactionInvalid<D>>>,
	) {
		segments.iter().for_each(|(segment_id, maybe_tx_invalid)| {
			// Remove the failing segments from `outputs` and `inputs`
			if maybe_tx_invalid.is_err() {
				self.outputs.remove(segment_id);
				self.inputs.remove(segment_id);
			}
		});
	}

	pub fn inputs(&self) -> Vec<UtxoInfo> {
		self.inputs.values().flat_map(|utxos| utxos.iter()).cloned().collect()
	}

	/// Drops every UTXO that this transaction both creates and spends.
	///
	/// A later intent may spend an earlier intent's output. That UTXO is in neither the
	/// initial nor the final ledger state, so [`Self::check_utxos_response_integrity`]
	/// would reject it. Matching on [`UtxoInfo::id`] suffices: the ledger already
	/// checked owner, type and value when it applied the spend. Call after removing
	/// failed segments, so a spend whose creating segment failed is not netted away.
	pub fn net_intra_tx_utxos(&mut self) {
		let spent: HashSet<_> = self.inputs.values().flatten().map(UtxoInfo::id).collect();
		let created = self.outputs.values().flatten().map(UtxoInfo::id);
		let both: HashSet<_> = created.filter(|id| spent.contains(id)).collect();
		for utxos in self.outputs.values_mut().chain(self.inputs.values_mut()) {
			utxos.retain(|u| !both.contains(&u.id()));
		}
	}

	pub fn outputs(&self) -> Vec<UtxoInfo> {
		self.outputs.values().flat_map(|utxos| utxos.iter()).cloned().collect()
	}

	/// The apply-time integrity check, limited to the guaranteed segment: mempool
	/// validation and `pre_dispatch` dry-run only that, so `state` holds no fallible
	/// effects. Run there, a tx apply would reject never reaches a block to sit in
	/// fee-free. The caller gates it by host-fn version.
	pub fn check_guaranteed_integrity<D: DB>(
		mut self,
		initial_utxos_size: usize,
		state: &LedgerState<D>,
	) -> Result<(), LedgerApiError> {
		self.outputs.retain(|segment, _| *segment == 0);
		self.inputs.retain(|segment, _| *segment == 0);
		self.net_intra_tx_utxos();
		self.check_utxos_response_integrity(initial_utxos_size, state).map(|_| ())
	}

	/// Checks the integrity of UTXO events against `state`: the final state at apply,
	/// the post-guaranteed state at validation.
	///
	/// This function verifies that:
	/// - All returned UTXO outputs are present in the updated Ledger state.
	/// - All returned UTXO inputs have been removed from the Ledger state.
	/// - The final number of UTXOs in the Ledger matches the expected size
	///   after applying the additions and deletions.
	///
	/// A UTXO created and spent within this transaction fails the check unless
	/// [`Self::net_intra_tx_utxos`] ran first.
	pub fn check_utxos_response_integrity<D: DB>(
		&self,
		initial_utxos_size: usize,
		state: &LedgerState<D>,
	) -> Result<(Vec<UtxoInfo>, Vec<UtxoInfo>), LedgerApiError> {
		// Check returned utxo outputs exist in the state
		for utxo_info in self.outputs.values().flatten() {
			let utxo = Utxo {
				value: utxo_info.value,
				owner: UserAddress(HashOutput(utxo_info.address)),
				type_: UnshieldedTokenType(HashOutput(utxo_info.token_type)),
				intent_hash: IntentHash(HashOutput(utxo_info.intent_hash)),
				output_no: utxo_info.output_no,
			};

			if !state.utxo.utxos.contains_key(&utxo) {
				log::error!(target: LOG_TARGET, "Returned UTXO output {utxo:?} should be present in the Ledger state");
				return Err(LedgerApiError::HostApiError);
			}
		}

		// Check returned utxo inputs do not exist in the state anymore
		for utxo_info in self.inputs.values().flatten() {
			let utxo = Utxo {
				value: utxo_info.value,
				owner: UserAddress(HashOutput(utxo_info.address)),
				type_: UnshieldedTokenType(HashOutput(utxo_info.token_type)),
				intent_hash: IntentHash(HashOutput(utxo_info.intent_hash)),
				output_no: utxo_info.output_no,
			};

			if state.utxo.utxos.contains_key(&utxo) {
				log::error!(target: LOG_TARGET, "Returned UTXO input {utxo:?} should NOT be present in the Ledger state");
				return Err(LedgerApiError::HostApiError);
			}
		}

		// Check no other utxos have been added or removed from the final Ledger state
		let final_utxos_size = state.utxo.utxos.size();

		let utxo_outputs = self.outputs();
		let num_additions = utxo_outputs.len();

		let utxo_inputs = self.inputs();
		let num_deletions = utxo_inputs.len();

		let expected_final_utxos_size =
			initial_utxos_size.saturating_add(num_additions).saturating_sub(num_deletions);

		if final_utxos_size != expected_final_utxos_size {
			log::error!(
				target: LOG_TARGET,
				"UTXOs mismatch: outputs={utxo_outputs:?}, inputs={utxo_inputs:?}, expected={expected_final_utxos_size}, got={final_utxos_size}"
			);
			return Err(LedgerApiError::HostApiError);
		}

		Ok((utxo_outputs, utxo_inputs))
	}
}

impl<S: SignatureKind<D>, D: DB> Transaction<S, D> {
	pub(crate) fn hash(&self) -> Hash {
		self.0.transaction_hash().0.0
	}

	pub(crate) fn identifiers(&self) -> impl Iterator<Item = TransactionIdentifier> + '_ {
		self.0.identifiers()
	}

	/// Number of contract actions, read from storage annotations: nothing is copied.
	pub(crate) fn action_count(&self) -> usize {
		match &self.0 {
			Tx::Standard(tx) => tx
				.intents
				.values()
				.fold(0usize, |count, intent| count.saturating_add(intent.actions.len())),
			Tx::ClaimRewards(_) => 1,
		}
	}

	/// Returns an iterator of `Operation`s from the transaction
	///
	/// Optionally, you can filter segments (failed segments, for example) by providing the segments IDs as `filtered_segments`
	pub(crate) fn calls_and_deploys(
		&self,
		filter_segments: Option<Vec<u16>>,
	) -> impl Iterator<Item = Operation> + '_ {
		let filtered_segments = filter_segments.unwrap_or_default();
		let actions = match &self.0 {
			Tx::Standard(tx) => tx
				.actions()
				.filter_map(|(segment, call)| {
					if filtered_segments.contains(&segment) {
						None
					} else {
						Some(ContractActionExt::ContractAction(Box::new(call.clone())))
					}
				})
				.collect(),
			Tx::ClaimRewards(ClaimRewardsTransaction { value, kind, .. }) => {
				let action = match kind {
					ClaimKind::Reward => ContractActionExt::ClaimRewards { value: *value },
					ClaimKind::CardanoBridge => {
						ContractActionExt::ClaimBridgeTransfer { value: *value }
					},
				};
				vec![action]
			},
		};

		actions.into_iter().map(|cd| match cd {
			ContractActionExt::ContractAction(inner) => match *inner {
				ContractAction::Call(call_data) => Operation::Call {
					address: call_data.address,
					entry_point: call_data.entry_point.to_vec(),
				},
				ContractAction::Deploy(deploy_data) => {
					Operation::Deploy { address: deploy_data.address() }
				},
				ContractAction::Maintain(maintain_data) => {
					Operation::Maintain { address: maintain_data.address }
				},
			},
			ContractActionExt::ClaimRewards { value } => Operation::ClaimRewards { value },
			ContractActionExt::ClaimBridgeTransfer { value } => {
				Operation::ClaimBridgeTransfer { value }
			},
		})
	}

	pub(crate) fn has_guaranteed_coins(&self) -> bool {
		match &self.0 {
			Tx::Standard(StandardTransaction { guaranteed_coins, .. }) => {
				guaranteed_coins.is_some()
			},
			_ => false,
		}
	}

	pub(crate) fn has_fallible_coins(&self) -> bool {
		match &self.0 {
			Tx::Standard(StandardTransaction { fallible_coins, .. }) => {
				fallible_coins.iter().count() > 0
			},
			_ => false,
		}
	}

	#[allow(dead_code)]
	pub(crate) fn fee(&self, params: &LedgerParameters) -> Result<u128, LedgerApiError> {
		self.0.fees(params, false).map_err(|e| {
			log::error!(target: LOG_TARGET, "Error getting the transaction fee: {e:?}");
			LedgerApiError::Transaction(TransactionError::Malformed(
				MalformedTransaction::<D>::from(e).into(),
			))
		})
	}

	/// Whether a guaranteed input spends a NIGHT output that an earlier intent of this
	/// transaction both creates and registers for DUST.
	pub(crate) fn has_registered_intra_tx_spend(&self) -> bool {
		let Tx::Standard(tx) = &self.0 else {
			return false;
		};
		let mut registered_outputs = HashSet::new();
		for intent in tx.intents.values() {
			let Some(actions) = intent.dust_actions.as_ref() else {
				continue;
			};
			let owners: HashSet<UserAddress> = actions
				.registrations
				.iter_deref()
				.filter(|reg| reg.dust_address.is_some())
				.map(|reg| UserAddress::from(reg.night_key.clone()))
				.collect();
			if owners.is_empty() {
				continue;
			}
			let intent_hash = intent.erase_proofs().erase_signatures().intent_hash(0).0.0;
			for (output_no, output) in intent.guaranteed_outputs().into_iter().enumerate() {
				if output.type_ == NIGHT && owners.contains(&output.owner) {
					registered_outputs.insert((intent_hash, output_no as u64));
				}
			}
		}
		!registered_outputs.is_empty()
			&& tx.intents.values().flat_map(|intent| intent.guaranteed_inputs()).any(|input| {
				registered_outputs.contains(&(input.intent_hash.0.0, u64::from(input.output_no)))
			})
	}

	pub(crate) fn unshielded_utxos(&self) -> UnshieldedUtxos {
		let mut outputs: BTreeMap<u16, Vec<UtxoInfo>> = BTreeMap::new();
		let mut inputs: BTreeMap<u16, Vec<UtxoInfo>> = BTreeMap::new();

		let mut update_outputs = |segment_id: SegmentId, outputs_info: Vec<UtxoInfo>| {
			if !outputs_info.is_empty() {
				outputs.entry(segment_id).or_default().extend(outputs_info);
			}
		};

		let mut update_inputs = |segment_id: SegmentId, inputs_info: Vec<UtxoInfo>| {
			if !inputs_info.is_empty() {
				inputs.entry(segment_id).or_default().extend(inputs_info);
			}
		};

		match &self.0 {
			Tx::Standard(tx) => {
				for segment_id in tx.segments() {
					// Guaranteed phase
					if segment_id == 0 {
						for intent in tx.intents.values() {
							let parent = intent.erase_proofs().erase_signatures();
							let intent_hash = parent.intent_hash(segment_id).0.0;

							let utxo_outputs = intent.guaranteed_outputs();
							let outputs_info =
								match Self::utxos_info_from_output(utxo_outputs, intent_hash) {
									Ok(info) => info,
									Err(e) => {
										log::error!(target: LOG_TARGET, "Output index exceeds u32::MAX in guaranteed phase: {e}");
										return UnshieldedUtxos::default();
									},
								};

							let utxo_inputs = intent.guaranteed_inputs();
							let inputs_info = Self::utxos_info_from_inputs(utxo_inputs);

							// Append outputs_info
							update_outputs(segment_id, outputs_info);

							// Append inputs_info
							update_inputs(segment_id, inputs_info);
						}
					// Fallible phase
					} else if let Some(intent) = tx.intents.get(&segment_id) {
						let parent = intent.erase_proofs().erase_signatures();
						let intent_hash = parent.intent_hash(segment_id).0.0;

						let utxo_outputs = intent.fallible_outputs();
						let outputs_info =
							match Self::utxos_info_from_output(utxo_outputs, intent_hash) {
								Ok(info) => info,
								Err(e) => {
									log::error!(target: LOG_TARGET, "Output index exceeds u32::MAX in fallible phase: {e}");
									return UnshieldedUtxos::default();
								},
							};

						let utxo_inputs = intent.fallible_inputs();
						let inputs_info = Self::utxos_info_from_inputs(utxo_inputs);

						// Append outputs_info
						update_outputs(segment_id, outputs_info);

						// Append inputs_info
						update_inputs(segment_id, inputs_info);
					}
				}
				UnshieldedUtxos { outputs, inputs }
			},
			Tx::ClaimRewards(claim) => {
				let address = UserAddress::from(claim.owner.clone());
				let address_bytes = address.0.0;
				let intent_hash = OutputInstructionUnshielded {
					amount: claim.value,
					target_address: address,
					nonce: claim.nonce,
				}
				.mk_intent_hash(NIGHT);
				update_outputs(
					0,
					vec![UtxoInfo {
						address: address_bytes,
						token_type: NIGHT.0.0,
						intent_hash: intent_hash.0.0,
						value: claim.value,
						output_no: 0,
					}],
				);
				UnshieldedUtxos { outputs, inputs }
			},
		}
	}

	pub(crate) fn utxos_info_from_output(
		outputs: Vec<UtxoOutput>,
		intent_hash: [u8; PERSISTENT_HASH_BYTES],
	) -> Result<Vec<UtxoInfo>, TryFromIntError> {
		outputs
			.into_iter()
			.enumerate()
			.map(|(output_no, output)| {
				let utxo_output_info =
					UtxoOutputInfo { output, intent_hash, output_no: u32::try_from(output_no)? };
				Ok(UtxoInfo::from(utxo_output_info))
			})
			.collect::<Result<Vec<_>, _>>()
	}

	pub(crate) fn utxos_info_from_inputs(inputs: Vec<UtxoSpend>) -> Vec<UtxoInfo> {
		inputs.into_iter().map(from_utxo_spend).collect()
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
	Call { address: ContractAddress, entry_point: Vec<u8> },
	Deploy { address: ContractAddress },
	Maintain { address: ContractAddress },
	ClaimRewards { value: u128 },
	ClaimBridgeTransfer { value: u128 },
}

// grcov-excl-start
#[cfg(test)]
mod tests {
	use super::*;
	use crate::ledger_9::{
		BlockContext, CRATE_NAME, TransactionSignature as Signature, api, api::Ledger,
	};
	use ledger_storage_local::DefaultDB;
	use midnight_ledger_unsafe_helpers::ledger_9::extract_tx_with_context;
	use midnight_serialize_local::tagged_deserialize;

	const DEPLOY: &[u8] = midnight_node_res::undeployed::transactions::DEPLOY_TX;
	const MALFORMED: &[u8] = include_bytes!("../../../test-data/malformed_tx.json");

	fn prepare_ledger() -> Ledger<DefaultDB> {
		sp_tracing::try_init_simple();

		// A ledger 9 state of the undeployed network: the live genesis is the latest ledger's.
		let genesis: &[u8] =
			include_bytes!("../../../test-data/genesis_state_undeployed_node_2_1_0_rc_4.raw");

		let ledger = tagged_deserialize::<LedgerState<DefaultDB>>(genesis);
		assert!(ledger.is_ok(), "Can't deserialize ledger from genesis: {}", ledger.unwrap_err());
		Ledger::new(ledger.unwrap())
	}

	fn prepare_transaction(
		api: &api::Api,
		bytes: &[u8],
	) -> (api::Transaction<Signature, DefaultDB>, BlockContext) {
		let (tx, block_context) = extract_tx_with_context(bytes);
		let tx = api.tagged_deserialize::<Transaction<Signature, DefaultDB>>(&tx);
		assert!(tx.is_ok(), "Can't deserialize transaction: {}", tx.unwrap_err());

		(tx.unwrap(), block_context.into())
	}

	#[test]
	fn should_validate_transaction() {
		use base_crypto_local::time::Timestamp;
		use std::borrow::Borrow;

		if CRATE_NAME != crate::latest::CRATE_NAME {
			println!("This test should only be run with ledger latest");
			return;
		}
		let api = api::new();
		let (tx, block_context) = prepare_transaction(&api, DEPLOY);
		let ledger = prepare_ledger();
		let result = tx.0.well_formed(
			<Ledger<DefaultDB> as Borrow<LedgerState<DefaultDB>>>::borrow(&ledger),
			mn_ledger_local::verify::WellFormedStrictness::default(),
			Timestamp::from_secs(block_context.tblock),
		);
		assert!(result.is_ok(), "Transaction is invalid: {result:?}");
	}

	#[test]
	#[should_panic]
	fn should_fail_to_deserialize_transaction() {
		let api = api::new();
		let bytes = "Invalid Tx".as_bytes();
		prepare_transaction(&api, bytes);
	}

	#[test]
	#[should_panic]
	fn should_not_validate_malformed_transactin() {
		let api = api::new();
		prepare_transaction(&api, MALFORMED);
	}

	#[test]
	fn should_extract_identifiers() {
		if CRATE_NAME != crate::latest::CRATE_NAME {
			println!("This test should only be run with ledger latest");
			return;
		}
		let api = api::new();
		let (tx, _block_context) = prepare_transaction(&api, DEPLOY);
		let result: Vec<String> = tx
			.identifiers()
			.map(|id| hex::encode(api.tagged_serialize(&id).expect("Serialization should work")))
			.collect();
		let set: std::collections::BTreeSet<&String> = result.iter().collect();

		assert_eq!(result.len(), 1);
		assert_eq!(set.len(), 1, "identifiers are not unique");
	}

	#[test]
	fn should_get_parameters() {
		if CRATE_NAME != crate::latest::CRATE_NAME {
			println!("This test should only be run with ledger latest");
			return;
		}
		let api = api::new();
		let ledger = prepare_ledger();
		let parameters = ledger.get_parameters();
		let (tx, _block_context) = prepare_transaction(&api, DEPLOY);

		let fee = tx.fee(&parameters);

		assert!(fee.unwrap() > 0);
		assert!(parameters.c_to_m_bridge_min_amount > 0);
	}

	fn make_utxo_output(value: u128, owner_byte: u8, type_byte: u8) -> UtxoOutput {
		UtxoOutput {
			value,
			owner: UserAddress(HashOutput([owner_byte; PERSISTENT_HASH_BYTES])),
			type_: UnshieldedTokenType(HashOutput([type_byte; PERSISTENT_HASH_BYTES])),
		}
	}

	#[test]
	fn utxos_info_from_output_empty_vec() {
		let result = Transaction::<Signature, DefaultDB>::utxos_info_from_output(
			vec![],
			[0u8; PERSISTENT_HASH_BYTES],
		);
		assert_eq!(result.unwrap(), vec![]);
	}

	#[test]
	fn utxos_info_from_output_single_output() {
		let output = make_utxo_output(100, 0x01, 0x02);
		let result = Transaction::<Signature, DefaultDB>::utxos_info_from_output(
			vec![output],
			[0u8; PERSISTENT_HASH_BYTES],
		);
		let infos = result.unwrap();
		assert_eq!(infos.len(), 1);
		assert_eq!(infos[0].output_no, 0);
	}

	#[test]
	fn utxos_info_from_output_sequential_indices() {
		let outputs = vec![
			make_utxo_output(10, 0, 0),
			make_utxo_output(20, 0, 0),
			make_utxo_output(30, 0, 0),
		];
		let result = Transaction::<Signature, DefaultDB>::utxos_info_from_output(
			outputs,
			[0u8; PERSISTENT_HASH_BYTES],
		);
		let infos = result.unwrap();
		assert_eq!(infos.len(), 3);
		for (i, info) in infos.iter().enumerate() {
			assert_eq!(info.output_no, u32::try_from(i).unwrap());
		}
	}

	#[test]
	fn utxos_info_from_output_field_propagation() {
		let owner_bytes = [0xAA; PERSISTENT_HASH_BYTES];
		let type_bytes = [0xBB; PERSISTENT_HASH_BYTES];
		let intent_hash = [0xCC; PERSISTENT_HASH_BYTES];
		let value = 42u128;

		let output = UtxoOutput {
			value,
			owner: UserAddress(HashOutput(owner_bytes)),
			type_: UnshieldedTokenType(HashOutput(type_bytes)),
		};
		let result =
			Transaction::<Signature, DefaultDB>::utxos_info_from_output(vec![output], intent_hash);
		let infos = result.unwrap();
		assert_eq!(infos.len(), 1);

		let info = &infos[0];
		assert_eq!(info.address, owner_bytes);
		assert_eq!(info.token_type, type_bytes);
		assert_eq!(info.intent_hash, intent_hash);
		assert_eq!(info.value, value);
		assert_eq!(info.output_no, 0);
	}

	#[test]
	fn unshielded_utxos_reports_claim_rewards_minted_utxo() {
		use coin_structure_local::coin::Nonce;
		use mn_ledger_local::structure::ClaimKind;

		let value: u128 = 4_242;
		let nonce = Nonce(HashOutput([7u8; PERSISTENT_HASH_BYTES]));

		let claim = ClaimRewardsTransaction::<(), DefaultDB> {
			network_id: "undeployed".to_string(),
			value,
			owner: Default::default(),
			nonce,
			signature: (),
			kind: ClaimKind::CardanoBridge,
		};

		let address = UserAddress::from(claim.owner.clone());
		let address_bytes = address.0.0;
		let expected_intent_hash =
			OutputInstructionUnshielded { amount: value, target_address: address, nonce }
				.mk_intent_hash(NIGHT)
				.0
				.0;

		let tx = Transaction::<(), DefaultDB>(Tx::ClaimRewards(claim));
		let utxos = tx.unshielded_utxos();

		assert!(utxos.inputs().is_empty(), "a claim spends no UTXO inputs");
		let outputs = utxos.outputs();
		assert_eq!(outputs.len(), 1, "a claim mints exactly one UTXO");

		let info = &outputs[0];
		assert_eq!(info.address, address_bytes, "minted UTXO owner must be the claimant");
		assert_eq!(info.token_type, NIGHT.0.0, "minted UTXO must be NIGHT");
		assert_eq!(
			info.intent_hash, expected_intent_hash,
			"intent hash must match claim_unshielded's"
		);
		assert_eq!(info.value, value, "minted UTXO value must equal the claimed amount");
		assert_eq!(info.output_no, 0);
	}

	fn utxo_info(intent_byte: u8, output_no: u32) -> UtxoInfo {
		UtxoInfo {
			address: [1u8; PERSISTENT_HASH_BYTES],
			token_type: NIGHT.0.0,
			intent_hash: [intent_byte; PERSISTENT_HASH_BYTES],
			value: 1_000_000,
			output_no,
		}
	}

	/// A later intent spends Y, created by an earlier one: Y is in neither the initial nor
	/// the final state.
	#[test]
	fn integrity_check_nets_a_utxo_created_and_spent_in_the_same_tx() {
		let ledger = prepare_ledger();
		let initial = ledger.state.utxo.utxos.size();
		let y = utxo_info(0xAA, 0);

		let mut utxos = UnshieldedUtxos::default();
		utxos.outputs.insert(1, vec![y.clone()]);
		utxos.inputs.insert(2, vec![y.clone()]);

		assert!(
			utxos.check_utxos_response_integrity(initial, &ledger.state).is_err(),
			"un-netted: Y is reported as created but is absent from the final state"
		);

		utxos.net_intra_tx_utxos();
		assert!(utxos.outputs().is_empty() && utxos.inputs().is_empty());
		let (outputs, inputs) = utxos
			.check_utxos_response_integrity(initial, &ledger.state)
			.expect("netted: nothing left to verify");
		assert!(outputs.is_empty() && inputs.is_empty());
	}

	#[test]
	fn netting_keeps_unpaired_utxos() {
		let y = utxo_info(0xAA, 0);
		let sibling = utxo_info(0xAA, 1);
		let other_spend = utxo_info(0xBB, 0);

		let mut utxos = UnshieldedUtxos::default();
		utxos.outputs.insert(0, vec![y.clone(), sibling.clone()]);
		utxos.inputs.insert(1, vec![other_spend.clone(), y]);

		utxos.net_intra_tx_utxos();
		assert_eq!(utxos.outputs(), vec![sibling]);
		assert_eq!(utxos.inputs(), vec![other_spend]);
	}

	#[test]
	fn netting_does_not_hide_a_missing_output() {
		let ledger = prepare_ledger();
		let initial = ledger.state.utxo.utxos.size();

		let mut utxos = UnshieldedUtxos::default();
		utxos.outputs.insert(0, vec![utxo_info(0xAA, 0)]);

		utxos.net_intra_tx_utxos();
		assert!(utxos.check_utxos_response_integrity(initial, &ledger.state).is_err());
	}

	/// [`UnshieldedUtxos::check_guaranteed_integrity`] of `(segment, utxo)` pairs, at most
	/// one per segment per side, against genesis, which holds none of them.
	fn guaranteed_integrity(
		outputs: &[(u16, UtxoInfo)],
		inputs: &[(u16, UtxoInfo)],
	) -> Result<(), LedgerApiError> {
		let ledger = prepare_ledger();
		let side = |p: &[(_, UtxoInfo)]| p.iter().map(|(s, u)| (*s, vec![u.clone()])).collect();
		let utxos = UnshieldedUtxos { outputs: side(outputs), inputs: side(inputs) };
		utxos.check_guaranteed_integrity(ledger.state.utxo.utxos.size(), &ledger.state)
	}

	/// Validation dry-runs only the guaranteed segment, so the check it runs must
	/// ignore fallible segments, which the state it is given has not applied.
	#[test]
	fn guaranteed_integrity_ignores_fallible_segments() {
		let checked = guaranteed_integrity(&[(1, utxo_info(0xAA, 0))], &[(2, utxo_info(0xBB, 0))]);
		checked.expect("fallible segments are not checked");
	}

	/// A UTXO created and spent within the guaranteed segment nets out at validation
	/// exactly as it does at apply.
	#[test]
	fn guaranteed_integrity_nets_within_the_segment() {
		let y = utxo_info(0xAA, 0);
		guaranteed_integrity(&[(0, y.clone())], &[(0, y)]).expect("netted to nothing");
	}

	/// A guaranteed output the dry-run state does not hold is rejected before the
	/// transaction can reach a block.
	#[test]
	fn guaranteed_integrity_rejects_a_missing_output() {
		assert!(guaranteed_integrity(&[(0, utxo_info(0xAA, 0))], &[]).is_err());
	}
}
// grcov-excl-stop
