#runtime #governance
# TxPause can no longer pause the governance recovery path

`pallet_tx_pause` now whitelists the same calls as safe mode: the Council and
Technical Committee calls, `FederatedAuthority::motion_approve`,
`motion_revoke` and `motion_close`, and `System::apply_authorized_upgrade`,
in addition to the inherents. `pause` and `unpause` both require Root, and
pauses never expire, so pausing any of these calls could leave governance
with no way to pass the motion needed to unpause them.

PR: https://github.com/midnightntwrk/midnight-node/pull/2630
