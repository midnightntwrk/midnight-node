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

//! # Rewards Pallet
//!
//! Splits each Cardano epoch's block rewards among each pool's operator, ADA delegators and
//! cNIGHT locks, and settles them in bounded chunks, never beyond the NIGHT the Cardano
//! Reserve has released.
//!
//! Implemented against the Native NIGHT Block Production Rewards MIP of
//! midnight-improvement-proposals PR 406, sections Epoch reward split and Bounded native
//! settlement.
//!
//! ## Input
//!
//! Each block draws its reward when it is executed (the MIP's Per-block reward calculation):
//! `N_b = floor(B_s × R)` of the outstanding reward Reserve, of which the fixed subsidy goes to
//! the producing pool and the rest to the treasury. A permissioned author is not eligible: its
//! block draws nothing. [`Pallet::note_block_reward`] adds the parts to the totals of the
//! Cardano epoch the producing committee was selected for (its `mc_epoch`), whichever Cardano
//! epoch the block's own slot is in. Committees produce in the order they were selected, so
//! the first report of a later Cardano epoch closes the epoch before it, and queues it for
//! settlement. Every block reports, an ineligible author's with zero rewards: an epoch closes,
//! is settled, and has its snapshots pruned only once a later one has a report.
//!
//! ## Split
//!
//! A closed epoch `E` is split pool by pool with snapshot `E`, which selected its committees:
//! the operator takes the fixed cost, then the margin of the rest, and what remains is shared
//! in proportion to stake among the pool's pledge, its ADA delegators and its locks, the
//! floors' remainder going to the operator. Stake here is weighed with the snapshot's
//! `ada_reward_weight` and `cnight_reward_weight`, not the weights of committee selection.
//! The operator is paid first, so the split sums every payee's share before anything is
//! paid, a bounded number of payees per block.
//!
//! ## Settlement
//!
//! Entries are then paid in the MIP's order: the treasury, then per pool, ascending, its
//! operator, its delegators by credential and its locks by UTXO, then escrow releases. Each
//! block pays at most `max_updates_per_block` entries (see Parameters), and stops before the
//! first one larger than the released NIGHT not yet paid out, which waits until more is
//! released.
//! A delegator without a single address-lock address for the pool is paid into escrow; an
//! escrow release pays a credential's whole escrow to the one address its address locks name.
//! Only staking locks, those with cNIGHT, are payees: an address lock is walked past.
//!
//! ## Parameters
//!
//! The draw's rate and subsidy and the settlement bound come from the MIP's versioned
//! [`RewardParametersV1`], kept with their whole history in [`RewardParameters`]. A block uses
//! the newest version whose `activation_slot` is not after its slot. Genesis writes version 1
//! from [`Config::InitialParameters`], and so does [`migrations::InitializeRewardParameters`]
//! on a chain that has none; governance appends a later one with
//! [`Pallet::set_reward_parameters`], which keeps the monetary parameters. A block cannot pay
//! more than [`Config::MaxSettlementStepsPerBlock`] entries, whatever the parameters say: its
//! weight is reserved for that many.
//!
//! ## Halt
//!
//! Settlement halts, closed, on a condition of the MIP's Halt and reconciliation, which other
//! pallets report through [`SettlementHalt`]: while [`Halt`] holds, no block pays anything, and
//! no new value becomes claimable. Draws, splits and snapshots go on. Only governance resumes
//! it, with [`Pallet::resume`], naming the published reconciliation, and not while a condition
//! is still outstanding ([`Config::Faults`]). A halt is runtime state like any other, so it
//! rolls back with the block that set it.
//!
//! Settlement runs at the end of the block (see [`Pallet::settle_block`]), the draw at its
//! start. A block's payments form one atomic chunk, identified by the epoch and the chunk's
//! index in it. The ledger applies its credits and its treasury amount together, and if it
//! refuses them, everything the block changed for settlement is rolled back and retried in a
//! later block. The runtime's [`RewardLedger`] applies them with the ledger's `DistributeNight`
//! of kind `Reward`, which moves STAR from `block_reward_pool` into each address's unclaimed
//! rewards, and `PayBlockRewardsToTreasury`. Holders withdraw with the ledger's `ClaimRewards`
//! transaction.
//!
//! ## Finality
//!
//! Rewards are runtime state: a block's draw, an epoch's closing, the split and settlement all
//! roll back with the block that made them, and a reward is final when its block is. What
//! settlement depends on from Cardano, released NIGHT, registrations, locks and stake, is read
//! only from blocks final on Cardano, so a Midnight fork cannot make them disagree.
//!
//! Locks are taken in storage key order: the transaction hash, then the output index's
//! little-endian bytes. For an output index above 255 that is not the MIP's numeric order.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use frame_support::pallet_prelude::*;
use frame_system::pallet_prelude::*;
use midnight_primitives_snapshot::{DelegatorPayout, SnapshotLock, StakeCredential};
pub use pallet::*;
use sidechain_domain::{MainchainKeyHash, McEpochNumber, UtxoId};
use sp_runtime::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};

/// Most payees a block walks or pays, by default: each costs a few storage reads and writes.
pub const DEFAULT_MAX_SETTLEMENT_STEPS_PER_BLOCK: u32 = 500;

mod halt;
pub mod migrations;
mod parameters;
mod runtime_api;
pub use halt::{HaltReason, HaltRecord, OutstandingFaults, SettlementHalt};
pub use parameters::{InvalidParameters, RewardParametersV1};
pub use runtime_api::*;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

/// What the split reads of a pool in the snapshot its epoch's committees were selected from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitTerms {
	/// Where the operator's amount goes.
	pub reward_address: [u8; 32],
	/// STAR per Cardano epoch the operator takes before the margin.
	pub fixed_cost: u128,
	/// The margin, numerator then denominator.
	pub margin: (u64, u64),
	/// The certificate's owners: their rows are the pledge, not delegators.
	pub owners: Vec<[u8; 28]>,
	/// `s`: its rows' terms, its owners' included, plus its locks' terms, each under the
	/// reward weights. Not the pool's virtual stake, and 0 for a pool a committee holds when
	/// the reward weights give its stake no weight.
	pub reward_stake: u128,
	/// The snapshot's `ada_reward_weight`, numerator then denominator.
	pub ada_reward_weight: (u64, u64),
	/// The snapshot's `cnight_reward_weight`, numerator then denominator.
	pub cnight_reward_weight: (u64, u64),
}

/// The stake snapshot, as the split and settlement read it.
pub trait RewardsSnapshot {
	/// The snapshot the committees of Cardano epoch `epoch` were selected from: `epoch`'s own,
	/// `None` when it was not ready and they had no registered members.
	fn selection_snapshot(epoch: McEpochNumber) -> Option<McEpochNumber>;
	/// The terms of `pool` in `snapshot`; `None` when it is not a registered candidate there.
	fn split_terms(snapshot: McEpochNumber, pool: MainchainKeyHash) -> Option<SplitTerms>;
	/// Chunk `chunk` of the pool's stake rows, ascending by credential; `None` past the last.
	fn rows_chunk(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		chunk: u32,
	) -> Option<Vec<(StakeCredential, u64)>>;
	/// Where a delegator's share goes.
	fn delegator_payout(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		credential: StakeCredential,
	) -> DelegatorPayout;
	/// Up to `max` of the pool's locks after `after`, ascending by UTXO.
	fn locks_after(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		after: Option<UtxoId>,
		max: u32,
	) -> Vec<SnapshotLock>;
	/// Holds `amount` STAR in escrow under `credential`.
	fn credit_escrow(credential: StakeCredential, amount: u128);
	/// Up to `max` credentials holding escrow after `after`, ascending.
	fn escrows_after(after: Option<StakeCredential>, max: u32) -> Vec<StakeCredential>;
	/// Takes the whole escrow of `credential` with the address `snapshot` releases it to;
	/// `None`, leaving it held, when there is no such address or nothing held.
	fn release_escrow(
		snapshot: McEpochNumber,
		credential: StakeCredential,
	) -> Option<([u8; 32], u128)>;
	/// Whether `snapshot`'s rows and lock pass are both in: the split reads them.
	fn complete(snapshot: McEpochNumber) -> bool;
	/// Every Cardano epoch up to `epoch` is settled, so nothing reads their snapshots any more.
	fn settled(epoch: McEpochNumber);

	/// Stores `pool` as a registered candidate of a ready, complete `snapshot`: `terms`
	/// except `reward_stake`, which follows from the rest, `rows` as its stake rows, `locks`
	/// as its counting locks, and each of `addresses` as where a delegator's share goes.
	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_pool(
		snapshot: McEpochNumber,
		pool: MainchainKeyHash,
		terms: &SplitTerms,
		rows: Vec<(StakeCredential, u64)>,
		locks: Vec<SnapshotLock>,
		addresses: Vec<(StakeCredential, [u8; 32])>,
	);

	/// Holds `amount` in escrow under `credential`, released with `snapshot` to `address`.
	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_escrow(
		snapshot: McEpochNumber,
		credential: StakeCredential,
		amount: u128,
		address: [u8; 32],
	);
}

/// A block's author, as the committee producing it records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Authorship {
	/// The Cardano epoch the committee was selected for: the block's rewards belong to it.
	pub mc_epoch: McEpochNumber,
	/// The author's pool, for a registered member; `None` for a permissioned one, which earns
	/// nothing.
	pub pool: Option<MainchainKeyHash>,
}

/// Who produced the block being executed.
pub trait BlockAuthorship {
	/// The author of the current block; `None` when it cannot be told, or its committee has no
	/// Cardano epoch (the genesis committee).
	fn block_author() -> Option<Authorship>;
}

/// The settlement gate: released NIGHT available to settle, `L - S`.
pub trait SettlementGate {
	/// `unassigned_released`, in STAR.
	fn unassigned_released() -> u128;
	/// Records `amount` paid out of `block_reward_pool`; `false` when it exceeds
	/// [`Self::unassigned_released`], which changes nothing.
	fn note_settled(amount: u128) -> bool;

	/// Makes `amount` more NIGHT released.
	#[cfg(feature = "runtime-benchmarks")]
	fn set_up_benchmark_release(amount: u128);
}

/// The ledger refused a reward operation.
#[derive(Debug, PartialEq, Eq)]
pub struct LedgerRejected;

/// One block's settlement chunk: what the ledger must move out of `block_reward_pool`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RewardChunk {
	/// The Cardano epoch being settled.
	pub epoch: McEpochNumber,
	/// The chunk's index within the epoch, from 0: with the epoch, its replay identifier.
	pub index: u32,
	/// STAR into the unclaimed rewards of each address, in settlement order.
	pub credits: Vec<([u8; 32], u128)>,
	/// STAR to the treasury.
	pub treasury: u128,
}

impl RewardChunk {
	/// Whether the chunk moves nothing.
	pub fn is_empty(&self) -> bool {
		self.credits.is_empty() && self.treasury == 0
	}
}

/// The ledger operations settlement applies.
pub trait RewardLedger {
	/// Applies `chunk` whole or not at all: its credits through the MIP's reward-chunk entry
	/// point, its treasury amount through the treasury path.
	fn apply_reward_chunk(chunk: &RewardChunk) -> Result<(), LedgerRejected>;
}

/// A payee of a pool (the MIP's `RewardPayee`).
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum RewardPayee {
	/// The pool's operator.
	Operator,
	/// An ADA delegator that is not one of the pool's owners.
	Delegator {
		/// Its stake credential.
		stake_credential: StakeCredential,
	},
	/// A lock naming the pool.
	Lock {
		/// The lock's UTXO.
		utxo: UtxoId,
	},
}

/// One entry of an epoch's settlement (the MIP's `SettlementEntry`).
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum SettlementEntry {
	/// The treasury's amount.
	Treasury,
	/// A payee of a pool.
	Pool {
		/// The pool.
		operator_id: MainchainKeyHash,
		/// The payee.
		payee: RewardPayee,
	},
	/// A credential's whole escrow, paid to the address its address locks name.
	EscrowRelease {
		/// The credential.
		stake_credential: StakeCredential,
	},
}

/// Where an entry was paid.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum Destination {
	/// The treasury.
	Treasury,
	/// The unclaimed rewards of a Midnight address.
	Address([u8; 32]),
	/// Escrow under a stake credential.
	Escrow(StakeCredential),
}

/// One pool's split of an epoch (the MIP's Epoch reward split), in STAR.
#[derive(
	Clone,
	Debug,
	Default,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub struct PoolSplit {
	/// `P_pool`: the pool's producer total.
	pub producer_total: u128,
	/// The fixed cost.
	pub fixed_cost: u128,
	/// The margin, numerator then denominator.
	pub margin: (u64, u64),
	/// The fixed cost and the margin the operator takes.
	pub operator_cut: u128,
	/// What is shared in proportion to stake.
	pub shared: u128,
	/// `s`: the pool's stake under the reward weights.
	pub stake: u128,
	/// `s_operator`: the pledge's terms of stake, `floor(lovelace × ada_reward_weight)` per
	/// owner's row.
	pub pledge: u128,
	/// The delegators' shares.
	pub delegators: u128,
	/// The locks' shares.
	pub locks: u128,
	/// What the floors left of `shared`, paid to the operator.
	pub remainder: u128,
	/// The operator's whole amount: the cut, the pledge's share and the remainder.
	pub operator: u128,
}

/// A position among a pool's payees: its stake rows, then its locks.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum PayeePos {
	/// Row `index` of rows chunk `chunk` comes next.
	Rows {
		/// The chunk.
		chunk: u32,
		/// The row within it.
		index: u32,
	},
	/// The lock after `after` comes next.
	Locks {
		/// The last lock taken.
		after: Option<UtxoId>,
	},
	/// No payee is left.
	Done,
}

impl PayeePos {
	/// Before the first payee.
	pub const START: Self = Self::Rows { chunk: 0, index: 0 };
}

/// What the split has summed of a pool's payees so far.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub struct SplitProgress {
	/// The owners' terms of stake under the reward weights.
	pub pledge: u128,
	/// The delegators' shares.
	pub delegators: u128,
	/// The locks' shares.
	pub locks: u128,
	/// Every payee's stake, the pledge included, to check against `s`.
	pub stake: u128,
}

/// Where the settlement of an epoch stands.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub enum Phase {
	/// Summing `pool`'s payees' shares.
	Split {
		/// The pool.
		pool: MainchainKeyHash,
		/// The next payee.
		payees: PayeePos,
		/// The sums so far.
		progress: SplitProgress,
	},
	/// The treasury's amount is due.
	Treasury,
	/// Paying `pool`'s payees: the operator while `payees` is `None`.
	Pools {
		/// The pool.
		pool: MainchainKeyHash,
		/// The next payee after the operator.
		payees: Option<PayeePos>,
	},
	/// Releasing escrows, the credential after `after` next.
	Escrow {
		/// The last credential taken.
		after: Option<StakeCredential>,
	},
}

/// The epoch being settled.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub struct Cursor {
	/// The Cardano epoch.
	pub epoch: McEpochNumber,
	/// The snapshot its committees were selected from; `None` when there was none, and so
	/// no pool to split.
	pub snapshot: Option<McEpochNumber>,
	/// Where it stands.
	pub phase: Phase,
}

/// The fixed cost and margin the operator takes of `producer_total`, and what is shared.
pub fn operator_cut(producer_total: u128, fixed_cost: u128, margin: (u64, u64)) -> (u128, u128) {
	let fixed = producer_total.min(fixed_cost);
	let rest = producer_total - fixed;
	let (m_n, m_d) = margin;
	let margin_cut =
		if m_d == 0 { rest } else { mul_div(rest, u128::from(m_n.min(m_d)), u128::from(m_d)) };
	let cut = fixed + margin_cut;
	(cut, producer_total - cut)
}

/// `floor(shared × stake / total)`; 0 when `total` is 0.
pub fn share(shared: u128, stake: u128, total: u128) -> u128 {
	if total == 0 { 0 } else { mul_div(shared, stake, total) }
}

/// A delegator's term of stake, `floor(lovelace × a_n / a_d)`, `a_n / a_d` being
/// `ada_reward_weight`.
pub fn ada_stake(lovelace: u64, ada_reward_weight: (u64, u64)) -> u128 {
	let (a_n, a_d) = ada_reward_weight;
	if a_d == 0 { 0 } else { u128::from(lovelace) * u128::from(a_n) / u128::from(a_d) }
}

/// A lock's term of stake, `floor(cnight × w_n / w_d)`, `w_n / w_d` being
/// `cnight_reward_weight`.
pub fn lock_stake(cnight: u128, cnight_reward_weight: (u64, u64)) -> u128 {
	let (w_n, w_d) = cnight_reward_weight;
	if w_d == 0 { 0 } else { mul_div(cnight, u128::from(w_n), u128::from(w_d)) }
}

/// `floor(a × b / c)` for `c > 0`, with a 256-bit intermediate; saturates if the result does
/// not fit, which no STAR amount reaches.
fn mul_div(a: u128, b: u128, c: u128) -> u128 {
	multiply_by_rational_with_rounding(a, b, c, Rounding::Down).unwrap_or(u128::MAX)
}

/// One of a pool's stake rows or locks, as the split and settlement walk them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PayeeItem {
	/// A row of one of the pool's owners: part of the pledge.
	Owner {
		/// Its lovelace.
		lovelace: u64,
	},
	/// Another row.
	Delegator {
		/// The credential.
		credential: StakeCredential,
		/// Its lovelace.
		lovelace: u64,
		/// Where its share goes.
		payout: DelegatorPayout,
	},
	/// A lock.
	Lock(SnapshotLock),
}

/// How a settlement step ended.
enum Flow {
	/// It can go on.
	Continue,
	/// It must wait for a later block: released NIGHT is short, or the ledger refused an
	/// operation.
	Wait,
	/// Every entry of the epoch is paid.
	Finished,
}

#[frame_support::pallet]
// clippy 1.100 lints FRAME-generated code; these fire on macro output, not on this module.
#[allow(clippy::clone_on_copy, clippy::redundant_field_names, clippy::duplicated_attributes)]
pub mod pallet {
	use super::*;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// The stake snapshot.
		type Snapshot: RewardsSnapshot;
		/// Released NIGHT available to settle.
		type Gate: SettlementGate;
		/// The ledger's reward operations.
		type Ledger: RewardLedger;
		/// Most payees a block walks or pays, whatever `max_updates_per_block` says: the
		/// weight `on_initialize` reserves.
		#[pallet::constant]
		type MaxSettlementStepsPerBlock: Get<u32>;
		/// Who produced the block being executed.
		type BlockAuthor: BlockAuthorship;
		/// The reward Reserve at activation, in STAR: `B_o` before the first draw.
		#[pallet::constant]
		type InitialRewardReserve: Get<u128>;
		/// Version 1 of the reward parameters, which genesis and
		/// [`migrations::InitializeRewardParameters`] write with their own `activation_slot`.
		type InitialParameters: Get<RewardParametersV1>;
		/// The slot of the block being executed.
		type CurrentSlot: Get<u64>;
		/// Who may append a parameter version or resume a halt: governance.
		type GovernanceOrigin: EnsureOrigin<Self::RuntimeOrigin>;
		/// Conditions that keep a halt in force until the reconciliation clears them.
		type Faults: OutstandingFaults;
	}

	#[pallet::genesis_config]
	#[derive(frame_support::DefaultNoBound)]
	pub struct GenesisConfig<T: Config> {
		#[serde(skip)]
		pub _marker: PhantomData<T>,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			let parameters = RewardParametersV1 {
				version: 1,
				activation_slot: 0,
				..T::InitialParameters::get()
			};
			parameters.validate().expect("the initial reward parameters must be valid");
			Pallet::<T>::store_parameters(parameters);
		}
	}

	#[pallet::error]
	pub enum Error<T> {
		/// `version` is not the latest version plus one.
		VersionNotNext,
		/// `activation_slot` is not later than the latest version's and the current slot.
		ActivationNotLater,
		/// A denominator, `expected_blocks_per_year` or `B` is 0.
		ZeroParameter,
		/// `B + T` is above one.
		AllocationAboveOne,
		/// The distribution rate is not the exactly reduced derivation from `pi`, `B`, `T` and
		/// `gamma`.
		DistributionRateNotDerived,
		/// The parameters overflow the arithmetic that checks them.
		ParameterOverflow,
		/// `pi`, `B`, `T` or the subsidy ratio differs from the latest version: no governance
		/// action changes them.
		MonetaryParameterChanged,
		/// `max_updates_per_block` is 0 or above `MaxSettlementStepsPerBlock`.
		UpdatesPerBlockOutOfRange,
		/// No parameter version exists yet.
		NoParameters,
		/// Settlement is not halted.
		NotHalted,
		/// A halt condition is still outstanding.
		FaultOutstanding,
	}

	impl<T> From<InvalidParameters> for Error<T> {
		fn from(invalid: InvalidParameters) -> Self {
			match invalid {
				InvalidParameters::Zero => Error::ZeroParameter,
				InvalidParameters::AllocationAboveOne => Error::AllocationAboveOne,
				InvalidParameters::DistributionRateNotDerived => Error::DistributionRateNotDerived,
				InvalidParameters::Overflow => Error::ParameterOverflow,
			}
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Appends a version of the reward parameters, which applies from its
		/// `activation_slot` (native NIGHT block rewards MIP, Tokenomics parameters).
		///
		/// The version must be the latest plus one, activate after the latest version and the
		/// current slot, pass the MIP's checks, and keep `pi`, `B`, `T` and the subsidy ratio:
		/// what it may change is `gamma` with `R` rescaled, `max_updates_per_block` and the
		/// hashes.
		// Reads the latest version and the current slot, writes the new version and the
		// latest; no benchmark yet.
		#[pallet::call_index(0)]
		#[pallet::weight(T::DbWeight::get().reads_writes(3, 2).saturating_add(Weight::from_parts(20_000_000, 0)))]
		pub fn set_reward_parameters(
			origin: OriginFor<T>,
			parameters: RewardParametersV1,
		) -> DispatchResult {
			T::GovernanceOrigin::ensure_origin(origin)?;
			let latest = LatestParametersVersion::<T>::get()
				.and_then(RewardParameters::<T>::get)
				.ok_or(Error::<T>::NoParameters)?;
			ensure!(parameters.version == latest.version + 1, Error::<T>::VersionNotNext);
			ensure!(
				parameters.activation_slot > latest.activation_slot
					&& parameters.activation_slot > T::CurrentSlot::get(),
				Error::<T>::ActivationNotLater
			);
			parameters.validate().map_err(Error::<T>::from)?;
			ensure!(
				latest.same_monetary_parameters(&parameters),
				Error::<T>::MonetaryParameterChanged
			);
			ensure!(
				(1..=T::MaxSettlementStepsPerBlock::get())
					.contains(&parameters.max_updates_per_block),
				Error::<T>::UpdatesPerBlockOutOfRange
			);
			Self::store_parameters(parameters);
			Ok(())
		}

		/// Resumes halted settlement once the incident reconciliation is published, naming it
		/// by `reconciliation_hash`. Refused while a halt condition is still outstanding: the
		/// state repairs the reconciliation calls for are actions of their own, taken before.
		#[pallet::call_index(1)]
		#[pallet::weight(T::DbWeight::get().reads_writes(3, 2))]
		pub fn resume(origin: OriginFor<T>, reconciliation_hash: [u8; 32]) -> DispatchResult {
			T::GovernanceOrigin::ensure_origin(origin)?;
			ensure!(Halt::<T>::exists(), Error::<T>::NotHalted);
			ensure!(T::Faults::outstanding().is_none(), Error::<T>::FaultOutstanding);
			Halt::<T>::kill();
			Self::deposit_event(Event::<T>::SettlementResumed { reconciliation_hash });
			Ok(())
		}
	}

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// A pool's split of an epoch.
		PoolSplit {
			/// The Cardano epoch.
			epoch: McEpochNumber,
			/// The pool.
			pool: MainchainKeyHash,
			/// The split.
			split: PoolSplit,
		},
		/// A pool with a producer total is not a registered candidate of the epoch's snapshot,
		/// so it cannot be split; its reward stays unsettled.
		PoolNotSplit {
			/// The Cardano epoch.
			epoch: McEpochNumber,
			/// The pool.
			pool: MainchainKeyHash,
			/// Its producer total.
			producer_total: u128,
		},
		/// An entry was paid.
		RewardSettled {
			/// The Cardano epoch.
			epoch: McEpochNumber,
			/// The entry.
			entry: SettlementEntry,
			/// Where it went.
			to: Destination,
			/// STAR.
			amount: u128,
		},
		/// The ledger applied a settlement chunk.
		ChunkApplied {
			/// The Cardano epoch.
			epoch: McEpochNumber,
			/// The chunk's index within the epoch.
			chunk_index: u32,
			/// How many address credits it held.
			credits: u32,
			/// Their STAR.
			credited: u128,
			/// The treasury's STAR.
			treasury: u128,
		},
		/// A block's reward (the MIP's `BlockRewardRecordV1`, without the fields not kept yet).
		BlockRewardRecorded {
			/// The version of the reward parameters the block used; `None` while there is
			/// none, when it draws nothing.
			parameters_version: Option<u32>,
			/// The Cardano epoch the producing committee was selected for.
			cardano_epoch: McEpochNumber,
			/// The author's pool; `None` for a permissioned author.
			operator_id: Option<MainchainKeyHash>,
			/// `N_b`: what the block drew from the reward Reserve, in STAR.
			base_draw: u128,
			/// `N_a`: the producing pool's part.
			producer_reward: u128,
			/// `N_t`: the treasury's part.
			treasury_reward: u128,
		},
		/// Every entry of an epoch is paid.
		EpochSettled {
			/// The Cardano epoch.
			epoch: McEpochNumber,
		},
		/// Settlement halted.
		SettlementHalted {
			/// The condition found.
			reason: HaltReason,
			/// The Cardano transaction it was found in, if any.
			cardano_tx: Option<sidechain_domain::McTxHash>,
		},
		/// Another halt condition, found while settlement was halted already.
		HaltConditionFound {
			/// The condition found.
			reason: HaltReason,
			/// The Cardano transaction it was found in, if any.
			cardano_tx: Option<sidechain_domain::McTxHash>,
		},
		/// Governance resumed settlement.
		SettlementResumed {
			/// The published incident reconciliation it relies on.
			reconciliation_hash: [u8; 32],
		},
		/// A version of the reward parameters is stored.
		RewardParametersSet {
			/// Its version.
			version: u32,
			/// The first slot it applies to.
			activation_slot: u64,
		},
	}

	/// Every version of the reward parameters, by version.
	#[pallet::storage]
	pub type RewardParameters<T: Config> =
		StorageMap<_, Twox64Concat, u32, RewardParametersV1, OptionQuery>;

	/// The halt in force, if settlement is halted.
	#[pallet::storage]
	pub type Halt<T: Config> = StorageValue<_, HaltRecord, OptionQuery>;

	/// The newest version in [`RewardParameters`].
	#[pallet::storage]
	pub type LatestParametersVersion<T: Config> = StorageValue<_, u32, OptionQuery>;

	/// Each pool's producer total per Cardano epoch, `P_pool`. Keyed by the pool's id as
	/// is, a hash, so a prefix iterates ascending by pool.
	#[pallet::storage]
	pub type PoolRewards<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Identity,
		MainchainKeyHash,
		u128,
		ValueQuery,
	>;

	/// The treasury's total per Cardano epoch.
	#[pallet::storage]
	pub type TreasuryRewards<T: Config> =
		StorageMap<_, Twox64Concat, McEpochNumber, u128, ValueQuery>;

	/// The Cardano epoch whose rewards are being added up.
	#[pallet::storage]
	pub type OpenEpoch<T: Config> = StorageValue<_, McEpochNumber, OptionQuery>;

	/// Closed epochs awaiting settlement, by their place in the queue: from [`QueueHead`], the
	/// one being settled, to [`QueueTail`], exclusive. Unbounded: an epoch whose settlement
	/// waits for released NIGHT holds up the later ones, and none of them is ever dropped.
	#[pallet::storage]
	pub type ClosedEpochs<T: Config> = StorageMap<_, Twox64Concat, u64, McEpochNumber, OptionQuery>;

	/// The place in [`ClosedEpochs`] of the epoch being settled.
	#[pallet::storage]
	pub type QueueHead<T: Config> = StorageValue<_, u64, ValueQuery>;

	/// The place in [`ClosedEpochs`] the next closed epoch takes.
	#[pallet::storage]
	pub type QueueTail<T: Config> = StorageValue<_, u64, ValueQuery>;

	/// Each pool's split per Cardano epoch, once its payees are summed.
	#[pallet::storage]
	pub type PoolSplits<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		McEpochNumber,
		Identity,
		MainchainKeyHash,
		PoolSplit,
		OptionQuery,
	>;

	/// `B_o`: the reward Reserve not drawn yet, in STAR; `None` before the first draw, when it
	/// is `InitialRewardReserve`.
	#[pallet::storage]
	pub type RewardReserveOutstanding<T: Config> = StorageValue<_, u128, OptionQuery>;

	/// `D`: every draw so far, in STAR. `InitialRewardReserve = B_o + D`.
	#[pallet::storage]
	pub type CumulativeBaseDraw<T: Config> = StorageValue<_, u128, ValueQuery>;

	/// STAR credited to each reward address by applied settlement chunks, cumulative: unlike
	/// the ledger's unclaimed rewards, claims do not reduce it.
	#[pallet::storage]
	pub type CreditedRewards<T: Config> = StorageMap<_, Identity, [u8; 32], u128, ValueQuery>;

	/// STAR paid to the treasury by applied settlement chunks.
	#[pallet::storage]
	pub type TreasuryPaid<T: Config> = StorageValue<_, u128, ValueQuery>;

	/// How many chunks of each Cardano epoch's settlement the ledger has applied: the index of
	/// the next.
	#[pallet::storage]
	pub type ChunkCount<T: Config> = StorageMap<_, Twox64Concat, McEpochNumber, u32, ValueQuery>;

	/// Where the settlement of the epoch at [`QueueHead`] stands.
	#[pallet::storage]
	pub type SettlementCursor<T: Config> = StorageValue<_, Cursor, OptionQuery>;

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
			Self::record_block();
			// Placeholder until the pallet is benchmarked: the block's draw, the parameter
			// lookups of the draw and of settlement, and a few reads and writes per payee for the
			// most `settle_block` may pay at the end of the block.
			let steps = u64::from(T::MaxSettlementStepsPerBlock::get());
			T::DbWeight::get().reads_writes(
				steps.saturating_mul(4).saturating_add(17),
				steps.saturating_mul(3).saturating_add(6),
			)
		}
	}

	impl<T: Config> Pallet<T> {
		/// The block's share of settlement. The runtime calls it at the end of the block, once
		/// the timestamp is set and before the ledger's post-block update, so the ledger applies
		/// the chunk with the block's own `tblock`. Its weight is reserved by `on_initialize`.
		pub fn settle_block() {
			Self::settle();
		}

		/// The halt in force, if settlement is halted.
		pub fn halt_state() -> Option<HaltRecord> {
			Halt::<T>::get()
		}

		/// Stores `parameters` as the newest version.
		pub(crate) fn store_parameters(parameters: RewardParametersV1) {
			let (version, activation_slot) = (parameters.version, parameters.activation_slot);
			RewardParameters::<T>::insert(version, parameters);
			LatestParametersVersion::<T>::put(version);
			Self::deposit_event(Event::<T>::RewardParametersSet { version, activation_slot });
		}

		/// The parameter version that applies to the block being executed: the newest whose
		/// `activation_slot` is not after the current slot.
		pub fn active_parameters() -> Option<RewardParametersV1> {
			let slot = T::CurrentSlot::get();
			let latest = LatestParametersVersion::<T>::get()?;
			(1..=latest)
				.rev()
				.filter_map(RewardParameters::<T>::get)
				.find(|parameters| parameters.activation_slot <= slot)
		}

		/// Every version of the reward parameters, oldest first.
		pub fn parameter_history() -> Vec<RewardParametersV1> {
			let latest = LatestParametersVersion::<T>::get().unwrap_or(0);
			(1..=latest).filter_map(RewardParameters::<T>::get).collect()
		}

		/// Draws the reward of the block being executed and adds it to its epoch's totals.
		fn record_block() {
			let Some(author) = T::BlockAuthor::block_author() else {
				return;
			};
			let parameters = Self::active_parameters();
			let (base_draw, producer_reward, treasury_reward) = match (author.pool, &parameters) {
				(Some(_), Some(parameters)) => Self::draw(parameters),
				_ => (0, 0, 0),
			};
			Self::deposit_event(Event::<T>::BlockRewardRecorded {
				parameters_version: parameters.map(|p| p.version),
				cardano_epoch: author.mc_epoch,
				operator_id: author.pool,
				base_draw,
				producer_reward,
				treasury_reward,
			});
			Self::note_block_reward(author.mc_epoch, author.pool, producer_reward, treasury_reward);
		}

		/// An eligible block's draw from the outstanding reward Reserve: `N_b`, the producer's
		/// `N_a` and the treasury's `N_t`.
		fn draw(parameters: &RewardParametersV1) -> (u128, u128, u128) {
			let outstanding =
				RewardReserveOutstanding::<T>::get().unwrap_or_else(T::InitialRewardReserve::get);
			let (r_n, r_d) = parameters.distribution_rate();
			let base = if r_d == 0 { 0 } else { mul_div(outstanding, r_n, r_d).min(outstanding) };
			let (s_n, s_d) = parameters.fixed_subsidy();
			let fixed = if s_d == 0 { base } else { mul_div(base, s_n.min(s_d), s_d) };
			// TODO: utilization, an open question in the MIP, is taken as 0, so the producer gets
			// the fixed subsidy alone and the treasury the rest.
			let producer = fixed;
			RewardReserveOutstanding::<T>::put(outstanding - base);
			CumulativeBaseDraw::<T>::mutate(|drawn| *drawn = drawn.saturating_add(base));
			(base, producer, base - producer)
		}

		/// Adds a block's reward to Cardano epoch `epoch`'s totals: `producer` STAR to
		/// `pool`'s, `treasury` STAR to the treasury's. `epoch` is the producing committee's
		/// `mc_epoch`. A report for a later epoch than the open one closes it and queues it for
		/// settlement. Every block reports, an ineligible author's with no pool and nothing.
		pub fn note_block_reward(
			epoch: McEpochNumber,
			pool: Option<MainchainKeyHash>,
			producer: u128,
			treasury: u128,
		) {
			match OpenEpoch::<T>::get() {
				Some(open) if epoch < open => {
					log::error!(
						target: "rewards",
						"A block reward for Cardano epoch {} after epoch {} was closed; ignored.",
						epoch.0, open.0,
					);
					return;
				},
				Some(open) if epoch > open => Self::close(open),
				_ => {},
			}
			OpenEpoch::<T>::put(epoch);
			if let (Some(pool), true) = (pool, producer > 0) {
				PoolRewards::<T>::mutate(epoch, pool, |total| {
					*total = total.saturating_add(producer)
				});
			}
			if treasury > 0 {
				TreasuryRewards::<T>::mutate(epoch, |total| {
					*total = total.saturating_add(treasury)
				});
			}
		}

		fn close(epoch: McEpochNumber) {
			let tail = QueueTail::<T>::get();
			ClosedEpochs::<T>::insert(tail, epoch);
			QueueTail::<T>::put(tail.saturating_add(1));
		}

		/// The reward Reserve and settlement, for [`RewardsApi`].
		pub fn rewards_state() -> RewardsState {
			RewardsState {
				reserve_outstanding: RewardReserveOutstanding::<T>::get()
					.unwrap_or_else(T::InitialRewardReserve::get),
				cumulative_base_draw: CumulativeBaseDraw::<T>::get(),
				treasury_paid: TreasuryPaid::<T>::get(),
				open_epoch: OpenEpoch::<T>::get(),
				closed_epochs: Self::closed_epochs(),
			}
		}

		/// Cardano epoch `epoch`'s rewards, for [`RewardsApi`].
		pub fn epoch_rewards(epoch: McEpochNumber) -> EpochRewards {
			EpochRewards {
				treasury: TreasuryRewards::<T>::get(epoch),
				pools: PoolRewards::<T>::iter_prefix(epoch)
					.map(|(pool, total)| (pool, total, PoolSplits::<T>::get(epoch, pool)))
					.collect(),
			}
		}

		/// STAR credited to each reward address, for [`RewardsApi`].
		pub fn credited_rewards() -> Vec<([u8; 32], u128)> {
			CreditedRewards::<T>::iter().collect()
		}

		/// The closed epochs awaiting settlement, oldest first.
		pub fn closed_epochs() -> Vec<McEpochNumber> {
			(QueueHead::<T>::get()..QueueTail::<T>::get())
				.filter_map(ClosedEpochs::<T>::get)
				.collect()
		}

		/// One block's share of settlement; returns how many steps it took.
		pub(crate) fn settle() -> u32 {
			use frame_support::storage::{TransactionOutcome, with_transaction};
			let mut steps = 0;
			let _ = with_transaction(|| -> TransactionOutcome<Result<(), DispatchError>> {
				let (taken, chunk) = Self::settle_pass();
				steps = taken;
				let Some(chunk) = chunk.filter(|c| !c.is_empty()) else {
					return TransactionOutcome::Commit(Ok(()));
				};
				match T::Ledger::apply_reward_chunk(&chunk) {
					Ok(()) => {
						Self::note_chunk_applied(&chunk);
						TransactionOutcome::Commit(Ok(()))
					},
					Err(LedgerRejected) => {
						log::warn!(
							target: "rewards",
							"The ledger refused chunk {} of Cardano epoch {}; retrying in a later block.",
							chunk.index, chunk.epoch.0,
						);
						TransactionOutcome::Rollback(Err(DispatchError::Other(
							"reward chunk refused",
						)))
					},
				}
			});
			steps
		}

		/// Records a chunk the ledger applied.
		pub(crate) fn note_chunk_applied(chunk: &RewardChunk) {
			ChunkCount::<T>::insert(chunk.epoch, chunk.index + 1);
			for (address, amount) in &chunk.credits {
				CreditedRewards::<T>::mutate(address, |credited| {
					*credited = credited.saturating_add(*amount)
				});
			}
			TreasuryPaid::<T>::mutate(|paid| *paid = paid.saturating_add(chunk.treasury));
			Self::deposit_event(Event::<T>::ChunkApplied {
				epoch: chunk.epoch,
				chunk_index: chunk.index,
				credits: chunk.credits.len() as u32,
				credited: chunk.credits.iter().map(|(_, a)| a).sum(),
				treasury: chunk.treasury,
			});
		}

		/// Settles up to the block's budget, within one epoch; returns the steps taken and the
		/// chunk the ledger must apply, if an epoch was being settled.
		pub(crate) fn settle_pass() -> (u32, Option<RewardChunk>) {
			if Halt::<T>::exists() {
				return (0, None);
			}
			let max = Self::active_parameters()
				.map_or(0, |p| p.max_updates_per_block.min(T::MaxSettlementStepsPerBlock::get()));
			let mut budget = max;
			let mut chunk: Option<RewardChunk> = None;
			while budget > 0 {
				let mut cursor = match SettlementCursor::<T>::get() {
					Some(cursor) => cursor,
					None => match Self::start() {
						Some(cursor) => cursor,
						None => break,
					},
				};
				let chunk = chunk.get_or_insert_with(|| RewardChunk {
					epoch: cursor.epoch,
					index: ChunkCount::<T>::get(cursor.epoch),
					..Default::default()
				});
				let flow = match cursor.phase {
					Phase::Split { .. } => Self::split_step(&mut cursor, &mut budget),
					Phase::Treasury => Self::treasury_step(&mut cursor, &mut budget, chunk),
					Phase::Pools { .. } => Self::pools_step(&mut cursor, &mut budget, chunk),
					Phase::Escrow { .. } => Self::escrow_step(&mut cursor, &mut budget, chunk),
				};
				match flow {
					Flow::Continue => SettlementCursor::<T>::put(cursor),
					Flow::Wait => {
						SettlementCursor::<T>::put(cursor);
						break;
					},
					// A chunk belongs to one epoch: the next starts in a later block.
					Flow::Finished => {
						Self::finish(cursor.epoch);
						break;
					},
				}
			}
			(max - budget, chunk)
		}

		/// Starts the settlement of the oldest closed epoch, if any.
		fn start() -> Option<Cursor> {
			let epoch = ClosedEpochs::<T>::get(QueueHead::<T>::get())?;
			let snapshot = T::Snapshot::selection_snapshot(epoch);
			let phase = match (snapshot, Self::next_pool(epoch, None)) {
				(Some(_), Some(pool)) => {
					Phase::Split { pool, payees: PayeePos::START, progress: Default::default() }
				},
				_ => Phase::Treasury,
			};
			Some(Cursor { epoch, snapshot, phase })
		}

		fn finish(epoch: McEpochNumber) {
			let head = QueueHead::<T>::get();
			ClosedEpochs::<T>::remove(head);
			QueueHead::<T>::put(head.saturating_add(1));
			SettlementCursor::<T>::kill();
			// Nothing reads the snapshots of this epoch and earlier ones any more.
			T::Snapshot::settled(epoch);
			Self::deposit_event(Event::<T>::EpochSettled { epoch });
		}

		/// The first pool of `epoch` with a producer total after `after`, ascending.
		fn next_pool(
			epoch: McEpochNumber,
			after: Option<MainchainKeyHash>,
		) -> Option<MainchainKeyHash> {
			match after {
				None => PoolRewards::<T>::iter_key_prefix(epoch).next(),
				Some(pool) => PoolRewards::<T>::iter_key_prefix_from(
					epoch,
					PoolRewards::<T>::hashed_key_for(epoch, pool),
				)
				.next(),
			}
		}

		/// Up to `max` of the pool's payees from `pos`, each with the position after it, and
		/// the position after the last one returned.
		pub(crate) fn payees(
			snapshot: McEpochNumber,
			pool: MainchainKeyHash,
			owners: &[[u8; 28]],
			mut pos: PayeePos,
			max: u32,
		) -> (Vec<(PayeeItem, PayeePos)>, PayeePos) {
			let mut out = Vec::new();
			while (out.len() as u32) < max {
				match pos {
					PayeePos::Rows { chunk, index } => {
						let Some(rows) = T::Snapshot::rows_chunk(snapshot, pool, chunk) else {
							pos = PayeePos::Locks { after: None };
							continue;
						};
						let room = (max as usize).saturating_sub(out.len());
						for (i, (credential, lovelace)) in
							rows.iter().enumerate().skip(index as usize).take(room)
						{
							let item = match credential {
								StakeCredential::Key(hash) if owners.contains(hash) => {
									PayeeItem::Owner { lovelace: *lovelace }
								},
								_ => PayeeItem::Delegator {
									credential: *credential,
									lovelace: *lovelace,
									payout: T::Snapshot::delegator_payout(
										snapshot,
										pool,
										*credential,
									),
								},
							};
							pos = PayeePos::Rows { chunk, index: i as u32 + 1 };
							out.push((item, pos));
						}
						if let PayeePos::Rows { chunk, index } = pos {
							if index as usize >= rows.len() {
								pos = PayeePos::Rows { chunk: chunk + 1, index: 0 };
							}
						}
					},
					PayeePos::Locks { after } => {
						let room = max - out.len() as u32;
						let locks = T::Snapshot::locks_after(snapshot, pool, after, room);
						let full = locks.len() as u32 == room;
						for lock in locks {
							pos = PayeePos::Locks { after: Some(lock.utxo) };
							out.push((PayeeItem::Lock(lock), pos));
						}
						if !full {
							pos = PayeePos::Done;
						}
					},
					PayeePos::Done => break,
				}
			}
			(out, pos)
		}

		fn split_step(cursor: &mut Cursor, budget: &mut u32) -> Flow {
			let (Some(snapshot), Phase::Split { pool, payees, mut progress }) =
				(cursor.snapshot, cursor.phase)
			else {
				return Flow::Continue;
			};
			// The rows of a large snapshot can still be coming in when its epoch closes.
			if !T::Snapshot::complete(snapshot) {
				return Flow::Wait;
			}
			let epoch = cursor.epoch;
			let producer_total = PoolRewards::<T>::get(epoch, pool);
			let Some(terms) = T::Snapshot::split_terms(snapshot, pool) else {
				*budget -= 1;
				Self::deposit_event(Event::<T>::PoolNotSplit { epoch, pool, producer_total });
				cursor.phase = Self::after_split(epoch, pool);
				return Flow::Continue;
			};
			let (_, shared) = operator_cut(producer_total, terms.fixed_cost, terms.margin);
			let s = terms.reward_stake;
			let (items, end) = Self::payees(snapshot, pool, &terms.owners, payees, *budget);
			*budget = budget.saturating_sub((items.len() as u32).max(1));
			for (item, _) in items {
				match item {
					PayeeItem::Owner { lovelace } => {
						let stake = ada_stake(lovelace, terms.ada_reward_weight);
						progress.pledge += stake;
						progress.stake += stake;
					},
					PayeeItem::Delegator { lovelace, .. } => {
						let stake = ada_stake(lovelace, terms.ada_reward_weight);
						progress.delegators += share(shared, stake, s);
						progress.stake += stake;
					},
					PayeeItem::Lock(lock) => {
						let stake = lock_stake(lock.cnight, terms.cnight_reward_weight);
						progress.locks += share(shared, stake, s);
						progress.stake += stake;
					},
				}
			}
			if end != PayeePos::Done {
				cursor.phase = Phase::Split { pool, payees: end, progress };
				return Flow::Continue;
			}
			if progress.stake != s {
				log::error!(
					target: "rewards",
					"Pool {pool} in snapshot {}: its rows and locks add up to {} but its reward stake \
					 is {s}; the floors' remainder absorbs the difference.",
					snapshot.0, progress.stake,
				);
			}
			Self::store_split(epoch, pool, producer_total, &terms, progress);
			cursor.phase = Self::after_split(epoch, pool);
			Flow::Continue
		}

		fn store_split(
			epoch: McEpochNumber,
			pool: MainchainKeyHash,
			producer_total: u128,
			terms: &SplitTerms,
			progress: SplitProgress,
		) {
			let (cut, shared) = operator_cut(producer_total, terms.fixed_cost, terms.margin);
			let pledge_share = share(shared, progress.pledge, terms.reward_stake);
			let remainder = shared
				.saturating_sub(pledge_share)
				.saturating_sub(progress.delegators)
				.saturating_sub(progress.locks);
			let split = PoolSplit {
				producer_total,
				fixed_cost: terms.fixed_cost,
				margin: terms.margin,
				operator_cut: cut,
				shared,
				stake: terms.reward_stake,
				pledge: progress.pledge,
				delegators: progress.delegators,
				locks: progress.locks,
				remainder,
				operator: cut + pledge_share + remainder,
			};
			PoolSplits::<T>::insert(epoch, pool, &split);
			Self::deposit_event(Event::<T>::PoolSplit { epoch, pool, split });
		}

		fn after_split(epoch: McEpochNumber, pool: MainchainKeyHash) -> Phase {
			match Self::next_pool(epoch, Some(pool)) {
				Some(pool) => {
					Phase::Split { pool, payees: PayeePos::START, progress: Default::default() }
				},
				None => Phase::Treasury,
			}
		}

		/// Adds `amount` of `entry` to the chunk if released NIGHT, less what the chunk already
		/// settles, covers it.
		fn pay(
			chunk: &mut RewardChunk,
			entry: SettlementEntry,
			to: Destination,
			amount: u128,
		) -> Flow {
			let epoch = chunk.epoch;
			if amount > 0 {
				if amount > T::Gate::unassigned_released() {
					return Flow::Wait;
				}
				match to {
					Destination::Treasury => chunk.treasury = chunk.treasury.saturating_add(amount),
					Destination::Address(address) => chunk.credits.push((address, amount)),
					Destination::Escrow(credential) => {
						T::Snapshot::credit_escrow(credential, amount)
					},
				}
				if !T::Gate::note_settled(amount) {
					log::error!(target: "rewards", "Settled {amount} STAR above the released NIGHT.");
				}
			}
			Self::deposit_event(Event::<T>::RewardSettled { epoch, entry, to, amount });
			Flow::Continue
		}

		fn treasury_step(cursor: &mut Cursor, budget: &mut u32, chunk: &mut RewardChunk) -> Flow {
			*budget -= 1;
			let epoch = cursor.epoch;
			if let Flow::Wait = Self::pay(
				chunk,
				SettlementEntry::Treasury,
				Destination::Treasury,
				TreasuryRewards::<T>::get(epoch),
			) {
				return Flow::Wait;
			}
			if cursor.snapshot.is_none() {
				return Flow::Finished;
			}
			cursor.phase = match Self::next_pool(epoch, None) {
				Some(pool) => Phase::Pools { pool, payees: None },
				None => Phase::Escrow { after: None },
			};
			Flow::Continue
		}

		fn after_pool(cursor: &mut Cursor, pool: MainchainKeyHash) {
			cursor.phase = match Self::next_pool(cursor.epoch, Some(pool)) {
				Some(pool) => Phase::Pools { pool, payees: None },
				None => Phase::Escrow { after: None },
			};
		}

		fn pools_step(cursor: &mut Cursor, budget: &mut u32, chunk: &mut RewardChunk) -> Flow {
			let (Some(snapshot), Phase::Pools { pool, payees }) = (cursor.snapshot, cursor.phase)
			else {
				return Flow::Continue;
			};
			let epoch = cursor.epoch;
			let (Some(split), Some(terms)) =
				(PoolSplits::<T>::get(epoch, pool), T::Snapshot::split_terms(snapshot, pool))
			else {
				*budget -= 1;
				Self::after_pool(cursor, pool);
				return Flow::Continue;
			};
			let entry = |payee| SettlementEntry::Pool { operator_id: pool, payee };
			let Some(mut pos) = payees else {
				*budget -= 1;
				let flow = Self::pay(
					chunk,
					entry(RewardPayee::Operator),
					Destination::Address(terms.reward_address),
					split.operator,
				);
				if let Flow::Continue = flow {
					cursor.phase = Phase::Pools { pool, payees: Some(PayeePos::START) };
				}
				return flow;
			};
			let (items, end) = Self::payees(snapshot, pool, &terms.owners, pos, *budget);
			if items.is_empty() {
				*budget -= 1;
			}
			for (item, after) in items {
				*budget -= 1;
				let flow = match item {
					PayeeItem::Owner { .. } => Flow::Continue,
					PayeeItem::Delegator { credential, lovelace, payout } => Self::pay(
						chunk,
						entry(RewardPayee::Delegator { stake_credential: credential }),
						match payout {
							DelegatorPayout::Address(address) => Destination::Address(address),
							DelegatorPayout::Escrow => Destination::Escrow(credential),
						},
						share(
							split.shared,
							ada_stake(lovelace, terms.ada_reward_weight),
							split.stake,
						),
					),
					// An address lock is no payee: it names where its owner's ADA share goes.
					PayeeItem::Lock(lock) if lock.is_address_lock() => Flow::Continue,
					PayeeItem::Lock(lock) => Self::pay(
						chunk,
						entry(RewardPayee::Lock { utxo: lock.utxo }),
						Destination::Address(lock.reward_address),
						share(
							split.shared,
							lock_stake(lock.cnight, terms.cnight_reward_weight),
							split.stake,
						),
					),
				};
				if let Flow::Wait = flow {
					cursor.phase = Phase::Pools { pool, payees: Some(pos) };
					return Flow::Wait;
				}
				pos = after;
			}
			if end == PayeePos::Done {
				Self::after_pool(cursor, pool);
			} else {
				cursor.phase = Phase::Pools { pool, payees: Some(end) };
			}
			Flow::Continue
		}

		fn escrow_step(cursor: &mut Cursor, budget: &mut u32, chunk: &mut RewardChunk) -> Flow {
			*budget -= 1;
			let (Some(snapshot), Phase::Escrow { mut after }) = (cursor.snapshot, cursor.phase)
			else {
				return Flow::Finished;
			};
			let epoch = cursor.epoch;
			let credentials = T::Snapshot::escrows_after(after, *budget + 1);
			if credentials.is_empty() {
				return Flow::Finished;
			}
			*budget += 1;
			for credential in credentials {
				*budget -= 1;
				if let Some((address, amount)) = T::Snapshot::release_escrow(snapshot, credential) {
					// Escrow is already settled, out of the released NIGHT: releasing it changes
					// neither `S` nor what is left to settle.
					chunk.credits.push((address, amount));
					Self::deposit_event(Event::<T>::RewardSettled {
						epoch,
						entry: SettlementEntry::EscrowRelease { stake_credential: credential },
						to: Destination::Address(address),
						amount,
					});
				}
				after = Some(credential);
			}
			cursor.phase = Phase::Escrow { after };
			Flow::Continue
		}
	}
}

impl<T: Config> SettlementHalt for Pallet<T> {
	fn halt(reason: HaltReason, cardano_tx: Option<sidechain_domain::McTxHash>) {
		use sp_runtime::traits::UniqueSaturatedInto;
		if Halt::<T>::exists() {
			Self::deposit_event(Event::<T>::HaltConditionFound { reason, cardano_tx });
			return;
		}
		log::error!(target: "rewards", "Settlement halts: {reason:?} (Cardano tx {cardano_tx:?}).");
		Halt::<T>::put(HaltRecord {
			reason,
			cardano_tx,
			block: frame_system::Pallet::<T>::block_number().unique_saturated_into(),
		});
		Self::deposit_event(Event::<T>::SettlementHalted { reason, cardano_tx });
	}
}
