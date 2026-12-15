//! Contract ("canary") tests for the upstream sync behaviour [`PartnerChainsBlockImport`]
//! relies on to penalise a peer that serves a block failing the Partner Chains check.
//!
//! [`PartnerChainsBlockImport`] returns `Ok(ImportResult::KnownBad)` for a block whose own data
//! is invalid and `Err` when local data is unavailable. Sync is expected to penalise the sending
//! peer for the former, and only to restart and fetch the block again for the latter. These
//! tests pin that on a two-node `sc-network-test` network, with an import that rejects one
//! chosen block.
//!
//! [`PartnerChainsBlockImport`]: crate::PartnerChainsBlockImport

use sc_consensus::block_import::{BlockCheckParams, BlockImport, BlockImportParams, ImportResult};
use sc_network::NetworkPeers;
use sc_network_test::{
	Block, BlockImportAdapter, PassThroughVerifier, Peer, PeersClient, TestNetFactory,
};
use sp_consensus::Error as ConsensusError;
use sp_runtime::traits::Block as BlockT;
use std::sync::{
	Arc, Mutex,
	atomic::{AtomicUsize, Ordering},
};
use std::task::Poll;
use std::time::Duration;

type Hash = <Block as BlockT>::Hash;

/// Imports every block through the client except the one set in `reject`, which it rejects
/// as [`Self::known_bad`] says and counts.
#[derive(Clone)]
struct RejectingImport {
	inner: PeersClient,
	reject: Arc<Mutex<Option<Hash>>>,
	attempts: Arc<AtomicUsize>,
	known_bad: bool,
}

#[async_trait::async_trait]
impl BlockImport<Block> for RejectingImport {
	type Error = ConsensusError;

	async fn check_block(
		&self,
		block: BlockCheckParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		self.inner.check_block(block).await
	}

	async fn import_block(
		&self,
		block: BlockImportParams<Block>,
	) -> Result<ImportResult, Self::Error> {
		if Some(block.post_hash()) == *self.reject.lock().unwrap() {
			self.attempts.fetch_add(1, Ordering::SeqCst);
			return if self.known_bad {
				Ok(ImportResult::KnownBad)
			} else {
				Err(ConsensusError::ClientImport("local data unavailable".into()))
			};
		}
		self.inner.import_block(block).await
	}
}

#[derive(Default)]
struct RejectingNet {
	peers: Vec<Peer<(), RejectingImport>>,
	reject: Arc<Mutex<Option<Hash>>>,
	attempts: Arc<AtomicUsize>,
	known_bad: bool,
}

impl TestNetFactory for RejectingNet {
	type Verifier = PassThroughVerifier;
	type BlockImport = RejectingImport;
	type PeerData = ();

	fn make_verifier(&self, _client: PeersClient, _peer_data: &()) -> Self::Verifier {
		PassThroughVerifier::new(false)
	}

	fn make_block_import(
		&self,
		client: PeersClient,
	) -> (
		BlockImportAdapter<Self::BlockImport>,
		Option<sc_consensus::BoxJustificationImport<Block>>,
		Self::PeerData,
	) {
		let import = RejectingImport {
			inner: client,
			reject: self.reject.clone(),
			attempts: self.attempts.clone(),
			known_bad: self.known_bad,
		};
		(BlockImportAdapter::new(import), None, ())
	}

	fn peer(&mut self, i: usize) -> &mut Peer<(), Self::BlockImport> {
		&mut self.peers[i]
	}

	fn peers(&self) -> &Vec<Peer<(), Self::BlockImport>> {
		&self.peers
	}

	fn peers_mut(&mut self) -> &mut Vec<Peer<(), Self::BlockImport>> {
		&mut self.peers
	}

	fn mut_peers<F: FnOnce(&mut Vec<Peer<(), Self::BlockImport>>)>(&mut self, closure: F) {
		closure(&mut self.peers);
	}
}

/// Below any penalty sync gives for a refused or failed request; reached only by a bad block.
const BAD_BLOCK_REPUTATION: i32 = -(1 << 28);

/// Peer 0 authors a block that peer 1 rejects; runs the network for `duration` and returns how
/// many times peer 1 tried to import it and peer 0's reputation at peer 1.
async fn serve_rejected_block(known_bad: bool, duration: Duration) -> (usize, i32) {
	let mut net = RejectingNet { known_bad, ..Default::default() };
	net.add_full_peer();
	net.add_full_peer();
	net.run_until_connected().await;

	// Peer 0 imports the block itself before peer 1 is told to reject it.
	let hash = net.peer(0).push_blocks(1, false)[0];
	*net.reject.lock().unwrap() = Some(hash);
	net.peer(0).announce_block(hash, None);

	let start = std::time::Instant::now();
	while start.elapsed() < duration {
		futures::future::poll_fn::<(), _>(|cx| {
			net.poll(cx);
			Poll::Ready(())
		})
		.await;
		tokio::time::sleep(Duration::from_millis(10)).await;
	}

	assert!(net.peer(1).client().header(hash).unwrap().is_none());
	let sender: sc_network::PeerId = net.peer(0).id().into();
	(net.attempts.load(Ordering::SeqCst), net.peer(1).network_service().peer_reputation(&sender))
}

// Multi-threaded, so the network tasks run while the test polls the peers.
#[tokio::test(flavor = "multi_thread")]
async fn sync_fetches_the_block_again_without_penalty_after_an_import_error() {
	let (attempts, reputation) = serve_rejected_block(false, Duration::from_secs(2)).await;

	assert!(attempts > 1, "the block must be fetched again, attempts: {attempts}");
	assert!(reputation > BAD_BLOCK_REPUTATION, "unexpected penalty: {reputation}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_penalises_the_peer_and_stops_fetching_after_a_known_bad_block() {
	let (attempts, reputation) = serve_rejected_block(true, Duration::from_secs(2)).await;

	assert_eq!(attempts, 1, "the block must be fetched only once");
	assert!(reputation <= BAD_BLOCK_REPUTATION, "missing penalty: {reputation}");
}
