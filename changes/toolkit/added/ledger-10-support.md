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

`toolkit-js` still targets ledger 9: no `compact-runtime` release pairs with
`onchain-runtime-v5` yet.

PR: https://github.com/midnightntwrk/midnight-node/pull/2537
Issue: https://github.com/midnightntwrk/midnight-node/issues/2461
