#storage #gc #performance
# Reclaim dead ledger tips with a background tagged-root GC

Without a GC, `ledger_storage` grows without bound on pruned nodes: every post-block ledger tip
is persisted as an arena GC root and never released (issue 1983 measured 197 GB of ledger storage
against a 6.8 GB paritydb).

## Mechanism

Every durable ledger state (post-block tip, genesis, warp-sync import, and the output of the
ledger 8 to 9 and 9 to 10 migrations) is persisted through a `TaggedRoot` wrapper carrying its block number; genesis is never released.
On each finality notification a background worker releases the wrappers of blocks more than
`--ledger-state-pruning` blocks behind finality, and a paced incremental arena sweep after block
imports deletes what they alone kept, also during major sync.

`midnight_ledgerStats` and warp ledger-sync serve the state of a block only while the wrapper
tagged with that block's number has a root count on disk (or, for a state persisted untagged by
an earlier node on a storage format 1 database, while the state itself is a GC root), and read it through an ephemeral storage that never
writes; a read whose state is released and swept while it runs returns an error instead of
exiting the node.

## Operator notes

- **Resync to enable GC.** GC runs only on a database created at storage format 2 (see the
  storage format change file); on an older format it logs a resync message and stays off, and on
  a newer one (created by a later node) it stays off.
- **Ledger states behind the window are deleted.** `midnight_ledgerStats` and warp ledger-sync requests at a
  released block return an error; runtime API calls at a released block may return an error. An
  indexer served by the node must validate against `pallet_midnight::StateKey` (midnight-indexer
  PR 1724 or later).
- **`--ledger-state-pruning <N>`** sets the window (default 4096, about 6.8 hours; at least
  256); changing it between restarts is safe. To keep every ledger state (archive use), use
  `--disable-ledger-gc` instead of a very large window: every release scan reads all roots.
- **`--disable-ledger-gc`** (or `disable_ledger_gc = true` in the config) turns ledger GC off. GC
  stays on with `--state-pruning archive`, so an archive node keeps only the window's ledger states
  unless GC is turned off. The `dev` preset turns it off, so a local dev node keeps every ledger
  state.

## Runtime migrations

After each block the node keeps what the block's `pallet_midnight::StateKey` reaches, so a
migration that spans blocks must follow these rules:

- **State a step needs from earlier blocks must be reachable from `StateKey` at the end of every
  block the migration runs in.** A step's output that no `StateKey` reaches is written by the
  flush and deleted by the next sweep, long before the window ends.
- **A state that was once under `StateKey` stays readable for the window,** at least 256 blocks.
  A migration that reads such a state (the hardfork block's state, say) and finishes within 256
  blocks needs nothing more. The cNIGHT dust replay of the ledger 8 to 9 hardfork
  (`pallet_cnight_observation::PreForkStateKey`, runtime 2.1.x) is the one such migration so far.
  It ran for 48 blocks on mainnet and within one block on preprod, so a node syncing through it
  finds the state it reads.
- **A longer migration** either migrates in place, writing a new `StateKey` every step so that the
  half-migrated state is a valid ledger state, or points `StateKey` at a temporary ledger type that
  holds both the source and the partial result until the last step swaps in the final state.
  Pinning a state through a host function is the last resort: it must run on-chain only, the
  pins of abandoned forks need cleaning up, and a node that warp-syncs into the migration has
  neither the pin nor the state.

## Observability

Metrics: `ledger_gc_tagged_roots`, `ledger_gc_untagged_roots` (roots that are not tagged-root
wrappers: contract state references the end-of-block flushes add and remove again; ones left by a
node stopped between those flushes stay forever, which GC does not reclaim),
`ledger_gc_released_total`, `ledger_gc_culled_total`, `ledger_gc_failures_total` (release slices
that panicked), `ledger_gc_sweeps_refused_total` (sweep slices refused because the write cache held
unflushed changes; rising while `ledger_gc_culled_total` stays flat means the sweep is not
running). Warnings when an arena hold is long. A failed release
does not end the process and is retried at the next finality notification; a failed sweep (a
database read or commit failure, an undecodable node) ends it, as a failed ledger flush does. If a
sweep fails again after every restart, start the node with `--disable-ledger-gc` and report it.

Issue: https://github.com/midnightntwrk/midnight-node/issues/1983
PR: https://github.com/midnightntwrk/midnight-node/pull/2561
