#node #genesis
# Genesis `send_mn_transaction` extrinsics are built as General extrinsics

Chain spec generation now encodes genesis `send_mn_transaction` extrinsics as General (v5)
extrinsics with an immortal era and nonce 0, matching the form the runtime authorizes through its
transaction extension. The other genesis extrinsics (system transactions, timestamp, remark,
cNIGHT observation) stay bare.

Genesis extrinsics are decoded but never executed, so existing chain specs with bare extrinsics
still load and their genesis hashes are unchanged. A chain spec generated or rebuilt from this
version has a different genesis extrinsics root, and therefore a different genesis hash, for any
network with Midnight transactions in its genesis block.

PR: https://github.com/midnightntwrk/midnight-node/pull/2634
Issue: https://github.com/midnightntwrk/midnight-node/issues/2205
