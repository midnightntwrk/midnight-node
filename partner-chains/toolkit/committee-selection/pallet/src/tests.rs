use crate::mock::*;
use frame_support::{
	assert_ok,
	inherent::ProvideInherent,
	traits::{Hooks, UnfilteredDispatchable},
};

mod inherent_tests {
	use super::*;
	use crate::{CommitteeInfo, Error, pallet};
	use frame_support::assert_err;
	use sidechain_domain::byte_string::SizedByteString;
	use sp_runtime::DispatchError;
	use sp_session_validator_management::InherentError;

	#[test]
	fn changes_validator_vec_based_on_inherent_data() {
		new_test_ext().execute_with(|| {
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee,
				ids_and_keys_fn(&[ALICE, BOB])
			);
			test_validators_change_through_inherents(&[ALICE]);
		});
	}

	#[test]
	fn prevent_overwriting_committee() {
		new_test_ext().execute_with(|| {
			assert_err!(
				set_validators_directly(&[ALICE, BOB], 0),
				DispatchError::from(Error::<Test>::InvalidEpoch)
			);
			assert_err!(
				set_validators_directly(&[ALICE], 0),
				DispatchError::from(Error::<Test>::InvalidEpoch)
			);
		});
	}

	#[test]
	fn only_one_inherent_can_run_per_block() {
		new_test_ext().execute_with(|| {
			set_validators_directly(&[ALICE, BOB], 1).expect("Frist call should succeed");
			set_validators_directly(&[ALICE, BOB], 1).expect_err("Second call should fail");
		});
	}

	#[test]
	fn set_rejects_empty_committee() {
		new_test_ext().execute_with(|| {
			assert_err!(
				set_validators_directly(&[], 1),
				DispatchError::from(Error::<Test>::EmptyCommittee)
			);
			assert!(pallet::NextCommittee::<Test>::get().is_none());
		});
	}

	#[test]
	fn empty_selection_keeps_queued_committee() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();
			SELECT_EMPTY_COMMITTEE.with(|flag| flag.set(true));
			let queued_committee = pallet::QueuedCommittee::<Test>::get().committee;
			assert!(!queued_committee.is_empty());

			let (inherent_data, _) = create_inherent_data(&[]);
			let call =
				<SessionCommitteeManagement as ProvideInherent>::create_inherent(&inherent_data)
					.expect("create_inherent should keep the queued committee");
			assert!(
				matches!(call, pallet::Call::keep_committee { .. }),
				"expected a keep_committee call, got {call:?}"
			);
			assert_ok!(<SessionCommitteeManagement as ProvideInherent>::check_inherent(
				&call,
				&inherent_data
			));

			assert_ok!(call.dispatch_bypass_filter(RuntimeOrigin::none()));
			assert_eq!(
				pallet::NextCommittee::<Test>::get().map(|c| c.committee),
				Some(queued_committee)
			);
		});
	}

	#[test]
	fn check_inherent_rejects_empty_committee_from_empty_selection() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();
			SELECT_EMPTY_COMMITTEE.with(|flag| flag.set(true));
			let (inherent_data, selection_inputs_hash) = create_inherent_data(&[]);
			let call = pallet::Call::set {
				validators: Default::default(),
				for_epoch_number: pallet::QueuedCommittee::<Test>::get().epoch + 1,
				selection_inputs_hash,
			};
			assert!(
				<SessionCommitteeManagement as ProvideInherent>::check_inherent(
					&call,
					&inherent_data
				)
				.is_err()
			);
		});
	}

	fn test_validators_change_through_inherents(new_validators: &[MockValidator]) {
		set_validators_through_inherents(new_validators);
		let mut expected_validators = ids_and_keys_fn(new_validators);

		expected_validators.sort();

		let mut actual_validators = SessionCommitteeManagement::next_committee_storage()
			.as_ref()
			.map(|c| c.committee.clone())
			.expect("Committee should be set after setting validators through inherents");
		actual_validators.sort();
		assert_eq!(actual_validators, expected_validators);
	}

	#[test]
	fn check_inherent_works() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();
			let validators = vec![ALICE];
			let call = create_inherent_set_validators_call(&validators).expect(
				"create inherent should create a validator set call if given new validators list",
			);
			assert_ok!(<SessionCommitteeManagement as ProvideInherent>::check_inherent(
				&call,
				&create_inherent_data(&validators).0
			));
		});
	}

	#[test]
	fn check_inherent_rejects_set_when_no_committee_can_be_selected() {
		// Whatever the chain state, `set` claims a selected committee, so inherent data
		// from which none can be selected rejects it.
		new_test_ext().execute_with(|| {
			pallet::NextCommittee::<Test>::put(CommitteeInfo {
				committee: ids_and_keys_fn(&[ALICE, BOB]),
				epoch: 43,
			});
			let (inherent_data, selection_inputs_hash) = create_inherent_data(&[]);
			let call = pallet::Call::set {
				validators: ids_and_keys_fn(&[ALICE, BOB]),
				for_epoch_number: 43,
				selection_inputs_hash,
			};
			assert!(
				<SessionCommitteeManagement as ProvideInherent>::check_inherent(
					&call,
					&inherent_data
				)
				.is_err()
			);
		});
	}

	#[test]
	fn check_inherent_rejects_keep_committee_when_a_committee_can_be_selected() {
		new_test_ext().execute_with(|| {
			let (inherent_data, selection_inputs_hash) = create_inherent_data(&[ALICE, BOB]);
			let call = pallet::Call::keep_committee {
				for_epoch_number: pallet::QueuedCommittee::<Test>::get().epoch + 1,
				selection_inputs_hash: selection_inputs_hash.clone(),
			};
			assert_eq!(
				<SessionCommitteeManagement as ProvideInherent>::check_inherent(
					&call,
					&inherent_data
				),
				Err(InherentError::CommitteeSelectable(selection_inputs_hash))
			);
		});
	}

	#[test]
	fn keep_committee_stores_the_queued_committee_read_at_dispatch() {
		// The kept committee comes from the state the call is dispatched on, so it is the
		// same for the author and every verifier.
		let genesis_validators = [ALICE, BOB];
		new_test_ext_with_genesis_initial_authorities(&genesis_validators).execute_with(|| {
			let queued = pallet::QueuedCommittee::<Test>::get();
			let (_, selection_inputs_hash) = create_inherent_data(&[]);
			assert_ok!(
				pallet::Call::<Test>::keep_committee {
					for_epoch_number: queued.epoch + 1,
					selection_inputs_hash,
				}
				.dispatch_bypass_filter(RuntimeOrigin::none())
			);
			let next = pallet::NextCommittee::<Test>::get().expect("next committee stored");
			assert_eq!(next.epoch, queued.epoch + 1);
			assert_eq!(next.committee, queued.committee);
		});
	}

	#[test]
	fn keep_committee_rejects_wrong_epoch_and_second_call() {
		new_test_ext_with_genesis_initial_authorities(&[ALICE, BOB]).execute_with(|| {
			let epoch = pallet::QueuedCommittee::<Test>::get().epoch;
			let (_, hash) = create_inherent_data(&[]);
			let call = |for_epoch_number| pallet::Call::<Test>::keep_committee {
				for_epoch_number,
				selection_inputs_hash: hash.clone(),
			};
			assert_err!(
				call(epoch + 2)
					.dispatch_bypass_filter(RuntimeOrigin::none())
					.map_err(|e| e.error),
				DispatchError::from(Error::<Test>::InvalidEpoch)
			);
			assert_ok!(call(epoch + 1).dispatch_bypass_filter(RuntimeOrigin::none()));
			assert_err!(
				call(epoch + 1)
					.dispatch_bypass_filter(RuntimeOrigin::none())
					.map_err(|e| e.error),
				DispatchError::from(Error::<Test>::NextCommitteeAlreadySet)
			);
		});
	}

	#[test]
	#[should_panic(expected = "must store the next committee")]
	fn block_without_next_committee_panics_on_finalize() {
		new_test_ext().execute_with(|| {
			assert!(pallet::NextCommittee::<Test>::get().is_none());
			SessionCommitteeManagement::on_finalize(System::block_number());
		});
	}

	#[test]
	fn block_with_next_committee_finalizes() {
		new_test_ext().execute_with(|| {
			set_validators_directly(&[ALICE, BOB], 1).expect("set succeeds");
			SessionCommitteeManagement::on_finalize(System::block_number());
		});
	}

	#[test]
	fn check_inherent_error_includes_hash_if_correct() {
		let mut genesis_validators = [ALICE, BOB];
		new_test_ext_with_genesis_initial_authorities(&genesis_validators).execute_with(|| {
			assert!(pallet::NextCommittee::<Test>::get().is_none());
			let (inherent_data_from_which_committee_cannot_be_selected, selection_inputs_hash) =
				create_inherent_data(&genesis_validators);
			genesis_validators.reverse();
			let call = pallet::Call::set {
				validators: ids_and_keys_fn(&genesis_validators),
				for_epoch_number: 43,
				selection_inputs_hash: selection_inputs_hash.clone(),
			};

			let expected_err =
				InherentError::InvalidValidatorsMatchingHash(selection_inputs_hash.clone());
			assert_eq!(
				<SessionCommitteeManagement as ProvideInherent>::check_inherent(
					&call,
					&inherent_data_from_which_committee_cannot_be_selected
				),
				Err(expected_err)
			);
		});
	}

	#[test]
	fn check_inherent_error_includes_both_hashes_if_different() {
		let mut genesis_validators = [ALICE, BOB];
		new_test_ext_with_genesis_initial_authorities(&genesis_validators).execute_with(|| {
			assert!(pallet::NextCommittee::<Test>::get().is_none());
			let (
				inherent_data_from_which_committee_cannot_be_selected,
				correct_selection_inputs_hash,
			) = create_inherent_data(&genesis_validators);
			let incorrect_selection_inputs_hash = SizedByteString([9u8; 32]);
			genesis_validators.reverse();
			let call = pallet::Call::set {
				validators: ids_and_keys_fn(&genesis_validators),
				for_epoch_number: 43,
				selection_inputs_hash: incorrect_selection_inputs_hash.clone(),
			};

			let expected_err = InherentError::InvalidValidatorsHashMismatch(
				correct_selection_inputs_hash.clone(),
				incorrect_selection_inputs_hash.clone(),
			);
			assert_eq!(
				<SessionCommitteeManagement as ProvideInherent>::check_inherent(
					&call,
					&inherent_data_from_which_committee_cannot_be_selected
				),
				Err(expected_err)
			);
		});
	}
}

mod committee_rotation_tests {
	use super::*;
	#[test]
	fn test_current_committee_epoch() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();
			set_validators_through_inherents(&[ALICE]);
			let current_committee_epoch =
				SessionCommitteeManagement::current_committee_storage().epoch;
			assert_eq!(current_committee_epoch, current_epoch_number());
		});
	}

	#[test]
	fn test_next_committee() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();

			let next_committee = SessionCommitteeManagement::next_committee();
			assert_eq!(next_committee, None);

			set_validators_through_inherents(&[ALICE]);

			let next_committee = SessionCommitteeManagement::next_committee();
			assert_eq!(next_committee, Some(authority_ids(&[ALICE])));
		});
	}

	#[test]
	fn test_rotate_committee() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();

			// first committee is Alice and Bob (from the mock)
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE, BOB])
			);

			// first committee epoch is the one set in the `initialize_first_committee`
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().epoch,
				current_epoch_number()
			);

			// verify that the next committee is not set yet
			assert_eq!(SessionCommitteeManagement::next_committee(), None);

			// set the new committee
			set_validators_through_inherents(&[ALICE]);

			// verify that the next committee is set
			assert_eq!(SessionCommitteeManagement::next_committee(), Some(authority_ids(&[ALICE])));

			// increment the epoch (this only changes to mock value for T::current_epoch_number)
			increment_epoch();

			// rotate the committee
			assert_eq!(rotate_committee(), Some(vec![ALICE.authority_id]));

			// the rotated committee is queued (the session machinery applies it one session
			// later), while the current committee is the previously queued one
			assert_eq!(
				SessionCommitteeManagement::queued_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE])
			);
			assert_eq!(
				SessionCommitteeManagement::queued_committee_storage().epoch,
				current_epoch_number()
			);
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE, BOB])
			);
			// the promoted committee's epoch is stamped with the epoch it starts serving in
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().epoch,
				current_epoch_number()
			);

			// verify that the next committee is not set
			assert_eq!(SessionCommitteeManagement::next_committee(), None);

			// the next rotation promotes the queued committee to the current one
			set_validators_through_inherents(&[BOB]);
			increment_epoch();
			assert_eq!(rotate_committee(), Some(vec![BOB.authority_id]));
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE])
			);
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().epoch,
				current_epoch_number()
			);
		});
	}

	/// After epochs without any block, the first rotation catches up in one step: the committee
	/// that was due in a skipped epoch is queued stamped with the *current* epoch, the inherent
	/// selects the following committee for the epoch after it, and no second rotation is asked
	/// for in this epoch (a second BABE epoch change in one BABE epoch would be rejected by the
	/// BABE client).
	#[test]
	fn test_recover_from_stale_committee() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();

			// first committee is Alice and Bob (from the mock)
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE, BOB])
			);

			// verify that the next committee is not set yet
			assert_eq!(SessionCommitteeManagement::next_committee(), None);

			// set the new committee
			set_validators_through_inherents(&[ALICE]);

			// 3 epochs pass without any blocks
			increment_epoch();
			increment_epoch();
			increment_epoch();
			let current_epoch = current_epoch_number();

			// Alice and Bob, which were the initial committee, are still the committee (stale)
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE, BOB])
			);

			// Alice, which was the next committee, is still the next committee, selected for an
			// epoch that has already passed
			assert_eq!(SessionCommitteeManagement::next_committee(), Some(authority_ids(&[ALICE])));
			assert_eq!(
				SessionCommitteeManagement::next_committee_storage().unwrap().epoch,
				current_epoch - 2
			);

			// the first block after 3 epochs rotates to the next committee (Alice), which is
			// queued for application at the following session — stamped with the current epoch,
			// not the one it was selected for, so the pipeline is caught up in this one rotation
			assert_eq!(rotate_committee(), Some(vec![ALICE.authority_id]));
			assert_eq!(
				SessionCommitteeManagement::queued_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE])
			);
			assert_eq!(SessionCommitteeManagement::queued_committee_storage().epoch, current_epoch);
			// Alice and Bob, promoted from the queue, serve the current epoch and are stamped so
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE, BOB])
			);
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().epoch,
				current_epoch
			);

			// the inherent now selects the committee for the *next* epoch, not for the skipped ones
			assert_eq!(SessionCommitteeManagement::next_committee(), None);
			assert_eq!(
				SessionCommitteeManagement::get_next_unset_epoch_number(),
				current_epoch + 1
			);
			set_validators_through_inherents(&[CHARLIE]);
			assert_eq!(
				SessionCommitteeManagement::next_committee_storage().unwrap().epoch,
				current_epoch + 1
			);

			// and no further rotation is due in this epoch
			assert!(!<SessionCommitteeManagement as pallet_session::ShouldEndSession<u64>>::should_end_session(2));

			// the next epoch rotates as usual: Alice serves, Charlie is queued
			increment_epoch();
			assert!(<SessionCommitteeManagement as pallet_session::ShouldEndSession<u64>>::should_end_session(3));
			assert_eq!(rotate_committee(), Some(vec![CHARLIE.authority_id]));
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE])
			);
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().epoch,
				current_epoch_number()
			);
			assert_eq!(
				SessionCommitteeManagement::queued_committee_storage().epoch,
				current_epoch_number()
			);
		});
	}

	#[test]
	fn store_committee_only_up_to_next_epoch() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();
			set_validators_through_inherents(&[BOB, ALICE]);

			// setting it again should not change the committee
			assert_eq!(create_inherent_set_validators_call(&[ALICE]), None);
		});
	}

	#[test]
	fn do_not_rotate_committee_if_next_committee_is_not_defined() {
		new_test_ext().execute_with(|| {
			initialize_first_committee();

			// verify that the next committee is not set
			assert_eq!(SessionCommitteeManagement::next_committee(), None);

			// rotation should not happen
			assert_eq!(rotate_committee(), None);

			// verify that the committee has not changed
			assert_eq!(
				SessionCommitteeManagement::current_committee_storage().committee.clone(),
				ids_and_keys_fn(&[ALICE, BOB])
			);
		});
	}
}

pub(crate) fn increment_epoch() {
	mock_pallet::CurrentEpoch::<Test>::put(current_epoch_number() + 1);
}

fn set_epoch(epoch: u64) {
	mock_pallet::CurrentEpoch::<Test>::put(epoch);
}

// in real life first epoch will be something much bigger than 0, that's why it is here
const ARBITRARY_FIRST_EPOCH: u64 = 189374234;
fn initialize_first_committee() {
	set_epoch(ARBITRARY_FIRST_EPOCH);
	SessionCommitteeManagement::on_initialize(1);
}

fn rotate_committee() -> Option<Vec<u64>> {
	let committee = SessionCommitteeManagement::rotate_committee_to_next_epoch()?;
	Some(committee.into_iter().map(|(id, _)| id).collect())
}
