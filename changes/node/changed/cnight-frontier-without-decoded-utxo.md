#security #cnight-observation
# Stop cNIGHT observation at the page frontier when nothing decodes past it

When a cost-bounded cNIGHT observation page fills its row cap, the batch now
ends at that page's frontier even if no decoded UTXO lies at or after it.
Previously such a batch reached the Cardano tip, so rows past the full page
were never fetched or observed. The new cut takes effect from runtime
`spec_version` 2_001_300, so every validator switches at the same block.

PR: https://github.com/shieldedtech/shadow-midnight-node/pull/118
Issue:
