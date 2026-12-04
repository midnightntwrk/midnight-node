#node #storage #breaking

# Remove the `separate` ledger storage layout; the node runs `unified` only

The ledger arena always lives in extra columns of the single Substrate parity-db (the layout
previously selected with `storage_separation = "unified"`). The `separate` layout, which kept the
ledger in its own parity-db under `<base-path>/ledger_storage/`, is gone, along with the storage
mode switch and the per-mode dispatch in the ledger host functions; `res/cfg/default.toml` no
longer sets `storage_separation`.

**Breaking for operators still on the `separate` layout** (the previous default). Such data cannot
be migrated in place, so the node refuses to start, with an error naming the paths to remove, on
a data directory that has `<base-path>/ledger_storage/`, whose Substrate parity-db has no ledger
columns, whose META-column storage-mode marker reads `separate`, or that has no marker but
separate-mode ledger column options. To upgrade, stop the node, remove the chain data directory
and `ledger_storage/`, and resync from genesis or from a unified-layout snapshot. A node already
on `unified` keeps its database.

`storage_separation` (and `STORAGE_SEPARATION`) is deprecated: `unified` is accepted as a no-op,
`separate` is rejected at config validation with the same resync guidance.

The `midnight:storage_format` marker records whether a database is on the new storage format
(see `changes/node/added/storage-format-marker.md`).

PR: https://github.com/midnightntwrk/midnight-node/pull/2333
Issue: https://github.com/midnightntwrk/midnight-node/issues/1464
