#node #ledger #runtime
# Keep registered intra-tx NIGHT spends out of ledger 10 blocks

A ledger 10 transaction that registers a NIGHT key for DUST and spends an output of
that key in the same transaction is now kept out of the mempool, and rejected at
`pre_dispatch`, as ledger 9 already does.

PR: https://github.com/midnightntwrk/midnight-node/pull/2646
