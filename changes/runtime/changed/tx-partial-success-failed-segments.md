#runtime #node #events #indexer

# `TxPartialSuccess` reports which segments failed

`pallet_midnight::Event::TxPartialSuccess` now carries `TxPartialSuccessDetails { tx_hash,
failed_segments }`. `failed_segments` is a `Vec<u16>` of each fallible segment that did not
apply. Every segment not listed did apply. An indexer reading node events can therefore decide
which fallible offers to apply without re-running the ledger. To learn why a segment failed,
re-run it off-chain.

`TxApplied` is unchanged. This is a breaking metadata change for decoders of `TxPartialSuccess`.

The ledger-10 `apply_transaction` host function now returns the failed segment ids. Its return
type changes in place, without a new host-function version, as no network runs ledger 10 yet.

PR: https://github.com/midnightntwrk/midnight-node/pull/2492
Issue: https://github.com/midnightntwrk/midnight-node/issues/2491
