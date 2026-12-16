#toolkit
# Reduce number of proves for transactions containing contract calls

Fee calculation now proves the main transaction once and the fee intent once.
It proves the transaction without fees, then balances a separate intent that
holds only the DUST spends using mock proofs, and merges the two once it
balances. The fee intent goes in the lowest segment the transaction leaves
free.

Previously, transactions containing contract calls were fully proven on every
balancing iteration (2-10 times per transaction).

Trade-offs:
- Transactions containing contract calls are much faster to build.
- Transactions without contract calls, which already balanced with mock
  proofs, now make two prove calls instead of one. The proving work is the
  same, but a remote proof server sees an extra round trip per transaction.
- Fees are slightly higher, due to the extra intent and a small
  over-estimate from balancing against mock proofs.

PR: https://github.com/midnightntwrk/midnight-node/pull/2598
