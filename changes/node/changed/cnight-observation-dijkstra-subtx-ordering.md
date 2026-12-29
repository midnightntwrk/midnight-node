#node #cnight #cardano #dijkstra

# Make cNIGHT observation paging total across Dijkstra sub-transactions

db-sync stores each Dijkstra sub-transaction as its own `tx` row with its parent's
`block_index`, so the registration and asset-create queries' `ORDER BY block_no,
block_index, tx_out.index` stops being total on any network once Cardano forks to
Dijkstra; on the Dijkstra testnet 13 output keys already collide. Validators could then
page different rows, and `utxo_offset` could skip or repeat UTXOs. Both queries now break
ties on `tx.hash`, the order `cmp_observed_utxos_by_data` already uses. Pre-Dijkstra
results are unchanged, since there each key holds one transaction.

PR: https://github.com/midnightntwrk/midnight-node/pull/2567
Issue: https://github.com/midnightntwrk/midnight-node/issues/2467
