#security #node #ledger
# Refuse ledger-8 transaction calls outside block execution

A runtime call at a historical block (`state_call` and the other RPCs taking a
block hash) runs that block's runtime, and so the ledger version it was built
for. Ledger 8 is no longer the live runtime of any chain, so the ledger-8 host
functions that take a caller-supplied transaction now run in block execution
only. Off-chain, validating, costing, decoding, applying or constructing one
answers with a host API error, and the governance allow-list check answers
`false`.

At the block that applied the ledger-9 runtime, decoding a transaction no longer
falls back to ledger 8.

Block import and sync from genesis are unchanged, as are reads of historical
ledger and contract state. A node on a chain still running a ledger-8 runtime
would not admit transactions to its pool; the fork test, which needs that, sets
`MIDNIGHT_LEDGER_8_OFFCHAIN_TRANSACTIONS` (test use only, temporary). Node-only
change, not part of consensus.
