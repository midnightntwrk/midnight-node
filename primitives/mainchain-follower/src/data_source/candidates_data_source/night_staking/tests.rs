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

use super::*;
use crate::data_source::candidates_data_source::registration_datum::encode::{byte_string, constr};
use cardano_serialization_lib::{BigInt, Credential, EnterpriseAddress, PlutusMap, ScriptHash};
use sqlx::PgPool;

const SCRIPT: [u8; 28] = [0x5a; 28];
const CNIGHT_POLICY: [u8; 28] = [0xc1; 28];
const POOL: [u8; 28] = [0x70; 28];
const OTHER_POOL: [u8; 28] = [0x71; 28];
const MIGRATIONS: &str = "testdata/night-staking";

fn validator_address() -> String {
	EnterpriseAddress::new(0, &Credential::from_scripthash(&ScriptHash::from(SCRIPT)))
		.to_address()
		.to_bech32(None)
		.unwrap()
}

fn lock_datum(
	owner: PlutusData,
	pool_id: &[u8],
	reward: &[u8],
	unbond_at: Option<u64>,
) -> PlutusData {
	let return_address = constr(0, &[constr(0, &[byte_string(&[0x0e; 28])]), constr(1, &[])]);
	lock_datum_returning_to(owner, pool_id, reward, unbond_at, return_address)
}

fn lock_datum_returning_to(
	owner: PlutusData,
	pool_id: &[u8],
	reward: &[u8],
	unbond_at: Option<u64>,
	return_address: PlutusData,
) -> PlutusData {
	let unbond_at = match unbond_at {
		Some(t) => constr(0, &[PlutusData::new_integer(&BigInt::from(t))]),
		None => constr(1, &[]),
	};
	constr(
		0,
		&[
			owner,
			byte_string(pool_id),
			byte_string(reward),
			return_address,
			unbond_at,
			PlutusData::new_map(&PlutusMap::new()),
		],
	)
}

fn key_owner() -> PlutusData {
	constr(0, &[byte_string(&[0x0a; 28])])
}

fn datum(pool_id: &[u8; 28], unbond_at: Option<u64>) -> Vec<u8> {
	lock_datum(key_owner(), pool_id, &[0x0b; 32], unbond_at).to_bytes()
}

fn action(action: StakingAction) -> Vec<u8> {
	constr(action as u64, &[]).to_bytes()
}

mod decoding {
	use super::*;

	#[test]
	fn reads_the_fields_midnight_needs() {
		let script_owner = constr(1, &[byte_string(&[0x0c; 28])]);
		let lock = decode_lock(&lock_datum(script_owner, &POOL, &[0x0b; 32], Some(9))).unwrap();
		assert_eq!(
			lock,
			DecodedLock {
				owner: LockOwner::Script([0x0c; 28]),
				pool_id: POOL,
				reward_address: [0x0b; 32],
				unbonding: true,
			}
		);
	}

	#[test]
	fn rejects_wrong_lengths() {
		assert!(decode_lock(&lock_datum(key_owner(), &[1; 27], &[0x0b; 32], None)).is_err());
		assert!(decode_lock(&lock_datum(key_owner(), &POOL, &[0x0b; 31], None)).is_err());
	}

	/// Rule 2, Output, through rule 13: the return address's payment credential holds 28 bytes.
	#[test]
	fn rejects_a_return_address_payment_hash_of_another_length() {
		let returning_to = |payment: PlutusData, stake: PlutusData| {
			decode_lock(&lock_datum_returning_to(
				key_owner(),
				&POOL,
				&[0x0b; 32],
				None,
				constr(0, &[payment, stake]),
			))
		};
		let none = || constr(1, &[]);
		for length in [27, 29, 0] {
			let key = constr(0, &[byte_string(&vec![0x0e; length])]);
			let script = constr(1, &[byte_string(&vec![0x0e; length])]);
			assert!(returning_to(key, none()).is_err(), "a {length}-byte key hash was read");
			assert!(returning_to(script, none()).is_err(), "a {length}-byte script hash was read");
		}
		let key = || constr(0, &[byte_string(&[0x0e; 28])]);
		assert!(returning_to(key(), none()).is_ok());
		assert!(returning_to(constr(1, &[byte_string(&[0x0e; 28])]), none()).is_ok());
		// A stake part, inline or a pointer, is any `StakeCredential`.
		let inline = constr(0, &[constr(0, &[constr(1, &[byte_string(&[0x0f; 28])])])]);
		assert!(returning_to(key(), inline).is_ok());
		let int = |n: u64| PlutusData::new_integer(&BigInt::from(n));
		let pointer = constr(0, &[constr(1, &[int(1), int(2), int(3)])]);
		assert!(returning_to(key(), pointer).is_ok());
	}

	#[test]
	fn rejects_a_return_address_that_is_not_an_address() {
		let returning_to = |return_address: PlutusData| {
			decode_lock(&lock_datum_returning_to(
				key_owner(),
				&POOL,
				&[0x0b; 32],
				None,
				return_address,
			))
		};
		let key = || constr(0, &[byte_string(&[0x0e; 28])]);
		for (what, return_address) in [
			("bytes", byte_string(&[0x0e; 28])),
			("another constructor", constr(1, &[key(), constr(1, &[])])),
			("no stake part", constr(0, &[key()])),
			(
				"a payment credential of 3",
				constr(0, &[constr(2, &[byte_string(&[0x0e; 28])]), constr(1, &[])]),
			),
			("a stake part not an Option", constr(0, &[key(), constr(2, &[])])),
			("a stake credential of 2", constr(0, &[key(), constr(0, &[constr(2, &[key()])])])),
			(
				"a pointer of two",
				constr(
					0,
					&[key(), constr(0, &[constr(1, &[byte_string(&[1]), byte_string(&[2])])])],
				),
			),
		] {
			assert!(returning_to(return_address).is_err(), "{what} was read");
		}
	}

	#[test]
	fn reads_every_action() {
		for (index, expected) in [
			StakingAction::Lock,
			StakingAction::Update,
			StakingAction::Unbond,
			StakingAction::Unlock,
		]
		.into_iter()
		.enumerate()
		{
			assert_eq!(decode_action(&constr(index as u64, &[])), Ok(expected));
		}
		assert!(decode_action(&constr(4, &[])).is_err());
	}
}

mod assembling {
	use super::*;

	fn row(block_no: u32, act: StakingAction) -> LockTxRow {
		LockTxRow {
			block_no: BlockNumber(block_no),
			epoch_no: EpochNumber(10),
			tx_index_in_block: TxIndexInBlock(0),
			tx_hash: [block_no as u8; 32],
			redeemer: Some(action(act)),
			spent_tx_hash: None,
			spent_index: None,
			spent_datum: None,
			created_index: Some(TxIndex(0)),
			created_datum: Some(datum(&POOL, None)),
			created_cnight: Some("500".into()),
		}
	}

	fn spending(mut row: LockTxRow, tx: u8, pool_id: &[u8; 28]) -> LockTxRow {
		row.spent_tx_hash = Some([tx; 32]);
		row.spent_index = Some(TxIndex(0));
		row.spent_datum = Some(datum(pool_id, None));
		row
	}

	#[test]
	fn a_lock_becomes_a_created_lock() {
		let observation =
			assemble_lock_observation(vec![row(1, StakingAction::Lock)], Default::default(), 5, 10);
		let (lock, terms) = observation.events[0].created.clone().unwrap();
		assert_eq!(lock.pool_id, MainchainKeyHash(POOL));
		assert_eq!(lock.utxo, UtxoId::new([1; 32], 0));
		assert_eq!(terms.cnight, 500);
		assert_eq!(observation.next_position, CardanoTxPosition::new(6, 0));
	}

	#[test]
	fn an_unbond_spends_and_creates_nothing() {
		let unbond = spending(row(2, StakingAction::Unbond), 1, &OTHER_POOL);
		let observation = assemble_lock_observation(vec![unbond], Default::default(), 5, 10);
		let event = &observation.events[0];
		assert_eq!(event.spent.unwrap().pool_id, MainchainKeyHash(OTHER_POOL));
		assert_eq!(event.created, None);
	}

	#[test]
	fn a_lock_created_unbonding_is_not_counted() {
		let mut lock = row(1, StakingAction::Lock);
		lock.created_datum = Some(datum(&POOL, Some(1)));
		let observation = assemble_lock_observation(vec![lock], Default::default(), 5, 10);
		assert_eq!(observation.events[0].created, None);
	}

	#[test]
	fn a_lock_created_with_a_short_return_address_hash_is_not_counted() {
		let mut lock = row(1, StakingAction::Lock);
		let return_address = constr(0, &[constr(0, &[byte_string(&[0x0e; 27])]), constr(1, &[])]);
		lock.created_datum = Some(
			lock_datum_returning_to(key_owner(), &POOL, &[0x0b; 32], None, return_address)
				.to_bytes(),
		);
		let observation = assemble_lock_observation(vec![lock], Default::default(), 5, 10);
		assert_eq!(observation.events[0].created, None);
	}

	#[test]
	fn an_unreadable_transaction_stalls_the_cursor_on_it() {
		let mut broken = row(2, StakingAction::Lock);
		broken.redeemer = None;
		let observation = assemble_lock_observation(
			vec![row(1, StakingAction::Lock), broken, row(3, StakingAction::Lock)],
			Default::default(),
			5,
			10,
		);
		assert_eq!(observation.events.len(), 1);
		assert_eq!(observation.next_position, CardanoTxPosition::new(2, 0));
	}

	/// The runtime needs only the spent lock's pool to find it: a datum Midnight would not
	/// take today, such as one with a short reward address, still names it.
	#[test]
	fn a_spent_lock_is_found_by_its_pool_whatever_else_its_datum_holds() {
		let mut update = spending(row(2, StakingAction::Update), 1, &OTHER_POOL);
		update.spent_datum =
			Some(lock_datum(key_owner(), &OTHER_POOL, &[0x0b; 31], None).to_bytes());
		let observation = assemble_lock_observation(vec![update], Default::default(), 5, 10);
		let spent = observation.events[0].spent.unwrap();
		assert_eq!(spent.pool_id, MainchainKeyHash(OTHER_POOL));
		assert_eq!(spent.utxo, UtxoId::new([1; 32], 0));
	}

	/// A spent lock whose pool does not read was never counted: no stall, nothing spent.
	#[test]
	fn a_spent_lock_without_a_readable_pool_was_never_counted() {
		for action in [StakingAction::Update, StakingAction::Unbond, StakingAction::Unlock] {
			let mut spend = spending(row(2, action), 1, &OTHER_POOL);
			spend.spent_datum = Some(constr(0, &[key_owner()]).to_bytes());
			if action != StakingAction::Update {
				spend.created_index = None;
				spend.created_datum = None;
			}
			let observation = assemble_lock_observation(vec![spend], Default::default(), 5, 10);
			assert_eq!(observation.events.len(), 1, "{action:?}");
			assert_eq!(observation.events[0].spent, None, "{action:?}");
			assert_eq!(observation.next_position, CardanoTxPosition::new(6, 0), "{action:?}");
		}
	}

	#[test]
	fn an_update_without_its_spent_lock_stalls() {
		let observation = assemble_lock_observation(
			vec![row(1, StakingAction::Update)],
			Default::default(),
			5,
			10,
		);
		assert!(observation.events.is_empty());
		assert_eq!(observation.next_position, CardanoTxPosition::new(1, 0));
	}

	#[test]
	fn a_full_batch_moves_the_cursor_only_past_its_last_row() {
		// The query reads one row past the limit: row 3 says the batch is full.
		let observation = assemble_lock_observation(
			vec![
				row(1, StakingAction::Lock),
				row(2, StakingAction::Lock),
				row(3, StakingAction::Lock),
			],
			Default::default(),
			5,
			2,
		);
		assert_eq!(observation.events.len(), 2);
		assert_eq!(observation.next_position, CardanoTxPosition::new(2, 1));
	}

	/// Dijkstra sub-transactions share their parent's position. A batch that would end among
	/// them leaves all of them to the next one, which starts at their position.
	#[test]
	fn a_full_batch_does_not_end_among_transactions_sharing_a_position() {
		let sub_tx = |n: u8| LockTxRow { tx_hash: [n; 32], ..row(2, StakingAction::Lock) };
		let observation = assemble_lock_observation(
			vec![row(1, StakingAction::Lock), sub_tx(0x20), sub_tx(0x21)],
			Default::default(),
			5,
			2,
		);
		assert_eq!(observation.events.len(), 1);
		assert_eq!(observation.next_position, CardanoTxPosition::new(1, 1));

		// From there, both are in one batch.
		let observation = assemble_lock_observation(
			vec![sub_tx(0x20), sub_tx(0x21)],
			CardanoTxPosition::new(1, 1),
			5,
			2,
		);
		assert_eq!(observation.events.len(), 2);
		assert!(observation.events.iter().all(|e| e.position == CardanoTxPosition::new(2, 0)));
		assert_eq!(observation.next_position, CardanoTxPosition::new(6, 0));
	}
}

/// Inserts db-sync rows for lock transactions.
struct Chain {
	pool: PgPool,
	next_id: i64,
}

impl Chain {
	async fn new(pool: PgPool) -> Self {
		sqlx::query("INSERT INTO stake_address (id, script_hash) VALUES (1, $1), (2, $2)")
			.bind(&SCRIPT[..])
			.bind(&[0x99u8; 28][..])
			.execute(&pool)
			.await
			.unwrap();
		sqlx::query(
			"INSERT INTO multi_asset (id, policy, name) VALUES (1, $1, ''), (2, $2, 'NIGHT')",
		)
		.bind(&SCRIPT[..])
		.bind(&CNIGHT_POLICY[..])
		.execute(&pool)
		.await
		.unwrap();
		for (id, block_no, epoch) in [(1i64, 100i32, 10i32), (2, 101, 10), (3, 102, 11)] {
			sqlx::query("INSERT INTO block (id, hash, epoch_no, block_no) VALUES ($1, $2, $3, $4)")
				.bind(id)
				.bind(&[block_no as u8; 32][..])
				.bind(epoch)
				.bind(block_no)
				.execute(&pool)
				.await
				.unwrap();
		}
		Self { pool, next_id: 1 }
	}

	fn id(&mut self) -> i64 {
		self.next_id += 1;
		self.next_id
	}

	async fn exec(&self, sql: &str, binds: &[i64]) {
		let mut query = sqlx::query(sql);
		for b in binds {
			query = query.bind(*b);
		}
		query.execute(&self.pool).await.unwrap();
	}

	/// A transaction with hash `[tx; 32]` in block `block_id`, returning its id.
	async fn tx(&mut self, tx: u8, block_id: i64, index: i32, valid: bool) -> i64 {
		let id = self.id();
		sqlx::query(
			"INSERT INTO tx (id, hash, block_id, block_index, valid_contract) VALUES ($1, $2, $3, $4, $5)",
		)
		.bind(id)
		.bind(&[tx; 32][..])
		.bind(block_id)
		.bind(index)
		.bind(valid)
		.execute(&self.pool)
		.await
		.unwrap();
		id
	}

	async fn withdraw(&mut self, tx_id: i64, stake_address: i64, act: StakingAction) {
		let (data, redeemer, withdrawal) = (self.id(), self.id(), self.id());
		sqlx::query("INSERT INTO redeemer_data (id, bytes) VALUES ($1, $2)")
			.bind(data)
			.bind(action(act))
			.execute(&self.pool)
			.await
			.unwrap();
		self.exec("INSERT INTO redeemer (id, redeemer_data_id) VALUES ($1, $2)", &[redeemer, data])
			.await;
		self.exec(
			"INSERT INTO withdrawal (id, addr_id, tx_id, redeemer_id) VALUES ($1, $2, $3, $4)",
			&[withdrawal, stake_address, tx_id, redeemer],
		)
		.await;
	}

	/// An output of `tx_id` at the script carrying `datum`, the lock token and `cnight`.
	async fn lock_output(&mut self, tx_id: i64, datum_bytes: Vec<u8>, cnight: i64) -> i64 {
		let (out, datum_id) = (self.id(), self.id());
		let hash = [datum_id as u8; 32];
		sqlx::query("INSERT INTO datum (id, hash, bytes) VALUES ($1, $2, $3)")
			.bind(datum_id)
			.bind(&hash[..])
			.bind(datum_bytes)
			.execute(&self.pool)
			.await
			.unwrap();
		sqlx::query(
			"INSERT INTO tx_out (id, tx_id, index, payment_cred, data_hash) VALUES ($1, $2, 0, $3, $4)",
		)
		.bind(out)
		.bind(tx_id)
		.bind(&SCRIPT[..])
		.bind(&hash[..])
		.execute(&self.pool)
		.await
		.unwrap();
		let token = self.id();
		self.exec(
			"INSERT INTO ma_tx_out (id, quantity, tx_out_id, ident) VALUES ($1, 1, $2, 1)",
			&[token, out],
		)
		.await;
		if cnight > 0 {
			let id = self.id();
			self.exec(
				"INSERT INTO ma_tx_out (id, quantity, tx_out_id, ident) VALUES ($1, $2, $3, 2)",
				&[id, cnight, out],
			)
			.await;
		}
		out
	}

	async fn spend(&mut self, tx_id: i64, out_tx_id: i64) {
		let id = self.id();
		self.exec(
			"INSERT INTO tx_in (id, tx_in_id, tx_out_id, tx_out_index) VALUES ($1, $2, $3, 0)",
			&[id, tx_id, out_tx_id],
		)
		.await;
	}
}

#[tokio::test]
async fn reads_lock_transactions_from_db_sync() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	let mut chain = Chain::new(pool.clone()).await;

	// Block 100: a Lock, then a transaction withdrawing from another script.
	let lock = chain.tx(1, 1, 0, true).await;
	chain.withdraw(lock, 1, StakingAction::Lock).await;
	chain.lock_output(lock, datum(&POOL, None), 700).await;
	let other = chain.tx(2, 1, 1, true).await;
	chain.withdraw(other, 2, StakingAction::Lock).await;

	// Block 101: an Update to another pool, then one that failed phase 2.
	let update = chain.tx(3, 2, 0, true).await;
	chain.withdraw(update, 1, StakingAction::Update).await;
	chain.spend(update, lock).await;
	chain.lock_output(update, datum(&OTHER_POOL, None), 900).await;
	let failed = chain.tx(4, 2, 1, false).await;
	chain.withdraw(failed, 1, StakingAction::Lock).await;

	// Block 102, epoch 11: an Unbond and the Unlock of its output.
	let unbond = chain.tx(5, 3, 0, true).await;
	chain.withdraw(unbond, 1, StakingAction::Unbond).await;
	chain.spend(unbond, update).await;
	chain.lock_output(unbond, datum(&OTHER_POOL, Some(1)), 900).await;
	let unlock = chain.tx(6, 3, 1, true).await;
	chain.withdraw(unlock, 1, StakingAction::Unlock).await;
	chain.spend(unlock, unbond).await;

	let source = CandidatesDataSourceImpl::new(pool, None).await.unwrap();
	let observation = source
		.get_lock_events(&validator_address(), Default::default(), &McBlockHash([102; 32]), 10)
		.await
		.unwrap();

	let summary: Vec<_> = observation
		.events
		.iter()
		.map(|e| {
			(
				e.position,
				e.mc_epoch.0,
				e.action,
				e.spent.map(|s| (s.pool_id.0[0], s.utxo.tx_hash.0[0])),
				e.created.as_ref().map(|(l, t)| (l.pool_id.0[0], l.utxo.tx_hash.0[0], t.cnight)),
			)
		})
		.collect();
	assert_eq!(
		summary,
		vec![
			(CardanoTxPosition::new(100, 0), 10, StakingAction::Lock, None, Some((0x70, 1, 700))),
			(
				CardanoTxPosition::new(101, 0),
				10,
				StakingAction::Update,
				Some((0x70, 1)),
				Some((0x71, 3, 900))
			),
			(CardanoTxPosition::new(102, 0), 11, StakingAction::Unbond, Some((0x71, 3)), None),
			(CardanoTxPosition::new(102, 1), 11, StakingAction::Unlock, Some((0x71, 5)), None),
		]
	);
	assert_eq!(observation.next_position, CardanoTxPosition::new(103, 0));
	assert_eq!(observation.read_through_epoch, Some(McEpochNumber(11)));
}
