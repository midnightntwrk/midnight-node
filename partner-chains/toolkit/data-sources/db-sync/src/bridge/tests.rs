extern crate alloc;

use crate::block::BlocksCache;
use crate::bridge::cache::CachedTokenBridgeDataSourceImpl;
use crate::{BlockDataSourceImpl, DbSyncBlockDataSourceConfig, TokenBridgeDataSourceImpl};
use chrono::TimeDelta;
use db_sync_sqlx::BlockNumber;
use hex_literal::hex;
use sidechain_domain::byte_string::ByteString;
use sidechain_domain::mainchain_epoch::{Duration, MainchainEpochConfig, Timestamp};
use sidechain_domain::{
	AssetName, MainchainAddress, McBlockHash, McBlockNumber, McTxHash, PolicyId, UtxoId, UtxoIndex,
};
use sp_partner_chains_bridge::{
	BridgeDataCheckpoint, BridgeTransferV1, MainChainScripts, ReserveClassification,
	ReserveRelease, ReserveRewardState, ReserveSpendKind, TokenBridgeDataSource, TransferRecipient,
};
use sqlx::PgPool;
use std::str::FromStr;
use std::sync::Arc;
use time_source::MockedTimeSource;

fn token_policy_id() -> PolicyId {
	PolicyId(hex!("500000000000000000000000000000000000434845434b504f494e69"))
}

fn token_asset_name() -> AssetName {
	AssetName(b"native token".to_vec().try_into().unwrap())
}

fn illiquid_circulation_supply_validator_address() -> MainchainAddress {
	MainchainAddress::from_str("ics address").unwrap()
}

fn reserve_validator_address() -> MainchainAddress {
	MainchainAddress::from_str("reserve address").unwrap()
}

fn block_2_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000002"))
}

fn block_3_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000003"))
}

fn block_4_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000004"))
}

fn block_8_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000008"))
}

fn block_9_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000009"))
}

fn init_ics_tx_hash() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000001"))
}

/// A reserve transfer of a transaction without a Reserve state UTXO, as before `reserve_logic_v2`
fn reserve_without_state(
	block_hash: McBlockHash,
	block_number: u32,
) -> TransferRecipient<ByteString> {
	TransferRecipient::Reserve {
		release: ReserveRelease {
			cardano_block_hash: block_hash,
			cardano_block_number: block_number,
			reserve_input: None,
			state_before: None,
			state_after: None,
			kind: ReserveSpendKind::Release,
		},
	}
}

fn reserve_v2_init_tx() -> McTxHash {
	McTxHash(hex!("c00000000000000000000000000000000000000000000000000000000000000a"))
}

fn reserve_release_tx() -> McTxHash {
	McTxHash(hex!("c00000000000000000000000000000000000000000000000000000000000000b"))
}

/// The `reserve_logic_v2` Release in block 9
fn reserve_release() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 40,
		mc_tx_hash: reserve_release_tx(),
		recipient: TransferRecipient::Reserve {
			release: ReserveRelease {
				cardano_block_hash: block_9_hash(),
				cardano_block_number: 9,
				reserve_input: Some(UtxoId { tx_hash: reserve_v2_init_tx(), index: UtxoIndex(0) }),
				state_before: Some(ReserveRewardState {
					curve_remaining_star: 1000,
					cumulative_released_star: 0,
					next_interval_start_ms: 21_600_000,
					paused: false,
				}),
				state_after: Some(ReserveRewardState {
					curve_remaining_star: 960,
					cumulative_released_star: 40,
					next_interval_start_ms: 43_200_000,
					paused: false,
				}),
				kind: ReserveSpendKind::Release,
			},
		},
	}
}

fn reserve_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 100,
		mc_tx_hash: reserve_transfer_tx(),
		recipient: reserve_without_state(block_2_hash(), 2),
	}
}

fn user_transfer_1() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		// user transfer 1 consumes utxo from reserve transfer
		amount: 110 - 100,
		recipient: TransferRecipient::Address { recipient: ByteString(hex!("abcd").to_vec()) },
		mc_tx_hash: user_transfer_1_tx(),
	}
}

fn user_transfer_2() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		// user transfer 2 consumes utxo from user transfer 1
		amount: 120 - 110,
		recipient: TransferRecipient::Address { recipient: ByteString(hex!("1234").to_vec()) },
		mc_tx_hash: user_transfer_2_tx(),
	}
}

// transfer with invalid datum
fn invalid_transfer_1() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		// invalid transfer consumes utxo from user transfer 2
		amount: 1000 - 120,
		mc_tx_hash: invalid_transfer_1_tx(),
		recipient: TransferRecipient::Invalid,
	}
}

// transfer whose metadata is nested deeper than any JSON decoder will accept
fn deep_metadata_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 7,
		mc_tx_hash: deep_metadata_tx(),
		recipient: TransferRecipient::Invalid,
	}
}

// transfer with no datum
fn invalid_transfer_2() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 1000,
		mc_tx_hash: invalid_transfer_2_tx(),
		recipient: TransferRecipient::Invalid,
	}
}

fn complex_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 50,
		mc_tx_hash: complex_transfer_tx(),
		recipient: reserve_without_state(block_5_hash(), 5),
	}
}

fn reserve_and_user_tx_reserve_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 100,
		mc_tx_hash: reserve_and_user_transfer_tx(),
		recipient: reserve_without_state(block_5_hash(), 5),
	}
}

fn reserve_and_user_tx_user_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 65,
		mc_tx_hash: reserve_and_user_transfer_tx(),
		recipient: TransferRecipient::Address { recipient: ByteString(hex!("9999").to_vec()) },
	}
}

fn reserve_transfer_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000002"))
}

fn user_transfer_1_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000003"))
}

fn user_transfer_2_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000004"))
}

fn invalid_transfer_1_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000005"))
}

fn invalid_transfer_2_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000006"))
}

fn complex_transfer_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000007"))
}

fn reserve_and_user_transfer_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000008"))
}

fn deep_metadata_tx() -> McTxHash {
	McTxHash(hex!("c000000000000000000000000000000000000000000000000000000000000009"))
}

fn main_chain_scripts() -> MainChainScripts {
	MainChainScripts {
		token_policy_id: token_policy_id(),
		token_asset_name: token_asset_name(),
		illiquid_circulation_supply_validator_address:
			illiquid_circulation_supply_validator_address(),
		reserve_validator_address: reserve_validator_address(),
	}
}

macro_rules! with_migration_versions_and_caching {
	($fixture:literal; $(async fn $name:ident($data_source:ident: &dyn TokenBridgeDataSource<ByteString>) $body:block )*) => {
		$(
		mod $name {
			use super::*;
			#[allow(unused_imports)]
			use pretty_assertions::assert_eq;

			async fn $name($data_source: &dyn TokenBridgeDataSource<ByteString>) $body

			mod uncached {
				use super::*;
				#[allow(unused_imports)]
				use pretty_assertions::assert_eq;

				#[tokio::test]
				async fn tx_in_enabled() {
					let (pool, _db) = crate::test_db::test_db(concat!("./testdata/", $fixture, "/migrations-tx-in-enabled")).await;
					$name(&create_data_source(pool)).await
				}

				#[tokio::test]
				async fn tx_in_consumed() {
					let (pool, _db) = crate::test_db::test_db(concat!("./testdata/", $fixture, "/migrations-tx-in-consumed")).await;
					$name(&create_data_source(pool)).await
				}
			}

			mod cached {
				use super::*;

				#[tokio::test]
				async fn tx_in_enabled() {
					let (pool, _db) = crate::test_db::test_db(concat!("./testdata/", $fixture, "/migrations-tx-in-enabled")).await;
					$name(&create_cached_source(pool)).await
				}

				#[tokio::test]
				async fn tx_in_consumed() {
					let (pool, _db) = crate::test_db::test_db(concat!("./testdata/", $fixture, "/migrations-tx-in-consumed")).await;
					$name(&create_cached_source(pool)).await
				}
			}

		}
		)*
	}
}

fn main_chain_epoch_config() -> MainchainEpochConfig {
	MainchainEpochConfig {
		first_epoch_timestamp_millis: Timestamp::from_unix_millis(1650558070000),
		epoch_duration_millis: Duration::from_millis(1000 * 1000),
		first_epoch_number: 189,
		first_slot_number: 189000,
		slot_duration_millis: Duration::from_millis(1000),
	}
}

fn block_data_source_config() -> DbSyncBlockDataSourceConfig {
	DbSyncBlockDataSourceConfig {
		cardano_security_parameter: 432,
		cardano_active_slots_coeff: 0.05,
		block_stability_margin: 0,
	}
}

fn create_data_source(pool: PgPool) -> TokenBridgeDataSourceImpl {
	TokenBridgeDataSourceImpl::new(pool, None)
}

fn create_cached_source(pool: PgPool) -> CachedTokenBridgeDataSourceImpl {
	let blocks = Arc::new(BlockDataSourceImpl::from_config(
		pool.clone(),
		block_data_source_config(),
		&main_chain_epoch_config(),
	));
	let cache_lookahead = 32;
	CachedTokenBridgeDataSourceImpl::new(pool, None, blocks, cache_lookahead)
}

with_migration_versions_and_caching! {
	"bridge";
	async fn reads_the_reserve_state_a_release_spent_and_produced(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Tx(deep_metadata_tx());

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, 5, block_9_hash(), ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(transfers, vec![reserve_release()]);
		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(9)))
	}

	async fn gets_transfers_from_init_to_block_2(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Tx(init_ics_tx_hash());
		let current_mc_block = block_2_hash();
		let max_transfers = 2;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		// There's two transfers done in block 2
		assert_eq!(transfers, vec![reserve_transfer(), user_transfer_1()]);

		// All transactions up to block 2 have been read, so the checkpoint advances to the block
		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(2)))
	}

	async fn gets_transfers_from_init_to_block_4(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Tx(init_ics_tx_hash());
		let current_mc_block = block_4_hash();
		let max_transfers = 5;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		// There's three valid transfers and one invalid done between blocks 2 and 4
		assert_eq!(
			transfers,
			vec![reserve_transfer(), user_transfer_1(), user_transfer_2(), invalid_transfer_1(), invalid_transfer_2()]
		);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(4)))
	}

	async fn accepts_block_checkpoint(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Block(McBlockNumber(1));
		let current_mc_block = block_4_hash();
		let max_transfers = 5;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		// There's three valid transfers and one invalid done between blocks 2 and 4
		assert_eq!(
			transfers,
			vec![reserve_transfer(), user_transfer_1(), user_transfer_2(), invalid_transfer_1(), invalid_transfer_2()]
		);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(4)))
	}

	async fn returns_block_checkpoint_when_no_transfers_are_found(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Block(McBlockNumber(6));
		let current_mc_block = block_8_hash();
		let max_transfers = 32;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(transfers, vec![]);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(8)))
	}

	async fn returns_block_checkpoint_when_less_than_maximum_transfers_found(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Block(McBlockNumber(0));
		let current_mc_block = block_8_hash();
		let max_transfers = 32;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(
			transfers,
			vec![reserve_transfer(), user_transfer_1(), user_transfer_2(), invalid_transfer_1(), invalid_transfer_2(), complex_transfer(), reserve_and_user_tx_reserve_transfer(), reserve_and_user_tx_user_transfer()]
		);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(8)))
	}

	async fn truncates_output_and_returns_utxo_checkpoint_if_max_output_is_reached(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Tx(init_ics_tx_hash());
		let current_mc_block = block_2_hash();
		let max_transfers = 1;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		// There's two transfers done in block 2
		assert_eq!(transfers, vec![reserve_transfer()]);

		// `reserve_transfer_tx` makes no ICS transfer, so this is the looser of the two ways to
		// point at it. It will be presented again, with nothing left to handle.
		assert_eq!(new_checkpoint, BridgeDataCheckpoint::TxReserveTransfer(reserve_transfer_tx()))
	}

	async fn cuts_between_the_two_transfers_of_a_tx_when_the_limit_is_reached(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Block(McBlockNumber(0));
		let current_mc_block = block_8_hash();
		// Only the first of the two transfers of reserve_and_user_tx fits
		let max_transfers = 7;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(
			transfers,
			vec![reserve_transfer(), user_transfer_1(), user_transfer_2(), invalid_transfer_1(), invalid_transfer_2(), complex_transfer(), reserve_and_user_tx_reserve_transfer()]
		);

		assert_eq!(
			new_checkpoint,
			BridgeDataCheckpoint::TxReserveTransfer(reserve_and_user_transfer_tx())
		)
	}

	async fn returns_a_single_transfer_of_a_two_transfer_tx_when_the_limit_is_one(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		// The two transfers of `reserve_and_user_tx` do not have to be returned together, so a
		// limit of a single transfer still makes progress.
		let data_checkpoint = BridgeDataCheckpoint::Tx(complex_transfer_tx());
		let current_mc_block = block_8_hash();
		let max_transfers = 1;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint.clone(), max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(transfers, vec![reserve_and_user_tx_reserve_transfer()]);

		assert_eq!(
			new_checkpoint,
			BridgeDataCheckpoint::TxReserveTransfer(reserve_and_user_transfer_tx())
		)
	}

	async fn reserve_transfer_checkpoint_skips_the_reserve_transfer_already_processed(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		// `reserve_and_user_tx` makes two transfers, of which the runtime handled the reserve one
		// before it stopped. Only the ICS transfer is left to handle.
		let data_checkpoint =
			BridgeDataCheckpoint::TxReserveTransfer(reserve_and_user_transfer_tx());
		let current_mc_block = block_8_hash();
		let max_transfers = 32;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(transfers, vec![reserve_and_user_tx_user_transfer()]);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(8)))
	}

	async fn reserve_transfer_checkpoint_of_a_tx_without_ics_transfer_leaves_nothing_of_it(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		// `complex_transfer_tx` makes only a reserve transfer, which has been handled, so only the
		// transfers of the transactions following it are returned.
		let data_checkpoint = BridgeDataCheckpoint::TxReserveTransfer(complex_transfer_tx());
		let current_mc_block = block_8_hash();
		let max_transfers = 32;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(
			transfers,
			vec![reserve_and_user_tx_reserve_transfer(), reserve_and_user_tx_user_transfer()]
		);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(8)))
	}

	async fn tx_checkpoint_returns_both_transfers_of_the_following_tx(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		// Nothing of `reserve_and_user_tx` has been handled, so both of its transfers are returned.
		let data_checkpoint = BridgeDataCheckpoint::Tx(complex_transfer_tx());
		let current_mc_block = block_8_hash();
		let max_transfers = 32;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(
			transfers,
			vec![reserve_and_user_tx_reserve_transfer(), reserve_and_user_tx_user_transfer()]
		);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(8)))
	}

	// Anyone can pay to the ICS address with metadata of their choosing. Metadata that no JSON
	// decoder will accept must be reported as an invalid recipient like any other unusable
	// metadata, not fail the query: a failed query stalls the bridge inherent on every node.
	async fn metadata_nested_too_deeply_to_decode_yields_an_invalid_recipient(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Tx(reserve_and_user_transfer_tx());
		let current_mc_block = block_9_hash();
		let max_transfers = 32;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		assert_eq!(transfers, vec![deep_metadata_transfer(), reserve_release()]);

		// The undecodable transfer does not block the checkpoint from advancing past it.
		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(9)))
	}

	async fn utxos_from_checkpoint_block_are_not_included_in_result(data_source: &dyn TokenBridgeDataSource<ByteString>) {
		let data_checkpoint = BridgeDataCheckpoint::Block(McBlockNumber(2));
		let current_mc_block = block_3_hash();
		let max_transfers = 10;

		let (transfers, new_checkpoint) = data_source
			.get_transfers(main_chain_scripts(), data_checkpoint, max_transfers, current_mc_block, ReserveClassification::Netting)
			.await
			.unwrap();

		// There's two transfers done in block 2
		assert_eq!(transfers, vec![]);

		assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(3)))
	}
}

// 2022-04-21T17:36:10Z, the time of the latest block in the block fixture.
const LATEST_BLOCK_TIME_MILLIS: u64 = 1650562570000;

// 2022-04-21T17:52:50Z, the time of the latest block in the bridge fixture.
const BRIDGE_LATEST_BLOCK_TIME_MILLIS: u64 = 1650563570000;

fn blocks_source(
	pool: PgPool,
	epoch_config: MainchainEpochConfig,
	security_parameter: u32,
	min_slot_boundary: TimeDelta,
	max_slot_boundary: TimeDelta,
	block_stability_margin: u32,
	current_time_millis: u64,
) -> Arc<BlockDataSourceImpl> {
	Arc::new(BlockDataSourceImpl::new(
		pool,
		security_parameter,
		min_slot_boundary,
		max_slot_boundary,
		epoch_config,
		block_stability_margin,
		100,
		100,
		BlocksCache::new_arc_mutex(),
		None,
		Arc::new(MockedTimeSource { current_time_millis }),
	))
}

// Maps the bridge fixture's slots (100000 at block 0) to its block times.
fn bridge_fixture_epoch_config() -> MainchainEpochConfig {
	MainchainEpochConfig {
		first_epoch_timestamp_millis: Timestamp::from_unix_millis(1650472080000),
		epoch_duration_millis: Duration::from_millis(1000 * 1000),
		first_epoch_number: 0,
		first_slot_number: 100000,
		slot_duration_millis: Duration::from_millis(1000),
	}
}

fn all_bridge_transfers() -> Vec<BridgeTransferV1<ByteString>> {
	vec![
		reserve_transfer(),
		user_transfer_1(),
		user_transfer_2(),
		invalid_transfer_1(),
		invalid_transfer_2(),
		complex_transfer(),
		reserve_and_user_tx_reserve_transfer(),
		reserve_and_user_tx_user_transfer(),
	]
}

fn block_6_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000006"))
}

fn block_5_hash() -> McBlockHash {
	McBlockHash(hex!("b000000000000000000000000000000000000000000000000000000000000005"))
}

// The latest block is 5. With security parameter 2 and stability window [5000s, 1667s] before
// the current time, the stable tip is block 3.
#[tokio::test]
async fn cache_resolves_latest_stable_block_from_current_time() {
	let (pool, _db) = crate::test_db::test_db("./testdata/migrations-tx-in-consumed").await;
	let blocks = blocks_source(
		pool.clone(),
		main_chain_epoch_config(),
		2,
		TimeDelta::seconds(1667),
		TimeDelta::seconds(5000),
		0,
		LATEST_BLOCK_TIME_MILLIS,
	);
	let source = CachedTokenBridgeDataSourceImpl::new(pool, None, blocks, 32);

	let stable_tip = source.get_latest_stable_block().await.unwrap();

	assert_eq!(stable_tip, Some(BlockNumber(3)));
}

// The latest block, 9, is at 17:52:50. At 18:00:00 the 3001s stability window admits block 6
// (17:02:50), which measuring from the latest block's time would not. The lookahead from block 4
// therefore reaches block 6.
#[tokio::test]
async fn cache_lookahead_is_measured_from_current_time() {
	let (pool, _db) = crate::test_db::test_db("./testdata/bridge/migrations-tx-in-consumed").await;
	let blocks = blocks_source(
		pool.clone(),
		bridge_fixture_epoch_config(),
		0,
		TimeDelta::seconds(3001),
		TimeDelta::days(30),
		0,
		1650564000000,
	);
	let source = CachedTokenBridgeDataSourceImpl::new(pool, None, blocks, 32);

	let (transfers, _) = (&source as &dyn TokenBridgeDataSource<ByteString>)
		.get_transfers(
			main_chain_scripts(),
			BridgeDataCheckpoint::Block(McBlockNumber(0)),
			32,
			block_6_hash(),
			ReserveClassification::Netting,
		)
		.await
		.unwrap();

	assert_eq!(transfers, all_bridge_transfers());
	assert_eq!(source.get_latest_stable_block().await.unwrap(), Some(BlockNumber(6)));
}

// The latest block is 9. With security parameter 3 the stable tip is block 6, whatever the
// stability margin, so the lookahead from block 4 reaches block 6.
#[tokio::test]
async fn cache_lookahead_ignores_stability_margin() {
	let (pool, _db) = crate::test_db::test_db("./testdata/bridge/migrations-tx-in-consumed").await;
	let blocks = blocks_source(
		pool.clone(),
		bridge_fixture_epoch_config(),
		3,
		TimeDelta::zero(),
		TimeDelta::days(30),
		4,
		BRIDGE_LATEST_BLOCK_TIME_MILLIS,
	);
	let source = CachedTokenBridgeDataSourceImpl::new(pool, None, blocks, 32);

	assert_eq!(source.get_latest_stable_block().await.unwrap(), Some(BlockNumber(6)));
}

// The latest block is 9, so with security parameter 5 the stable tip is block 4. A requested block
// above it, such as a parent's reference not verified against this node's Db-Sync, is still served.
#[tokio::test]
async fn cache_serves_a_requested_block_above_the_stable_tip() {
	let (pool, _db) = crate::test_db::test_db("./testdata/bridge/migrations-tx-in-consumed").await;
	let blocks = blocks_source(
		pool.clone(),
		bridge_fixture_epoch_config(),
		5,
		TimeDelta::zero(),
		TimeDelta::days(30),
		0,
		BRIDGE_LATEST_BLOCK_TIME_MILLIS,
	);
	let source = CachedTokenBridgeDataSourceImpl::new(pool, None, blocks, 32);
	assert_eq!(source.get_latest_stable_block().await.unwrap(), Some(BlockNumber(4)));

	let (transfers, new_checkpoint) = (&source as &dyn TokenBridgeDataSource<ByteString>)
		.get_transfers(
			main_chain_scripts(),
			BridgeDataCheckpoint::Block(McBlockNumber(0)),
			32,
			block_5_hash(),
			ReserveClassification::Netting,
		)
		.await
		.unwrap();

	assert!(!transfers.is_empty());
	assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(5)))
}

fn block_9_sub_tx() -> McTxHash {
	McTxHash(hex!("c00000000000000000000000000000000000000000000000000000000000000f"))
}

// Hashes below `deep_metadata_tx`'s, so the tie group is not already in insertion order.
fn block_9_low_sub_tx() -> McTxHash {
	McTxHash(hex!("b00000000000000000000000000000000000000000000000000000000000000a"))
}

fn block_9_low_sub_tx_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 5,
		recipient: TransferRecipient::Address { recipient: ByteString(hex!("5555").to_vec()) },
		mc_tx_hash: block_9_low_sub_tx(),
	}
}

fn block_9_sub_tx_transfer() -> BridgeTransferV1<ByteString> {
	BridgeTransferV1 {
		amount: 3,
		recipient: TransferRecipient::Address { recipient: ByteString(hex!("7777").to_vec()) },
		mc_tx_hash: block_9_sub_tx(),
	}
}

// Db-Sync stores a Dijkstra sub-transaction as its own `tx` row with its parent's `block_index`,
// so these deposits share block 9's position 0 with `deep_metadata_tx`, one hashing below it
// and one above (and above the Reserve transactions later in block 9). Real Db-Sync has no
// unique index on `(block_id, block_index)`; the fixture schema does.
async fn add_sub_txs_sharing_deep_metadata_tx_position(pool: &PgPool) {
	sqlx::raw_sql(
		"
ALTER TABLE tx DROP CONSTRAINT unique_tx_block_index;
INSERT INTO tx ( id, hash, block_id, block_index, out_sum, fee, deposit, size, invalid_before, invalid_hereafter, valid_contract, script_size )
	VALUES ( 72, decode('c00000000000000000000000000000000000000000000000000000000000000f', 'hex'), 9, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024 );
INSERT INTO tx_out ( id, tx_id, index, address, address_raw, address_has_script, payment_cred, stake_address_id, value, data_hash )
	VALUES ( 72, 72, 0, 'ics address', '', TRUE, NULL, NULL, 0, NULL );
INSERT INTO ma_tx_out ( id, quantity, tx_out_id, ident ) VALUES ( 72, 3, 72, 1 );
INSERT INTO tx_metadata ( id, \"key\", json, bytes, tx_id ) VALUES ( 72, 6500973, '[\"0x7777\"]', '', 72 );
INSERT INTO tx ( id, hash, block_id, block_index, out_sum, fee, deposit, size, invalid_before, invalid_hereafter, valid_contract, script_size )
	VALUES ( 73, decode('b00000000000000000000000000000000000000000000000000000000000000a', 'hex'), 9, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024 );
INSERT INTO tx_out ( id, tx_id, index, address, address_raw, address_has_script, payment_cred, stake_address_id, value, data_hash )
	VALUES ( 73, 73, 0, 'ics address', '', TRUE, NULL, NULL, 0, NULL );
INSERT INTO ma_tx_out ( id, quantity, tx_out_id, ident ) VALUES ( 73, 5, 73, 1 );
INSERT INTO tx_metadata ( id, \"key\", json, bytes, tx_id ) VALUES ( 73, 6500973, '[\"0x5555\"]', '', 73 );
",
	)
	.execute(pool)
	.await
	.unwrap();
}

// Paging one transfer at a time through a tie group must still return each transfer once.
async fn pages_through_sub_txs_sharing_a_tx_position(
	data_source: &dyn TokenBridgeDataSource<ByteString>,
) {
	let mut checkpoint = BridgeDataCheckpoint::Tx(reserve_and_user_transfer_tx());
	let mut seen = vec![];
	for _ in 0..10 {
		let (transfers, next) = data_source
			.get_transfers(
				main_chain_scripts(),
				checkpoint.clone(),
				1,
				block_9_hash(),
				ReserveClassification::Netting,
			)
			.await
			.unwrap();
		seen.extend(transfers);
		if next == checkpoint {
			break;
		}
		checkpoint = next;
	}
	seen.sort_by_key(|t| t.mc_tx_hash.0);
	assert_eq!(
		seen,
		vec![
			block_9_low_sub_tx_transfer(),
			deep_metadata_transfer(),
			reserve_release(),
			block_9_sub_tx_transfer()
		]
	);
	assert_eq!(checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(9)));
}

mod sub_tx_sharing_a_tx_position {
	use super::*;

	async fn run(migrations: &str, cached: bool) {
		let (pool, _db) = crate::test_db::test_db(migrations).await;
		add_sub_txs_sharing_deep_metadata_tx_position(&pool).await;
		if cached {
			pages_through_sub_txs_sharing_a_tx_position(&create_cached_source(pool)).await
		} else {
			pages_through_sub_txs_sharing_a_tx_position(&create_data_source(pool)).await
		}
	}

	#[tokio::test]
	async fn uncached_tx_in_enabled() {
		run("./testdata/bridge/migrations-tx-in-enabled", false).await
	}

	#[tokio::test]
	async fn uncached_tx_in_consumed() {
		run("./testdata/bridge/migrations-tx-in-consumed", false).await
	}

	#[tokio::test]
	async fn cached_tx_in_enabled() {
		run("./testdata/bridge/migrations-tx-in-enabled", true).await
	}

	#[tokio::test]
	async fn cached_tx_in_consumed() {
		run("./testdata/bridge/migrations-tx-in-consumed", true).await
	}
}

mod reserve_reward_state_datum {
	use super::super::reserve_reward_state;
	use hex_literal::hex;

	#[test]
	fn reads_aikens_encoding_with_indefinite_field_lists() {
		// Constr 0 [1000, 0, 21600000, False], as reserve_logic_v2 writes it.
		let state = reserve_reward_state(&hex!("d8799f1903e8001a01499700d87980ff")).unwrap();
		assert_eq!(state.curve_remaining_star, 1000);
		assert_eq!(state.cumulative_released_star, 0);
		assert_eq!(state.next_interval_start_ms, 21_600_000);
		assert!(!state.paused);
	}

	#[test]
	fn reads_definite_field_lists_and_paused() {
		// Constr 0 [960, 40, 43200000, True], all lists definite.
		let state = reserve_reward_state(&hex!("d879841903c018281a02932e00d87a80")).unwrap();
		assert_eq!(state.cumulative_released_star, 40);
		assert!(state.paused);
	}

	#[test]
	fn reads_the_general_constructor_form() {
		// 102([0, [1, 2, 3, Constr 0 []]])
		let state =
			reserve_reward_state(&hex!("d866820084010203d87980")).unwrap_or_else(|e| panic!("{e}"));
		assert_eq!(state.next_interval_start_ms, 3);
	}

	#[test]
	fn refuses_anything_else() {
		for (what, bytes) in [
			("another constructor", &hex!("d87a9f1903e8001a01499700d87980ff")[..]),
			("three fields", &hex!("d879831903e8001a01499700")[..]),
			("five fields, indefinite", &hex!("d8799f1903e8001a01499700d8798000ff")[..]),
			("paused not a Bool", &hex!("d8799f1903e8001a01499700d87b80ff")[..]),
			("a Bool with fields", &hex!("d8799f1903e8001a01499700d8798100ff")[..]),
			("not CBOR Plutus data", &hex!("01")[..]),
		] {
			assert!(reserve_reward_state(bytes).is_err(), "{what} was read");
		}
	}
}

/// Reserve classification under pallet version 2, on the `bridge-reserve` fixture: one
/// transaction per block, each spending the Reserve UTXO the one before left.
mod positive_classification {
	use super::*;

	fn tx(n: u8) -> McTxHash {
		let mut hash = [0u8; 32];
		hash[0] = 0xd0;
		hash[31] = n;
		McTxHash(hash)
	}

	fn block_hash(n: u8) -> McBlockHash {
		let mut hash = hex!("b000000000000000000000000000000000000000000000000000000000000000");
		hash[31] = n;
		McBlockHash(hash)
	}

	fn state(curve: u128, cumulative: u128, next: u64, paused: bool) -> ReserveRewardState {
		ReserveRewardState {
			curve_remaining_star: curve,
			cumulative_released_star: cumulative,
			next_interval_start_ms: next,
			paused,
		}
	}

	fn s0() -> ReserveRewardState {
		state(1000, 0, 21_600_000, false)
	}
	fn s1() -> ReserveRewardState {
		state(960, 40, 43_200_000, false)
	}
	fn s2() -> ReserveRewardState {
		state(920, 80, 64_800_000, false)
	}

	/// A reserve transfer of tx `n`, which spent output `input` of tx `n - 1`
	fn reserve(
		n: u8,
		input: u16,
		amount: u64,
		before: ReserveRewardState,
		after: ReserveRewardState,
		kind: ReserveSpendKind,
	) -> BridgeTransferV1<ByteString> {
		BridgeTransferV1 {
			mc_tx_hash: tx(n),
			amount,
			recipient: TransferRecipient::Reserve {
				release: ReserveRelease {
					cardano_block_hash: block_hash(n),
					cardano_block_number: n.into(),
					reserve_input: Some(UtxoId { tx_hash: tx(n - 1), index: UtxoIndex(input) }),
					state_before: Some(before),
					state_after: Some(after),
					kind,
				},
			},
		}
	}

	fn user(n: u8, amount: u64, recipient: [u8; 2]) -> BridgeTransferV1<ByteString> {
		BridgeTransferV1 {
			mc_tx_hash: tx(n),
			amount,
			recipient: TransferRecipient::Address { recipient: ByteString(recipient.to_vec()) },
		}
	}

	/// Tx 2, Init, and tx 5, Unpause, are read but make no transfer.
	fn all_transfers() -> Vec<BridgeTransferV1<ByteString>> {
		vec![
			// The Release.
			reserve(3, 0, 40, s0(), s1(), ReserveSpendKind::Release),
			// A Pause: the user's ICS payment beside it is counted in full.
			user(4, 30, hex!("abcd")),
			// 40 of the Reserve paid elsewhere, with nothing paid to the ICS.
			reserve(6, 0, 40, s1(), s2(), ReserveSpendKind::Unexpected),
			// NIGHT put back at the reserve address: the Reserve nets to 0, its state still moves.
			reserve(7, 1, 0, s2(), s1(), ReserveSpendKind::Unexpected),
			user(7, 40, hex!("1234")),
			// 40 of the Reserve paid elsewhere: it is kept out of the user's 100 too.
			reserve(8, 1, 40, s1(), s2(), ReserveSpendKind::Unexpected),
			user(8, 60, hex!("9999")),
		]
	}

	with_migration_versions_and_caching! {
		"bridge-reserve";
		async fn classifies_every_reserve_spend(data_source: &dyn TokenBridgeDataSource<ByteString>) {
			let (transfers, new_checkpoint) = data_source
				.get_transfers(
					main_chain_scripts(),
					BridgeDataCheckpoint::Block(McBlockNumber(0)),
					32,
					block_hash(9),
					ReserveClassification::Positive,
				)
				.await
				.unwrap();

			assert_eq!(transfers, all_transfers());
			assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(9)));
		}

		async fn a_reserve_spend_without_transfers_counts_toward_the_limit(data_source: &dyn TokenBridgeDataSource<ByteString>) {
			// Two transactions are read for one transfer: Init, which makes none, and the Release.
			let (transfers, new_checkpoint) = data_source
				.get_transfers(
					main_chain_scripts(),
					BridgeDataCheckpoint::Block(McBlockNumber(0)),
					1,
					block_hash(9),
					ReserveClassification::Positive,
				)
				.await
				.unwrap();

			assert_eq!(transfers, all_transfers()[..1]);
			assert_eq!(new_checkpoint, BridgeDataCheckpoint::TxReserveTransfer(tx(3)));
		}

		async fn netting_reads_the_same_transactions_as_before(data_source: &dyn TokenBridgeDataSource<ByteString>) {
			// What pallet version 1 is given, which must not change: the spend without an ICS
			// payment is not read, and the one that nets the Reserve out is a user transfer only.
			let (transfers, new_checkpoint) = data_source
				.get_transfers(
					main_chain_scripts(),
					BridgeDataCheckpoint::Block(McBlockNumber(0)),
					32,
					block_hash(9),
					ReserveClassification::Netting,
				)
				.await
				.unwrap();

			let release = |n: u8, input: u16, before, after| {
				reserve(n, input, 40, before, after, ReserveSpendKind::Release)
			};
			assert_eq!(
				transfers,
				vec![
					release(3, 0, s0(), s1()),
					user(4, 30, hex!("abcd")),
					user(7, 40, hex!("1234")),
					release(8, 1, s1(), s2()),
					user(8, 60, hex!("9999")),
				]
			);
			assert_eq!(new_checkpoint, BridgeDataCheckpoint::Block(McBlockNumber(9)));
		}
	}

	/// At the runtime upgrade to pallet version 2 the cache holds what Netting read, which leaves
	/// Reserve spends out: it must be read again.
	#[tokio::test]
	async fn the_cache_is_read_again_when_the_classification_changes() {
		let (pool, _db) =
			crate::test_db::test_db("./testdata/bridge-reserve/migrations-tx-in-consumed").await;
		let source = create_cached_source(pool);
		let source = &source as &dyn TokenBridgeDataSource<ByteString>;
		let read = |classification| {
			source.get_transfers(
				main_chain_scripts(),
				BridgeDataCheckpoint::Block(McBlockNumber(0)),
				32,
				block_hash(9),
				classification,
			)
		};

		assert_eq!(read(ReserveClassification::Netting).await.unwrap().0.len(), 5);
		assert_eq!(read(ReserveClassification::Positive).await.unwrap().0, all_transfers());
	}
}
