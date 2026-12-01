#node #ledger #hardfork

# Support ledger 10 alongside ledger 8 and ledger 9

The node links ledger 10 (`ledger-10.1.0.0-rc.0`) as a third ledger generation. It registers
the `ledger_10_bridge` host functions next to the ledger 8 and ledger 9 ones, so blocks from
earlier runtimes still replay through the bridge they were built against.

Ledger 10 changes the stored state (`ledger-state[v19]`): `midnight-storage` 4 builds canonical
Merkle Patricia tries and `ContractOperation` gains a verifier-key slot. The new
`migrate_state_v9_to_v10` host function translates a ledger 9 state with the ledger team's
`v9-to-v10-state-translation` table and returns the new root. A state that is already ledger 10
is left unchanged.

A node may still boot on a ledger 8 or ledger 9 genesis: the ledger arena is seeded with the
generation the genesis state is tagged with.

Dependencies (release candidates are not on crates.io, so each is pinned by git commit or tag):

| Crate                     | Version | Source                                        |
| ------------------------- | ------- | --------------------------------------------- |
| midnight-ledger-v10       | 1.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-zswap            | 10.0.0  | ledger commit `ad17dd0c834f`                  |
| midnight-onchain-runtime  | 5.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-onchain-state    | 5.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-onchain-vm       | 5.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-storage          | 4.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-storage-core     | 1.3.0   | ledger commit `ad17dd0c834f`                  |
| midnight-transient-crypto | 4.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-coin-structure   | 4.0.0   | ledger commit `ad17dd0c834f`                  |
| midnight-ledger-static    | 11.0.0  | ledger commit `ad17dd0c834f`                  |
| midnight-serialize        | 1.2.1   | ledger commit `ad17dd0c834f` (was crates.io)  |
| midnight-base-crypto      | 1.1.1   | ledger commit `ad17dd0c834f` (was crates.io)  |
| midnight-storage-macros   | 1.0.1   | ledger commit `ad17dd0c834f` (was crates.io)  |
| midnight-zkir             | 4.0.0   | midnight-zkir tag `zkir-4.0.0-rc.1`           |
| midnight-zk-stdlib        | 3.0.0   | midnight-zk tag `midnight-zk-stdlib-v3.0.0-rc.2` |
| midnight-transient-crypto | 3.1.0   | crates.io (was 3.0.1)                         |
| midnight-zkir             | 3.2.1   | crates.io (was 3.2.0)                         |

`midnight-storage-core` is one instance shared by every ledger generation, so ledger 8 and
ledger 9 now run on 1.3.0 too. Downgrade check against the previous sources: the commits
crates.io `midnight-storage-core` 1.2.3, `midnight-storage` 3.0.0, `midnight-transient-crypto`
3.0.1 and `midnight-ledger-v9` 1.0.1 were published from are all ancestors of the rc.0 tag. The
`storage-core` source diff (1.2.3 to 1.3.0) is confined to `arena`, `backend` and `gc`: the
`sp_cache` and reference-count leak fixes and `StorageBackend::get_root_count`. The ledger
9.1.0.2 release differs from the rc.0 tree only by its version-bump and release-notes commits.
The `midnight-zkir` 3.2.0 to 3.2.1 bump is registry to registry and was not diffed.

The state translation table and every ledger 10 crate come from one commit of the ledger
repository (`ad17dd0c834f`, branch `giles-state-translation-v9-to-v10-rc0`): the
`state-translation/v9-to-v10` branch with `ledger-10.1.0.0-rc.0` merged in. The translation
crate takes its ledger 10 side by path, so it unifies with the node's ledger 10 only when both
share a source. Each crate directory in that commit matches its per-crate rc.0 tag apart from
`Cargo.toml`. `midnight-serialize`, `midnight-base-crypto`, their macro crates and
`midnight-storage-macros` now also resolve to that commit for every ledger generation; their
sources match the crates.io releases they replace, bar a copyright header.

The 48 commits rc.0 has over the translation branch were read for stored-state changes: none.
They add the `ProtocolMint` system transaction (`system-transaction[v10]`), re-measure proof
sizes and move zswap proving to ZKIR v4; `ledger-state[v19]` and `contract-state[v9]` are
unchanged, and the table's closure and tag tests pass on the merged tree.

PR: https://github.com/midnightntwrk/midnight-node/pull/2537
Issue: https://github.com/midnightntwrk/midnight-node/issues/2461
