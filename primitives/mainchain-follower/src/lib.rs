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

#![cfg_attr(not(feature = "std"), no_std)]

pub mod idp;

pub use midnight_primitives_cnight_observation::{
	CreateData, DeregistrationData, MidnightObservationTokenMovement, ObservedUtxo,
	ObservedUtxoData, ObservedUtxoHeader, RegistrationData, SpendData, UtxoIndexInTx,
};

#[cfg(feature = "std")]
pub mod db;

#[cfg(feature = "std")]
pub mod data_source;

#[cfg(all(test, feature = "std"))]
pub(crate) mod test_db;

#[cfg(feature = "std")]
pub use {
	data_source::{
		CNightObservationDataSourceMock, CandidateDataSourceCached,
		CandidateRegistrationsDataSourceMock, CandidatesDataSourceImpl,
		FederatedAuthorityObservationDataSourceImpl, FederatedAuthorityObservationDataSourceMock,
		MidnightCNightObservationDataSourceImpl, NightStakingDataSourceMock,
		SnapshotDataSourceMock, get_epoch_for_block_hash, metrics::MidnightDataSourceMetrics,
	},
	inherent_provider::*,
	partner_chains_db_sync_data_sources,
};

#[cfg(feature = "std")]
pub mod inherent_provider {
	use midnight_primitives_candidate_registrations::{
		CardanoTxPosition, RegistrationsObservation,
	};
	use midnight_primitives_cnight_observation::{
		CNightAddresses, CardanoPosition, ObservationCostModel, ObservedUtxos,
	};
	use midnight_primitives_federated_authority_observation::{
		FederatedAuthorityData, FederatedAuthorityObservationConfig,
	};
	use sidechain_domain::{MainchainKeyHash, McBlockHash, McEpochNumber, StakeDelegation};
	use std::collections::BTreeMap;

	/// How one block's cNIGHT observation batch is bounded.
	#[derive(Clone, Debug, PartialEq, Eq)]
	pub enum ObservationBound {
		/// Fewer than this many Cardano transactions, with a fixed row cap per UTXO kind.
		/// For API version 1 runtimes and genesis construction; must build the same
		/// batch as nodes without the cost model, off-by-one included.
		Count(usize),
		/// Pessimistic price within the runtime's budget. `utxo_gas` must be positive:
		/// it sets the fetch row cap.
		Cost(ObservationCostModel),
	}

	#[async_trait::async_trait]
	// Simple wrapper trait for native token observation
	pub trait MidnightCNightObservationDataSource {
		// TODO: Change the error type to something explicit
		/// Observed UTXOs from `start_position` towards `current_tip`, after the first
		/// `start_offset` UTXOs of the transaction at `start_position`, cut by `bound`.
		async fn get_utxos_up_to_capacity(
			&self,
			config: &CNightAddresses,
			start_position: &CardanoPosition,
			start_offset: u32,
			current_tip: McBlockHash,
			bound: &ObservationBound,
			spec_version: u32,
		) -> Result<ObservedUtxos, Box<dyn std::error::Error + Send + Sync>>;
	}

	/// What the node reads from Cardano to keep the registration set current.
	///
	/// Both halves of a registered candidate come from here, but on different
	/// clocks. The registration itself is observed once, as an event, and from
	/// then on lives in runtime state. Its stake is Cardano's and changes every
	/// epoch, so it is the only part still read per selection.
	/// Reads what Cardano states for a NIGHT stake snapshot.
	#[async_trait::async_trait]
	pub trait SnapshotDataSource {
		/// Phase 1 of snapshot `snapshot`: one header per pool of `pools`, in that order,
		/// with its stake in the `epoch_stake` of `snapshot - 2` and its certificate at the
		/// snapshot point, the end of Cardano epoch `snapshot - 4` (MIP rules 16 and 18).
		///
		/// `up_to_block` is the Cardano block the Midnight block names: db-sync must hold
		/// it, which puts both read points behind db-sync's tip.
		async fn get_pool_stake_headers(
			&self,
			snapshot: McEpochNumber,
			pools: &[MainchainKeyHash],
			up_to_block: &McBlockHash,
		) -> Result<
			midnight_primitives_snapshot::PoolStakeHeaders,
			Box<dyn std::error::Error + Send + Sync>,
		>;

		/// Phase 2: the next rows of the stake distribution of `request.snapshot - 2`
		/// for `request.pools`, from the first pool after `request.after`, ascending by
		/// pool then credential, at most `request.max_rows`.
		async fn get_stake_rows(
			&self,
			request: &midnight_primitives_snapshot::StakeRowsRequest,
			up_to_block: &McBlockHash,
		) -> Result<
			Vec<midnight_primitives_snapshot::StakeRow>,
			Box<dyn std::error::Error + Send + Sync>,
		>;
	}

	/// Reads NIGHT delegation lock transactions from Cardano.
	#[async_trait::async_trait]
	pub trait NightStakingDataSource {
		/// Lock events of the `night_staking` script at `validator_address` from
		/// `start_position` on, in Cardano order, up to and including the block
		/// `up_to_block`, from at most `limit` transactions.
		///
		/// A lock transaction is one with a withdrawal from the script's stake
		/// credential (MIP rule 12); it holds at most one event. The returned
		/// `next_position` does not advance past a transaction that does not read
		/// as the contract guarantees, and never moves backwards.
		async fn get_lock_events(
			&self,
			validator_address: &str,
			start_position: midnight_primitives_night_staking::CardanoTxPosition,
			up_to_block: &McBlockHash,
			limit: u32,
		) -> Result<
			midnight_primitives_night_staking::LockObservation,
			Box<dyn std::error::Error + Send + Sync>,
		>;
	}

	#[async_trait::async_trait]
	pub trait CandidateRegistrationsDataSource {
		/// Registration events of the NIGHT registration set at
		/// `validator_address` after `start_position`, in Cardano order, up to
		/// and including the block `up_to_block`, from at most `limit`
		/// transactions.
		///
		/// Only outputs carrying the set's token count: the validator address
		/// is permissionless and anyone can leave anything there. By design the
		/// validator and the token's minting policy are one script, so the
		/// policy id is the script hash in `validator_address`, which must be
		/// an enterprise script address. What a transaction did is read from
		/// the datum of its first output there alone (MIP rule 12).
		///
		/// The returned
		/// [`next_position`](midnight_primitives_candidate_registrations::RegistrationsObservation::next_position)
		/// is where the cursor goes once the batch has been applied. It does
		/// not advance past a transaction that was not read, including one that
		/// does not read as the contract guarantees, and never moves backwards.
		async fn get_registrations(
			&self,
			validator_address: &str,
			start_position: CardanoTxPosition,
			up_to_block: &McBlockHash,
			limit: u32,
		) -> Result<RegistrationsObservation, Box<dyn std::error::Error + Send + Sync>>;

		/// Stake delegated to each of `pool_ids` in the settled epoch backing
		/// `epoch`.
		///
		/// Pools Cardano states no stake for are absent from the result rather
		/// than present with zero, because the join against the registration
		/// set is an inner one: a pool with no stake keeps its registration and
		/// is simply not selected this epoch.
		async fn get_registered_candidate_stake(
			&self,
			epoch: McEpochNumber,
			pool_ids: &[MainchainKeyHash],
		) -> Result<
			BTreeMap<MainchainKeyHash, StakeDelegation>,
			Box<dyn std::error::Error + Send + Sync>,
		>;
	}

	#[async_trait::async_trait]
	pub trait FederatedAuthorityObservationDataSource {
		async fn get_federated_authority_data(
			&self,
			config: &FederatedAuthorityObservationConfig,
			mc_block_hash: &McBlockHash,
		) -> Result<FederatedAuthorityData, Box<dyn std::error::Error + Send + Sync>>;
	}

	#[derive(Clone, Debug)]
	// Extended mainchain scripts
	pub struct MidnightMainChainScripts {
		pub registrants_list_contract: String,
	}
}
