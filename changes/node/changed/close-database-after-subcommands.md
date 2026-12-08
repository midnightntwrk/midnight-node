#node #database

# Close the databases before subcommands exit

Subcommands that open the databases (`revert`, `import-blocks`, `export-blocks`, `export-state`,
`check-block`, `benchmark`, partner-chains) exited with the ledger storage still open, leaving
queued commits lost or in the write-ahead log. They now close the databases before exiting.

PR: https://github.com/midnightntwrk/midnight-node/pull/2566
