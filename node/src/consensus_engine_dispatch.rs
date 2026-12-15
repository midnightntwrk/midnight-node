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

//! Consensus-engine dispatch for the AURA→BABE migration.
//!
//! During the migration the chain switches its block-production engine at the consensus flip, so
//! both engines' verification and import logic must coexist behind the node's single import queue.
//! [`EngineDispatchVerifier`] and [`EngineDispatchBlockImport`] route each block to the AURA or BABE
//! verifier / block import for the engine that **authored** it, read from the block's own header —
//! see [`engine_from_pre_runtime_digest`].
//!
//! # Routing key: the header, read by [`crate::engine_digests`]
//!
//! The key must come from the block being routed, not from chain state. Reading the engine from the
//! parent's runtime state (`ConsensusEngineApi::active_engine`) needs the parent to be *imported*,
//! and at the flip boundary it is not: a sync batch `[…, flip, flip+1, …]` carries the first BABE
//! block together with its parent, so the parent's state does not exist when the batch is queued.
//! The engine change is only visible in the flip block's post-state, so nothing derived from
//! earlier blocks in the batch can see it either. Warp and gap sync have no state or bodies at all.
//!
//! The header can. [`engine_digests::authoring_engine`](crate::engine_digests::authoring_engine)
//! names the engine that authored a block from its pre-runtime digests, trusting their layout only
//! for blocks executed by a runtime that contains `pallet-consensus-engine` (which enforces it) as
//! told by the `pallet-version` digest, and treating everything older as plain AURA. That module
//! is the single place in the node that makes this decision; this one only routes on its answer.
//!
//! Routing on the header does not weaken the migration guards: it decides *which verifier runs*,
//! not whether the block is valid. A block whose digests misstate its engine fails either the
//! receiving verifier's seal/author checks or the pallet's digest assertions at execution.
//!
//! # Ordering
//!
//! Both engines sit behind one `BasicQueue`, whose single worker verifies and imports blocks one at
//! a time in submission order. At the flip a sync batch `[…, flip, flip+1, …]` is therefore
//! processed in order — the first BABE block is verified only after the flip block is imported —
//! with no cross-engine coordination.
//!
//! # Seeding BABE's epoch tree on the import path
//!
//! Nothing is imported through the BABE pipeline before the flip, so `BabeLink`'s `EpochChanges`
//! is empty and the first BABE block has no epoch to be verified under ("Could not fetch epoch at
//! <flip block>"). The tree has to be seeded at the flip block *after* it is imported and *before*
//! its child reaches the BABE verifier. Block-import notifications cannot drive that: the client
//! emits none for `BlockOrigin::NetworkInitialSync` (and other sync origins), and even at the tip a
//! notification-driven task runs asynchronously to the import worker.
//!
//! The verifier sees every BABE block right after its parent was imported, so
//! [`EngineDispatchVerifier`] asks an [`EpochSeeder`] to cover the block's parent immediately before
//! handing the block to the BABE verifier. The seeder must be idempotent and cheap once the tree
//! covers the parent, since this runs for every BABE block.
//!
//! # BABE chain weight of AURA blocks
//!
//! BABE's fork choice compares cumulative chain weights. [`AuraWeightBlockImport`] records weight
//! 0 for the AURA blocks of the pallet's era, on the import queue and on the AURA authoring path,
//! so a BABE block can be weighed against an AURA parent or best block. AURA blocks themselves
//! keep AURA's longest-chain rule, so between a flipped and an unflipped branch the best block
//! depends on import order until one branch extends. A BABE block wins over a longer AURA best
//! block only once its branch holds a primary block (weight above 0); until then, and whenever an
//! AURA block is imported, the higher number wins. Blocks in the block gap are skipped, as in
//! BABE's own import, and so are warp-proof headers.
//!
//! Justifications are finality (GRANDPA) and engine-agnostic; the GRANDPA justification import is
//! registered on the queue directly and is not part of this dispatch.

use crate::engine_digests::{authoring_engine, has_authoritative_babe_pre_digest};
use async_trait::async_trait;
use midnight_primitives_consensus_engine::ActiveEngine;
use parity_scale_codec::Encode;
use sc_consensus::{BlockCheckParams, BlockImport, BlockImportParams, ImportResult, Verifier};
use sc_consensus_babe::{
	BabeBlockWeight, BabeIntermediate, INTERMEDIATE_KEY, aux_schema::block_weight_key,
	find_next_epoch_digest, find_pre_digest,
};
use sp_blockchain::HeaderBackend;
use sp_consensus::{BlockOrigin, Error as ConsensusError};
use sp_runtime::traits::{Block as BlockT, Header as _, NumberFor};
use std::{marker::PhantomData, sync::Arc};

/// The pipeline a block is routed to: the engine that authored it. A header without an AURA/BABE
/// pre-runtime digest can't be routed and defaults to AURA, whose verifier produces the clearer
/// error for it.
fn route<Block: BlockT>(header: &Block::Header) -> ActiveEngine {
	authoring_engine::<Block>(header).unwrap_or(ActiveEngine::Aura)
}

/// Makes BABE's epoch tree able to resolve epochs for the children of a given parent block.
///
/// Called by [`EngineDispatchVerifier`] right before a block is handed to the BABE verifier (see the
/// module docs). Implementations must be idempotent, cheap when the tree already covers `parent`,
/// and must refuse to seed at a block whose state has not flipped to BABE — the parent is taken from
/// a peer-supplied header, so this is what stops a peer from adding epochs at an arbitrary block.
pub trait EpochSeeder<Block: BlockT>: Send + Sync {
	/// Best-effort: `parent` may not be imported (the BABE block import then rejects the child with
	/// `UnknownParent` and sync re-offers it later).
	fn ensure_seeded_for_child_of(&self, parent: Block::Hash);
}

/// [`Verifier`] that hands each block to the AURA or BABE verifier by the engine that authored it,
/// seeding BABE's epoch tree at the block's parent before a BABE verification.
pub struct EngineDispatchVerifier<Block: BlockT, Aura, Babe> {
	aura: Aura,
	babe: Babe,
	seeder: Arc<dyn EpochSeeder<Block>>,
	parent_header: ParentHeader<Block>,
}

/// Looks up an imported header by hash.
pub type ParentHeader<Block> = Arc<
	dyn Fn(<Block as BlockT>::Hash) -> Result<Option<<Block as BlockT>::Header>, String>
		+ Send
		+ Sync,
>;

impl<Block: BlockT, Aura, Babe> EngineDispatchVerifier<Block, Aura, Babe> {
	pub fn new(
		seeder: Arc<dyn EpochSeeder<Block>>,
		parent_header: ParentHeader<Block>,
		aura: Aura,
		babe: Babe,
	) -> Self {
		Self { aura, babe, seeder, parent_header }
	}

	/// BABE picks the epoch from a block's claimed number and its block import `expect`s a BABE
	/// pre-digest on the parent, which AURA blocks from before `pallet-consensus-engine` lack. An
	/// unknown parent is left to BABE.
	fn check_babe_parent(&self, header: &Block::Header) -> Result<(), String> {
		use sp_runtime::traits::One;
		let Some(parent) = (self.parent_header)(*header.parent_hash())? else {
			return Ok(());
		};
		if *header.number() != *parent.number() + One::one() {
			return Err(format!(
				"BABE block #{:?} does not follow its parent #{:?}",
				header.number(),
				parent.number()
			));
		}
		sc_consensus_babe::find_pre_digest::<Block>(&parent).map_err(|e| {
			format!(
				"BABE block #{:?}: parent has no readable BABE pre-digest: {e}",
				header.number()
			)
		})?;
		Ok(())
	}
}

#[async_trait]
impl<Block, Aura, Babe> Verifier<Block> for EngineDispatchVerifier<Block, Aura, Babe>
where
	Block: BlockT,
	Aura: Verifier<Block>,
	Babe: Verifier<Block>,
{
	async fn verify(
		&self,
		block: BlockImportParams<Block>,
	) -> Result<BlockImportParams<Block>, String> {
		match route::<Block>(&block.header) {
			ActiveEngine::Aura => self.aura.verify(block).await,
			ActiveEngine::Babe => {
				self.check_babe_parent(&block.header)?;
				self.seeder.ensure_seeded_for_child_of(*block.header.parent_hash());
				self.babe.verify(block).await
			},
		}
	}
}

/// Whether a block number lies in the node's block gap, the history still being fetched after a
/// warp sync.
pub type InBlockGap<Block> = Arc<dyn Fn(NumberFor<Block>) -> bool + Send + Sync>;

/// [`InBlockGap`] answered from the client's chain info.
pub fn in_block_gap<Block, C>(client: Arc<C>) -> InBlockGap<Block>
where
	Block: BlockT,
	C: HeaderBackend<Block> + Send + Sync + 'static,
{
	Arc::new(move |number| {
		client
			.info()
			.block_gap
			.is_some_and(|gap| gap.start <= number && number <= gap.end)
	})
}

/// [`BlockImport`] for AURA-authored blocks that records a zero BABE chain weight for the blocks of
/// the pallet's era, the value the epoch seeder gives the flip block.
///
/// Only matters while AURA and BABE blocks can compete, until the flip block is finalized; it can
/// be removed once that holds on every network.
pub struct AuraWeightBlockImport<Block: BlockT, Inner> {
	inner: Inner,
	in_block_gap: InBlockGap<Block>,
}

impl<Block: BlockT, Inner> AuraWeightBlockImport<Block, Inner> {
	pub fn new(inner: Inner, in_block_gap: InBlockGap<Block>) -> Self {
		Self { inner, in_block_gap }
	}
}

#[async_trait]
impl<Block, Inner> BlockImport<Block> for AuraWeightBlockImport<Block, Inner>
where
	Block: BlockT,
	Inner: BlockImport<Block, Error = ConsensusError> + Send + Sync,
{
	type Error = ConsensusError;

	async fn check_block(
		&self,
		block: BlockCheckParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		self.inner.check_block(block).await
	}

	async fn import_block(
		&self,
		mut block: BlockImportParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		// Gap blocks and warp-proof headers are finalized history: fork choice never weighs them,
		// and no finality notification would prune their entry.
		if has_authoritative_babe_pre_digest::<Block>(&block.header)
			&& block.origin != BlockOrigin::WarpSync
			&& !(self.in_block_gap)(*block.header.number())
		{
			block
				.auxiliary
				.push((block_weight_key(block.post_hash()), Some((0 as BabeBlockWeight).encode())));
		}
		self.inner.import_block(block).await
	}
}

/// [`BlockImport`] that hands each block to the AURA or BABE block import by the engine that
/// authored it. Both must ultimately write to the same backend.
pub struct EngineDispatchBlockImport<Block: BlockT, Aura, Babe> {
	aura: Aura,
	babe: Babe,
	parent_header: ParentHeader<Block>,
	in_chain: InChain<Block>,
	in_block_gap: InBlockGap<Block>,
	_phantom: PhantomData<Block>,
}

/// Whether a block is already in the chain.
pub type InChain<Block> =
	Arc<dyn Fn(<Block as BlockT>::Hash) -> Result<bool, String> + Send + Sync>;

/// [`InChain`] answered from the client's block status.
pub fn in_chain<Block, C>(client: Arc<C>) -> InChain<Block>
where
	Block: BlockT,
	C: HeaderBackend<Block> + Send + Sync + 'static,
{
	Arc::new(move |hash| {
		client
			.status(hash)
			.map(|status| status == sp_blockchain::BlockStatus::InChain)
			.map_err(|e| e.to_string())
	})
}

impl<Block: BlockT, Aura, Babe> EngineDispatchBlockImport<Block, Aura, Babe> {
	pub fn new(
		parent_header: ParentHeader<Block>,
		in_chain: InChain<Block>,
		in_block_gap: InBlockGap<Block>,
		aura: Aura,
		babe: Babe,
	) -> Self {
		Self { aura, babe, parent_header, in_chain, in_block_gap, _phantom: PhantomData }
	}

	/// The slot and epoch-announcement rules of BABE's block import, checked before the BABE side,
	/// whose Partner Chains inherent check can wait minutes for Cardano data.
	///
	/// Uses the same inputs as BABE's import: the parent's slot and the epoch descriptor the BABE
	/// verifier attached. Skipped wherever BABE's import skips these rules (a block already in the
	/// chain or in the block gap) and where the BABE verifier attached no descriptor; an unknown
	/// parent is left to BABE's import.
	fn check_babe_import_rules(&self, block: &BlockImportParams<Block>) -> Result<(), String> {
		let Ok(intermediate) = block.get_intermediate::<BabeIntermediate<Block>>(INTERMEDIATE_KEY)
		else {
			return Ok(());
		};
		if (self.in_block_gap)(*block.header.number()) || (self.in_chain)(block.post_hash())? {
			return Ok(());
		}
		let Some(parent) = (self.parent_header)(*block.header.parent_hash())? else {
			return Ok(());
		};
		let number = *block.header.number();
		let slot_of = |header: &Block::Header| -> Result<u64, String> {
			Ok(find_pre_digest::<Block>(header)
				.map_err(|e| format!("BABE block #{number:?}: {e}"))?
				.slot()
				.into())
		};
		let (slot, parent_slot) = (slot_of(&block.header)?, slot_of(&parent)?);
		if slot <= parent_slot {
			return Err(format!(
				"BABE block #{number:?}: slot {slot} does not increase on its parent's slot {parent_slot}"
			));
		}
		let first_in_epoch = parent_slot < u64::from(intermediate.epoch_descriptor.start_slot());
		let announces_next_epoch = find_next_epoch_digest::<Block>(&block.header)
			.map_err(|e| format!("BABE block #{number:?}: {e}"))?
			.is_some();
		match (first_in_epoch, announces_next_epoch) {
			(true, false) => Err(format!(
				"BABE block #{number:?}: first block of its epoch does not announce the next epoch"
			)),
			(false, true) => Err(format!(
				"BABE block #{number:?}: announces an epoch change outside the first block of its epoch"
			)),
			_ => Ok(()),
		}
	}
}

#[async_trait]
impl<Block, Aura, Babe> BlockImport<Block> for EngineDispatchBlockImport<Block, Aura, Babe>
where
	Block: BlockT,
	Aura: BlockImport<Block, Error = ConsensusError> + Send + Sync,
	Babe: BlockImport<Block, Error = ConsensusError> + Send + Sync,
{
	type Error = ConsensusError;

	async fn check_block(
		&self,
		block: BlockCheckParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		// `BlockCheckParams` carries no header to route on. Neither engine's block import adds
		// checks of its own here — both forward to the same client-level preconditions beneath — so
		// the AURA side answers for both.
		self.aura.check_block(block).await
	}

	async fn import_block(
		&self,
		block: BlockImportParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		match route::<Block>(&block.header) {
			ActiveEngine::Aura => self.aura.import_block(block).await,
			ActiveEngine::Babe => {
				self.check_babe_import_rules(&block).map_err(ConsensusError::ClientImport)?;
				self.babe.import_block(block).await
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use futures::executor::block_on;
	use midnight_node_runtime::VERSION_ID;
	use midnight_node_runtime::opaque::{Block, Header};
	use midnight_primitives_consensus_engine::ACTIVATION_SPEC_VERSION;
	use parity_scale_codec::Encode;
	use sp_consensus_aura::AURA_ENGINE_ID;
	use sp_consensus_babe::BABE_ENGINE_ID;
	use sp_core::H256;
	use sp_runtime::{ConsensusEngineId, DigestItem, traits::Header as HeaderT};
	use std::sync::Mutex;

	/// Records the numbers of the blocks handed to it, as a verifier or as a block import.
	#[derive(Clone, Default)]
	struct Recorder(Arc<Mutex<Vec<u32>>>);
	impl Recorder {
		fn seen(&self) -> Vec<u32> {
			self.0.lock().unwrap().clone()
		}
	}

	#[async_trait]
	impl Verifier<Block> for Recorder {
		async fn verify(
			&self,
			block: BlockImportParams<Block>,
		) -> Result<BlockImportParams<Block>, String> {
			self.0.lock().unwrap().push(*block.header.number());
			Ok(block)
		}
	}

	#[async_trait]
	impl BlockImport<Block> for Recorder {
		type Error = ConsensusError;
		async fn check_block(
			&self,
			block: BlockCheckParams<Block>,
		) -> Result<ImportResult, Self::Error> {
			self.0.lock().unwrap().push(block.number);
			Ok(ImportResult::imported(false))
		}
		async fn import_block(
			&self,
			block: BlockImportParams<Block>,
		) -> Result<ImportResult, Self::Error> {
			self.0.lock().unwrap().push(*block.header.number());
			Ok(ImportResult::imported(false))
		}
	}

	/// Records the parents it was asked to seed at (first byte of each hash).
	#[derive(Clone, Default)]
	struct SeedRecorder(Arc<Mutex<Vec<u8>>>);
	impl SeedRecorder {
		fn parents(&self) -> Vec<u8> {
			self.0.lock().unwrap().clone()
		}
	}
	impl EpochSeeder<Block> for SeedRecorder {
		fn ensure_seeded_for_child_of(&self, parent: H256) {
			self.0.lock().unwrap().push(parent.as_ref()[0]);
		}
	}

	/// Harness: a dispatching verifier and block import over recording AURA/BABE sides.
	/// The block import over `parents`, where `in_chain` is the one block already in the chain
	/// and `in_gap` puts every block number in the block gap.
	fn block_import_with(
		parents: std::collections::HashMap<H256, Header>,
		aura: &Recorder,
		babe: &Recorder,
		in_chain: Option<H256>,
		in_gap: bool,
	) -> EngineDispatchBlockImport<Block, Recorder, Recorder> {
		EngineDispatchBlockImport::new(
			Arc::new(move |hash| Ok(parents.get(&hash).cloned())),
			Arc::new(move |hash| Ok(Some(hash) == in_chain)),
			Arc::new(move |_| in_gap),
			aura.clone(),
			babe.clone(),
		)
	}

	struct Harness {
		verifier: EngineDispatchVerifier<Block, Recorder, Recorder>,
		block_import: EngineDispatchBlockImport<Block, Recorder, Recorder>,
		aura: Recorder,
		babe: Recorder,
		seeder: SeedRecorder,
	}

	impl Harness {
		fn new() -> Self {
			// No parents are known: routing only, the parent check defers to BABE.
			Self::with_parents(Vec::new())
		}

		/// A harness whose parent lookup knows `parents`.
		fn with_parents(parents: Vec<Header>) -> Self {
			let (aura, babe, seeder) =
				(Recorder::default(), Recorder::default(), SeedRecorder::default());
			let parents: std::collections::HashMap<H256, Header> =
				parents.into_iter().map(|header| (header.hash(), header)).collect();
			Self {
				verifier: EngineDispatchVerifier::new(
					Arc::new(seeder.clone()),
					Arc::new({
						let parents = parents.clone();
						move |hash| Ok(parents.get(&hash).cloned())
					}),
					aura.clone(),
					babe.clone(),
				),
				block_import: block_import_with(parents.clone(), &aura, &babe, None, false),
				aura,
				babe,
				seeder,
			}
		}

		fn verify(&self, header: Header) {
			block_on(self.verifier.verify(params(header))).unwrap();
		}

		fn import(&self, header: Header) {
			block_on(self.block_import.import_block(params(header))).unwrap();
		}
	}

	fn params(header: Header) -> BlockImportParams<Block> {
		BlockImportParams::new(BlockOrigin::NetworkInitialSync, header)
	}

	fn hash_with_first_byte(byte: u8) -> H256 {
		let mut bytes = [0u8; 32];
		bytes[0] = byte;
		H256::from(bytes)
	}

	/// Some other engine's pre-runtime digest, as the partner-chains main-chain hash digest is.
	const OTHER_ENGINE_ID: ConsensusEngineId = *b"mcsh";

	fn pre_runtime(id: ConsensusEngineId) -> DigestItem {
		DigestItem::PreRuntime(id, vec![0])
	}

	/// The `pallet-version` consensus digest of a block executed by runtime `spec_version`.
	fn version_digest(spec_version: u32) -> DigestItem {
		DigestItem::Consensus(VERSION_ID, spec_version.encode())
	}

	/// A runtime from before `pallet-consensus-engine` existed.
	const PRE_ACTIVATION_SPEC_VERSION: u32 = ACTIVATION_SPEC_VERSION - 1;

	/// Header of block `number` whose parent hash starts with `number - 1`, carrying `logs`
	/// verbatim (no version digest unless `logs` has one).
	fn raw_header_with(number: u32, logs: Vec<DigestItem>) -> Header {
		let mut header = Header::new(
			number,
			Default::default(),
			Default::default(),
			hash_with_first_byte((number - 1) as u8),
			Default::default(),
		);
		for log in logs {
			header.digest_mut().push(log);
		}
		header
	}

	/// Header of a block executed by the runtime that introduced the pallet.
	fn header_with(number: u32, logs: Vec<DigestItem>) -> Header {
		let mut all = vec![version_digest(ACTIVATION_SPEC_VERSION)];
		all.extend(logs);
		raw_header_with(number, all)
	}

	/// Header of a block executed by a runtime from before the pallet existed.
	fn pre_activation_header_with(number: u32, logs: Vec<DigestItem>) -> Header {
		let mut all = vec![version_digest(PRE_ACTIVATION_SPEC_VERSION)];
		all.extend(logs);
		raw_header_with(number, all)
	}

	/// An AURA block from a pre-migration author: AURA pre-runtime digest only (plus the mc-hash
	/// one), AURA seal.
	fn aura_block(number: u32) -> Header {
		header_with(
			number,
			vec![
				pre_runtime(OTHER_ENGINE_ID),
				pre_runtime(AURA_ENGINE_ID),
				DigestItem::Seal(AURA_ENGINE_ID, vec![1]),
			],
		)
	}

	/// A pre-flip AURA block from a migration-aware author: AURA pre-runtime digest first, then the
	/// BABE `SecondaryPlain` one, in the order `pallet-consensus-engine` enforces. AURA seal.
	fn dual_digest_aura_block(number: u32) -> Header {
		header_with(
			number,
			vec![
				pre_runtime(OTHER_ENGINE_ID),
				pre_runtime(AURA_ENGINE_ID),
				pre_runtime(BABE_ENGINE_ID),
				DigestItem::Seal(AURA_ENGINE_ID, vec![1]),
			],
		)
	}

	/// A post-flip BABE block: BABE pre-runtime digest only, BABE seal.
	fn babe_block(number: u32) -> Header {
		header_with(
			number,
			vec![
				pre_runtime(OTHER_ENGINE_ID),
				pre_runtime(BABE_ENGINE_ID),
				DigestItem::Seal(BABE_ENGINE_ID, vec![2]),
			],
		)
	}

	/// A block with no AURA/BABE pre-runtime digest at all; it can't be routed.
	fn engineless_block(number: u32) -> Header {
		header_with(number, vec![pre_runtime(OTHER_ENGINE_ID)])
	}

	#[test]
	fn verifier_routes_a_pre_activation_block_with_a_leading_babe_digest_to_aura() {
		let h = Harness::new();
		h.verify(pre_activation_header_with(
			5,
			vec![
				pre_runtime(BABE_ENGINE_ID),
				pre_runtime(AURA_ENGINE_ID),
				DigestItem::Seal(AURA_ENGINE_ID, vec![1]),
			],
		));
		assert_eq!(h.aura.seen(), vec![5]);
		assert!(h.babe.seen().is_empty());
		assert!(h.seeder.parents().is_empty());
	}

	#[test]
	fn verifier_routes_by_authoring_engine() {
		let h = Harness::new();

		h.verify(dual_digest_aura_block(10));
		h.verify(babe_block(20));
		h.verify(aura_block(30));

		assert_eq!(h.aura.seen(), vec![10, 30]);
		assert_eq!(h.babe.seen(), vec![20]);
	}

	#[test]
	fn verifier_routes_block_without_engine_digest_to_aura() {
		let h = Harness::new();
		h.verify(engineless_block(43));
		assert_eq!(h.aura.seen(), vec![43]);
		assert!(h.babe.seen().is_empty());
	}

	#[test]
	fn verifier_seeds_at_the_parent_before_every_babe_verification_and_never_for_aura() {
		let h = Harness::new();

		// The flip-boundary sequence: the last AURA blocks, then the first BABE blocks.
		h.verify(dual_digest_aura_block(96));
		h.verify(dual_digest_aura_block(97));
		assert!(h.seeder.parents().is_empty());

		h.verify(babe_block(98));
		assert_eq!(h.seeder.parents(), vec![97], "seeded at the flip block before its child");
		h.verify(babe_block(99));
		assert_eq!(h.seeder.parents(), vec![97, 98]);
		assert_eq!(h.babe.seen(), vec![98, 99]);
	}

	#[test]
	fn verifier_surfaces_the_inner_error() {
		struct Failing;
		#[async_trait]
		impl Verifier<Block> for Failing {
			async fn verify(
				&self,
				_: BlockImportParams<Block>,
			) -> Result<BlockImportParams<Block>, String> {
				Err("bad seal".into())
			}
		}
		let verifier = EngineDispatchVerifier::<Block, _, _>::new(
			Arc::new(SeedRecorder::default()),
			Arc::new(|_| Ok(None)),
			Recorder::default(),
			Failing,
		);
		assert_eq!(
			block_on(verifier.verify(params(babe_block(5)))).err(),
			Some("bad seal".to_string())
		);
	}

	/// Block `number` on `parent` with a readable BABE pre-digest, after `aura_digest` if set.
	fn babe_child(parent: &Header, number: u32, aura_digest: bool) -> Header {
		use sc_consensus_babe::CompatibleDigestItem;
		use sp_consensus_babe::digests::{PreDigest, SecondaryPlainPreDigest};
		let babe =
			DigestItem::babe_pre_digest(PreDigest::SecondaryPlain(SecondaryPlainPreDigest {
				authority_index: 0,
				slot: u64::from(number).into(),
			}));
		let logs = if aura_digest { vec![pre_runtime(AURA_ENGINE_ID), babe] } else { vec![babe] };
		let mut header = header_with(number, logs);
		header.set_parent_hash(parent.hash());
		header
	}

	#[test]
	fn verifier_checks_the_babe_parent_before_seeding_and_verifying() {
		let genesis = Header::new(
			0,
			Default::default(),
			Default::default(),
			H256::zero(),
			Default::default(),
		);
		let aura = aura_block(40);
		let undecodable = header_with(44, vec![pre_runtime(BABE_ENGINE_ID)]);
		let mut duplicated = babe_child(&genesis, 45, false);
		let babe_digest = duplicated.digest().logs().last().cloned().unwrap();
		duplicated.digest_mut().push(babe_digest);
		let babe = babe_child(&genesis, 50, false);
		let flip = babe_child(&babe, 51, true);
		let h = Harness::with_parents(vec![
			genesis.clone(),
			aura.clone(),
			undecodable.clone(),
			duplicated.clone(),
			babe.clone(),
			flip.clone(),
		]);

		let mut claims_zero = babe_child(&babe, 1, false);
		claims_zero.set_number(0);
		for rejected in [
			babe_child(&babe, 1, false),
			babe_child(&babe, 52, false),
			claims_zero,
			babe_child(&genesis, 2, false),
			babe_child(&aura, 41, false),
			babe_child(&undecodable, 45, false),
			babe_child(&duplicated, 46, false),
		] {
			assert!(block_on(h.verifier.verify(params(rejected))).is_err());
		}
		assert!(h.seeder.parents().is_empty());
		assert!(h.babe.seen().is_empty());

		h.verify(babe_child(&genesis, 1, false));
		h.verify(babe_child(&babe, 51, false));
		h.verify(babe_child(&flip, 52, false));
		assert_eq!(h.babe.seen(), vec![1, 51, 52]);
	}

	/// `child` as the BABE verifier leaves it: with an epoch descriptor starting at `epoch_start`.
	fn verified(child: Header, epoch_start: u64) -> BlockImportParams<Block> {
		let mut block = params(child);
		block.insert_intermediate(
			INTERMEDIATE_KEY,
			BabeIntermediate::<Block> {
				epoch_descriptor: sc_consensus_epochs::ViableEpochDescriptor::UnimportedGenesis(
					epoch_start.into(),
				),
			},
		);
		block
	}

	/// `child` with its BABE pre-digest slot set to `slot`.
	fn with_slot(mut child: Header, slot: u64) -> Header {
		use sc_consensus_babe::CompatibleDigestItem;
		use sp_consensus_babe::digests::{PreDigest, SecondaryPlainPreDigest};
		for log in child.digest_mut().logs.iter_mut() {
			if log.as_babe_pre_digest().is_some() {
				*log = DigestItem::babe_pre_digest(PreDigest::SecondaryPlain(
					SecondaryPlainPreDigest { authority_index: 0, slot: slot.into() },
				));
			}
		}
		child
	}

	/// `child` announcing the next epoch.
	fn announcing_next_epoch(mut child: Header) -> Header {
		use sp_consensus_babe::{ConsensusLog, digests::NextEpochDescriptor};
		child.digest_mut().push(DigestItem::Consensus(
			BABE_ENGINE_ID,
			ConsensusLog::NextEpochData(NextEpochDescriptor {
				authorities: Vec::new(),
				randomness: [0; 32],
			})
			.encode(),
		));
		child
	}

	fn genesis() -> Header {
		Header::new(0, Default::default(), Default::default(), H256::zero(), Default::default())
	}

	#[test]
	fn block_import_rejects_a_babe_slot_that_does_not_increase_before_the_babe_side() {
		let parent = babe_child(&genesis(), 50, false);
		let h = Harness::with_parents(vec![parent.clone()]);
		for slot in [49, 50] {
			let child = with_slot(babe_child(&parent, 51, false), slot);
			let result = block_on(h.block_import.import_block(verified(child, 0)));
			assert!(matches!(result, Err(ConsensusError::ClientImport(_))), "slot {slot}");
		}
		assert!(h.babe.seen().is_empty());
		block_on(h.block_import.import_block(verified(babe_child(&parent, 51, false), 0))).unwrap();
		assert_eq!(h.babe.seen(), vec![51]);
	}

	#[test]
	fn block_import_requires_the_epoch_announcement_exactly_in_the_first_block_of_an_epoch() {
		let parent = babe_child(&genesis(), 50, false);
		let h = Harness::with_parents(vec![parent.clone()]);
		let import = |child, epoch_start| {
			block_on(h.block_import.import_block(verified(child, epoch_start)))
		};
		// An epoch starting at slot 51 makes the child at slot 51 its first block.
		assert!(import(babe_child(&parent, 51, false), 51).is_err());
		assert!(import(announcing_next_epoch(babe_child(&parent, 51, false)), 10).is_err());
		assert!(h.babe.seen().is_empty());
		import(announcing_next_epoch(babe_child(&parent, 51, false)), 51).unwrap();
		import(babe_child(&parent, 51, false), 10).unwrap();
		assert_eq!(h.babe.seen(), vec![51, 51]);
	}

	#[test]
	fn block_import_leaves_unverified_blocks_and_unknown_parents_to_babe() {
		let parent = babe_child(&genesis(), 50, false);
		let h = Harness::with_parents(vec![parent.clone()]);
		// No descriptor: the BABE verifier skipped verification (warp sync, state, block gap).
		h.import(with_slot(babe_child(&parent, 51, false), 50));
		// Unknown parent.
		let orphan = with_slot(babe_child(&babe_child(&genesis(), 60, false), 61, false), 1);
		block_on(h.block_import.import_block(verified(orphan, 0))).unwrap();
		assert_eq!(h.babe.seen(), vec![51, 61]);
	}

	#[test]
	fn block_import_skips_the_rules_where_babe_import_does() {
		let parent = babe_child(&genesis(), 50, false);
		let parents = std::collections::HashMap::from([(parent.hash(), parent.clone())]);
		let stale = with_slot(babe_child(&parent, 51, false), 50);
		for (in_chain, in_gap) in [(Some(stale.hash()), false), (None, true)] {
			let babe = Recorder::default();
			let import =
				block_import_with(parents.clone(), &Recorder::default(), &babe, in_chain, in_gap);
			block_on(import.import_block(verified(stale.clone(), 0))).unwrap();
			assert_eq!(babe.seen(), vec![51]);
		}
	}

	#[test]
	fn block_import_reads_the_parent_slot_from_the_flip_block() {
		// The flip block is AURA-authored and carries a BABE pre-digest; the epoch tree is seeded
		// with an epoch starting after it, so its BABE child is the first block of that epoch.
		let flip = babe_child(&genesis(), 50, true);
		let h = Harness::with_parents(vec![flip.clone()]);
		let import = |child, epoch_start| {
			block_on(h.block_import.import_block(verified(child, epoch_start)))
		};
		assert!(import(with_slot(babe_child(&flip, 51, false), 50), 51).is_err());
		assert!(import(babe_child(&flip, 51, false), 51).is_err());
		import(announcing_next_epoch(babe_child(&flip, 51, false)), 51).unwrap();
		assert_eq!(h.babe.seen(), vec![51]);
	}

	#[test]
	fn verifier_fails_closed_on_a_parent_lookup_error() {
		let (seeder, babe) = (SeedRecorder::default(), Recorder::default());
		let verifier = EngineDispatchVerifier::<Block, _, _>::new(
			Arc::new(seeder.clone()),
			Arc::new(|_| Err("db read failed".to_string())),
			Recorder::default(),
			babe.clone(),
		);
		assert_eq!(
			block_on(verifier.verify(params(babe_block(5)))).err(),
			Some("db read failed".to_string())
		);
		assert!(seeder.parents().is_empty());
		assert!(babe.seen().is_empty());
	}

	/// Block import that records the auxiliary entries of the blocks handed to it.
	#[derive(Clone, Default)]
	struct AuxRecorder(Arc<Mutex<AuxEntries>>);
	type AuxEntries = Vec<(Vec<u8>, Option<Vec<u8>>)>;

	#[async_trait]
	impl BlockImport<Block> for AuxRecorder {
		type Error = ConsensusError;
		async fn check_block(
			&self,
			_: BlockCheckParams<Block>,
		) -> Result<ImportResult, Self::Error> {
			Ok(ImportResult::imported(false))
		}
		async fn import_block(
			&self,
			block: BlockImportParams<Block>,
		) -> Result<ImportResult, Self::Error> {
			self.0.lock().unwrap().extend(block.auxiliary);
			Ok(ImportResult::imported(false))
		}
	}

	#[test]
	fn aura_weight_import_records_zero_weight_only_for_pallet_era_blocks_outside_the_gap() {
		let pallet_era = dual_digest_aura_block(11);
		let weight =
			vec![(block_weight_key(pallet_era.hash()), Some((0 as BabeBlockWeight).encode()))];
		let warp_header = BlockImportParams::new(BlockOrigin::WarpSync, dual_digest_aura_block(11));
		let pre_activation = pre_activation_header_with(
			11,
			vec![pre_runtime(AURA_ENGINE_ID), pre_runtime(BABE_ENGINE_ID)],
		);
		for (block, gap_end, expected) in [
			(params(pallet_era), 10, weight),
			(params(dual_digest_aura_block(10)), 10, vec![]),
			(warp_header, 0, vec![]),
			(params(aura_block(11)), 0, vec![]),
			(params(pre_activation), 0, vec![]),
		] {
			let inner = AuxRecorder::default();
			let import = AuraWeightBlockImport::new(inner.clone(), Arc::new(move |n| n <= gap_end));
			block_on(import.import_block(block)).unwrap();
			assert_eq!(*inner.0.lock().unwrap(), expected);
		}
	}

	#[test]
	fn block_import_routes_by_authoring_engine() {
		let h = Harness::new();

		h.import(dual_digest_aura_block(10));
		h.import(babe_block(20));
		h.import(engineless_block(30));

		assert_eq!(h.aura.seen(), vec![10, 30]);
		assert_eq!(h.babe.seen(), vec![20]);
	}

	#[test]
	fn block_import_checks_preconditions_on_the_aura_side() {
		let h = Harness::new();
		let check = BlockCheckParams {
			hash: hash_with_first_byte(7),
			number: 7,
			parent_hash: hash_with_first_byte(6),
			allow_missing_state: false,
			allow_missing_parent: false,
			import_existing: false,
		};
		block_on(h.block_import.check_block(check)).unwrap();
		assert_eq!(h.aura.seen(), vec![7]);
		assert!(h.babe.seen().is_empty());
	}
}

/// [`AuraWeightBlockImport`] against the real BABE block import, on the substrate test runtime.
#[cfg(test)]
mod babe_fork_choice_tests {
	use super::*;
	use sc_block_builder::BlockBuilderBuilder;
	use sc_consensus::{BoxBlockImport, ForkChoiceStrategy};
	use sc_consensus_babe::{BabeIntermediate, INTERMEDIATE_KEY};
	use sc_consensus_epochs::descendent_query;
	use sc_transaction_pool_api::{OffchainTransactionPoolFactory, RejectAllTxPool};
	use sp_consensus_babe::{
		digests::{PreDigest, PrimaryPreDigest, SecondaryPlainPreDigest},
		inherents::InherentDataProvider,
		make_vrf_sign_data,
	};
	use sp_consensus_slots::Slot;
	use sp_core::{H256, crypto::VrfSecret};
	use sp_keyring::Sr25519Keyring;
	use sp_runtime::{Digest, DigestItem};
	use substrate_test_runtime_client::{
		DefaultTestClientBuilderExt, TestClient, TestClientBuilder, TestClientBuilderExt,
		runtime::Block as TestBlock,
	};

	struct Chain {
		client: Arc<TestClient>,
		babe: BoxBlockImport<TestBlock>,
		link: sc_consensus_babe::BabeLink<TestBlock>,
	}

	fn chain() -> Chain {
		let (client, longest_chain) = TestClientBuilder::new().build_with_longest_chain();
		let client = Arc::new(client);
		let config = sc_consensus_babe::configuration(&*client).unwrap();
		let (babe, link) = sc_consensus_babe::block_import(
			config,
			client.clone(),
			client.clone(),
			|_, _| async { Ok((InherentDataProvider::new(Slot::from(100)),)) },
			longest_chain,
			OffchainTransactionPoolFactory::new(RejectAllTxPool::default()),
		)
		.unwrap();
		Chain { client, babe: Box::new(babe), link }
	}

	fn pre_digest(pre_digest: PreDigest) -> Digest {
		Digest {
			logs: vec![<DigestItem as sc_consensus_babe::CompatibleDigestItem>::babe_pre_digest(
				pre_digest,
			)],
		}
	}

	fn build(chain: &Chain, parent: H256, digest: Digest) -> BlockImportParams<TestBlock> {
		let parent_number = chain.client.number(parent).unwrap().unwrap();
		let block = BlockBuilderBuilder::new(&*chain.client)
			.on_parent_block(parent)
			.with_parent_block_number(parent_number)
			.with_inherent_digests(digest)
			.build()
			.unwrap()
			.build()
			.unwrap()
			.block;
		let mut params = BlockImportParams::new(BlockOrigin::NetworkBroadcast, block.header);
		params.body = Some(block.extrinsics);
		params
	}

	/// An AURA block of the pallet's era: carries a BABE pre-runtime digest, imported with AURA's
	/// longest-chain rule.
	fn aura_block(chain: &Chain, parent: H256, slot: u64) -> BlockImportParams<TestBlock> {
		let digest = pre_digest(PreDigest::SecondaryPlain(SecondaryPlainPreDigest {
			authority_index: 0,
			slot: slot.into(),
		}));
		let mut params = build(chain, parent, digest);
		params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		params
	}

	/// A primary BABE block (chain weight 1) on genesis, prepared as the BABE verifier would.
	fn babe_block_on_genesis(chain: &Chain, slot: u64) -> BlockImportParams<TestBlock> {
		let genesis = chain.client.info().genesis_hash;
		let randomness = chain.link.config().randomness;
		let vrf_signature =
			Sr25519Keyring::Alice
				.pair()
				.vrf_sign(&make_vrf_sign_data(&randomness, slot.into(), 0));
		let digest = pre_digest(PreDigest::Primary(PrimaryPreDigest {
			authority_index: 0,
			slot: slot.into(),
			vrf_signature,
		}));
		let mut params = build(chain, genesis, digest);
		let epoch_descriptor = chain
			.link
			.epoch_changes()
			.shared_data()
			.epoch_descriptor_for_child_of(
				descendent_query(&*chain.client),
				&genesis,
				0,
				slot.into(),
			)
			.unwrap()
			.unwrap();
		params.insert_intermediate(
			INTERMEDIATE_KEY,
			BabeIntermediate::<TestBlock> { epoch_descriptor },
		);
		params
	}

	fn import_aura(chain: &Chain, params: BlockImportParams<TestBlock>) -> H256 {
		let hash = params.post_hash();
		let aura = AuraWeightBlockImport::new(chain.client.clone(), Arc::new(|_| false));
		futures::executor::block_on(aura.import_block(params)).unwrap();
		hash
	}

	#[test]
	fn babe_block_outweighs_a_longer_aura_best_block() {
		let chain = chain();
		let genesis = chain.client.info().genesis_hash;
		let a1 = import_aura(&chain, aura_block(&chain, genesis, 1));
		let a2 = import_aura(&chain, aura_block(&chain, a1, 2));
		assert_eq!(chain.client.info().best_hash, a2);

		let b1 = babe_block_on_genesis(&chain, 3);
		let b1_hash = b1.post_hash();
		futures::executor::block_on(chain.babe.import_block(b1)).unwrap();
		assert_eq!(chain.client.info().best_hash, b1_hash, "weight 1 beats weight 0 at #2");

		// AURA blocks keep the longest-chain rule: a longer AURA branch takes the best block back.
		let a3 = import_aura(&chain, aura_block(&chain, a2, 4));
		assert_eq!(chain.client.info().best_hash, a3);
	}

	#[test]
	fn babe_import_fails_against_an_aura_best_block_without_a_weight() {
		let chain = chain();
		let genesis = chain.client.info().genesis_hash;
		let a1 = aura_block(&chain, genesis, 1);
		let a1_hash = a1.post_hash();
		futures::executor::block_on(chain.client.clone().import_block(a1)).unwrap();
		assert_eq!(chain.client.info().best_hash, a1_hash);

		let error =
			futures::executor::block_on(chain.babe.import_block(babe_block_on_genesis(&chain, 3)))
				.unwrap_err();
		assert!(error.to_string().contains("No block weight"), "{error}");
	}
}
