use crate::{InherentDigest, SlotExtractor};
use log::warn;
use sp_api::{ApiExt, ProvideRuntimeApi};
use sp_block_builder::{BlockBuilder as BlockBuilderApi, CheckInherentsError};
use sp_consensus_slots::Slot;
use sp_inherents::{CreateInherentDataProviders, InherentDataProvider};
use sp_runtime::traits::{Block as BlockT, Header};
use std::{error::Error, fmt, sync::Arc};

const LOG_TARGET: &str = "partner-chains-consensus";

/// Error an inherent data provider factory returns, boxed, when the block itself carries
/// invalid data (e.g. a Cardano reference that a healthy Cardano view does not know), rather
/// than when local data is unavailable. Such a block is rejected as bad and its sender
/// penalised. Any other factory error is treated as local and transient.
#[derive(Debug)]
pub struct InvalidBlockData(pub Box<dyn Error + Send + Sync>);

impl fmt::Display for InvalidBlockData {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

impl Error for InvalidBlockData {
	fn source(&self) -> Option<&(dyn Error + 'static)> {
		Some(self.0.as_ref())
	}
}

/// Outcome of a failed [`check_partner_chains_inherents`].
#[derive(Debug)]
pub(crate) enum InherentCheckError {
	/// The block is invalid whatever our local state.
	InvalidBlock(String),
	/// The block could not be checked against local data; it may be valid.
	Unavailable(String),
}

impl fmt::Display for InherentCheckError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::InvalidBlock(e) | Self::Unavailable(e) => f.write_str(e),
		}
	}
}

impl From<InherentCheckError> for String {
	fn from(e: InherentCheckError) -> String {
		e.to_string()
	}
}

/// The complete Partner Chains inherent check, shared by
/// [`PartnerChainsVerifier`](crate::PartnerChainsVerifier) and
/// [`PartnerChainsBlockImport`](crate::PartnerChainsBlockImport).
///
/// Extracts the slot and the [`InherentDigest`] value from the block header, recreates
/// the inherent data providers parameterised by them, and checks the block's inherents
/// against the recreated inherent data. The check is skipped for blocks without a body
/// and for runtimes too old to support it; the header extraction is performed (and
/// validated) regardless.
pub(crate) async fn check_partner_chains_inherents<B, C, CIDP, SE, ID>(
	client: &Arc<C>,
	create_inherent_data_providers: &CIDP,
	header: &B::Header,
	body: Option<&Vec<B::Extrinsic>>,
	post_hash: B::Hash,
) -> Result<(), InherentCheckError>
where
	B: BlockT,
	C: ProvideRuntimeApi<B> + Send + Sync,
	C::Api: BlockBuilderApi<B> + ApiExt<B>,
	CIDP: CreateInherentDataProviders<B, (Slot, ID::Value)> + Send + Sync,
	SE: SlotExtractor<B>,
	ID: InherentDigest + Send + Sync + 'static,
{
	let parent_hash = *header.parent_hash();
	let slot = SE::extract_slot(header).map_err(InherentCheckError::InvalidBlock)?;
	let digest_value = ID::value_from_digest(header.digest().logs()).map_err(|e| {
		InherentCheckError::InvalidBlock(format!(
			"Failed to retrieve inherent digest from header of block {post_hash:?}: {e}"
		))
	})?;

	if let Some(inner_body) = body {
		// Skip the inherents check if the runtime API is too old to support it.
		if client
			.runtime_api()
			.has_api_with::<dyn BlockBuilderApi<B>, _>(parent_hash, |v| v >= 2)
			.map_err(|e| InherentCheckError::Unavailable(e.to_string()))?
		{
			let inherent_data_providers = create_inherent_data_providers
				.create_inherent_data_providers(parent_hash, (slot, digest_value))
				.await
				.map_err(|e| {
					let msg = format!("Failed to create inherent data providers: {e}");
					if e.downcast_ref::<InvalidBlockData>().is_some() {
						InherentCheckError::InvalidBlock(msg)
					} else {
						InherentCheckError::Unavailable(msg)
					}
				})?;

			let inherent_data =
				inherent_data_providers.create_inherent_data().await.map_err(|e| {
					InherentCheckError::Unavailable(format!("Failed to create inherent data: {e}"))
				})?;

			let check_block = B::new(header.clone(), inner_body.clone());

			sp_block_builder::check_inherents_with_data(
				client.clone(),
				parent_hash,
				check_block,
				&inherent_data_providers,
				inherent_data,
			)
			.await
			.map_err(|e| {
				warn!(
					target: LOG_TARGET,
					"Rejecting block {post_hash:?}: inherent check failed: {e:?}",
				);
				let msg = format!("Inherent check failed: {e:?}");
				match e {
					CheckInherentsError::CheckInherents(_)
					| CheckInherentsError::CheckInherentsUnknownError(_) => InherentCheckError::InvalidBlock(msg),
					CheckInherentsError::Client(_) | CheckInherentsError::CreateInherentData(_) => {
						InherentCheckError::Unavailable(msg)
					},
				}
			})?;
		}
	}

	Ok(())
}
