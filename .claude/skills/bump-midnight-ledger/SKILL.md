---
name: bump-midnight-ledger
description: Bump the midnight-ledger crates in midnight-node, or integrate a new ledger generation (ledger N beside N-1) with its hard-fork state translation. Use for ledger bumps, pinning ledger tags or release candidates, switching between crates.io and git sources, adding a ledger_N module, a ledger hard fork, or "integrate ledger N".
---

# Bump midnight-ledger

Two jobs share this skill. Decide which before touching anything:

| The change                                                         | Mode                          |
| ------------------------------------------------------------------ | ----------------------------- |
| New version of a generation already in the tree (`ledger_9` 1.0.1 -> 1.0.2, an rc -> release) | [A. Bump](#a-bump-an-existing-generation) |
| New generation: `ledger-state[vNN]` tag changes and a `ledger_N` module is needed | [B. Integrate](#b-integrate-a-new-generation) |

Not sure? Diff the stored-state tags (`ledger-state[v..]`, `contract-state[v..]`,
`transaction[v..]`) between the old and new ledger. Any change to a stored-state tag is B.

Every ledger generation stays compiled in: syncing nodes replay historic blocks through the
bridge they were built against, and the toolkit replays chains from genesis. Never delete an older
generation's module, host functions or state translation as part of either mode.

## A. Bump an existing generation

### A0. The downgrade check (before and after the bump)

A git tag is not the registry crate of the same number. A tag can be cut from a branch that
predates a fix the crates.io release carries; node 2.1.100 shipped such a tag and needed a
same-day 2.1.101. A version string proves nothing. Ancestry and a source diff do.

For every crate whose source changes (git `#<sha>` or registry version):

1. **Ancestry.** Find the previous source for the crate: the `Cargo.lock` at the last `node-*`
   tag (git sha, or for a registry crate the sha in its `.crate`'s `.cargo_vcs_info.json`). In a
   midnight-ledger clone:

   ```sh
   git merge-base --is-ancestor <previous-sha> <new-sha> && echo OK || echo DOWNGRADE?
   ```

   A `DOWNGRADE?` is a finding, not a verdict: the new commit may carry the fixes by cherry-pick.
2. **Source diff.** Extract both (`git archive <sha> <crate-dir>`, or
   `tar xzf ~/.cargo/registry/cache/*/<name>-<ver>.crate`) and `diff -r -u old/src new/src`. Read
   every removed line that is not a comment or a clippy rewrite: those are fixes the new source
   lacks.
3. **Fix-commit sweep.** List the fix commits the previous release carried, take each one's added
   lines of 25+ characters, and grep for them in the new tree. Report present/missing per crate.

Same version number on both sides is exactly the case to check, never the case to skip. Moving
from a git tag back to crates.io is checked the same way with the roles swapped.

### A1. Make the bump

- Edit the `*-ledger-<N>` entries in the root `Cargo.toml` (and `[patch.crates-io]` for
  unpublished crates). One tag per crate where per-crate tags exist; a workspace tag drags every
  path dependency along with it.
- Regenerate the lock with `cargo update --workspace`, never a bare `cargo update` and never
  `-p <crate>` (it re-resolves unrelated edges). The lock diff must be the intended crates only.
- `midnight-storage-core` is one instance shared by every generation, so bumping it moves all of
  them. Run A0 for it under every generation.
- `.cargo/config.toml` sets `global-min-publish-age = "7 days"`. A release younger than that will
  not resolve; wait, or get an explicit decision to bypass it for that one crate.

### A2. Verify

- `cargo clippy --workspace --all-targets`, then the ledger, helper, pallet and toolkit tests.
- `cargo tree -i <crate>@<ver>` for each moved crate: confirm who pulls it and that the other
  generations' copies are untouched.
- Rerun A0 on the final lock.
- Diff the new ledger's error enums against the node's mappings (trap T6); a patch release can
  add a variant too.
- A ledger patch bump is a node-binary release; a ledger major bump is a runtime release.

### A3. Change file

`changes/node/changed/bump-ledger-<ver>.md` (`#node #ledger`, plus `#runtime` when the runtime
links the crate). Include a dependency table with a Source column (`crates.io` or
`ledger tag <name> (<sha12>)`), what the source diff contains, and the A0 result.

## B. Integrate a new generation

Worked example: ledger 10 beside 8 and 9, https://github.com/midnightntwrk/midnight-node/pull/2537.
Below, `N` is the new generation and `P` the previous one (`N-1`).

### B0. Collect before starting

- [ ] The ledger release or rc tags: one per crate (`crate-ledger-…`, `zswap-…`, `storage-…`,
      `storage-core-…`, `onchain-runtime-…`, `onchain-state-…`, `onchain-vm-…`,
      `coin-structure-…`, `transient-crypto-…`, `static-…`), plus `midnight-zk` / `midnight-zkir`
      tags they need.
- [ ] The `P -> N` state translation crate from the ledger team: tag or commit, and whether its
      `N` side uses path or version dependencies (see trap T1).
- [ ] Which stored-state tags change. Each one changed needs a translation-table entry.
- [ ] The npm packages for the new ledger (`@midnightntwrk/ledger-v<N>`,
      `@midnightntwrk/onchain-runtime-v<M>`) and whether a `compact-runtime` / `compact-js` built
      on them is published (usually not at first; see B7).
- [ ] The spec version that switches to the new ledger (each major runtime line is one ledger).

### B1. Cargo resolution (gate for everything else)

- [ ] Root `Cargo.toml`: `mn-ledger-<N>`, `onchain-runtime-ledger-<N>`, `onchain-state-ledger-<N>`
      (`public-internal-structure`), `ledger-storage-ledger-<N>` (`parity-db`,
      `state-translation`), `zswap-ledger-<N>`, `coin-structure-ledger-<N>`,
      `transient-crypto-ledger-<N>`; `[patch.crates-io]` entries for anything unpublished.
- [ ] `ledger-storage-ledger-<P>` gains `public-internal-structure` if the table needs the `P`
      internals.
- [ ] The translation crate as a dependency, pinned by tag or by sha (never a branch).
- [ ] `cargo update --workspace`, then confirm one copy each of `midnight-storage-core`,
      `midnight-serialize` and `midnight-base-crypto` (`cargo tree -d`). Two copies means two
      arenas and is a bug even if it compiles.
- [ ] Run A0 for every crate whose source moved, including the shared ones under `P`.

### B2. `ledger` crate

- [ ] Copy `ledger/src/ledger_<P>/` to `ledger_<N>/` from current `main`; rewrite the crate
      aliases, `CRATE_NAME` and `crate::ledger_<P>::` paths.
- [ ] `ledger/src/host_api/ledger_<N>.rs`: a new `#[runtime_interface] trait Ledger<N>Bridge`, every
      function at version 1. The `P` bridge is frozen from now on.
- [ ] `ledger/src/lib.rs`: `pub use ledger_<N> as latest`, `active_ledger_bridge`, a new arm in
      every `ledger_state_tag_version` dispatch, a branch in `init_ledger_storage_separate` and
      `init_ledger_storage_unified`, and the new version in `STATE_KEY_CONTRACT_VERSIONS` with a
      golden block-0 `StateKey` test (see `docs/development-workflow.md`, "Pin the `StateKey`
      Contract").
- [ ] Fix the new ledger's API changes (new system transactions, proof and verifier-key versions,
      prover types).
- [ ] Map every new ledger error variant (trap T6). For each `match` in
      `ledger/src/ledger_<N>/conversions.rs` with a wildcard arm, diff the ledger enum's variants
      against the arms. For each unmapped one:
  - append a variant to the node enum in `ledger/src/ledger_<N>/types.rs`, never in the middle
    (SCALE encodes the variant index, so insertion renumbers every later one);
  - give it a code in `From<LedgerApiError> for u8` that is unused and not in
    `RETIRED_U8_ERROR_CODES` (`error_codes_are_unique` and `retired_codes_are_not_reused` check);
  - add a test that converts the ledger variant and asserts its code, red before the mapping;
  - list the new codes in the runtime change file, and rebuild metadata (the enums are in it).
- [ ] Freeze the `P` tests on `P` fixtures: anything in `ledger_<P>` that reads
      `midnight_node_res` "latest" fixtures starts reading `N` bytes once genesis is rebuilt.

### B3. State translation (tests first)

- [ ] `ledger/src/host_api/migration_<P>_to_<N>.rs`, modelled on the previous migration:
      idempotency guard (an `N` key is returned unchanged at zero cost), a
      `TypedTranslationState` loop under a step cap, persist before the translation state drops,
      the off-chain ephemeral path. Exposed as `Ledger<N>Bridge::migrate_state_v<P>_to_v<N>`.
- [ ] Unit tests: the table is closed, its tags match this workspace's own crate types (rebuild
      each id from the types), and state the translation must keep (or drop) is checked
      explicitly.
- [ ] Integration test on paritydb: a real `P` genesis `StateKey` translates to an `N` root,
      tag-stable fields survive, the `P` root stays readable, a corrupt key errors, a second call
      is a no-op.
- [ ] Off-chain isolation and off-chain read tests extended to the new bridge.

### B4. Pallet migration and runtime

- [ ] `pallets/midnight/src/migrations/v<K>.rs`: a `VersionedMigration` that calls
      `migrate_state_v<P>_to_v<N>` and repoints `StateKey`; bump the pallet `STORAGE_VERSION`.
      Gate on the storage version, never on `spec_version` (see AGENTS.md).
- [ ] Wire it into `SingleBlockMigrations` in `runtime/src/lib.rs`, first, so every later
      migration reads an `N` root.
- [ ] A pallet test: a `P` `StateKey` at the old storage version migrates once, the version bumps,
      the weight is non-zero, and a rerun is a no-op.
- [ ] Measure the migration on preview, preprod and mainnet-sized state before release; a single
      block that overruns the block time needs a multi-block migration.

### B5. Node

- [ ] `node/src/service.rs`: `ledger_<N>_bridge::HostFunctions` in both host-function tuples.
- [ ] `node/src/chain_spec/mod.rs`, `node/src/backend/custom_parity_db.rs`: their direct
      `ledger_<P>` references move to `midnight_node_ledger::latest`.
- [ ] Warp ledger-sync fixtures still cover the `P` path.

### B6. Helpers and toolkit

- [ ] `ledger/helpers/src/ledger_<N>/` and `ledger/helpers/unsafe/src/ledger_<N>/` (copies of
      `P`); `LEDGER_ALIASES` in `ledger/helpers/build.rs`.
- [ ] `ledger/helpers/src/fork/raw_block_data.rs`: `LedgerVersion::Ledger<N>` with the next
      postcard discriminant (never renumber: it is the on-disk cache format) and the
      `from_spec_version` split, with a boundary test.
- [ ] `ledger/helpers/unsafe/src/fork/fork_<P>_to_<N>.rs` runs the real translation table (not a
      recast of the arena key); `ForkAwareLedgerContext` gains the variant.
- [ ] `util/toolkit`: `builders/ledger_<N>/`, `commands/fork/ledger_<N>/`, the fork-if-needed
      step in `tx_generator/builder/mod.rs`, the per-command dispatch arms, the wallet state
      cache, the indexer context (it must decode `P` history too on real networks).

### B7. JS toolchain (toolkit-js)

toolkit-js writes the intents and deploys the toolkit e2e tests send. Until it targets `N` the
node rejects them with `expected header tag '…[vN]…', got '…[vP]…'`.

- [ ] A `compact-runtime` built on the new `onchain-runtime`. If none is published, build one from
      the `compact` repo with only the dependency swapped, and give it its own version suffix
      (for example `0.22.0-ledger10.0`) so it never shares a number with a published release.
- [ ] `compact-js` with an era for `N` (`/v<N>/effect`, `--ledger-era <N>`), same suffix rule.
- [ ] A `util/toolkit-js/compact-<ver>/` variant on those packages; vendored tarballs go in its
      `vendor/` directory. A variant can declare `toolkit.aliases` and `toolkit.ledgerEra` in its
      `package.json` (see `util/toolkit-js/README.md`).
- [ ] `COMPACTC_VERSION` and, if used, the `compact` submodule. Record which commit each vendored
      tarball was packed from, and check that repacking that commit is byte-identical.
- [ ] Track replacing the vendored packages with published ones in an issue.

### B8. Fixtures, metadata, CI image

- [ ] `rth -P +rebuild-metadata` (or `/bot rebuild-metadata` on the PR).
- [ ] `+rebuild-genesis-state-undeployed` and `-local`, then chainspecs; other networks only when
      their genesis is wanted.
- [ ] Toolkit contract fixtures (`util/toolkit/test-data/contract/`) and the toolkit-js managed
      outputs, compiled with the new `COMPACTC_VERSION`.
- [ ] `local-environment/.env.default` proof server image for the new ledger.
- [ ] A new `COMPACTC_VERSION`, Rust toolchain or npm version changes the CI base image tag. Run
      the `build-publish-contract-precompiles.yml` workflow on the branch **after** pushing the
      change (it builds from the branch head), then re-run the failed PR jobs.

### B9. Hard-fork test

- [ ] `util/toolkit/test-images.docker-compose.yml`: `midnight-node-fork-from` is the latest
      release on ledger `P`.
- [ ] `util/toolkit/tests/hardfork_e2e.rs` asserts at the boundary block: the pallet storage
      version bump, `StateKey` tag `P` -> `N`, ledger state readable either side, a payment made
      on `P` still held after the fork and a payment made on `N` beside it.
- [ ] Run it locally (`NODE_BINARY=target/release/midnight-node cargo test --release -p
      midnight-node-toolkit --test hardfork_e2e`). CI runs it in the `Test Toolkit` job.

### B10. Close-out

- [ ] Change files under `changes/{node,runtime,toolkit}/added/`: dependency table with sources,
      the A0 result, what changed in stored state.
- [ ] `docs/development-workflow.md` if a step here changed.
- [ ] Ask the ledger team to tag the translation crate if it is pinned by commit.

## Traps

- **T1. Path dependencies do not unify with tags.** A git dependency on a crate inside a
  workspace follows that workspace's path dependencies, which gives a different source id from
  the per-crate tags: two copies of every ledger crate, and `[patch."<same url>"]` is rejected
  ("points to the same source"). Use a translation-crate commit whose `N` side has version
  dependencies, so the node's `[patch.crates-io]` tags supply them, or pin every `N` crate to the
  one commit the translation crate lives at.
- **T2. The compiler version check and pre-releases.** `COMPACTC_VERSION` is compared with
  `compactc --version`. A release candidate reports its pre-release tag, so the check must accept
  `COMPACTC_VERSION` equal to the reported version or followed by `-<suffix>`.
- **T3. npm cooldown.** `.npmrc` sets `min-release-age=7` and exempts the Midnight scopes, but only
  the npm pinned in `packageManager` honours the exemption list. Use that npm
  (`npx npm@<pinned> install`) when regenerating `package-lock.json`.
- **T4. A missing CI image fails every job in seconds** at the `FROM` in `+prep-no-copy`. It is
  not a code failure; see B8.
- **T5. Version strings of modified builds.** A modified package must never reuse a published
  version number. Suffix it, and keep the upstream compiler's own version where the compiler is
  unmodified.
- **T6. Ledger error enums are `#[non_exhaustive]`.** The node's `match` on `TransactionInvalid`,
  `MalformedTransaction`, `MalformedContractDeploy` and `FeeCalculationError` needs a wildcard
  arm, so the compiler never flags a variant the new ledger adds. It is logged and reported as a
  generic unknown code (109, 139, 174, 145), which wallets and the indexer cannot explain. Diff
  the variants by hand on every bump, in mode A too.
