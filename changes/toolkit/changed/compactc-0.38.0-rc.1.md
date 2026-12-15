#toolkit #compact
# Use the published compactc 0.38.0-rc.1 and compact-js 6.2.0-rc.0 for ledger 10

The ledger 10 `toolkit-js` variant moves from `compact-0.37.0` to `compact-0.38.0`, and
`COMPACTC_VERSION` to `0.38.0-rc.1`. The variant installs the published `@midnightntwrk/compact-js`,
`-command` and `-node` 6.2.0-rc.0 and `@midnightntwrk/compact-runtime-v2` 0.23.0 from npm, in place
of the four tarballs that were built from the `compact-js` and forked `compact` submodules. The
`compact-js` submodule is removed, and the `compact` submodule points at the upstream 0.38.0-rc.1
release commit.

compactc 0.38 compiles for ledger 9 unless given `--feature-ledger-10`, so every toolkit contract
compile now passes it. The battleship, dao and minter test contracts move to the ledger 10 coin API:
`ShieldedCoinInfo` cells written with `write`, `mergeCoin` and `sendShielded`.

PR: https://github.com/midnightntwrk/midnight-node/pull/2623
Issue: https://github.com/midnightntwrk/midnight-node/issues/2465
