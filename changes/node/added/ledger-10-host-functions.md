#node #ledger
# Ledger 10 host functions

Adds the `Ledger10Bridge` host-function interface, backed by `midnight-ledger-v10`
1.0.0 (tag `crate-ledger-10.1.0.0-rc.0`). Every function starts at version 1 with
the latest ledger-9 behaviour. `Ledger8Bridge` and `Ledger9Bridge` stay registered
so blocks from older runtimes still execute.

Also adds the `migrate_state_v9_to_v10` host function, which translates a ledger-9
state root to ledger 10 using the ledger team's v9->v10 translation table (vendored
in `ledger/v9-to-v10-state-translation` until ledger 10 is published). Warp
ledger-sync, ledger stats and genesis seeding dispatch on the `ledger-state[v19]`
tag.

Ledger 10 moves `midnight-storage-core` to 1.3.0, which is shared by all three
ledger generations.

PR: https://github.com/midnightntwrk/midnight-node/pull/2542
