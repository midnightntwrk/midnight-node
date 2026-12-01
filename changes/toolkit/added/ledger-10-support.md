#toolkit #ledger #hardfork

# Build transactions for ledger 10 and replay across the ledger 9 to 10 fork

The toolkit builds, proves and decodes ledger 10 transactions, and generates genesis at ledger
10. Blocks from a runtime with spec version 3.0.0 or later are read as ledger 10.

Replaying a chain crosses both fork boundaries: ledger 8 to 9, then ledger 9 to 10. At the
second, the ledger state goes through the same translation table the node's migration uses,
and wallets carry over unchanged. Cached wallet states and ledger snapshots saved under ledger
9 are still resumed, in a ledger 9 context.

Contract verifier keys tagged `verifier-key[v8]` go in the new `V5` slot. Contract-owned coins
are spent from their `CoinInfo`, with the Merkle tree index passed as a hint.

`toolkit-js` gains a `compact-0.37.0` variant that emits ledger 10 intents, and `COMPACTC_VERSION`
moves to `0.37.0-rc.0`. No published `compact-js` or `compact-runtime` targets ledger 10 yet, so
the variant installs four tarballs vendored under `util/toolkit-js/compact-0.37.0/vendor`. Their
versions carry a `-ledger10` suffix, as the same numbers without it are published releases that
do not target ledger 10. The compiler is the unmodified `compactc` 0.37.0-rc.0 release:

| Tarball                                            | Built from                                                             |
| -------------------------------------------------- | ---------------------------------------------------------------------- |
| `compact-runtime` 0.22.0-ledger10.0                | `compact` submodule (`9b6896408d7f`): runtime on `onchain-runtime-v5`  |
| `compact-js`, `-node`, `-command` 4.1.0-ledger10.0 | `compact-js` submodule (`c10b1aad53af`): adds the ledger 10 era        |

The `compact` submodule points at a fork until that commit is upstream. Swap the tarballs for the
published packages once they exist. A variant can now declare `toolkit.aliases` and
`toolkit.ledgerEra` in its `package.json`: the ledger 10 `compact-js` lives under the
`@midnightntwrk` scope, binds ledger 10 at `/v10/effect`, and selects its era with `--ledger-era`.

PR: https://github.com/midnightntwrk/midnight-node/pull/2537
Issue: https://github.com/midnightntwrk/midnight-node/issues/2461
