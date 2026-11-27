use crate::{Call, pallet};
use frame_support::{
	derive_impl,
	dispatch::PostDispatchInfo,
	pallet_prelude::*,
	parameter_types,
	traits::{ConstU64, UnfilteredDispatchable},
};
use frame_system::EnsureRoot;
use pallet_balances::AccountData;
use sidechain_domain::byte_string::SizedByteString;
use sp_core::{ConstU128, H256};
use sp_crypto_hashing::blake2_256;
use sp_runtime::{
	BuildStorage, KeyTypeId,
	key_types::DUMMY,
	testing::UintAuthorityId,
	traits::{BlakeTwo256, IdentityLookup},
};
use sp_session_validator_management::MainChainScripts;
use std::cell::Cell;

type Block = frame_system::mocking::MockBlock<Test>;

thread_local! {
	/// Makes the mock selector return an empty committee instead of `None` when given no candidates.
	pub static SELECT_EMPTY_COMMITTEE: Cell<bool> = const { Cell::new(false) };
}

type AccountId = u64;
type AuthorityId = u64;
pub type ScEpochNumber = u64;
pub type AuthorityKeys = u64;

sp_runtime::impl_opaque_keys! {
	pub struct SessionKeys {
		pub foo: UintAuthorityId,
	}
}

impl From<u64> for SessionKeys {
	fn from(value: u64) -> Self {
		SessionKeys { foo: UintAuthorityId::from(value) }
	}
}

#[allow(dead_code)]
#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod mock_pallet {
	use frame_support::pallet_prelude::*;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config {}

	#[pallet::storage]
	pub type CurrentEpoch<T: Config> = StorageValue<_, u64, ValueQuery>;
}

// Configure a mock runtime to test the pallet.
frame_support::construct_runtime!(
	pub enum Test {
		System: frame_system,
		Balances: pallet_balances,
		SessionCommitteeManagement: pallet,
		Session: pallet_session,
		Historical: pallet_session::historical,
		Mock: mock_pallet,
	}
);

impl mock_pallet::Config for Test {}

parameter_types! {
	pub const SS58Prefix: u8 = 42;
}

impl frame_system::Config for Test {
	type BaseCallFilter = frame_support::traits::Everything;
	type BlockWeights = ();
	type BlockLength = ();
	type DbWeight = ();
	type RuntimeOrigin = RuntimeOrigin;
	type RuntimeCall = RuntimeCall;
	type Hash = H256;
	type Hashing = BlakeTwo256;
	type AccountId = AccountId;
	type Lookup = IdentityLookup<Self::AccountId>;
	type RuntimeEvent = RuntimeEvent;
	type BlockHashCount = ConstU64<250>;
	type Version = ();
	type PalletInfo = PalletInfo;
	type AccountData = AccountData<u128>;
	type OnNewAccount = ();
	type OnKilledAccount = ();
	type SystemWeightInfo = ();
	type ExtensionsWeightInfo = ();
	type SS58Prefix = SS58Prefix;
	type OnSetCode = ();
	type MaxConsumers = ConstU32<16>;
	type Nonce = u64;
	type Block = Block;
	type RuntimeTask = RuntimeTask;
	type SingleBlockMigrations = ();
	type MultiBlockMigrator = ();
	type PreInherents = ();
	type PostInherents = ();
	type PostTransactions = ();
}

#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config for Test {
	type Balance = u128;
	type AccountStore = System;
}

impl pallet::Config for Test {
	type MaxValidators = ConstU32<32>;
	type AuthorityId = AuthorityId;
	type AuthorityKeys = AuthorityKeys;
	type AuthoritySelectionInputs =
		BoundedVec<(Self::AuthorityId, Self::AuthorityKeys), Self::MaxValidators>;
	type ScEpochNumber = ScEpochNumber;
	type CommitteeMember = (Self::AuthorityId, Self::AuthorityKeys);
	type MainChainScriptsOrigin = EnsureRoot<Self::AccountId>;

	fn select_authorities(
		input: Self::AuthoritySelectionInputs,
		_sidechain_epoch: Self::ScEpochNumber,
	) -> Option<BoundedVec<(Self::AuthorityId, Self::AuthorityKeys), Self::MaxValidators>> {
		// This is a good approximation of the real selection algorithm, that returns None iff there are no valid candidates to select from.
		if input.is_empty() && !SELECT_EMPTY_COMMITTEE.with(Cell::get) { None } else { Some(input) }
	}

	fn current_epoch_number() -> Self::ScEpochNumber {
		current_epoch_number()
	}

	type WeightInfo = ();

	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = ();
}

parameter_types! {
	pub const Period: u64 = 1;
	pub const Offset: u64 = 0;
}

pub struct TestSessionHandler;
impl pallet_session::SessionHandler<AccountId> for TestSessionHandler {
	const KEY_TYPE_IDS: &'static [KeyTypeId] = &[DUMMY];

	fn on_genesis_session<Ks: sp_runtime::traits::OpaqueKeys>(_validators: &[(AccountId, Ks)]) {}

	fn on_new_session<Ks: sp_runtime::traits::OpaqueKeys>(
		_: bool,
		_: &[(AccountId, Ks)],
		_: &[(AccountId, Ks)],
	) {
	}

	fn on_disabled(_: u32) {}
}

impl pallet_session::Config for Test {
	type ValidatorId = AuthorityId;
	type ValidatorIdOf = sp_runtime::traits::ConvertInto;
	type ShouldEndSession = crate::Pallet<Test>;
	type NextSessionRotation = ();
	type SessionManager = crate::Pallet<Test>;
	type SessionHandler = TestSessionHandler;
	type Keys = SessionKeys;
	type DisablingStrategy = ();
	type WeightInfo = ();
	type RuntimeEvent = RuntimeEvent;
	type Currency = Balances;
	type KeyDeposit = ConstU128<0>;
}

pub struct FullIdentificationOf;
impl sp_runtime::traits::Convert<AuthorityId, Option<()>> for FullIdentificationOf {
	fn convert(_: AuthorityId) -> Option<()> {
		Some(())
	}
}

impl pallet_session::historical::Config for Test {
	type RuntimeEvent = RuntimeEvent;
	type FullIdentification = ();
	type FullIdentificationOf = FullIdentificationOf;
}

/// Build genesis storage according to the mock runtime.
pub fn new_test_ext() -> sp_io::TestExternalities {
	new_test_ext_with_genesis_initial_authorities(&[ALICE, BOB])
}

/// Build genesis storage according to the mock runtime.
pub fn new_test_ext_with_genesis_initial_authorities(
	validators: &[MockValidator],
) -> sp_io::TestExternalities {
	let initial_authorities: Vec<(AuthorityId, AuthorityKeys)> =
		validators.iter().map(MockValidator::ids_and_keys).collect();
	let main_chain_scripts = MainChainScripts::default();
	let session_committee_management =
		SessionCommitteeManagementConfig { initial_authorities, main_chain_scripts };
	let t = RuntimeGenesisConfig { session_committee_management, ..Default::default() }
		.build_storage()
		.unwrap();
	t.into()
}

pub const ALICE: MockValidator =
	MockValidator { name: "Alice", authority_keys: 11, authority_id: 21 };
pub const BOB: MockValidator = MockValidator { name: "Bob", authority_keys: 12, authority_id: 22 };
pub const CHARLIE: MockValidator =
	MockValidator { name: "Charlie", authority_keys: 13, authority_id: 23 };
pub const DAVE: MockValidator =
	MockValidator { name: "Dave", authority_keys: 14, authority_id: 24 };
pub const EVE: MockValidator = MockValidator { name: "Eve", authority_keys: 15, authority_id: 25 };

#[derive(Clone, PartialEq, Eq, Debug, TypeInfo)]
pub struct MockValidator {
	pub name: &'static str,
	pub authority_keys: AuthorityKeys,
	pub authority_id: AuthorityId,
}

impl MockValidator {
	pub fn ids_and_keys(&self) -> (AuthorityId, AuthorityKeys) {
		(self.authority_id, self.authority_keys)
	}
}

pub fn ids_and_keys_fn(
	validators: &[MockValidator],
) -> BoundedVec<(AuthorityId, AuthorityKeys), ConstU32<32>> {
	BoundedVec::truncate_from(
		validators.iter().map(MockValidator::ids_and_keys).collect::<Vec<_>>(),
	)
}
pub fn authority_ids(validators: &[MockValidator]) -> BoundedVec<AuthorityId, ConstU32<32>> {
	BoundedVec::truncate_from(validators.iter().map(|v| v.authority_id).collect())
}

pub fn set_validators_through_inherents(
	expected_authorities: &[MockValidator],
) -> PostDispatchInfo {
	let call = create_inherent_set_validators_call(expected_authorities).unwrap();

	call.dispatch_bypass_filter(RuntimeOrigin::none()).unwrap()
}

pub fn set_validators_directly(
	expected_validators: &[MockValidator],
	for_epoch: u64,
) -> DispatchResult {
	let expected_validators: Vec<_> =
		expected_validators.iter().map(MockValidator::ids_and_keys).collect();
	let data_hash = SizedByteString(blake2_256(&expected_validators.encode()));
	SessionCommitteeManagement::set(
		RuntimeOrigin::none(),
		BoundedVec::truncate_from(expected_validators),
		for_epoch,
		data_hash,
		MOCK_MC_EPOCH,
		Some(MOCK_MC_EPOCH),
	)
}

/// Cardano epoch that [create_inherent_data] provides
pub const MOCK_MC_EPOCH: sidechain_domain::McEpochNumber = sidechain_domain::McEpochNumber(500);

pub fn create_inherent_data(validators: &[MockValidator]) -> (InherentData, SizedByteString<32>) {
	create_inherent_data_with_mc_epoch(validators, MOCK_MC_EPOCH)
}

/// [create_inherent_data] for Cardano epoch `mc_epoch`, its own snapshot selecting.
pub fn create_inherent_data_with_mc_epoch(
	validators: &[MockValidator],
	mc_epoch: sidechain_domain::McEpochNumber,
) -> (InherentData, SizedByteString<32>) {
	create_inherent_data_with_source(validators, mc_epoch, Some(mc_epoch))
}

/// [create_inherent_data] for Cardano epoch `mc_epoch`, `snapshot` selecting.
pub fn create_inherent_data_with_source(
	validators: &[MockValidator],
	mc_epoch: sidechain_domain::McEpochNumber,
	snapshot: Option<sidechain_domain::McEpochNumber>,
) -> (InherentData, SizedByteString<32>) {
	let inputs = selection_inputs(validators);
	let mut inherent_data = InherentData::new();
	inherent_data
		.put_data(
			SessionCommitteeManagement::INHERENT_IDENTIFIER,
			&sp_session_validator_management::SelectionInherentData {
				inputs: inputs.clone(),
				mc_epoch,
				snapshot,
			},
		)
		.unwrap();
	(inherent_data, SizedByteString(blake2_256(&inputs.encode())))
}

/// Inherent data in the format of runtime API versions before 3: the selection inputs alone
pub fn create_inputs_only_inherent_data(validators: &[MockValidator]) -> InherentData {
	let mut inherent_data = InherentData::new();
	inherent_data
		.put_data(SessionCommitteeManagement::INHERENT_IDENTIFIER, &selection_inputs(validators))
		.unwrap();
	inherent_data
}

fn selection_inputs(
	validators: &[MockValidator],
) -> BoundedVec<(AuthorityId, AuthorityKeys), ConstU32<32>> {
	BoundedVec::truncate_from(validators.iter().map(MockValidator::ids_and_keys).collect())
}

pub fn create_inherent_set_validators_call(
	expected_authorities: &[MockValidator],
) -> Option<Call<Test>> {
	let inherent_data = create_inherent_data(expected_authorities);
	<SessionCommitteeManagement as ProvideInherent>::create_inherent(&inherent_data.0)
}

pub(crate) fn current_epoch_number() -> u64 {
	mock_pallet::CurrentEpoch::<Test>::get()
}

#[track_caller]
pub(crate) fn start_session(session_index: u32) {
	for i in Session::current_index()..session_index {
		System::on_finalize(System::block_number());
		Session::on_finalize(System::block_number());

		let parent_hash = if System::block_number() > 1 {
			let hdr = System::finalize();
			hdr.hash()
		} else {
			System::parent_hash()
		};

		System::reset_events();
		System::initialize(&(i as u64 + 1), &parent_hash, &Default::default());
		System::set_block_number((i + 1).into());

		System::on_initialize(System::block_number());
		Session::on_initialize(System::block_number());
	}

	assert_eq!(Session::current_index(), session_index);
}

pub(crate) fn advance_one_block() {
	let block_number = System::block_number();
	System::on_finalize(block_number);
	Session::on_finalize(block_number);
	let parent_hash =
		if block_number > 1 { System::finalize().hash() } else { System::parent_hash() };
	System::reset_events();
	let next_block_number = block_number as u64 + 1;
	System::initialize(&next_block_number, &parent_hash, &Default::default());
	System::set_block_number(next_block_number.into());

	System::on_initialize(next_block_number);
	Session::on_initialize(next_block_number);
}
