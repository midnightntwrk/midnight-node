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

//! Reading NIGHT delegation locks from db-sync (MIP rules 11 to 13).
//!
//! It shares the candidates data source because it reads the same Cardano blocks the
//! same way: a cursor of transaction positions, bounded by a Midnight block's Cardano
//! reference, with the epoch read through reported alongside.

use super::{CandidatesDataSourceImpl, observed_async_trait, registration_policy_id};
use crate::NightStakingDataSource;
use crate::data_source::metrics::start_sub_query_timer;
use cardano_serialization_lib::{PlutusData, PlutusList};
use db_sync_sqlx::{BlockNumber, EpochNumber, TxIndex, TxIndexInBlock};
use midnight_primitives_night_staking::{
	CardanoTxPosition, LockObservation, LockOwner, LockRef, LockTerms, ObservedLockEvent,
	RewardAddressBytes, StakingAction,
};
use sidechain_domain::{MainchainKeyHash, McBlockHash, McEpochNumber, PolicyId, UtxoId};
use sqlx::{Pool, Postgres};

observed_async_trait!(
impl NightStakingDataSource for CandidatesDataSourceImpl {
	async fn get_lock_events(
		&self,
		validator_address: &str,
		start_position: CardanoTxPosition,
		up_to_block: &McBlockHash,
		limit: u32,
	) -> Result<LockObservation, Box<dyn std::error::Error + Send + Sync>> {
		// The script is the address's payment credential, the lock token's policy and
		// the stake credential of the withdrawal that marks a lock transaction.
		let script = registration_policy_id(validator_address)?;
		let tip_block_no = self.tip_block_number(up_to_block).await?.0;
		let rows = if start_position.block_no > tip_block_no || limit == 0 {
			Vec::new()
		} else {
			let _sq_timer = start_sub_query_timer(&self.metrics_opt, "night_staking_get_lock_txs");
			// One past the page, for `whole_positions`.
			get_lock_transactions(
				&self.pool,
				&script,
				start_position,
				BlockNumber(tip_block_no),
				limit.saturating_add(1),
			)
			.await?
		};
		let mut observation = assemble_lock_observation(rows, start_position, tip_block_no, limit);
		observation.read_through_epoch = self.read_through_epoch(observation.next_position).await?;
		Ok(observation)
	}
});

/// One lock transaction as the query returns it: the transaction, its withdrawal's
/// redeemer, the input it spends at the script and the output it leaves there.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct LockTxRow {
	pub block_no: BlockNumber,
	pub epoch_no: EpochNumber,
	pub tx_index_in_block: TxIndexInBlock,
	pub tx_hash: [u8; 32],
	/// CBOR of the withdrawal's redeemer.
	pub redeemer: Option<Vec<u8>>,
	pub spent_tx_hash: Option<[u8; 32]>,
	pub spent_index: Option<TxIndex>,
	/// CBOR of the spent lock's inline datum.
	pub spent_datum: Option<Vec<u8>>,
	pub created_index: Option<TxIndex>,
	/// CBOR of the created output's inline datum.
	pub created_datum: Option<Vec<u8>>,
	/// Every token in the created output under a policy other than the script's, as
	/// decimal text: the contract allows cNIGHT alone there (rule 2, Output).
	pub created_cnight: Option<String>,
}

impl LockTxRow {
	fn position(&self) -> CardanoTxPosition {
		CardanoTxPosition::new(self.block_no.0, self.tx_index_in_block.0)
	}
}

/// Lock transactions in `(block_no, tx_index_in_block, tx hash)` order from `start` through
/// the last transaction of `end_block`, at most `limit`. Dijkstra sub-transactions share
/// their parent's `block_index`, so the hash makes the order total.
///
/// A lock transaction is one with a withdrawal from `Script(script)` (rule 12). The rules
/// allow it at most one input and one output at the script (rule 7), so the lateral joins
/// return at most one each. Transactions that failed phase-2 validation are left out:
/// they spent and created nothing.
pub(crate) async fn get_lock_transactions(
	pool: &Pool<Postgres>,
	script: &PolicyId,
	start: CardanoTxPosition,
	end_block: BlockNumber,
	limit: u32,
) -> Result<Vec<LockTxRow>, sqlx::Error> {
	let sql = "SELECT
			block.block_no          AS block_no,
			block.epoch_no          AS epoch_no,
			tx.block_index          AS tx_index_in_block,
			tx.hash                 AS tx_hash,
			redeemer_data.bytes     AS redeemer,
			spent.tx_hash           AS spent_tx_hash,
			spent.index             AS spent_index,
			spent.datum             AS spent_datum,
			created.index           AS created_index,
			created.datum           AS created_datum,
			created.cnight          AS created_cnight
		FROM withdrawal
		INNER JOIN stake_address  ON stake_address.id = withdrawal.addr_id
		INNER JOIN tx             ON tx.id = withdrawal.tx_id
		INNER JOIN block          ON block.id = tx.block_id
		LEFT JOIN redeemer        ON redeemer.id = withdrawal.redeemer_id
		LEFT JOIN redeemer_data   ON redeemer_data.id = redeemer.redeemer_data_id
		LEFT JOIN LATERAL (
			SELECT out_tx.hash AS tx_hash, tx_out.index AS index, datum.bytes AS datum
			FROM tx_in
			INNER JOIN tx_out       ON tx_out.tx_id = tx_in.tx_out_id
				AND tx_out.index = tx_in.tx_out_index
			INNER JOIN tx AS out_tx ON out_tx.id = tx_out.tx_id
			LEFT JOIN datum         ON datum.hash = tx_out.data_hash
			WHERE tx_in.tx_in_id = tx.id AND tx_out.payment_cred = $1
			ORDER BY out_tx.hash, tx_out.index
			LIMIT 1
		) AS spent ON TRUE
		LEFT JOIN LATERAL (
			SELECT tx_out.index AS index, datum.bytes AS datum,
				(SELECT CAST(COALESCE(SUM(ma_tx_out.quantity), 0) AS TEXT)
					FROM ma_tx_out
					INNER JOIN multi_asset ON multi_asset.id = ma_tx_out.ident
					WHERE ma_tx_out.tx_out_id = tx_out.id AND multi_asset.policy <> $1
				) AS cnight
			FROM tx_out
			LEFT JOIN datum ON datum.hash = tx_out.data_hash
			WHERE tx_out.tx_id = tx.id AND tx_out.payment_cred = $1
			ORDER BY tx_out.index
			LIMIT 1
		) AS created ON TRUE
		WHERE stake_address.script_hash = $1
			AND tx.valid_contract
			AND block.block_no >= $2 AND block.block_no <= $4
			AND (block.block_no > $2 OR tx.block_index >= $3)
		ORDER BY block.block_no, tx.block_index, tx.hash
		LIMIT $5";
	sqlx::query_as::<_, LockTxRow>(sql)
		.bind(&script.0[..])
		.bind(BlockNumber(start.block_no))
		.bind(start.tx_index_in_block as i32)
		.bind(end_block)
		.bind(limit as i64)
		.fetch_all(pool)
		.await
}

/// Turns one query's rows into the batch the runtime applies, and says where the cursor
/// goes once it has.
///
/// A row that does not read as the contract guarantees stops the batch at its
/// transaction and leaves the cursor on it: lock processing halts, loudly, until a node
/// that understands it ships. A created lock whose datum fails rule 13's checks is not
/// such a row: it is read as a lock that never counts.
pub(crate) fn assemble_lock_observation(
	mut rows: Vec<LockTxRow>,
	start_position: CardanoTxPosition,
	tip_block_no: u32,
	limit: u32,
) -> LockObservation {
	let more = super::whole_positions(&mut rows, limit, LockTxRow::position);
	let row_count = rows.len();
	let last_row_position = rows.last().map(LockTxRow::position);
	let mut events = Vec::with_capacity(row_count);
	let mut stalled_at = None;

	for row in rows {
		let position = row.position();
		match lock_event(&row) {
			Ok(event) => events.push(event),
			Err(e) => {
				log::error!(
					"Cannot read NIGHT staking transaction 0x{} at {position}: {e}",
					hex_of(&row.tx_hash)
				);
				stalled_at = Some(position);
				break;
			},
		}
	}

	// A short batch reached the tip, so every block through it has been read. A full one
	// says nothing past its last row.
	let next_position = if let Some(position) = stalled_at {
		position
	} else if limit == 0 {
		start_position
	} else if more {
		last_row_position.map_or(start_position, CardanoTxPosition::next)
	} else {
		CardanoTxPosition::new(tip_block_no.saturating_add(1), 0)
	};

	LockObservation {
		events,
		next_position: next_position.max(start_position),
		read_through_epoch: None,
	}
}

/// What one lock transaction did, as the runtime applies it.
fn lock_event(row: &LockTxRow) -> Result<ObservedLockEvent, String> {
	let redeemer = row.redeemer.as_deref().ok_or("the withdrawal has no redeemer")?;
	let action = decode_action(&plutus(redeemer)?)?;

	// The runtime finds a spent lock by its pool and UTxO, so only the pool id is read: a
	// lock stored once is found however strictly its datum would be decoded today. A spent
	// lock whose pool id does not read was never counted (`created` treats its datum the
	// same way), so it is no spend the runtime has anything to apply to.
	let spent = match (&row.spent_tx_hash, row.spent_index) {
		(Some(tx_hash), Some(index)) => {
			let utxo = UtxoId::new(*tx_hash, index.0);
			match row.spent_datum.as_deref().and_then(spent_pool_id) {
				Some(pool_id) => Some(LockRef { pool_id: MainchainKeyHash(pool_id), utxo }),
				None => {
					log::warn!(
						"NIGHT lock 0x{}#{} spent at {} has no readable pool id: it was never \
						 counted",
						hex_of(tx_hash),
						index.0,
						row.position()
					);
					None
				},
			}
		},
		_ => None,
	};
	// Every action but a Lock spends a lock at the script (rule 7): one missing from the
	// row is db-sync disagreeing with the contract, not a datum to skip.
	if action != StakingAction::Lock && row.spent_tx_hash.is_none() {
		return Err(format!("a {action:?} that spends no lock"));
	}

	// An Unbond's output is unbonding and an Unlock leaves none: neither creates a lock.
	let created = match action {
		StakingAction::Lock | StakingAction::Update => {
			let index = row.created_index.ok_or("no output at the script")?;
			let datum = row.created_datum.as_deref().ok_or("the lock output has no datum")?;
			let cnight: u128 = row
				.created_cnight
				.as_deref()
				.unwrap_or("0")
				.parse()
				.map_err(|e| format!("unreadable cNIGHT amount: {e}"))?;
			let lock_ref = |pool_id| LockRef {
				pool_id: MainchainKeyHash(pool_id),
				utxo: UtxoId::new(row.tx_hash, index.0),
			};
			match decode_lock(&plutus(datum)?).and_then(|lock| valid_lock(lock, row.position())) {
				Ok(lock) => Some((
					lock_ref(lock.pool_id),
					LockTerms {
						owner: lock.owner,
						cnight,
						reward_address: RewardAddressBytes(lock.reward_address),
					},
				)),
				Err(e) => {
					log::warn!(
						"NIGHT lock 0x{}#{} at {} is not counted: {e}",
						hex_of(&row.tx_hash),
						index.0,
						row.position()
					);
					None
				},
			}
		},
		StakingAction::Unbond | StakingAction::Unlock => None,
	};

	let event = ObservedLockEvent {
		position: row.position(),
		mc_epoch: McEpochNumber(row.epoch_no.0),
		action,
		spent,
		created,
	};
	if !event.is_well_formed() {
		return Err(format!("a {action:?} that spends {:?}", event.spent));
	}
	Ok(event)
}

/// The fields of a `DelegationLock` datum Midnight reads.
#[derive(Debug, PartialEq)]
pub(crate) struct DecodedLock {
	pub owner: LockOwner,
	pub pool_id: [u8; 28],
	pub reward_address: [u8; 32],
	pub unbonding: bool,
}

/// Rule 13, Datum validation: the datum checks of rule 2, Output, which a lock at the
/// script must pass however it reached the chain. Lengths are checked by decoding; what
/// is left is that a created lock is not unbonding.
fn valid_lock(lock: DecodedLock, position: CardanoTxPosition) -> Result<DecodedLock, String> {
	if lock.unbonding {
		return Err(format!("the lock created at {position} is already unbonding"));
	}
	Ok(lock)
}

/// The `pool_id` of a spent lock's `DelegationLock` datum, its second field, if it reads as
/// 28 bytes; nothing else of the datum is read.
fn spent_pool_id(datum: &[u8]) -> Option<[u8; 28]> {
	let (_, fields) = constructor(&plutus(datum).ok()?, "DelegationLock").ok()?;
	fixed(fields.get(1)?, "pool_id").ok()
}

/// `StakingAction`: a constructor with no fields, in declaration order.
fn decode_action(data: &PlutusData) -> Result<StakingAction, String> {
	let (alternative, fields) = constructor(data, "StakingAction")?;
	if !fields.is_empty() {
		return Err("StakingAction carries fields".into());
	}
	Ok(match alternative {
		0 => StakingAction::Lock,
		1 => StakingAction::Update,
		2 => StakingAction::Unbond,
		3 => StakingAction::Unlock,
		other => return Err(format!("unknown StakingAction {other}")),
	})
}

/// `DelegationLock { owner, pool_id, reward_address, return_address, unbond_at,
/// attributes }`. `return_address` is only checked, as rule 2, Output, requires; Midnight does not
/// use it. `attributes` defines no name Midnight reads (rule 13), but must be a map.
pub(crate) fn decode_lock(data: &PlutusData) -> Result<DecodedLock, String> {
	let (alternative, fields) = constructor(data, "DelegationLock")?;
	if alternative != 0 || fields.len() != 6 {
		return Err(format!(
			"DelegationLock is constructor {alternative} with {} fields",
			fields.len()
		));
	}
	let owner = match constructor(&fields[0], "owner")? {
		(0, hash) if hash.len() == 1 => LockOwner::Key(fixed(&hash[0], "owner")?),
		(1, hash) if hash.len() == 1 => LockOwner::Script(fixed(&hash[0], "owner")?),
		_ => return Err("owner is not a Credential".into()),
	};
	let unbonding = match constructor(&fields[4], "unbond_at")? {
		(0, value) if value.len() == 1 && value[0].as_integer().is_some() => true,
		(1, none) if none.is_empty() => false,
		_ => return Err("unbond_at is not an Option<Int>".into()),
	};
	check_return_address(&fields[3])?;
	if fields[5].as_map().is_none() {
		return Err("attributes is not a map".into());
	}
	Ok(DecodedLock {
		owner,
		pool_id: fixed(&fields[1], "pool_id")?,
		reward_address: fixed(&fields[2], "reward_address")?,
		unbonding,
	})
}

/// Rule 2, Output: `return_address` is an `Address`, as the contract's `expect` decodes it, whose
/// payment credential holds a 28-byte hash.
fn check_return_address(data: &PlutusData) -> Result<(), String> {
	let credential = |data: &PlutusData, what: &str| match constructor(data, what)? {
		(0 | 1, hash) if hash.len() == 1 && hash[0].as_bytes().is_some() => {
			Ok(hash[0].as_bytes().unwrap_or_default())
		},
		_ => Err(format!("{what} is not a Credential")),
	};
	let (0, fields) = constructor(data, "return_address")? else {
		return Err("return_address is not an Address".into());
	};
	let [payment, stake] = &fields[..] else {
		return Err("return_address is not an Address".into());
	};
	let hash = credential(payment, "the return address's payment credential")?;
	if hash.len() != 28 {
		return Err(format!(
			"the return address's payment credential is {} bytes, not 28",
			hash.len()
		));
	}
	let is_int = |data: &PlutusData| data.as_integer().is_some();
	match constructor(stake, "the return address's stake credential")? {
		(1, none) if none.is_empty() => Ok(()),
		(0, some) if some.len() == 1 => match constructor(&some[0], "a stake credential")? {
			(0, inline) if inline.len() == 1 => {
				credential(&inline[0], "the return address's stake credential").map(|_| ())
			},
			(1, pointer) if pointer.len() == 3 && pointer.iter().all(is_int) => Ok(()),
			_ => Err("the return address's stake credential is not a StakeCredential".into()),
		},
		_ => Err("the return address's stake credential is not an Option".into()),
	}
}

fn plutus(cbor: &[u8]) -> Result<PlutusData, String> {
	PlutusData::from_bytes(cbor.to_vec()).map_err(|e| format!("not Plutus data: {e}"))
}

fn constructor(data: &PlutusData, what: &str) -> Result<(u64, Vec<PlutusData>), String> {
	let constr = data.as_constr_plutus_data().ok_or(format!("{what} is not a constructor"))?;
	Ok((u64::from(constr.alternative()), plutus_list(&constr.data())))
}

fn fixed<const N: usize>(data: &PlutusData, field: &str) -> Result<[u8; N], String> {
	let bytes = data.as_bytes().ok_or(format!("{field} is not bytes"))?;
	bytes
		.try_into()
		.map_err(|b: Vec<u8>| format!("{field} is {} bytes, not {N}", b.len()))
}

/// `PlutusList::get` panics out of range, so every list is read as a `Vec` first.
fn plutus_list(list: &PlutusList) -> Vec<PlutusData> {
	list.into_iter().cloned().collect()
}

fn hex_of(bytes: &[u8]) -> String {
	bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
