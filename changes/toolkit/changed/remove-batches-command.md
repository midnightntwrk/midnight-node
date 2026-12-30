#toolkit #breaking
# Remove `generate-txs batches`

**Breaking:** `generate-txs batches` is gone. Use `generate-txs batch-single-tx` instead, with the
transfers listed in a JSON file (`--transfers-file`) or inline (`--transfers`).

The two are not equivalent. `batches` funded a set of derived wallets from one seed, then chained
transactions between them, each spending unconfirmed outputs of earlier transactions in the same run.
`batch-single-tx` sends independent transfers from wallets that are already funded. To use freshly
funded wallets, fund them first (e.g. with `single-tx`) and wait for that transaction to be finalized.

Give each transfer its own `source_seed`. Coins are not reserved between transfers, so two transfers
from the same source can pick the same coin, and only one of them will be accepted.

Also fixes the inline `--transfers` option, which panicked on every use.

PR: https://github.com/midnightntwrk/midnight-node/pull/2668
