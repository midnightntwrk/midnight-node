#toolkit
# Reduce number of proves for transactions containing contract calls

Fee calculation for transactions containing contract calls now proves the
main transaction once and the fee intent once. It proves the transaction
without fees, then balances a separate intent that holds only the DUST spends
using mock proofs, and merges the two once it balances. The fee intent goes in
the lowest segment the transaction leaves free.

Previously, transactions containing contract calls were fully proven on every
balancing iteration (2-10 times per transaction).

Transactions without contract calls are unchanged: they balance with mock
proofs, carry the DUST spends in their own intent, and are proven once.

Trade-offs:
- Transactions containing contract calls are much faster to build.
- Fees for transactions containing contract calls are slightly higher, due to
  the extra intent and a small over-estimate from balancing against mock
  proofs.

PR: https://github.com/midnightntwrk/midnight-node/pull/2598
