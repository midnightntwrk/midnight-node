#runtime #client #breaking
# `send_mn_transaction` must be submitted as a General extrinsic

`Midnight::send_mn_transaction` is now authorized by its `#[pallet::authorize]` callback,
run by `frame_system::AuthorizeCall`, instead of `ValidateUnsigned`. The bare (unsigned v4/v5) form is rejected.
Clients must submit it as a General (v5) extrinsic in exactly one encoding: no signer, immortal
era, nonce 0. Any other era or nonce, or a signed submission, is rejected with
`InvalidTransaction::Call`, so a Midnight transaction has a single extrinsic hash.

No other call changes form. `send_mn_system_transaction` is still dispatched as Root by a
federated-authority motion.

The encoded extrinsic is the compact length prefix followed by:

```
0x45        General | extrinsic version 5
0x00        transaction extension version
0x00        era: immortal
0x00        nonce: compact 0
<call>      pallet index, call index, arguments
```

Only the era and nonce extensions encode any bytes; they appear in metadata as `CheckMortality`
and `CheckNonce`. `CheckCallFilter` now precedes them in the extension list, and `AuthorizeCall`
moves from first to just before `WeightReclaim`. Both change the metadata but not the encoding.

## subxt (0.50)

subxt only encodes a General extrinsic through its signing path. The runtime has no
`VerifySignature` extension, so the placeholder account and signature are never encoded.
`create_v5_signable_offline` does not fetch an account nonce, so the default parameters give an
immortal era and nonce 0.

```rust
let call = mn_meta::tx().midnight().send_mn_transaction(tx_bytes);
let tx_client = api.tx().await?;
let extrinsic = tx_client
    .create_v5_signable_offline(&call, DefaultParams::default_params())?
    .sign_with_account_and_signature(&AccountId32([0; 32]), &MultiSignature::Ed25519([0; 64]))?;
extrinsic.submit_and_watch().await?;
```

The toolkit exposes this as `midnight_node_toolkit::sender::create_general`.

## polkadot.js (@polkadot/api 16.4)

Build a `GeneralExtrinsic` directly and submit the hex through the provider:

```ts
const call = api.tx.midnight.sendMnTransaction(txBytes).method;
const extrinsic = api.registry.createType('GeneralExtrinsic', {
  payload: { method: call, era: '0x00', nonce: 0 },
});
await provider.send('author_submitExtrinsic', [extrinsic.toHex()]);
```

Do not go through `api.tx(...).send()` or `api.rpc.author.submitExtrinsic`: both re-wrap the
bytes in the generic `Extrinsic` type, which in 16.4.8 re-encodes a General extrinsic with a
second version byte and length prefix.

PR: https://github.com/midnightntwrk/midnight-node/pull/2634
Issue: https://github.com/midnightntwrk/midnight-node/issues/2205
