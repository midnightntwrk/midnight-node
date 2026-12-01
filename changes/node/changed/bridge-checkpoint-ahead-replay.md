#node #bridge

# Verify bridge blocks of runtimes that move a checkpoint ahead back

The node keeps a bridge data checkpoint that is ahead of the observed Cardano block only when the
parent block's runtime implements `TokenBridgeCheckpointAheadApi` and returns `true`. On earlier
runtimes it moves the checkpoint back to the observed block, as nodes did before
[#2369](https://github.com/midnightntwrk/midnight-node/pull/2369).

Blocks produced on those runtimes were built that way, so a node that kept the checkpoint
rejected them with `IncorrectInherent`. This stopped a from-genesis sync of QANet at block
3380954, the first bridge inherent after the bridge was enabled with a checkpoint ahead of the
stable Cardano tip.

PR: https://github.com/midnightntwrk/midnight-node/pull/2547
Issue: https://github.com/midnightntwrk/midnight-security-engineering/issues/874
