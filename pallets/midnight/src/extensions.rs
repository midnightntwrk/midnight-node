use core::{fmt, marker::PhantomData};

use frame_support::{
	pallet_prelude::{TransactionSource, TransactionValidityError},
	traits::{Get, IsSubType, PalletInfoAccess},
};
use scale_info::TypeInfo;
use sp_runtime::{
	Weight,
	codec::{Decode, DecodeWithMemTracking, Encode},
	traits::{
		DispatchInfoOf, DispatchOriginOf, TransactionExtension, UniqueSaturatedInto as _,
		ValidateResult,
	},
	transaction_validity::{InvalidTransaction, ValidTransaction},
};

use crate::{Call, Config, MaxSkippedSlots, Origin, Pallet, StateKey};
use midnight_node_ledger::{latest::api::LedgerApiError, types::active_ledger_bridge as LedgerApi};
use midnight_primitives::LedgerBlockContextProvider;

/// Helper struct to organize the data needed for signature verification of both parties involved.
#[derive(Clone, Debug, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
pub struct AuthMarker;

#[derive(Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct AuthorizeTransaction<T> {
	_phantom: PhantomData<T>,
}

impl<T: Config> Default for AuthorizeTransaction<T> {
	fn default() -> Self {
		Self { _phantom: Default::default() }
	}
}

impl<T: Config> fmt::Debug for AuthorizeTransaction<T> {
	#[cfg(feature = "std")]
	fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
		write!(f, "AuthorizeTransaction")
	}

	#[cfg(not(feature = "std"))]
	fn fmt(&self, _: &mut fmt::Formatter) -> fmt::Result {
		Ok(())
	}
}

fn invalid_transaction<T: Config>(error: LedgerApiError) -> TransactionValidityError {
	let index = <Pallet<T> as PalletInfoAccess>::index() as u8;
	TransactionValidityError::Invalid(InvalidTransaction::Module(sp_runtime::ModuleInvalidity {
		index,
		error: u8::from(error).into(),
	}))
}

impl<T: Config + Send + Sync> TransactionExtension<T::RuntimeCall> for AuthorizeTransaction<T>
where
	T::RuntimeCall: IsSubType<Call<T>>,
{
	const IDENTIFIER: &'static str = "AuthorizeTransaction";
	type Implicit = ();
	type Val = ();
	type Pre = ();

	fn weight(&self, _call: &T::RuntimeCall) -> sp_runtime::Weight {
		// TODO: Does ledger expose validate_tx weights?
		Weight::zero()
	}

	fn validate(
		&self,
		origin: DispatchOriginOf<T::RuntimeCall>,
		call: &T::RuntimeCall,
		_info: &DispatchInfoOf<T::RuntimeCall>,
		_len: usize,
		_self_implicit: Self::Implicit,
		_inherited_implication: &impl sp_runtime::traits::Implication,
		source: TransactionSource,
	) -> ValidateResult<Self::Val, T::RuntimeCall> {
		let Some(Call::send_mn_transaction { midnight_tx }) = call.is_sub_type() else {
			return Ok((ValidTransaction::default(), (), origin));
		};

		let mut block_context = Pallet::<T>::get_block_context();
		let slot_duration: u64 = T::SlotDuration::get().unique_saturated_into();
		let slot_duration_secs = slot_duration.saturating_div(1000);

		if source != TransactionSource::InBlock {
			// During block execution, source == InBlock
			// So when source != InBlock, we're outside block execution (likely Mempool entry)
			// so we can relax our checks - strict checks deny transactions that may be valid
			// next-block

			// Simulate the expected next block time during validation.
			// This is needed to avoid potential `OutOfDustValidityWindow` tx validation errors where `ctime > tblock`.
			// During transaction pool validation, the stored Timestamp still corresponds to the last produced block.
			// Validity is increased by `slot_duration_secs * MaxSkippedSlots` to prevent the node
			// from rejecting potentially valid transactions if an AURA block production slots are skipped.
			let skipped_slots_margin =
				slot_duration_secs.saturating_mul(MaxSkippedSlots::<T>::get() as u64);
			block_context.tblock = block_context
				.tblock
				.saturating_add(slot_duration_secs)
				.saturating_add(skipped_slots_margin);
		}

		let state_key = StateKey::<T>::get();
		let runtime_version = <frame_system::Pallet<T>>::runtime_version().spec_version;
		let max_weight = T::BlockWeights::get().max_block.ref_time();

		Pallet::<T>::ensure_declared_nodes_within_limit(midnight_tx)
			.map_err(invalid_transaction::<T>)?;

		let tx_hash = LedgerApi::validate_transaction(
			&state_key,
			midnight_tx,
			block_context,
			runtime_version,
			max_weight,
		)
		.map_err(invalid_transaction::<T>)?;

		let valid_tx = ValidTransaction::with_tag_prefix("Midnight")
			// Transactions can live in the pool for max 600 blocks before they must be revalidated
			.longevity(600)
			.and_provides(tx_hash)
			.build()?;

		// Construct a `pallet_coownership::Origin`.
		let local_origin = Origin::Authorized;
		// Turn it into a local `PalletsOrigin`.
		let local_origin = <T as Config>::PalletsOrigin::from(local_origin);
		// Then finally into a pallet `RuntimeOrigin`.
		let local_origin = <T as Config>::RuntimeOrigin::from(local_origin);

		Ok((valid_tx, (), local_origin.into()))
	}

	fn prepare(
		self,
		_val: Self::Val,
		_origin: &DispatchOriginOf<T::RuntimeCall>,
		call: &T::RuntimeCall,
		_info: &DispatchInfoOf<T::RuntimeCall>,
		_len: usize,
	) -> Result<Self::Pre, frame_support::pallet_prelude::TransactionValidityError> {
		let Some(Call::send_mn_transaction { midnight_tx }) = call.is_sub_type() else {
			return Ok(());
		};

		let block_context = Pallet::<T>::get_block_context();
		let state_key = StateKey::<T>::get();
		let runtime_version = <frame_system::Pallet<T>>::runtime_version().spec_version;

		Pallet::<T>::ensure_declared_nodes_within_limit(midnight_tx)
			.map_err(invalid_transaction::<T>)?;

		LedgerApi::validate_guaranteed_execution(
			&state_key,
			midnight_tx,
			block_context,
			runtime_version,
		)
		.map_err(invalid_transaction::<T>)?;
		Ok(())
	}
}
