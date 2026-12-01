#runtime #ledger #migration
# Runtime 3.0.0 runs ledger 10

The runtime calls the ledger through `Ledger10Bridge`. On upgrade, the
pallet-midnight migration `MigrateV2ToV3` (storage version 2 -> 3) translates the
on-chain ledger state from ledger 9 to ledger 10 in a single block and repoints
`StateKey` at the new root. The migration is a no-op on a state that is already
ledger 10.

New system-transaction errors: `ZeroMintAmount` (code 147) and
`UtxoAlreadyPresent` (code 148).

PR: https://github.com/midnightntwrk/midnight-node/pull/2542
