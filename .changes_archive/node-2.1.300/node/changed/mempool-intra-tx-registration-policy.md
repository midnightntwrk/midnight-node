#node #runtime #ledger

# Reject registered intra-tx NIGHT spends in the mempool and at pre-dispatch

Ledger 9 transactions in which a guaranteed input spends a NIGHT output that an
earlier intent of the same transaction both creates and registers for DUST are
rejected with `LedgerApiError::HostApiError`.

Mempool validation (`validate_transaction`) rejects them off-chain as node
policy, from the moment a node upgrades. `pre_dispatch` rejects them through the
new `validate_guaranteed_execution` v3 host function, which makes this a
consensus rule only once the runtime upgrade binds v3. Runtimes bound to v2 keep
admitting such transactions on replay.
