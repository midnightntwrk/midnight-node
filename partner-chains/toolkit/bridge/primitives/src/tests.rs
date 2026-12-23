use super::*;
use core::str::FromStr;
use sidechain_domain::{MainchainAddress, McBlockHash, McBlockNumber};
use sp_runtime::{OpaqueExtrinsic, generic, traits::BlakeTwo256};

type Block = generic::Block<generic::Header<u32, BlakeTwo256>, OpaqueExtrinsic>;
type Recipient = Vec<u8>;

#[derive(Clone, Default)]
struct TestRuntimeApi {
	main_chain_scripts: Option<MainChainScripts>,
	data_checkpoint: Option<BridgeDataCheckpoint>,
	pallet_version: u32,
}

impl sp_api::ProvideRuntimeApi<Block> for TestRuntimeApi {
	type Api = TestRuntimeApi;

	fn runtime_api(&self) -> sp_api::ApiRef<'_, Self::Api> {
		self.clone().into()
	}
}

sp_api::mock_impl_runtime_apis! {
	impl TokenBridgeIDPRuntimeApi<Block> for TestRuntimeApi {
		fn get_pallet_version() -> u32 {
			self.pallet_version
		}
		fn get_main_chain_scripts() -> Option<MainChainScripts> {
		self.main_chain_scripts.clone()
		}
		fn get_max_transfers_per_block() -> u32 {
			32
		}
		fn get_last_data_checkpoint() -> Option<BridgeDataCheckpoint> {
			self.data_checkpoint.clone()
		}
	}
}

struct NoTransfers;

#[async_trait::async_trait]
impl TokenBridgeDataSource<u32> for NoTransfers {
	async fn get_transfers(
		&self,
		_main_chain_scripts: MainChainScripts,
		data_checkpoint: BridgeDataCheckpoint,
		_max_transfers: u32,
		_current_mc_block: McBlockHash,
	) -> Result<TransfersQueryResult<u32>, Box<dyn std::error::Error + Send + Sync>> {
		Ok(TransfersQueryResult::Transfers(TokenBridgeTransfersV1 {
			transfers: vec![],
			data_checkpoint,
		}))
	}
}

async fn test_api_for_pallet_version_handling(
	pallet_version: u32,
) -> Result<TokenBridgeInherentDataProvider<u32>, InherentDataCreationError> {
	TokenBridgeInherentDataProvider::new::<Block, _>(
		&TestRuntimeApi {
			pallet_version,
			main_chain_scripts: Some(MainChainScripts {
				token_policy_id: PolicyId::default(),
				token_asset_name: AssetName::empty(),
				illiquid_circulation_supply_validator_address: MainchainAddress::default(),
				reserve_validator_address: MainchainAddress::default(),
			}),
			data_checkpoint: Some(BridgeDataCheckpoint::Block(McBlockNumber(0))),
		},
		Default::default(),
		McBlockHash::default(),
		&NoTransfers,
	)
	.await
}

#[tokio::test]
async fn creates_v1_provider_for_pallet_version_1() {
	assert!(matches!(
		test_api_for_pallet_version_handling(1).await,
		Ok(TokenBridgeInherentDataProvider::ActiveV1 { .. })
	));
}

/// The addresses are empty, which only the v2 provider treats as inert.
#[tokio::test]
async fn creates_v2_provider_for_pallet_version_2() {
	assert!(matches!(
		test_api_for_pallet_version_handling(2).await,
		Ok(TokenBridgeInherentDataProvider::Inert)
	));
}

/// The runtime API version stays 1 here, so only the pallet version can reject the data.
#[tokio::test]
async fn rejects_pallet_version_unknown_to_the_node() {
	assert!(matches!(
		test_api_for_pallet_version_handling(3).await,
		Err(InherentDataCreationError::UnsupportedPalletVersion(3, 2))
	));
}

/// A `None` response fails every call, for cases where the data source must not be reached
struct MockDataSource {
	response: Option<TransfersQueryResult<Recipient>>,
}

#[async_trait::async_trait]
impl TokenBridgeDataSource<Recipient> for MockDataSource {
	async fn get_transfers(
		&self,
		_main_chain_scripts: MainChainScripts,
		_data_checkpoint: BridgeDataCheckpoint,
		_max_transfers: u32,
		_current_mc_block: McBlockHash,
	) -> Result<TransfersQueryResult<Recipient>, Box<dyn std::error::Error + Send + Sync>> {
		self.response.clone().ok_or_else(|| "data source must not be called".into())
	}
}

fn scripts() -> MainChainScripts {
	MainChainScripts {
		token_policy_id: Default::default(),
		token_asset_name: Default::default(),
		illiquid_circulation_supply_validator_address: MainchainAddress::from_str("ics").unwrap(),
		reserve_validator_address: MainchainAddress::from_str("reserve").unwrap(),
	}
}

fn scripts_without_reserve_address() -> MainChainScripts {
	MainChainScripts { reserve_validator_address: MainchainAddress::default(), ..scripts() }
}

fn scripts_without_ics_address() -> MainChainScripts {
	MainChainScripts {
		illiquid_circulation_supply_validator_address: MainchainAddress::default(),
		..scripts()
	}
}

fn checkpoint() -> BridgeDataCheckpoint {
	BridgeDataCheckpoint::Tx(McTxHash([1; 32]))
}

fn configured(main_chain_scripts: MainChainScripts) -> TestRuntimeApi {
	TestRuntimeApi {
		main_chain_scripts: Some(main_chain_scripts),
		data_checkpoint: Some(checkpoint()),
		pallet_version: 0,
	}
}

fn data() -> TokenBridgeTransfersV1<Recipient> {
	TokenBridgeTransfersV1 {
		transfers: vec![BridgeTransferV1 {
			mc_tx_hash: McTxHash([2; 32]),
			amount: 10,
			recipient: TransferRecipient::Address { recipient: vec![1, 2] },
		}],
		data_checkpoint: BridgeDataCheckpoint::Block(McBlockNumber(7)),
	}
}

fn transfers() -> Option<TransfersQueryResult<Recipient>> {
	Some(TransfersQueryResult::Transfers(data()))
}

fn after_reference() -> Option<TransfersQueryResult<Recipient>> {
	Some(TransfersQueryResult::CheckpointAfterReference { reference_block: McBlockNumber(5) })
}

async fn create_v1(
	runtime_api: TestRuntimeApi,
	response: Option<TransfersQueryResult<Recipient>>,
) -> Result<TokenBridgeInherentDataProvider<Recipient>, InherentDataCreationError> {
	TokenBridgeInherentDataProvider::new_v1::<Block, _>(
		runtime_api.into(),
		Default::default(),
		McBlockHash([3; 32]),
		&MockDataSource { response },
	)
	.await
}

async fn create_v2(
	runtime_api: TestRuntimeApi,
	response: Option<TransfersQueryResult<Recipient>>,
) -> Result<TokenBridgeInherentDataProvider<Recipient>, InherentDataCreationError> {
	TokenBridgeInherentDataProvider::new_v2::<Block, _>(
		runtime_api.into(),
		Default::default(),
		McBlockHash([3; 32]),
		&MockDataSource { response },
	)
	.await
}

fn active_data(
	idp: TokenBridgeInherentDataProvider<Recipient>,
) -> TokenBridgeTransfersV1<Recipient> {
	match idp {
		TokenBridgeInherentDataProvider::ActiveV1 { data } => data,
		TokenBridgeInherentDataProvider::Inert => panic!("IDP should be active"),
	}
}

fn is_inert(idp: &TokenBridgeInherentDataProvider<Recipient>) -> bool {
	matches!(idp, TokenBridgeInherentDataProvider::Inert)
}

mod v1 {
	use super::*;

	#[tokio::test]
	async fn provides_transfers_when_fully_configured() {
		let idp = create_v1(configured(scripts()), transfers()).await.unwrap();

		assert_eq!(active_data(idp), data());
	}

	#[tokio::test]
	async fn is_inert_without_data_checkpoint() {
		let api = TestRuntimeApi { data_checkpoint: None, ..configured(scripts()) };

		assert!(is_inert(&create_v1(api, None).await.unwrap()));
	}

	#[tokio::test]
	async fn is_inert_without_main_chain_scripts() {
		let api = TestRuntimeApi { main_chain_scripts: None, ..configured(scripts()) };

		assert!(is_inert(&create_v1(api, None).await.unwrap()));
	}

	#[tokio::test]
	async fn observes_with_empty_addresses() {
		for scripts in [scripts_without_reserve_address(), scripts_without_ics_address()] {
			let idp = create_v1(configured(scripts), transfers()).await.unwrap();

			assert_eq!(active_data(idp), data());
		}
	}

	#[tokio::test]
	async fn fails_when_checkpoint_tx_is_not_found() {
		let result =
			create_v1(configured(scripts()), Some(TransfersQueryResult::CheckpointNotFound)).await;

		assert!(matches!(result, Err(InherentDataCreationError::DataSourceError(_))));
	}

	#[tokio::test]
	async fn moves_a_checkpoint_after_the_reference_back_to_the_reference_block() {
		let idp = create_v1(configured(scripts()), after_reference()).await.unwrap();

		assert_eq!(
			active_data(idp),
			TokenBridgeTransfersV1 {
				transfers: vec![],
				data_checkpoint: BridgeDataCheckpoint::Block(McBlockNumber(5)),
			}
		);
	}
}

mod v2 {
	use super::*;

	#[tokio::test]
	async fn provides_transfers_when_fully_configured() {
		let idp = create_v2(configured(scripts()), transfers()).await.unwrap();

		assert_eq!(active_data(idp), data());
	}

	#[tokio::test]
	async fn is_inert_without_data_checkpoint() {
		let api = TestRuntimeApi { data_checkpoint: None, ..configured(scripts()) };

		assert!(is_inert(&create_v2(api, None).await.unwrap()));
	}

	#[tokio::test]
	async fn is_inert_without_main_chain_scripts() {
		let api = TestRuntimeApi { main_chain_scripts: None, ..configured(scripts()) };

		assert!(is_inert(&create_v2(api, None).await.unwrap()));
	}

	#[tokio::test]
	async fn is_inert_when_reserve_validator_address_is_empty() {
		let idp = create_v2(configured(scripts_without_reserve_address()), None).await.unwrap();

		assert!(is_inert(&idp));
	}

	#[tokio::test]
	async fn is_inert_when_illiquid_circulation_supply_validator_address_is_empty() {
		let idp = create_v2(configured(scripts_without_ics_address()), None).await.unwrap();

		assert!(is_inert(&idp));
	}

	#[tokio::test]
	async fn is_inert_when_checkpoint_tx_is_not_found() {
		let idp = create_v2(configured(scripts()), Some(TransfersQueryResult::CheckpointNotFound))
			.await
			.unwrap();

		assert!(is_inert(&idp));
	}

	#[tokio::test]
	async fn is_inert_when_checkpoint_is_after_the_reference() {
		let idp = create_v2(configured(scripts()), after_reference()).await.unwrap();

		assert!(is_inert(&idp));
	}
}
