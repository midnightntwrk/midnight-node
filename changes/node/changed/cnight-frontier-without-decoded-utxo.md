#node #cnight #security

# Stop cNIGHT observation at the page frontier when nothing decodes past it

When a cost-bounded cNIGHT observation page fills its row cap, the batch now
ends at that page's frontier even if no decoded UTXO lies at or after it.
Previously such a batch reached the Cardano tip, so rows past the full page
were never fetched or observed.

Node-only change: the runtime code is unchanged. The node applies the new cut
only once the runtime at `spec_version` 2_001_300 or later is enacted, so
every validator switches at the same block and node binaries can be upgraded
ahead of it in any order.

PR: https://github.com/shieldedtech/shadow-midnight-node/pull/118
Issue:
