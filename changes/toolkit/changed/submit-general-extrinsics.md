#toolkit #runtime
# Toolkit submits Midnight transactions as General extrinsics

The runtime now authorizes `send_mn_transaction` through a transaction extension and rejects the
bare form, so the toolkit sender and the e2e helper build a General (v5) extrinsic with no signer,
an immortal era and nonce 0.

PR: https://github.com/midnightntwrk/midnight-node/pull/2634
Issue: https://github.com/midnightntwrk/midnight-node/issues/2205
