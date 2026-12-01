#toolkit #ledger
# Toolkit support for ledger 10

Blocks from runtime 3.0.0 onwards (spec version 3_000_000 and up) are treated
as ledger 10. Replay crosses both the 8->9 and 9->10 forks, translating the
state and carrying wallets across each one. The wallet cache keeps ledger-9
snapshots and resumes from them mid-replay, alongside ledger-10 ones.
`generate-genesis` emits ledger-10 genesis.

Known gaps:
- `--indexer-url` errors on ledger-10 chains (block replay still works).
- toolkit-js contract flows (`generate-intent` and the contract e2e tests) stay
  on ledger 9 until a Compact toolchain on ledger 10 is available.

PR: https://github.com/midnightntwrk/midnight-node/pull/2542
Issue: https://github.com/midnightntwrk/midnight-node/issues/2539
