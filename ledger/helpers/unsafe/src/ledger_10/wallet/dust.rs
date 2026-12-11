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

use derive_where::derive_where;
use thiserror::Error;

use crate::ledger_10::{
	ArenaKey, DB, DerivationPath, DerivationPathError, DeriveSeed, Deserializable, DustLocalState,
	DustNullifier, DustOutput, DustParameters, DustPublicKey, DustSecretKey, DustSpend, Event,
	EventReplayError, HRP_CONSTANT, HRP_CREDENTIAL_DUST, HashSet, IntoWalletAddress,
	LedgerParameters, Loader, MnLedgerDustSpendError, ProofPreimageMarker, QualifiedDustOutput,
	Role, Serializable, Sp, Storable, Tagged, Timestamp, WalletAddress, WalletSeed,
	deserialize_untagged, mn_ledger_serialize as serialize, mn_ledger_storage as storage,
	serialize_untagged,
};

pub type DustSpendResult<D> = (Vec<DustSpend<ProofPreimageMarker, D>>, Sp<DustLocalState<D>, D>);

#[derive(Debug, Storable)]
#[derive_where(Clone)]
#[storable(db = D)]
#[tag = "dust-wallet"]
pub struct DustWallet<D: DB> {
	pub public_key: DustPublicKey,
	secret_key: Option<Sp<DustSecretKey, D>>,
	pub dust_local_state: Option<Sp<DustLocalState<D>, D>>,
	// We track the UTXOs we spent, to avoid spending the same UTXO twice in one batch of TXs.
	// This set is cleared in `process_ttls`, because that is called when a new block is produced.
	spent_utxos: HashSet<DustNullifier, D>,
}

impl<D: DB> DeriveSeed for DustWallet<D> {}

impl<D: DB> IntoWalletAddress for DustWallet<D> {
	fn address(&self, network_id: &str) -> WalletAddress {
		let hrp_string =
			format!("{HRP_CONSTANT}_{HRP_CREDENTIAL_DUST}{}", Self::network_suffix(network_id));
		let hrp = bech32::Hrp::parse(&hrp_string)
			.unwrap_or_else(|err| panic!("Error while bech32 parsing: {err}"));

		let address = DustAddress { public_key: self.public_key };
		let data = serialize_untagged(&address).expect("failed to serialize dust address");
		WalletAddress::new(hrp, data)
	}
}

impl<D: DB> DustWallet<D> {
	fn from_seed(derived_seed: [u8; 32], params: Option<&LedgerParameters>) -> Self {
		let secret_key = DustSecretKey::derive_secret_key(&derived_seed);
		let public_key = secret_key.clone().into();
		let dust_local_state = params.map(|p| Sp::new(DustLocalState::new(p.dust)));
		let spent_utxos = HashSet::new();
		Self { public_key, secret_key: Some(Sp::new(secret_key)), dust_local_state, spent_utxos }
	}

	pub fn default(root_seed: WalletSeed, params: Option<&LedgerParameters>) -> Self {
		let role = Role::Dust;
		let path = DerivationPath::default_for_role(role);
		let derived_seed = Self::derive_seed(root_seed, &path);

		Self::from_seed(derived_seed, params)
	}

	pub fn from_path(
		root_seed: WalletSeed,
		path: &DerivationPath,
		params: Option<&LedgerParameters>,
	) -> Result<Self, DerivationPathError> {
		path.validate_role(&[Role::Dust])?;
		let derived_seed = Self::derive_seed(root_seed, path);
		Ok(Self::from_seed(derived_seed, params))
	}

	/// Drop everything this wallet knows about its dust — UTxOs, generation
	/// info, merkle witnesses, in-flight spends — keeping only its keys, as if
	/// it had just been derived. Used to mirror a hardfork that wipes the
	/// on-chain dust state (ledger 8 -> 9): keeping the old local state would
	/// have the wallet spend dust the chain no longer has.
	///
	/// A watch-only wallet (no local state) stays watch-only.
	pub fn wipe_local_state(&mut self, params: &LedgerParameters) {
		self.dust_local_state = self
			.dust_local_state
			.as_ref()
			.map(|_| Sp::new(DustLocalState::new(params.dust)));
		self.spent_utxos = HashSet::new();
	}

	/// `None` for a watch-only wallet.
	pub fn secret_key(&self) -> Option<&DustSecretKey> {
		self.secret_key.as_deref()
	}

	pub fn replay_events<'a>(
		&mut self,
		events: impl IntoIterator<Item = &'a Event<D>>,
	) -> Result<(), EventReplayError>
	where
		D: 'a,
	{
		if let Some(state) = self.dust_local_state.as_mut()
			&& let Some(sk) = self.secret_key.as_ref()
		{
			*state = Sp::new(state.replay_events(sk, events)?);
		}
		Ok(())
	}

	pub fn process_ttls(&mut self, tblock: Timestamp) {
		if let Some(state) = self.dust_local_state.as_mut() {
			*state = Sp::new(state.process_ttls(tblock));
		}
		self.spent_utxos = HashSet::new()
	}

	pub fn speculative_spend(
		&self,
		amount: u128,
		ctime: Timestamp,
		params: &DustParameters,
	) -> Result<DustSpendResult<D>, DustSpendError> {
		let Some(original_state) = self.dust_local_state.as_ref() else {
			return Err(DustSpendError::MissingLocalState);
		};
		let Some(sk) = self.secret_key.as_ref() else {
			return Err(DustSpendError::MissingLocalState);
		};
		let mut candidates = vec![];
		for qdo in original_state.utxos() {
			if self.spent_utxos.member(&qdo.nullifier(sk)) {
				continue;
			}
			let Some(gen_info) = original_state.generation_info(&qdo) else {
				return Err(DustSpendError::UnrecognizedDustOutput(Box::new(qdo)));
			};
			let output_amount_now = DustOutput::from(qdo).updated_value(&gen_info, ctime, params);
			if output_amount_now > 0 {
				candidates.push((output_amount_now, qdo));
			}
		}
		// Largest first: every spend raises the fee being paid, so walking storage
		// order through many small outputs can keep the fee loop from converging.
		candidates.sort_by(|(a, _), (b, _)| b.cmp(a));

		let mut spends = vec![];
		let mut remaining_amount = amount;
		let mut state = original_state.clone();
		for (output_amount_now, qdo) in candidates {
			if remaining_amount == 0 {
				break;
			}
			let v_fee = remaining_amount.min(output_amount_now);
			let (new_state, spend) = state
				.spend(sk, &qdo, v_fee, ctime)
				.map_err(|e| DustSpendError::Internal(Box::new(e)))?;
			state = Sp::new(new_state);
			spends.push(spend);
			remaining_amount -= v_fee;
		}
		Ok((spends, state))
	}

	pub fn mark_spent(
		&mut self,
		spends: &[DustSpend<ProofPreimageMarker, D>],
		updated_state: Sp<DustLocalState<D>, D>,
	) {
		self.dust_local_state = Some(updated_state);
		for spend in spends {
			self.spent_utxos = self.spent_utxos.insert(spend.old_nullifier);
		}
	}
}

#[derive(Serializable)]
#[tag = "dust-address[v1]"]
struct DustAddress {
	public_key: DustPublicKey,
}

#[derive(Debug)]
pub enum DustAddressParseError {
	DecodeError(bech32::DecodeError),
	InvalidHrpPrefix,
	InvalidHrpCredential,
	AddressNotDust,
	Deserialize(std::io::Error),
}

impl<D: DB> TryFrom<&WalletAddress> for DustWallet<D> {
	type Error = DustAddressParseError;

	fn try_from(address: &WalletAddress) -> Result<Self, Self::Error> {
		let hrp = address.human_readable_part();
		let data = address.data();

		let prefix_parts = hrp.as_str().split('_').collect::<Vec<&str>>();

		prefix_parts
			.first()
			.filter(|c| *c == &HRP_CONSTANT)
			.ok_or(DustAddressParseError::InvalidHrpPrefix)?;

		let hrp_credential = prefix_parts
			.get(1)
			.ok_or(DustAddressParseError::InvalidHrpCredential)?
			.to_string();

		if hrp_credential != HRP_CREDENTIAL_DUST {
			return Err(DustAddressParseError::AddressNotDust);
		}

		let dust_address: DustAddress = deserialize_untagged(&mut data.as_slice())
			.map_err(DustAddressParseError::Deserialize)?;
		Ok(DustWallet {
			public_key: dust_address.public_key,
			secret_key: None,
			dust_local_state: None,
			spent_utxos: HashSet::new(),
		})
	}
}

#[cfg(test)]
mod tests {
	use super::{DerivationPath, DustWallet, Role, WalletSeed};
	use crate::DefaultDB;
	use crate::ledger_10::{
		DustGenerationInfo, Event, Fr, HashOutput, InitialNonce, QualifiedDustOutput, Timestamp,
		TransactionHash,
	};
	use mn_ledger_10::events::{EventDetails, EventSource};

	fn test_seed() -> WalletSeed {
		WalletSeed::from([0u8; 32])
	}

	#[test]
	fn from_path_accepts_dust_role() {
		let path = DerivationPath::default_for_role(Role::Dust);
		let _wallet = DustWallet::<DefaultDB>::from_path(test_seed(), &path, None).unwrap();
	}

	#[test]
	fn from_path_rejects_zswap_role() {
		let path = DerivationPath::default_for_role(Role::Zswap);
		assert!(DustWallet::<DefaultDB>::from_path(test_seed(), &path, None).is_err());
	}

	#[test]
	fn from_path_rejects_unshielded_role() {
		let path = DerivationPath::default_for_role(Role::UnshieldedExternal);
		assert!(DustWallet::<DefaultDB>::from_path(test_seed(), &path, None).is_err());
	}

	#[test]
	fn wipe_local_state_resets_state_but_keeps_keys() {
		let params = crate::ledger_10::INITIAL_PARAMETERS;
		let mut wallet = DustWallet::<DefaultDB>::default(test_seed(), Some(&params));
		let public_key = wallet.public_key;

		// Stand in for a synced-up wallet: a non-default local state, as it would
		// look after replaying pre-fork dust events.
		let mut synced = (**wallet.dust_local_state.as_ref().unwrap()).clone();
		synced.sync_time = super::Timestamp::from_secs(1_000);
		wallet.dust_local_state = Some(super::Sp::new(synced));

		wallet.wipe_local_state(&params);

		let wiped = wallet.dust_local_state.as_ref().unwrap();
		assert_eq!(wiped.sync_time, super::Timestamp::default());
		assert_eq!(wallet.public_key, public_key, "keys must survive the wipe");
		assert!(
			wallet
				.speculative_spend(1, super::Timestamp::from_secs(1_000), &params.dust)
				.is_ok()
		);
	}

	/// A watch-only wallet (address-derived, no local state) must stay that way.
	#[test]
	fn wipe_local_state_leaves_watch_only_wallets_alone() {
		let mut wallet = DustWallet::<DefaultDB>::default(test_seed(), None);
		wallet.wipe_local_state(&crate::ledger_10::INITIAL_PARAMETERS);
		assert!(wallet.dust_local_state.is_none());
	}

	/// Replays one dust output per entry of `values` into `wallet`, each created
	/// at `now` so that its current value is exactly its entry.
	fn receive_dust(wallet: &mut DustWallet<DefaultDB>, values: &[u128], now: Timestamp) {
		let events: Vec<Event<DefaultDB>> = values
			.iter()
			.enumerate()
			.map(|(i, &value)| {
				let backing_night = InitialNonce(HashOutput([i as u8 + 1; 32]));
				Event {
					source: EventSource {
						transaction_hash: TransactionHash(HashOutput([0; 32])),
						logical_segment: 0,
						physical_segment: 0,
					},
					content: EventDetails::DustInitialUtxo {
						output: QualifiedDustOutput {
							initial_value: value,
							owner: wallet.public_key,
							nonce: Fr::from(i as u64),
							seq: 0,
							ctime: now,
							backing_night,
							mt_index: i as u64,
						},
						generation: DustGenerationInfo {
							value,
							owner: wallet.public_key,
							nonce: backing_night,
							dtime: Timestamp::MAX,
						},
						generation_index: i as u64,
						block_time: now,
					},
				}
			})
			.collect();
		wallet.replay_events(&events).unwrap();
	}

	/// A wallet that has received many small outputs must still pay a fee from
	/// one large output rather than a spend per small one: each spend adds to
	/// the fee, so the caller's fee loop may never catch up otherwise.
	#[test]
	fn speculative_spend_takes_the_largest_outputs_first() {
		let params = crate::ledger_10::INITIAL_PARAMETERS;
		let now = Timestamp::from_secs(1_000);
		let mut wallet = DustWallet::<DefaultDB>::default(test_seed(), Some(&params));
		let mut values = vec![10; 20];
		values.push(1_000_000);
		receive_dust(&mut wallet, &values, now);

		let (spends, _) = wallet.speculative_spend(1_000, now, &params.dust).unwrap();
		assert_eq!(spends.iter().map(|s| s.v_fee).collect::<Vec<_>>(), vec![1_000]);

		let (spends, _) = wallet.speculative_spend(1_000_015, now, &params.dust).unwrap();
		assert_eq!(spends.iter().map(|s| s.v_fee).collect::<Vec<_>>(), vec![1_000_000, 10, 5]);
	}
}

#[derive(Debug, Error)]
pub enum DustSpendError {
	#[error("This wallet was not initialized with all required data")]
	MissingLocalState,
	#[error("Unrecognized dust output {0:?}")]
	UnrecognizedDustOutput(Box<QualifiedDustOutput>),
	#[error("{0}")]
	Internal(Box<MnLedgerDustSpendError>),
}
