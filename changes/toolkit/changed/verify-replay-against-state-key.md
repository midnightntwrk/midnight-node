#toolkit
# Verify replayed ledger state against the on-chain StateKey

The toolkit checks each replayed block against the `Midnight.StateKey` storage value, as the
indexer does, instead of asking the node for the ledger state root. This needs only Substrate
state, so a cold cache syncs from a node whose ledger GC has released old ledger states. A
mismatch is still a hard error.

The fetch cache tables move to `_v4`, so existing caches are refetched once.

PR: https://github.com/midnightntwrk/midnight-node/pull/2572
