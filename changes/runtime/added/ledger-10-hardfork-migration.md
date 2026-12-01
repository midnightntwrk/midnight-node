#runtime #ledger #hardfork

# Switch the runtime to ledger 10 and migrate the ledger state at the upgrade

The runtime now executes through the `ledger_10_bridge` host functions. Their behaviour is
that of the newest ledger 9 host function versions: contract events are withheld only for the
segments that failed, a UTXO created and spent within one transaction is netted out before
the integrity check, and transaction validation runs the guaranteed-segment UTXO check.

`pallet_midnight` moves to storage version 3. The `MigrateV2ToV3` single-block migration runs
first among the runtime's migrations: it hands the ledger 9 `StateKey` to the node, which
translates the state to ledger 10, and stores the returned root. The translation's synthetic
cost is charged as the migration's weight. The migration aborts the upgrade if the translation
fails.

A node must support ledger 10 before this runtime is enacted: the runtime imports host
functions that older node binaries do not provide.

Two ledger errors are new, both from the `ProtocolMint` system transaction: `ZeroMintAmount`
(code 147) and `UtxoAlreadyPresent` (code 148). No runtime call applies `ProtocolMint` yet.

PR: https://github.com/midnightntwrk/midnight-node/pull/2537
Issue: https://github.com/midnightntwrk/midnight-node/issues/2461
