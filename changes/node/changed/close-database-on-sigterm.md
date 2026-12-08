#node #database

# Close the chain database before exiting on SIGTERM

Since the polkadot-sdk upgrade that gave the RPC server its own runtime, the node could exit
before parity-db finished closing the chain database, leaving its write-ahead log to be replayed
on the next start. The node now waits up to 25 seconds for the chain database, and with separate
storage the ledger database, to close before it exits. That leaves the node 5 seconds to stop
within Kubernetes' default 30 second grace period. Docker allows only 10 seconds by default; raise
it (`docker stop -t`, or `stop_grace_period` in Compose), or a slow close is cut short by SIGKILL.
Shutdown also clears the transaction validation caches and stops refilling them, because their
entries kept the ledger storage, and with unified storage the chain database, open.

PR: https://github.com/midnightntwrk/midnight-node/pull/2563
