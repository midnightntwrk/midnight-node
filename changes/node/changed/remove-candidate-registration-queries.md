#node #rpc #cli #partner-chains

# Remove Cardano candidate registration queries

Removes the legacy SPO registration lookup against Db-Sync. Committee selection already stopped
using it, so the only callers left were read-only RPC and CLI paths. Registrations will be
observed through new contracts as part of the decentralization work.

Removed:

- the `sidechain_getRegistrations` RPC method;
- the `registration-status` node subcommand;
- `AuthoritySelectionDataSource::get_candidates` and its Db-Sync, cached and mock
  implementations, including the registration UTXO and stake distribution queries.

The `sidechain_getAriadneParameters` and `systemParameters_getAriadneParameters` responses keep
their `candidateRegistrations` field so existing clients still parse them, but it is now always
`{}`. Clients that build data from it, such as the indexer's SPO data, stop receiving
registrations.

Permissioned candidates, D Parameter and epoch nonce queries are unchanged.

PR: https://github.com/midnightntwrk/midnight-node/pull/2546
Issue:
