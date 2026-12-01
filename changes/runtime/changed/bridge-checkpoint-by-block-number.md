#runtime #bridge
# Bridge `set_main_chain_scripts` takes a Cardano block number

The `data_checkpoint` argument of `bridge.set_main_chain_scripts` changes from
`BridgeDataCheckpoint` to `McBlockNumber`. A transaction hash unknown to
Db-Sync can no longer be set, so governance cannot halt the chain this way.

The new checkpoint is not checked against the current one, so governance can still
move it back or forward.

Issue: https://github.com/midnightntwrk/midnight-node/issues/2543
