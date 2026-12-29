//! Logic to provide committee selection inputs compatible with the Ariadne algorithm, based on Cardano observation.
#[cfg(feature = "std")]
use crate::authority_selection_inputs::AuthoritySelectionDataSource;
use crate::authority_selection_inputs::AuthoritySelectionInputs;
use parity_scale_codec::{Decode, Encode};
#[cfg(feature = "std")]
use {
	crate::authority_selection_inputs::AuthoritySelectionInputsCreationError,
	sidechain_domain::mainchain_epoch::MainchainEpochDerivation,
	sidechain_domain::*,
	sp_api::{ApiExt, ProvideRuntimeApi},
	sp_consensus_slots::Slot,
	sp_inherents::{InherentData, InherentIdentifier},
	sp_runtime::traits::Block as BlockT,
	sp_session_validator_management::CommitteeMember as CommitteeMemberT,
	sp_session_validator_management::{
		INHERENT_IDENTIFIER, InherentError, MainChainScripts, SessionValidatorManagementApi,
	},
};

#[cfg(feature = "std")]
pub use {sidechain_domain::mainchain_epoch::MainchainEpochConfig, sidechain_slots::ScSlotConfig};

#[derive(Clone, Debug, Encode, Decode)]
/// Inherent data provider providing inputs for authority selection.
pub struct AriadneInherentDataProvider {
	/// Authority selection inputs.
	pub data: Option<AuthoritySelectionInputs>,
}

#[cfg(feature = "std")]
impl AriadneInherentDataProvider {
	/// Creates a new [AriadneInherentDataProvider] for use in [sp_inherents::CreateInherentDataProviders].
	///
	/// Parameters:
	/// - `client`: runtime client capable of providing [SessionValidatorManagementApi] runtime API
	/// - `sc_slot_config`: partner chain slot configuration
	/// - `mc_epoch_config`: main chain epoch configuration
	/// - `parent_hash`: parent hash of the current block
	/// - `slot`: slot of the current block
	/// - `data_source`: data source implementing [AuthoritySelectionDataSource]
	/// - `mc_reference_epoch`: latest stable mainchain epoch
	pub async fn new<Block, CommitteeMember, T>(
		client: &T,
		sc_slot_config: &ScSlotConfig,
		mc_epoch_config: &MainchainEpochConfig,
		parent_hash: <Block as BlockT>::Hash,
		slot: Slot,
		data_source: &(dyn AuthoritySelectionDataSource + Send + Sync),
		mc_reference_epoch: McEpochNumber,
	) -> Result<Self, InherentProviderCreationError>
	where
		CommitteeMember: CommitteeMemberT + Decode + Encode,
		CommitteeMember::AuthorityKeys: Decode + Encode,
		CommitteeMember::AuthorityId: Decode + Encode,
		Block: BlockT,
		T: ProvideRuntimeApi<Block> + Send + Sync,
		T::Api: SessionValidatorManagementApi<
				Block,
				CommitteeMember,
				AuthoritySelectionInputs,
				ScEpochNumber,
			>,
	{
		let for_mc_epoch = mc_epoch_for_next_ariadne_cidp(
			client,
			sc_slot_config,
			mc_epoch_config,
			parent_hash,
			slot,
		)?;

		let data_epoch = data_source.data_epoch(for_mc_epoch).await?;
		// We could accept mc_reference at last slot of data_epoch, but calculations are much easier like that.
		// Additionally, in current implementation, the inequality below is always true, thus there is no need to make it more accurate.
		let scripts = client.runtime_api().get_main_chain_scripts(parent_hash)?;
		if data_epoch < mc_reference_epoch {
			Ok(AriadneInherentDataProvider::from_mc_data(data_source, for_mc_epoch, scripts)
				.await?)
		} else {
			Ok(AriadneInherentDataProvider { data: None })
		}
	}

	async fn from_mc_data(
		candidate_data_source: &(dyn AuthoritySelectionDataSource + Send + Sync),
		for_epoch: McEpochNumber,
		scripts: MainChainScripts,
	) -> Result<Self, InherentProviderCreationError> {
		Ok(Self {
			data: Some(
				AuthoritySelectionInputs::from_mc_data(candidate_data_source, for_epoch, scripts)
					.await?,
			),
		})
	}
}

#[cfg(feature = "std")]
#[derive(Debug, thiserror::Error)]
/// Error type returned when creation of [AriadneInherentDataProvider] fails.
pub enum InherentProviderCreationError {
	/// Slot represents a timestamp bigger than of [u64::MAX].
	#[error("Slot represents a timestamp bigger than of u64::MAX")]
	SlotTooBig,
	/// Couldn't convert timestamp to main chain epoch.
	#[error("Couldn't convert timestamp to main chain epoch: {0}")]
	McEpochDerivationError(#[from] sidechain_domain::mainchain_epoch::EpochDerivationError),
	/// Runtime API call failed.
	#[error("Runtime API call failed: {0}")]
	ApiError(#[from] sp_api::ApiError),
	/// Failed to create authority selection inputs.
	#[error("Failed to create authority selection inputs: {0}")]
	InputsCreationError(#[from] AuthoritySelectionInputsCreationError),
	/// Data source call failed.
	#[error("Data source call failed: {0}")]
	DataSourceError(#[from] Box<dyn std::error::Error + Send + Sync>),
}

#[cfg(feature = "std")]
fn mc_epoch_for_next_ariadne_cidp<Block, CommitteeMember, T>(
	client: &T,
	sc_slot_config: &ScSlotConfig,
	epoch_config: &MainchainEpochConfig,
	parent_hash: <Block as BlockT>::Hash,
	slot: Slot,
) -> Result<McEpochNumber, InherentProviderCreationError>
where
	Block: BlockT,
	CommitteeMember: Decode + Encode + CommitteeMemberT,
	CommitteeMember::AuthorityKeys: Decode + Encode,
	CommitteeMember::AuthorityId: Decode + Encode,
	T: ProvideRuntimeApi<Block> + Send + Sync,
	T::Api: SessionValidatorManagementApi<
			Block,
			CommitteeMember,
			AuthoritySelectionInputs,
			ScEpochNumber,
		>,
{
	let for_sc_epoch_number = selection_target_epoch::<Block, CommitteeMember, T>(
		client,
		sc_slot_config,
		parent_hash,
		slot,
	)?;

	sc_epoch_to_mc_epoch(for_sc_epoch_number, sc_slot_config, epoch_config)
}

/// The epoch that the block at `slot`, built on `parent_hash`, selects a committee for.
///
/// From API version 3 the runtime computes it, including the catch-up rotation and block 1's
/// re-stamping of the genesis committees. Older runtimes keep the previous rule, which fetches
/// inputs for the parent's next unset epoch and for block 1 uses the block's own epoch. Blocks
/// already on chain were built with that rule and must still verify.
#[cfg(feature = "std")]
fn selection_target_epoch<Block, CommitteeMember, T>(
	client: &T,
	sc_slot_config: &ScSlotConfig,
	parent_hash: <Block as BlockT>::Hash,
	slot: Slot,
) -> Result<ScEpochNumber, InherentProviderCreationError>
where
	Block: BlockT,
	CommitteeMember: Decode + Encode + CommitteeMemberT,
	CommitteeMember::AuthorityKeys: Decode + Encode,
	CommitteeMember::AuthorityId: Decode + Encode,
	T: ProvideRuntimeApi<Block> + Send + Sync,
	T::Api: SessionValidatorManagementApi<
			Block,
			CommitteeMember,
			AuthoritySelectionInputs,
			ScEpochNumber,
		>,
{
	let api = client.runtime_api();
	let api_version = api
		.api_version::<dyn SessionValidatorManagementApi<
				Block,
				CommitteeMember,
				AuthoritySelectionInputs,
				ScEpochNumber,
			>>(parent_hash)?
		.unwrap_or(1);
	if api_version >= 3 {
		return Ok(api.get_selection_target_epoch(parent_hash, ScSlotNumber(*slot))?);
	}
	let next_unset_epoch = api.get_next_unset_epoch_number(parent_hash)?;
	// The genesis committees are stored with epoch 0, so the next unset epoch is 1 at genesis.
	if next_unset_epoch == ScEpochNumber(1) {
		Ok(sc_slot_config.epoch_number(slot))
	} else {
		Ok(next_unset_epoch)
	}
}

#[cfg(feature = "std")]
fn sc_epoch_to_mc_epoch(
	sc_epoch: ScEpochNumber,
	sc_slot_config: &ScSlotConfig,
	epoch_config: &MainchainEpochConfig,
) -> Result<McEpochNumber, InherentProviderCreationError> {
	let timestamp = sc_slot_config
		.epoch_start_time(sc_epoch)
		.ok_or(InherentProviderCreationError::SlotTooBig)?;

	epoch_config
		.timestamp_to_mainchain_epoch(timestamp)
		.map_err(InherentProviderCreationError::McEpochDerivationError)
}

#[cfg(feature = "std")]
#[async_trait::async_trait]
impl sp_inherents::InherentDataProvider for AriadneInherentDataProvider {
	async fn provide_inherent_data(
		&self,
		inherent_data: &mut InherentData,
	) -> Result<(), sp_inherents::Error> {
		match &self.data {
			None => Ok(()),
			Some(data) => inherent_data.put_data(INHERENT_IDENTIFIER, data),
		}
	}

	async fn try_handle_error(
		&self,
		identifier: &InherentIdentifier,
		error: &[u8],
	) -> Option<Result<(), sp_inherents::Error>> {
		// Don't process inherents from other modules
		if *identifier != INHERENT_IDENTIFIER {
			return None;
		}

		let mut error = error;
		Some(Err(sp_inherents::Error::Application(Box::from(
			<InherentError as parity_scale_codec::Decode>::decode(&mut error).ok()?,
		))))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ariadne_inherent_data_provider::AriadneInherentDataProvider;
	use crate::mock::MockAuthoritySelectionDataSource;
	use crate::runtime_api_mock::*;
	use SlotDuration;
	use sidechain_domain::mainchain_epoch::*;
	use sidechain_slots::*;
	use sp_core::H256;
	use sp_core::offchain::Timestamp;

	#[tokio::test]
	async fn return_empty_ariadne_cidp_if_runtime_requests_too_new_epoch() {
		// This is the epoch number that is too new
		let next_unset_epoch_number = ScEpochNumber(42);
		let mc_reference_epoch = McEpochNumber(1);
		let empty_ariadne_idp = AriadneInherentDataProvider::new(
			&client(next_unset_epoch_number),
			&sc_slot_config(),
			&epoch_config(),
			H256::zero(),
			// This is the slot that will be used to calculate current_epoch_number
			Slot::from(400u64),
			&MockAuthoritySelectionDataSource::default(),
			mc_reference_epoch,
		)
		.await;

		assert!(empty_ariadne_idp.is_ok());
		assert!(empty_ariadne_idp.unwrap().data.is_none());
	}

	#[tokio::test]
	async fn error_if_num_permissioned_candidates_non_zero_and_no_permissioned_candidate_list() {
		use crate::ariadne_inherent_data_provider::InherentProviderCreationError::InputsCreationError;
		use crate::authority_selection_inputs::AuthoritySelectionInputsCreationError::AriadneParametersQuery;

		let next_unset_epoch_number = ScEpochNumber(42);
		let mc_reference_epoch = McEpochNumber(5);
		let ariadne_idp = AriadneInherentDataProvider::new(
			&client(next_unset_epoch_number),
			&sc_slot_config(),
			&epoch_config(),
			H256::zero(),
			// This is the slot that will be used to calculate current_epoch_number
			Slot::from(400u64),
			&MockAuthoritySelectionDataSource::default()
				.with_permissioned_candidates(vec![None, None, None, None, None])
				.with_num_permissioned_candidates(3),
			mc_reference_epoch,
		)
		.await;

		assert!(ariadne_idp.is_err());
		assert!(matches!(
			ariadne_idp.unwrap_err(),
			InputsCreationError(AriadneParametersQuery(_, _, _, _))
		));
	}

	#[tokio::test]
	async fn error_if_epoch_nonce_not_found() {
		use crate::ariadne_inherent_data_provider::InherentProviderCreationError::InputsCreationError;
		use crate::authority_selection_inputs::AuthoritySelectionInputsCreationError::EpochNonceNotFound;

		let next_unset_epoch_number = ScEpochNumber(42);
		let mc_reference_epoch = McEpochNumber(5);
		let ariadne_idp = AriadneInherentDataProvider::new(
			&client(next_unset_epoch_number),
			&sc_slot_config(),
			&epoch_config(),
			H256::zero(),
			// This is the slot that will be used to calculate current_epoch_number
			Slot::from(400u64),
			&MockAuthoritySelectionDataSource::default()
				.with_permissioned_candidates(vec![Some(vec![]); 5])
				.with_epoch_nonce(None),
			mc_reference_epoch,
		)
		.await;

		assert!(matches!(ariadne_idp, Err(InputsCreationError(EpochNonceNotFound(_)))));
	}

	#[tokio::test]
	async fn ok_if_num_permissioned_candidates_zero_and_no_permissioned_candidate_list() {
		let next_unset_epoch_number = ScEpochNumber(42);
		let mc_reference_epoch = McEpochNumber(5);
		let ariadne_idp = AriadneInherentDataProvider::new(
			&client(next_unset_epoch_number),
			&sc_slot_config(),
			&epoch_config(),
			H256::zero(),
			// This is the slot that will be used to calculate current_epoch_number
			Slot::from(400u64),
			&MockAuthoritySelectionDataSource::default()
				.with_permissioned_candidates(vec![None, None, None, None, None])
				.with_num_permissioned_candidates(0),
			mc_reference_epoch,
		)
		.await;

		assert!(ariadne_idp.is_ok());
		assert!(ariadne_idp.unwrap().data.is_some());
	}

	fn sc_slot_config() -> ScSlotConfig {
		ScSlotConfig {
			slots_per_epoch: SlotsPerEpoch(10),
			slot_duration: SlotDuration::from_millis(1000),
		}
	}

	fn client(next_unset_epoch_number: ScEpochNumber) -> TestApi {
		TestApi { next_unset_epoch_number, selection_target_epoch: next_unset_epoch_number }
	}

	fn permissioned_candidate(key: u8) -> PermissionedCandidateData {
		PermissionedCandidateData {
			sidechain_public_key: SidechainPublicKey(vec![key; 33]),
			keys: CandidateKeys(vec![]),
		}
	}

	/// After skipped epochs the next block's catch-up rotation moves the selection target
	/// forward. The inputs come from the main chain epoch of that target, not of the parent's
	/// next unset epoch, even when the two fall into different main chain epochs.
	#[tokio::test]
	async fn fetches_inputs_for_the_selection_target_epoch() {
		// 10 partner chain epochs per main chain epoch: epoch 9 maps to main chain epoch 0,
		// epoch 11 to main chain epoch 1.
		let api = TestApi {
			next_unset_epoch_number: ScEpochNumber(9),
			selection_target_epoch: ScEpochNumber(11),
		};
		let data_source =
			MockAuthoritySelectionDataSource::default().with_permissioned_candidates(vec![
				Some(vec![permissioned_candidate(0)]),
				Some(vec![permissioned_candidate(1)]),
			]);
		let ariadne_idp = AriadneInherentDataProvider::new(
			&api,
			&sc_slot_config(),
			&epoch_config(),
			H256::zero(),
			// First slot of epoch 11, the block whose initialization catches up.
			Slot::from(110u64),
			&data_source,
			McEpochNumber(5),
		)
		.await
		.unwrap();

		assert_eq!(
			ariadne_idp.data.unwrap().permissioned_candidates,
			vec![permissioned_candidate(1)]
		);
	}

	/// Inputs for block 1, whose epoch is `block_epoch`, with permissioned candidate `n` in
	/// main chain epoch `n`.
	async fn first_block_inputs(block_epoch: u64) -> AuthoritySelectionInputs {
		// At genesis the next unset epoch is 1. The runtime reports the epoch block 1 selects for.
		let api = TestApi {
			next_unset_epoch_number: ScEpochNumber(1),
			selection_target_epoch: ScEpochNumber(block_epoch + 1),
		};
		let data_source =
			MockAuthoritySelectionDataSource::default().with_permissioned_candidates(vec![
				Some(vec![permissioned_candidate(0)]),
				Some(vec![permissioned_candidate(1)]),
			]);
		AriadneInherentDataProvider::new(
			&api,
			&sc_slot_config(),
			&epoch_config(),
			H256::zero(),
			Slot::from(block_epoch * 10),
			&data_source,
			McEpochNumber(5),
		)
		.await
		.unwrap()
		.data
		.unwrap()
	}

	/// Block 1 selects for the epoch after its own. When that epoch starts in the next main
	/// chain epoch, the inputs come from there, not from the main chain epoch of block 1.
	#[tokio::test]
	async fn first_block_fetches_inputs_for_the_epoch_after_its_own() {
		// Epoch 9 maps to main chain epoch 0, epoch 10 to main chain epoch 1.
		assert_eq!(
			first_block_inputs(9).await.permissioned_candidates,
			vec![permissioned_candidate(1)]
		);
	}

	/// Control: both epochs start in the same main chain epoch, so the inputs are the same as
	/// for block 1's own epoch.
	#[tokio::test]
	async fn first_block_inputs_within_one_main_chain_epoch() {
		// Epochs 5 and 6 both map to main chain epoch 0.
		assert_eq!(
			first_block_inputs(5).await.permissioned_candidates,
			vec![permissioned_candidate(0)]
		);
	}

	fn epoch_config() -> MainchainEpochConfig {
		MainchainEpochConfig {
			first_epoch_timestamp_millis: Timestamp::from_unix_millis(0),
			first_epoch_number: 0,
			epoch_duration_millis: Duration::from_millis(
				u64::from(sc_slot_config().slots_per_epoch.0)
					* sc_slot_config().slot_duration.as_millis()
					* 10,
			),
			first_slot_number: 0,
			slot_duration_millis: Duration::from_millis(1000),
		}
	}
}
