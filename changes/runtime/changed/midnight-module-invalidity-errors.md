#runtime #client #breaking
# Midnight transaction rejections are reported as module errors

A `send_mn_transaction` that fails validation is now rejected with
`InvalidTransaction::Module(ModuleInvalidity { index, error })` instead of
`InvalidTransaction::Custom(u8)`. `index` is the `Midnight` pallet index (5) and `error` is the
same ledger error code as before, widened from `u8` to `u16`. The meaning of every code is
unchanged; only the shape around it changes, and Midnight codes no longer share a number space
with other pallets.

What a client sees, for code 170:

| Surface | Before | After |
|---|---|---|
| `author_submitExtrinsic` error 1010 `data` | string `"Custom error: 170"` | object `{"palletIndex":5,"error":170}` |
| `transactionWatch_v1` `invalid` event | `"Invalid transaction with custom error: 170"` | `"Invalid transaction: module invalidity (pallet: 5, error: 170)"` |
| SCALE `TransactionValidity` | `0x01 00 07 aa` | `0x01 00 0d 05 aa 00` |

Clients must update how they extract the code:

- On `author_submitExtrinsic`, `data` changes JSON type from string to object.
- Decoders with a hardcoded `InvalidTransaction` enum need the `Module` variant (index 13).
  Metadata-driven decoders pick it up.
- `error` is a ledger error code, not an index into the pallet's `Error` enum in metadata, so it
  cannot be resolved the way a `DispatchError::Module` is.

Throttle rejections are unchanged and still use `InvalidTransaction::Custom(254)`.

PR: https://github.com/midnightntwrk/midnight-node/pull/2634
Issue: https://github.com/midnightntwrk/midnight-node/issues/2205
