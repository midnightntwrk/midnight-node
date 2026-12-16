#runtime #bridge #governance

# Bridge scripts setter takes optional scripts and checkpoint

`Bridge::set_main_chain_scripts` now takes `Option<MainChainScripts>` and
`Option<BridgeDataCheckpoint>` and writes only the values given. Governance can correct the
scripts, for example the empty `reserve_validator_address` left by the legacy scripts
migration, without overwriting the checkpoint, which advances every block. Replacing it with
a value fixed at proposal time could replay or skip transfers.

The call moved to call index 2, so motions encoded against the old signature no longer decode.
`transaction_version` is bumped to 5 accordingly.
Switching the bridge on still requires passing both scripts and a checkpoint.

`TokenBridgeIDPRuntimeApi` is now version 2, which switches nodes to the stricter bridge
observation described in the node change file `bridge-idp-inert-on-incomplete-config.md`.

PR: https://github.com/midnightntwrk/midnight-node/pull/2640
