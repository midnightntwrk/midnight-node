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

Ledger 10 adds nine errors, each with its own code. Each new variant is appended to its enum,
so existing SCALE indices are unchanged:

| Error                                                         | Code |
| ------------------------------------------------------------- | ---- |
| `SystemTransactionError::ZeroMintAmount`                      | 147  |
| `SystemTransactionError::UtxoAlreadyPresent`                  | 148  |
| `InvalidError::ContractMetadataTooLarge`                      | 149  |
| `InvalidError::ContractAuthorityMetadataTooLarge`             | 158  |
| `InvalidError::IrNotFound`                                    | 159  |
| `InvalidError::IrAlreadyPresent`                              | 160  |
| `MalformedError::ZeroValueUtxo`                               | 161  |
| `MalformedContractDeployErrorCode::MetadataTooLarge`          | 162  |
| `MalformedContractDeployErrorCode::AuthorityMetadataTooLarge` | 163  |

Without them the last seven were reported as the generic unknown codes 109, 139 and 174. The
first two come from the `ProtocolMint` system transaction, which no runtime call applies yet.

PR: https://github.com/midnightntwrk/midnight-node/pull/2537
Issue: https://github.com/midnightntwrk/midnight-node/issues/2461
