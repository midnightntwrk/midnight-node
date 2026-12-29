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

//! The registration queries, run against a db-sync schema.
//!
//! Each test starts its own Postgres container (see [`crate::test_db`]), so
//! these need a running Docker.
//!
//! The fixtures in `testdata/candidate-registrations` are what the queries are
//! stated against: Cardano blocks holding the NIGHT registration set's
//! transactions, interleaved with the near misses that must not be read as
//! events.

use super::*;
use midnight_primitives_candidate_registrations::{
	CROSS_CHAIN_PUBLIC_KEY_LEN, CROSS_CHAIN_SIGNATURE_LEN, CandidateKey, CrossChainPublicKeyBytes,
	CrossChainSignatureBytes, RegistrationDatum, RegistrationInvalidReason, RegistrationNode,
	RewardAddressBytes,
};
use sqlx::PgPool;

use super::cached;

const MIGRATIONS: &str = "./testdata/candidate-registrations";

/// Enterprise script address of the candidates validator. Its script hash,
/// `[0xa1; 28]`, is also the Registration Token's policy id.
const VALIDATOR_ADDRESS: &str = "addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml";
/// Another validator, whose script hash `[0xb2; 28]` is the policy of the
/// fixtures' other token.
const OTHER_VALIDATOR_ADDRESS: &str =
	"addr_test1wzet9v4jk2et9v4jk2et9v4jk2et9v4jk2et9v4jk2et9vsgm9unz";
/// Past every fixture block, so a query bounded by it sees all of them.
const TIP: u32 = 105;
/// More than the fixtures hold, so a query bounded by it is bounded by the tip.
const NO_LIMIT: u32 = 100;

async fn source(pool: PgPool) -> CandidatesDataSourceImpl {
	CandidatesDataSourceImpl::new(pool, None).await.unwrap()
}

/// The hash of the fixture block with this number, as `get_registrations`
/// takes its upper bound.
fn block_hash(block_no: u32) -> McBlockHash {
	McBlockHash([u8::try_from(block_no % 256).unwrap(); 32])
}

fn position(block_no: u32, tx_index_in_block: u32) -> CardanoTxPosition {
	CardanoTxPosition::new(block_no, tx_index_in_block)
}

fn utxo(tx_hash_byte: u8, index: u16) -> UtxoId {
	UtxoId { tx_hash: McTxHash([tx_hash_byte; 32]), index: UtxoIndex(index) }
}

fn key(id: [u8; 4], byte: u8) -> CandidateKey {
	CandidateKey {
		id,
		bytes: vec![byte; 32].try_into().unwrap(),
		proof: vec![byte; 64].try_into().unwrap(),
	}
}

/// The registration a fixture node carries: pool `pool_byte` with cross-chain
/// key (`crch`) `crch_byte`, and every other byte as the fixtures write it.
fn datum(pool_byte: u8, crch_byte: u8, keys: Vec<CandidateKey>) -> RegistrationDatum {
	RegistrationDatum {
		pool_id: MainchainKeyHash([pool_byte; 28]),
		cross_chain_pub_key: CrossChainPublicKeyBytes([crch_byte; CROSS_CHAIN_PUBLIC_KEY_LEN]),
		cross_chain_signature: CrossChainSignatureBytes([0x44; CROSS_CHAIN_SIGNATURE_LEN]),
		keys: keys.try_into().unwrap(),
		reward_address: RewardAddressBytes([0x0f; 32]),
		fixed_cost: 340_000_000,
		// The CBOR of the empty map every fixture node carries.
		attributes: vec![0xa0].try_into().unwrap(),
	}
}

/// `Create`, whose anchor — the Tail, at output 1 — is not an event.
fn pool_a_activates() -> ObservedRegistration {
	ObservedRegistration {
		position: position(100, 0),
		mc_epoch: McEpochNumber(19),
		utxo: utxo(0xe8, 0),
		event: RegistrationEvent::Registered(RegistrationNode::Readable(datum(
			0x0a,
			0x3a,
			vec![key(*b"aura", 0x71), key(*b"gran", 0x72)],
		))),
	}
}

/// `Deactivate` of pool B's registration, named by its crch; output 1, pool
/// D's node as the pool anchor, is not an event.
fn pool_b_inactivates() -> ObservedRegistration {
	ObservedRegistration {
		position: position(101, 3),
		mc_epoch: McEpochNumber(19),
		utxo: utxo(0xeb, 0),
		event: RegistrationEvent::Deactivated { crch_hash: CrchHash::of(&[0x3b; 33]) },
	}
}

/// `Update`, in the first block of epoch 20.
fn pool_c_activates() -> ObservedRegistration {
	ObservedRegistration {
		position: position(103, 2),
		mc_epoch: McEpochNumber(20),
		utxo: utxo(0xed, 0),
		event: RegistrationEvent::Registered(RegistrationNode::Readable(datum(
			0x0c,
			0x3c,
			vec![key(*b"gran", 0x73)],
		))),
	}
}

async fn registrations(
	pool: PgPool,
	start: CardanoTxPosition,
	up_to_block: u32,
	limit: u32,
) -> RegistrationsObservation {
	source(pool)
		.await
		.get_registrations(VALIDATOR_ADDRESS, start, &block_hash(up_to_block), limit)
		.await
		.unwrap()
}

#[tokio::test]
async fn reads_deposits_in_cardano_order_ignoring_everything_else() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// Everything up to the undecodable deposit in block 104: the token-less
	// output, the token at another address and the token of another policy are
	// all passed over, and pool B's second token-bearing output does not
	// become a second deposit for the one transaction that paid it.
	let observed = registrations(pool, position(0, 0), TIP, NO_LIMIT).await;

	assert_eq!(
		observed.registrations,
		vec![pool_a_activates(), pool_b_inactivates(), pool_c_activates()]
	);
	assert_eq!(observed.next_position, position(104, 0));
	assert_eq!(observed.read_through_epoch, Some(McEpochNumber(20)), "block 103 opens epoch 20");
}

#[tokio::test]
async fn starts_at_the_cursor() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// The cursor sits on pool B's transaction, which has not been applied yet.
	let observed = registrations(pool, position(101, 3), TIP, NO_LIMIT).await;

	assert_eq!(observed.registrations, vec![pool_b_inactivates(), pool_c_activates()]);
}

/// Db-sync stores a Dijkstra sub-transaction as its own `tx` row with its
/// parent's `block_index`: a second deposit at pool C's position, hashing
/// below it, with pool F's node. Real db-sync has no unique index on
/// `(block_id, block_index)`; the fixture schema does.
async fn add_sub_tx_at_pool_c_position(pool: &PgPool) {
	sqlx::raw_sql(
		"
ALTER TABLE tx DROP CONSTRAINT unique_tx_block_index;
INSERT INTO tx ( id , hash , block_id , block_index , out_sum , fee , deposit , size , valid_contract , script_size )
	VALUES ( 1010 , decode('dcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdc','hex') , 4 , 2 , 0 , 0 , 0 , 0 , TRUE , 0 );
INSERT INTO tx_out ( id , tx_id , index , address , address_raw , address_has_script , payment_cred , stake_address_id , value , data_hash )
	VALUES ( 2020 , 1010 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') );
INSERT INTO ma_tx_out ( id , quantity , tx_out_id , ident ) VALUES ( 3020 , 1 , 2020 , 1 );
",
	)
	.execute(pool)
	.await
	.unwrap();
}

#[tokio::test]
async fn reads_every_deposit_at_a_position_shared_by_sub_transactions() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	add_sub_tx_at_pool_c_position(&pool).await;
	let sub_tx = ObservedRegistration {
		position: position(103, 2),
		mc_epoch: McEpochNumber(20),
		utxo: utxo(0xdc, 0),
		event: RegistrationEvent::Registered(RegistrationNode::Readable(datum(
			0x0f,
			0x3f,
			vec![key(*b"gran", 0x74)],
		))),
	};

	// Both, in hash order: one transaction is one deposit, whatever its position.
	let observed = registrations(pool.clone(), position(103, 0), 103, NO_LIMIT).await;
	assert_eq!(observed.registrations, vec![sub_tx.clone(), pool_c_activates()]);

	// A batch that would end between them leaves both to the next one.
	let observed = registrations(pool.clone(), position(101, 4), 103, 1).await;
	assert_eq!(observed.registrations, vec![]);
	assert_eq!(observed.next_position, position(101, 4));
	let observed = registrations(pool, position(101, 4), 103, 2).await;
	assert_eq!(observed.registrations, vec![sub_tx, pool_c_activates()]);
}

/// Every node holds one token of the set's policy with the empty asset name (MIP
/// rule 9, Nodes). An output at the address with a token of that policy under
/// another name is not a node, even with a node's datum.
#[tokio::test]
async fn a_token_of_the_policy_with_a_name_is_not_a_node() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	sqlx::raw_sql(
		"
INSERT INTO multi_asset ( id , policy , name , fingerprint )
	VALUES ( 3 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , decode('6e616d6564','hex') , 'named' );
INSERT INTO tx ( id , hash , block_id , block_index , out_sum , fee , deposit , size , valid_contract , script_size )
	VALUES ( 1011 , decode('dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd','hex') , 2 , 2 , 0 , 0 , 0 , 0 , TRUE , 0 );
INSERT INTO tx_out ( id , tx_id , index , address , address_raw , address_has_script , payment_cred , stake_address_id , value , data_hash )
	VALUES ( 2021 , 1011 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') );
INSERT INTO ma_tx_out ( id , quantity , tx_out_id , ident ) VALUES ( 3021 , 1 , 2021 , 3 );
",
	)
	.execute(&pool)
	.await
	.unwrap();

	// From the named token's position through block 101: only pool B's deposit.
	let observed = registrations(pool, position(101, 2), 101, NO_LIMIT).await;
	assert_eq!(observed.registrations, vec![pool_b_inactivates()]);
}

#[tokio::test]
async fn skips_what_the_cursor_has_passed() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// One past pool B's transaction, which is where applying it leaves the
	// cursor. Earlier transactions of the same block stay behind it.
	let observed = registrations(pool, position(101, 4), TIP, NO_LIMIT).await;

	assert_eq!(observed.registrations, vec![pool_c_activates()]);
}

#[tokio::test]
async fn stops_at_the_requested_block() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// The caller's Cardano tip is block 101, so block 103's deposit is not yet
	// visible and the cursor stops just past 101.
	let observed = registrations(pool, position(0, 0), 101, NO_LIMIT).await;

	assert_eq!(observed.registrations, vec![pool_a_activates(), pool_b_inactivates()]);
	assert_eq!(observed.next_position, position(102, 0));
	assert_eq!(observed.read_through_epoch, Some(McEpochNumber(19)));
}

#[tokio::test]
async fn a_full_batch_advances_only_past_what_it_carries() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	let observed = registrations(pool, position(0, 0), TIP, 2).await;

	assert_eq!(observed.registrations, vec![pool_a_activates(), pool_b_inactivates()]);
	assert_eq!(observed.next_position, position(101, 4));
	// Block 101 may hold more deposits, so only block 100 has been read in full.
	assert_eq!(observed.read_through_epoch, Some(McEpochNumber(19)));
}

#[tokio::test]
async fn an_undecodable_deposit_stalls_the_cursor_on_itself() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// Block 104's deposit carries a datum this node has no decoder for. The
	// three before it are still handed over, and the cursor stops *at* the bad
	// one rather than stepping over it, so block 105's deposit waits.
	let observed = registrations(pool.clone(), position(0, 0), TIP, NO_LIMIT).await;

	assert_eq!(
		observed.registrations,
		vec![pool_a_activates(), pool_b_inactivates(), pool_c_activates()]
	);
	assert_eq!(observed.next_position, position(104, 0));

	let stuck = registrations(pool, observed.next_position, TIP, NO_LIMIT).await;
	assert_eq!(stuck.registrations, vec![]);
	assert_eq!(stuck.next_position, position(104, 0));
}

#[tokio::test]
async fn the_token_filter_discriminates_by_policy() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// Block 102 holds an output at the validator address carrying a token of
	// another policy, over a datum that would decode perfectly well. The same
	// transaction pays that token to the validator whose script *is* that
	// policy, and asking there finds it — which is what makes its absence from
	// every query above a filter rather than a coincidence.
	let observed = source(pool)
		.await
		.get_registrations(OTHER_VALIDATOR_ADDRESS, position(0, 0), &block_hash(TIP), NO_LIMIT)
		.await
		.unwrap();

	assert_eq!(
		observed.registrations.iter().map(|r| r.position).collect::<Vec<_>>(),
		vec![position(102, 0)]
	);
}

#[tokio::test]
async fn the_cursor_never_moves_backwards() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// A node whose Cardano tip lags the cursor — because another node's
	// observation was already applied past it — must not rewind it.
	let ahead = position(104, 0);
	let observed = registrations(pool, ahead, 101, NO_LIMIT).await;

	assert_eq!(observed.registrations, vec![]);
	assert_eq!(observed.next_position, ahead);
}

#[tokio::test]
async fn a_drained_tip_is_observed_again_without_touching_the_database() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// Steady state: block 103 is the Cardano tip for a run of Midnight blocks,
	// the first of which drains it and leaves the cursor at (104, 0). Every
	// later block in that run asks the same question and must be answered
	// without a query.
	//
	// The fixtures are dropped between the two calls to prove it. A second
	// call that reached db-sync at all — for the deposits, or merely to
	// resolve the tip's block number — would fail instead of answering.
	let source = source(pool.clone()).await;
	let drained = source
		.get_registrations(VALIDATOR_ADDRESS, position(0, 0), &block_hash(103), NO_LIMIT)
		.await
		.unwrap();
	assert_eq!(drained.next_position, position(104, 0));

	sqlx::query("DROP TABLE ma_tx_out, multi_asset, tx_out, datum, tx, block CASCADE")
		.execute(&pool)
		.await
		.unwrap();

	let observed = source
		.get_registrations(VALIDATOR_ADDRESS, drained.next_position, &block_hash(103), NO_LIMIT)
		.await
		.expect("a cursor past the tip is answered from memory");

	assert_eq!(observed.registrations, vec![]);
	assert_eq!(observed.next_position, drained.next_position);
}

#[tokio::test]
async fn an_unknown_tip_is_an_error() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	let result = source(pool)
		.await
		.get_registrations(VALIDATOR_ADDRESS, position(0, 0), &McBlockHash([0xff; 32]), NO_LIMIT)
		.await;

	assert!(result.is_err(), "a tip db-sync has never seen cannot bound a query");
}

/// The caching wrapper, with no gap between the chain's last block and the
/// last one it considers stable — the fixtures are all stable history.
async fn cached_source(pool: PgPool) -> cached::CandidateDataSourceCached {
	cached::CandidateDataSourceCached::new(source(pool).await, 8, 0)
}

#[tokio::test]
async fn the_read_ahead_buffer_reports_the_epoch_read_through_like_the_query() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	let cached = cached_source(pool.clone()).await;
	let direct = source(pool).await;

	for (start, up_to) in [(position(0, 0), 101), (position(102, 0), TIP)] {
		let from_buffer = cached
			.get_registrations(VALIDATOR_ADDRESS, start, &block_hash(up_to), NO_LIMIT)
			.await
			.unwrap();
		let from_query = direct
			.get_registrations(VALIDATOR_ADDRESS, start, &block_hash(up_to), NO_LIMIT)
			.await
			.unwrap();

		assert_eq!(from_buffer, from_query);
		assert!(from_buffer.read_through_epoch.is_some());
	}
}

#[tokio::test]
async fn a_replay_reads_past_the_blocks_it_is_replaying() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// A replaying node names Cardano references far behind where Cardano is,
	// and reading to where Cardano *is* answers the whole replay from one query.
	//
	// Every table is dropped after the first block's question, to prove the
	// rest of the replay never goes back to db-sync, neither for the deposits
	// nor to resolve each replayed block's Cardano reference.
	let source = cached_source(pool.clone()).await;

	let first = source
		.get_registrations(VALIDATOR_ADDRESS, position(0, 0), &block_hash(100), NO_LIMIT)
		.await
		.unwrap();
	assert_eq!(first.registrations, vec![pool_a_activates()]);
	assert_eq!(first.next_position, position(101, 0));

	sqlx::query("DROP TABLE ma_tx_out, multi_asset, tx_out, datum, tx, block CASCADE")
		.execute(&pool)
		.await
		.unwrap();

	let replayed = |start, tip| {
		let source = &source;
		async move {
			source
				.get_registrations(VALIDATOR_ADDRESS, start, &block_hash(tip), NO_LIMIT)
				.await
				.expect("the replay is served from the buffer")
		}
	};

	// The Cardano reference advances block by block, and each answer is cut
	// off at it even though the buffer holds more.
	let second = replayed(first.next_position, 102).await;
	assert_eq!(second.registrations, vec![pool_b_inactivates()]);
	assert_eq!(second.next_position, position(103, 0));
	assert_eq!(second.read_through_epoch, Some(McEpochNumber(19)), "from the buffer, too");

	let third = replayed(second.next_position, 103).await;
	assert_eq!(third.registrations, vec![pool_c_activates()]);
	assert_eq!(third.next_position, position(104, 0));

	// A deposit the buffer holds but cannot decode stalls the replay where it
	// sits, exactly as it would have had it been read one block at a time.
	let stalled = replayed(third.next_position, 105).await;
	assert_eq!(stalled.registrations, vec![]);
	assert_eq!(stalled.next_position, position(104, 0));
}

#[tokio::test]
async fn a_buffered_batch_stops_at_the_limit() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	let source = cached_source(pool.clone()).await;

	let batch = source
		.get_registrations(VALIDATOR_ADDRESS, position(0, 0), &block_hash(TIP), 1)
		.await
		.unwrap();

	// One deposit, and a cursor that advances only past it — the buffer holds
	// the rest, but the caller asked for one.
	assert_eq!(batch.registrations, vec![pool_a_activates()]);
	assert_eq!(batch.next_position, position(100, 1));
}

#[tokio::test]
async fn buffering_does_not_change_any_answer() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// Everything the buffer does is invisible: for every cursor, tip and
	// limit the fixtures can be asked about, it answers what a query bounded
	// by that tip alone would have.
	let buffered = cached_source(pool.clone()).await;
	let direct = source(pool).await;

	for tip in [100, 101, 102, 103, 104, TIP] {
		for start in [position(0, 0), position(100, 1), position(101, 3), position(104, 0)] {
			for limit in [0, 1, 2, NO_LIMIT] {
				let expected = direct
					.get_registrations(VALIDATOR_ADDRESS, start, &block_hash(tip), limit)
					.await
					.unwrap();
				let actual = buffered
					.get_registrations(VALIDATOR_ADDRESS, start, &block_hash(tip), limit)
					.await
					.unwrap();

				assert_eq!(actual, expected, "at tip {tip}, from {start}, limit {limit}");
			}
		}
	}
}

#[tokio::test]
async fn moving_the_validator_empties_the_buffer() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// A runtime upgrade can move the validator address, and with it the
	// Registration policy; the buffer must then go rather than be consulted
	// and declined.
	let source = cached_source(pool.clone()).await;

	let under_old_policy = source
		.get_registrations(VALIDATOR_ADDRESS, position(0, 0), &block_hash(TIP), NO_LIMIT)
		.await
		.unwrap();
	assert_eq!(
		under_old_policy.registrations,
		vec![pool_a_activates(), pool_b_inactivates(), pool_c_activates()]
	);

	let under_new_policy = source
		.get_registrations(OTHER_VALIDATOR_ADDRESS, position(0, 0), &block_hash(TIP), NO_LIMIT)
		.await
		.unwrap();

	// Only the one output that carries the other policy, read afresh.
	assert_eq!(
		under_new_policy.registrations.iter().map(|r| r.position).collect::<Vec<_>>(),
		vec![position(102, 0)]
	);

	// And the buffer now holds that policy's deposits, not the old one's.
	let moved_back = source
		.get_registrations(VALIDATOR_ADDRESS, position(0, 0), &block_hash(TIP), NO_LIMIT)
		.await
		.unwrap();
	assert_eq!(moved_back, under_old_policy);
}

#[tokio::test]
async fn a_datum_that_cannot_be_read_stalls_like_any_other() {
	// The validator address is permissionless, so a deposit can carry a datum
	// that is not merely undecodable but unreadable — db-sync stores it, and
	// nothing can get it out of the row as Plutus data. Block 106 holds one:
	// sixty-four nested lists, which reaches serde_json's nesting limit.
	//
	// It has to stall where it sits, like a datum this node has no decoder
	// for. Letting the row's own decoding fail would take the whole query
	// with it, which loses the deposits before it as well and names no
	// position for an operator to look at.
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;

	let observed = registrations(pool, position(105, 0), 106, NO_LIMIT).await;

	assert_eq!(
		observed.registrations.iter().map(|r| r.position).collect::<Vec<_>>(),
		vec![position(105, 0)]
	);
	assert_eq!(observed.next_position, position(106, 0));
}

#[tokio::test]
async fn a_validator_address_without_a_script_hash_is_an_error() {
	let (pool, _db) = crate::test_db::test_db(MIGRATIONS).await;
	// An enterprise address whose payment credential is a key hash names no
	// script, so there is no policy to filter by.
	let key_hash_address = "addr_test1vrxumnwdehxumnwdehxumnwdehxumnwdehxumnwdehxumng5y82j7";

	let result = source(pool)
		.await
		.get_registrations(key_hash_address, position(0, 0), &block_hash(TIP), NO_LIMIT)
		.await;

	assert!(result.is_err());
}

#[test]
fn the_policy_id_is_the_validator_script_hash() {
	assert_eq!(super::registration_policy_id(VALIDATOR_ADDRESS).unwrap(), PolicyId([0xa1; 28]));
	assert_eq!(
		super::registration_policy_id(OTHER_VALIDATOR_ADDRESS).unwrap(),
		PolicyId([0xb2; 28])
	);
}

/// What `assemble_observation` makes of rows, without a database: the cases a
/// well-behaved fixture would have to fake the contract to produce.
mod interpretation {
	use super::*;
	use crate::db::DbDatum;
	use cardano_serialization_lib::PlutusData;
	use db_model::RegistrationDepositRow;
	use db_sync_sqlx::{TxIndex, TxIndexInBlock};
	use registration_datum::encode;

	fn row(tx_index_in_block: u32, output: PlutusData) -> RegistrationDepositRow {
		RegistrationDepositRow {
			block_no: BlockNumber(100),
			epoch_no: EpochNumber(19),
			tx_index_in_block: TxIndexInBlock(tx_index_in_block),
			utxo_tx_hash: [tx_index_in_block as u8; 32],
			utxo_index: TxIndex(0),
			datum_bytes: Some(output.to_bytes()),
			datum: Some(DbDatum(output)),
		}
	}

	fn assemble(rows: Vec<RegistrationDepositRow>, limit: u32) -> RegistrationsObservation {
		assemble_observation(rows, position(100, 0), 100, limit)
	}

	fn pool(byte: u8) -> RegistrationDatum {
		datum(byte, byte | 0x30, vec![key(*b"gran", byte)])
	}

	#[test]
	fn a_reserved_node_at_output_0_is_not_an_event() {
		let observed = assemble(vec![row(0, encode::reserved(&[3; 33]))], NO_LIMIT);

		assert_eq!(observed.registrations, vec![]);
		assert_eq!(observed.next_position, position(101, 0));
	}

	#[test]
	fn init_is_not_an_event_but_the_cursor_passes_it() {
		let observed =
			assemble(vec![row(0, encode::tail()), row(1, encode::active(&pool(1)))], NO_LIMIT);

		assert_eq!(
			observed.registrations.iter().map(|r| r.event.clone()).collect::<Vec<_>>(),
			vec![RegistrationEvent::Registered(RegistrationNode::Readable(pool(1)))]
		);
		assert_eq!(observed.next_position, position(101, 0));
	}

	#[test]
	fn a_full_batch_ending_in_init_advances_past_it() {
		// The limit counts transactions, and the cursor follows the last one
		// read, even when it produced no event. The query reads one row past the
		// limit: the third says the batch is full.
		let observed = assemble(
			vec![
				row(0, encode::active(&pool(1))),
				row(1, encode::tail()),
				row(2, encode::active(&pool(2))),
			],
			2,
		);

		assert_eq!(observed.registrations.len(), 1);
		assert_eq!(observed.next_position, position(100, 2));
	}

	/// Dijkstra sub-transactions share their parent's position. A batch that
	/// would end among them leaves all of them to the next one.
	#[test]
	fn a_full_batch_does_not_end_among_transactions_sharing_a_position() {
		let sub_tx = |n: u8, byte| RegistrationDepositRow {
			utxo_tx_hash: [n; 32],
			..row(1, encode::active(&pool(byte)))
		};
		let observed =
			assemble(vec![row(0, encode::active(&pool(1))), sub_tx(0x20, 2), sub_tx(0x21, 3)], 2);
		assert_eq!(observed.registrations.len(), 1);
		assert_eq!(observed.next_position, position(100, 1));

		let observed =
			assemble_observation(vec![sub_tx(0x20, 2), sub_tx(0x21, 3)], position(100, 1), 100, 2);
		assert_eq!(observed.registrations.len(), 2);
		assert!(observed.registrations.iter().all(|r| r.position == position(100, 1)));
		assert_eq!(observed.next_position, position(101, 0));
	}

	#[test]
	fn unreadable_keys_register_the_pool_as_malformed() {
		let mut fields = encode::registration_fields(&pool(1));
		fields[7] = encode::byte_string(b"not a map");

		let observed = assemble(vec![row(0, encode::constr(2, &fields))], NO_LIMIT);

		assert_eq!(
			observed.registrations[0].event,
			RegistrationEvent::Registered(RegistrationNode::Malformed {
				reason: RegistrationInvalidReason::MalformedDatum,
				pool_id: MainchainKeyHash([1; 28]),
				crch_hash: pool(1).crch_hash(),
				terms: Some(pool(1).terms()),
			})
		);
	}

	#[test]
	fn a_deactivation_is_named_by_the_crch_its_node_keeps() {
		let deactivated = pool(2);
		let observed =
			assemble(vec![row(0, encode::inactive(&deactivated.cross_chain_pub_key.0))], NO_LIMIT);

		assert_eq!(
			observed.registrations[0].event,
			RegistrationEvent::Deactivated { crch_hash: deactivated.crch_hash() }
		);
	}

	#[test]
	fn a_malformed_registration_keeps_its_crch_for_deactivation() {
		// Midnight reads a 33-byte crch; the validator takes any length, so a
		// crch of another one makes the registration malformed, but still
		// deactivatable.
		let mut fields = encode::registration_fields(&pool(1));
		fields[1] = encode::byte_string(&[7; 32]);

		let observed = assemble(vec![row(0, encode::constr(2, &fields))], NO_LIMIT);

		assert_eq!(
			observed.registrations[0].event,
			RegistrationEvent::Registered(RegistrationNode::Malformed {
				reason: RegistrationInvalidReason::MalformedDatum,
				pool_id: MainchainKeyHash([1; 28]),
				crch_hash: CrchHash::of(&[7; 32]),
				terms: Some(pool(1).terms()),
			})
		);
	}

	#[test]
	fn a_crch_of_any_length_neither_stalls_registration_nor_deactivation() {
		// MIP rule 9: the contract bounds only the whole datum
		// (NODE_DATUM_MAX), not crch. A long one is the registrant's error.
		let long_crch = vec![7; 4_000];
		let mut fields = encode::registration_fields(&pool(1));
		fields[1] = encode::byte_string(&long_crch);

		let observed = assemble(
			vec![row(0, encode::constr(2, &fields)), row(1, encode::inactive(&long_crch))],
			NO_LIMIT,
		);

		assert_eq!(
			observed.registrations.iter().map(|r| r.event.clone()).collect::<Vec<_>>(),
			vec![
				RegistrationEvent::Registered(RegistrationNode::Malformed {
					reason: RegistrationInvalidReason::MalformedDatum,
					pool_id: MainchainKeyHash([1; 28]),
					crch_hash: CrchHash::of(&long_crch),
					terms: Some(pool(1).terms()),
				}),
				RegistrationEvent::Deactivated { crch_hash: CrchHash::of(&long_crch) },
			]
		);
	}
}
