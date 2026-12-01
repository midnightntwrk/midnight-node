#runtime #bridge

# Add TokenBridgeCheckpointAheadApi

The runtime implements `TokenBridgeCheckpointAheadApi`, which tells the node to keep a bridge data
checkpoint that is ahead of the observed Cardano block instead of moving it back. From this
runtime on, a checkpoint set ahead of the stable Cardano tip no longer causes transfers to be
observed twice.

Nodes older than [#2369](https://github.com/midnightntwrk/midnight-node/pull/2369) move the
checkpoint back on any runtime, so do not set a checkpoint ahead of the stable tip while such
nodes remain on the network.

PR: https://github.com/midnightntwrk/midnight-node/pull/2547
Issue: https://github.com/midnightntwrk/midnight-security-engineering/issues/874
