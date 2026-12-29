#toolkit #breaking
# Remove `generate-txs batches`

**Breaking:** `generate-txs batches` is gone. Use `generate-txs batch-single-tx` instead, with the
transfers listed in a JSON file (`--transfers-file`) or inline (`--transfers`).

The two are not equivalent. `batches` funded a set of derived wallets from one seed, then chained
transactions between them, each spending unconfirmed outputs of earlier transactions in the same run.
`batch-single-tx` sends independent transfers from wallets that are already funded. To use freshly
funded wallets, fund them first (e.g. with `single-tx`) and wait for that transaction to be finalized.

PR: https://github.com/midnightntwrk/midnight-node/pull/TBD
