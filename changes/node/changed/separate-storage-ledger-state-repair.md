#node #ledger #storage

# Restore ledger state lost by an unclean shutdown on separate storage

With separate ledger storage, a node killed right after importing a block could keep the block but
lose its ledger state, and then fail every later block with "Ledger state root ... not in storage".
On startup the node now re-executes the blocks at the head of the chain whose ledger state is
missing, which writes it again, including when those blocks are already finalized.

PR: https://github.com/midnightntwrk/midnight-node/pull/2639
