#node #database

# Close the chain database before exiting on SIGTERM

Since the polkadot-sdk upgrade that gave the RPC server its own runtime, the node could exit
before parity-db finished closing the chain database, leaving its write-ahead log to be replayed
on the next start. The node now waits up to 30 seconds for the database to close before it exits.
Shutdown also clears the transaction validation caches, whose entries kept the ledger storage,
and with unified storage the chain database, open.

PR: https://github.com/midnightntwrk/midnight-node/pull/2563
