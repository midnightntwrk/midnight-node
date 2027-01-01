#toolkit
# Balance shielded value a contract takes into or releases from its own balance

`generate-txs contract-custom` and `send-intent` balanced the shielded offer from a call's mints
alone. A contract that minted a shielded token and kept it (`kernel.incUnshieldedInputs` with a
shielded token type) got a spurious change output and failed with `BalanceCheckOverspend`, and
value it released (`kernel.incUnshieldedOutputs`) was never returned to the caller.

The toolkit now nets `unshielded_inputs` and `unshielded_outputs` of shielded token types the way
the ledger's balance check does, for every segment a call has effects in.

PR: https://github.com/midnightntwrk/midnight-node/pull/2601
Issue: https://github.com/midnightntwrk/midnight-node/issues/2597
