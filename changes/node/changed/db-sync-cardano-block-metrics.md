#node #metrics #db-sync

# Report the Cardano block the node last read from Db-Sync

`partner_chains_data_source_latest_cardano_block_{number,slot}` and
`partner_chains_data_source_referenced_cardano_block_{number,slot}` were registered but always 0:
the node built both Db-Sync block data sources without the metrics client, so the code that sets
them never ran. Both data sources now get it, and the gauges show the latest and referenced
Cardano block, so an operator can alert when the node stops seeing new Cardano blocks.

PR: https://github.com/midnightntwrk/midnight-node/pull/2550
