#node #bridge #governance #cardano #dijkstra
# Order bridge and governance observation totally across Dijkstra sub-transactions

db-sync stores each Dijkstra sub-transaction as its own `tx` row with its parent's
`block_index`. The C2M bridge paged and checkpointed on `(block_no, block_index)`, so a page
that ended inside such a group skipped the group's remaining transfers for good. The
federated-authority and candidates "latest UTxO" queries (`LIMIT 1`) could also return a
different row on each validator. All of them now break ties on the transaction hash, and the
`LIMIT 1` queries also on the output index. Pre-Dijkstra results are unchanged.

PR: https://github.com/midnightntwrk/midnight-node/pull/2653
Issue: https://github.com/midnightntwrk/midnight-node/issues/2467
