#runtime
# Bump `transaction_version` to 5

Against 2.1.300 the 3.0.0 runtime gives pallet index 3 to Babe, moves Grandpa from 3 to 7 and
removes PalletSession (17), so a Grandpa call signed offline against 2.x metadata would decode as
a Babe call. Bumping `transaction_version` from 4 to 5 makes `CheckTxVersion` reject transactions
signed for the 2.x runtime instead.

Metadata is regenerated; `midnight_metadata_3.0.0.scale` also picks up the 500-seat
`MaxCommitteeSize` it was missing.

PR: https://github.com/midnightntwrk/midnight-node/pull/2638
