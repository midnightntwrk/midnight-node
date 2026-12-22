# Midnight Network Tools

Tools for bringing up local forks of well-known Midnight networks and rehearsing
upgrade flows against them.

## Features

- Restore a well-known network from an `http(s)` snapshot and replace the live
  authority set with locally generated mock validators.
- Reuse an existing restored fork across `run`, `image-upgrade`,
  `governance-runtime-upgrade`, and `full-upgrade` commands without
  re-downloading the snapshot each time.
- Rehearse image-only upgrades, governance runtime upgrades, or a two-phase
  rollout that does both in sequence.
- Launch the standalone `local-env` stack for fast local Partner Chains testing.

## Usage

All commands are exposed through the npm scripts in
[package.json](./package.json).

### Well-known network forks

Supported fork targets are `devnet`, `qanet`, `testnet-02`, `preview`,
`preprod`, and `mainnet`.

The first bring-up for a well-known network needs `--from-snapshot`. The CLI
downloads the archive, restores it into each compose data directory, runs
`mock-authorities convert`, and writes a compose override that switches the fork
into mock-validator mode.

```bash
npm run run:preview -- --from-snapshot https://example.com/snapshots/preview-latest.tar.zst
npm run run:preprod -- --from-snapshot https://example.com/snapshots/preprod-latest.tar.gz
npm run run:mainnet -- --from-snapshot https://example.com/snapshots/mainnet-latest.tar.gz
```

Real snapshot URLs for each network can be resolved from the backup system's
public index — see
[Finding snapshot archives](../docs/fork-testing.md#finding-snapshot-archives).

Use `--num-validators` to run a smaller mock authority set than the network's
Compose topology defines. For example, this restores the Preview snapshot,
generates three validator keysets, and starts only `node1` through `node3`:

```bash
npm run run:preview -- \
  --from-snapshot https://example.com/snapshots/preview-latest.tar.zst \
  --num-validators 3
```

The count must be a positive integer no larger than the network's
`mock.validatorServices` list in `src/networks/well-known/<network>/config.json`.
Changing the count requires `--from-snapshot` so `mock-authorities` can rewrite
the authority set and regenerate seeds. Later restarts omit both options and
reuse the generated selection. The option is not supported by the standalone
`local-env` stack, whose five-validator topology and keys are fixed.

After that initial restore, the same network can be restarted without
`--from-snapshot` as long as the restored `data/` directories and generated
mock-authorities output are still present:

```bash
npm run run:preview
```

Before forking from a snapshot, confirm the chainspec embedded in the node
image was built with the same `networkId` as the genesis used to produce the
snapshot. Recent runtimes validate this at boot and the node will refuse to
start on a mismatch.

### Starting a well-known network from genesis

`--from-genesis` skips the snapshot/fork flow entirely and brings up the
network's base compose from block 0:

```bash
npm run run:devnet -- --from-genesis --env-file ../devnet.env
```

Unlike fork mode, nothing is mocked: each validator needs its real seed phrase
(e.g. `MIDNIGHT_NODE_01_0_SEED`) supplied via `--env-file` or the process
environment. The node only imports keystore keys from `AURA_SEED_FILE` /
`GRANDPA_SEED_FILE` / `CROSS_CHAIN_SEED_FILE`, so the CLI writes each provided
phrase to per-validator seed files under `genesis-config/` (gitignored) and
generates a `<network>.genesis.override.yaml` that mounts them — the same
phrase drives all three key types, as in the original genesis deployment. At
least one seed phrase is required; validators without one start with empty
keystores and cannot author blocks. Note that only holders of the network's
genesis authority keys can produce blocks from genesis.

Networks whose validators were deployed with a _distinct_ phrase per key type
can set per-type vars instead: the base var's `_SEED` suffix is replaced by
`_AURA_SEED` / `_GRANDPA_SEED` / `_CROSS_CHAIN_SEED` (e.g.
`MIDNIGHT_NODE_01_0_AURA_SEED`). Each key type falls back to the base var when
its per-type var is unset; a validator is seeded only when all three key types
resolve.

Each node also needs a main-chain data source: either the real db-sync
connection strings (the `DB_SYNC_POSTGRES_CONNECTION_STRING_NODE_*` vars) or
the node's built-in mock follower, enabled through an extra override file:

```yaml
# mock-follower.override.yaml
services:
  node1: &mock
    environment:
      USE_MAIN_CHAIN_FOLLOWER_MOCK: "true"
      MOCK_REGISTRATIONS_FILE: /res/mock-bridge-data/default-registrations.json
      DB_SYNC_POSTGRES_CONNECTION_STRING: ""
  node2: *mock
  # ... one entry per validator service
```

```bash
npm run run:devnet -- --from-genesis --env-file ../devnet.env \
  --compose-override ../mock-follower.override.yaml
```

The CLI warns about any compose variables left unset, and about existing
`data/` directories (nodes resume from existing chain data; wipe the network's
`data/` directories first for a clean block-0 start). Restarting a genesis
environment uses the same flags.

### Upgrade rehearsals

`image-upgrade` rolls service containers from `NODE_IMAGE` to `NEW_NODE_IMAGE`.

```bash
NODE_IMAGE=ghcr.io/midnight-ntwrk/midnight-node:old \
NEW_NODE_IMAGE=ghcr.io/midnight-ntwrk/midnight-node:new \
npm run image-upgrade:preview -- --from-snapshot https://example.com/snapshots/preview-latest.tar.zst
```

`governance-runtime-upgrade` submits the federated-authority flow against a
running fork. The candidate runtime comes either from a node image or from a
`--wasm` path, which must resolve under the repo-level `artifacts/` directory.

Node images ship the runtime they were built with under `/artifacts-<arch>/`, so
the simplest form takes it straight from the image being rolled out — no
pre-populated `artifacts/` needed. With `--wasm` omitted it defaults to
`$NEW_NODE_IMAGE`, else `$NODE_IMAGE` / `$MIDNIGHT_NODE_IMAGE`:

```bash
NEW_NODE_IMAGE=ghcr.io/midnight-ntwrk/midnight-node:new \
npm run governance-runtime-upgrade:preview -- \
  --council-uris //Dave //Eve //Ferdie \
  --technical-uris //Alice //Bob //Charlie \
  --executor-uri //Alice
```

`--wasm-from-image <image>` names the source image explicitly. The blob is
extracted with `docker create` + `docker cp` (nothing in the image is executed),
the `*.compact.compressed.wasm` variant is preferred — what production upgrades
submit — and it lands in `artifacts/from-image/<image>/`, re-extracted on every
run so a moved tag never leaves a stale runtime behind.

Use `--wasm` when the blob is not in an image: notably a **release asset**, which
is the srtool deterministic build rather than the Earthly build an image carries.
That is the one to validate before a real release.

```bash
npm run governance-runtime-upgrade:preview -- \
  --wasm upgrade/midnight_node_runtime.compact.wasm \
  --council-uris //Dave //Eve //Ferdie \
  --technical-uris //Alice //Bob //Charlie \
  --executor-uri //Alice
```

Taking the runtime from the image the network is already running gives a
candidate with the same `spec_version`, which the runtime rejects; the command
warns and points at `--allow-same-version` for local rehearsals.

`full-upgrade` runs the production-shaped rehearsal: first the image rollout,
then the governance runtime upgrade against the running fork.

```bash
NODE_IMAGE=ghcr.io/midnight-ntwrk/midnight-node:old \
NEW_NODE_IMAGE=ghcr.io/midnight-ntwrk/midnight-node:new \
npm run full-upgrade:preview -- \
  --from-snapshot https://example.com/snapshots/preview-latest.tar.zst \
  --council-uris //Dave //Eve //Ferdie \
  --technical-uris //Alice //Bob //Charlie \
  --executor-uri //Alice
```

Use `--allow-same-version` only for local rehearsals where the candidate wasm
does not bump `spec_version`. It deliberately bypasses the runtime-side version
check and should not be used for production-shaped validation.

### Consensus engine (AURA → BABE) transition

`pallet-consensus-engine`'s `schedule_flip` call is gated by the governance
motion filter, like runtime upgrades. The runtime upgrade that adds the pallet
activates it, and migration-aware nodes attach the BABE pre-runtime digest to
every AURA block they author.

`consensus-upgrade-schedule-flip` moves the engine from `Aura` to `ScheduledFlip`.
Run it only after the block that activated the pallet (the runtime-upgrade
block, first with both AURA and BABE pre-runtime digests) is finalized.

```bash
npm run consensus-upgrade-schedule-flip:local-env -- \
  --technical-uris //One //Two //Three \
  --council-uris //Four //Five //Six \
  --executor-uri //One
```

The command errors if the engine is not in the state expected for the call.

### Stopping networks

```bash
npm run stop:preview
npm run stop:preprod
npm run stop:mainnet
```

### Fork testing

See [fork-testing.md](../docs/fork-testing.md) for snapshot prerequisites and
archive format details.

### Attaching external services to a fork

Downstream consumers (e.g. [midnight-indexer](https://github.com/midnightntwrk/midnight-indexer))
can run their own services against a fork without any coupling to this repo's
layout. The contract has two parts:

1. **A named docker network.** The fork's compose project declares a stable
   default-network name (mainnet: `midnight-fork-mainnet`). External compose
   projects join it by declaring it `external: true`.
2. **A connection manifest.** Every successful `run` writes
   `artifacts/<network>.manifest.env` describing the fork:
   `MIDNIGHT_FORK_NETWORK` (docker network name), `MIDNIGHT_FORK_NETWORK_ID`,
   `MIDNIGHT_FORK_NODE_IMAGE` / `MIDNIGHT_FORK_NODE_TAG`,
   `MIDNIGHT_FORK_NODE_WS` (in-network primary validator RPC on node1),
   `MIDNIGHT_FORK_NODE_WS_HOST` (the same RPC published on localhost), plus
   per-validator `MIDNIGHT_FORK_<SERVICE>_WS[_HOST]`
   entries. The file reflects the most recent bring-up.

A minimal consumer overlay, run as its own compose project from the consumer's
repo:

```yaml
services:
  my-service:
    image: my-image
    environment:
      NODE_URL: ${MIDNIGHT_FORK_NODE_WS}
    networks: [default, fork]

networks:
  fork:
    name: ${MIDNIGHT_FORK_NETWORK}
    external: true
```

```bash
docker compose --env-file <midnight-node>/local-environment/artifacts/mainnet.manifest.env \
  -f my-overlay.yaml up -d
```

Only services that talk to the node need to join the fork network; a
consumer's private dependencies (databases, brokers) should stay on the
overlay's own default network. Host-side (non-docker) consumers can use
`MIDNIGHT_FORK_NODE_WS_HOST` directly and skip the network entirely.

Caveats:

- Tear down the consumer project before `npm run stop:<network>`; the fork
  cannot remove its network while foreign containers are attached.
- Don't combine an external indexer overlay with `-p withindexer` — the
  in-tree indexer profile uses a fixed container name (`midnight-indexer`)
  that will collide with a second copy of the stack.
- The manifest is regenerated on every `run`; consumers should re-source it
  after a fork restart rather than caching values.

### Local environment

In addition to the fork-based workflows above, you can launch a dynamic local
environment that connects multiple components together.

### Local env - step by step

> **Note:** The governance contracts are tracked as a git submodule at
> `midnight-reserve-contracts/`. If you cloned without `--recurse-submodules`,
> run:
>
> ```bash
> git submodule update --init midnight-reserve-contracts
> ```
>
> The submodule pin is the version used in CI; do not edit it on the local-env
> path.

> **Note:** Local development environments use a self-signed TLS certificate for
> PostgreSQL connections. Production deployments should set `ssl_root_cert` for
> full certificate validation (`PgSslMode::VerifyFull`).

When first run, all images are pulled from public repositories. This may take
some time.

The stack is built and started. A Cardano node begins block production from a
pre-configured genesis file (private testnet, no public connectivity).

Once Cardano is synced, Ogmios and DB-Sync connect and begin syncing.

The `contract-compiler` job compiles and deploys the Aiken governance contracts
to Cardano.

Once Postgres is populated, Midnight nodes begin block production after 2 main
chain epochs.

#### Startup phases

`docker compose up` brings the stack up in dependency order: the one-shot jobs
(`contract-compiler` → `init-night-registration` → `init-night-staking` → `mint-cnight-supply` →
`midnight-setup-configs` → `midnight-setup-genesis` → `midnight-setup` →
`init-mnight-faucet`, `sign-night-registrations` → `register-night-candidates`,
`reserve-release-register` → `reserve-release-promote`) each run to completion (`exit 0`) before
the next phase starts; `reserve-release-keeper` then keeps running.

| Phase | Container(s)                          | Does                                                                                                                        |
| ----: | ------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
|     0 | `cardano-node-1`, `postgres`          | base                                                                                                                        |
|     1 | `ogmios`, `kupo`, `db-sync`           | Cardano API + chain indexing                                                                                                |
|     2 | `contract-compiler`                   | compile + deploy the Aiken governance contracts                                                                             |
|   2.5 | `init-night-registration`             | deploy the NIGHT registration set (`night_registration`): register its stake credential, `Init` the set                    |
|   2.6 | `init-night-staking`                  | deploy NIGHT staking (`night_staking`): register its stake credential, which every lock transaction withdraws from        |
|     3 | `mint-cnight-supply`                  | mint the cNIGHT supply → Reserve / ICS / faucet pools, then send the c2m bridge transfer funding wallet `0x..01` (1B NIGHT) |
|     4 | `midnight-setup-configs`              | patch `res/local/*` with the deployed addresses, policy ids and UTxOs (bridge checkpoint + pre-approved faucet tx)          |
|     5 | `midnight-setup-genesis`              | build the genesis ledger state with `${TOOLKIT_IMAGE}` into `/shared/genesis`                                               |
|     6 | `midnight-setup`                      | build the chainspec from the patched configs + that genesis, then wait for the D-parameter                                  |
|     7 | `midnight-node-1` … `midnight-node-6` | nodes 1–5: validators; produce + finalize blocks. node 6: non-validator archive follower                                    |
|     8 | `init-mnight-faucet`                  | claim the bridged NIGHT + DUST-register wallet `0x..01`                                                                     |
|     8 | `sign-night-registrations`            | sign nodes 4 and 5's NIGHT registrations with their nodes' keys (`midnight-node night-registration-signatures`)           |
|     9 | `register-night-candidates`           | register node 4's and node 5's pools in the NIGHT registration set (one `Create` each)                                     |
|    10 | `demo-stake`                          | the rewards demo's stake: alice (900 ADA to node 5, with a lock), bob (500 ADA to node 4, no lock), a cNIGHT lock on node 4 |
|    10 | `bulk-locks`                          | the bulk stake's locks: 1,750 address and staking locks on nodes 4 and 5 (see "Bulk stake")                             |
|     7 | `reserve-release-register`            | register `reserve_logic_v2`'s stake credential and mint its one-shot `"main"`/`"staging"` init tokens                      |
|     8 | `reserve-release-promote`             | stage and promote `reserve_logic_v2` to the Reserve's logic, then `Init` the Reserve under the same governance, burning the `"main"` init token (one UTxO: forever NFT, NIGHT, state) |
|     9 | `reserve-release-keeper`              | release one interval to the ICS every minute from the Reserve's single UTxO; Midnight's bridge mirrors each                |

#### NIGHT staking

`init-night-staking` deploys midnight-reserve-contracts' `night_staking`, the script holding
delegation locks. `contract-compiler` builds it with the local `night_registration` hash and
cNIGHT policy; it needs no initialization, only its stake credential registered.
`midnight-setup-configs` writes its address to
`res/local/night_registrations_addresses.json` as `staking_validator_address`, from which a node
built with the `decentralization` feature observes locks.

`configurations/init-night-staking/staking.sh` runs the lock scripts against a running
local-env from the host. `--owner alice|bob` signs as a `demo-stake` delegator, whose stake key owns
the lock; without it the funded wallet owns. The funded wallet pays every fee and deposit.

```sh
cd src/networks/local-env/configurations/init-night-staking
./staking.sh list-locks.sh                                  # refs, owners, cNIGHT, unbonding state
./staking.sh --pool 4 --owner bob create-lock.sh /pool <reward hex> [cNIGHT STAR]
./staking.sh --owner bob unlock-address-lock.sh <tx#ix>     # a lock without cNIGHT: at once
./staking.sh --owner bob unbond-lock.sh <tx#ix>             # a cNIGHT lock: first unbond...
./staking.sh --owner bob unlock-cnight-lock.sh <tx#ix>      # ...then unlock after 4 epochs
```

A lock without cNIGHT only names where its owner's ADA delegation is paid, so the contract
unlocks it at once. A cNIGHT lock is unbonded first: it counts for no snapshot from then on.
It can be unlocked `unbonding_delay_ms` (four Cardano epochs, 20 minutes by default) after its
`unbond_at`; `unlock-cnight-lock.sh` waits for that unless `NO_WAIT` is set, then returns the
cNIGHT to the lock's return address.

#### Reserve release

The Reserve releases NIGHT to the ICS on the fixed timer of the Reserve release MIP, through
midnight-reserve-contracts' `reserve_logic_v2` (its `docs/transactions/reserve.typ`, diagrams 10,
12a, 13, 16 and 17). `contract-compiler` compiles it with its init-token seed (simple-tx output 17)
and the release anchor set to the deploy time; `config.local` sets one-minute intervals and the
mainnet Reserve of 6,000,000,000,873,988 STAR, which `mint-cnight-supply` seeds. After
`midnight-setup`, `reserve-release-register` and `reserve-release-promote` make `reserve_logic_v2`
the Reserve's logic, and `reserve-release-keeper` submits `Init` once and then one `Release` per
ended interval. Each `Release` reaches Midnight as a bridge Reserve transfer, which
`pallet-c2m-bridge` applies with `DistributeReserve` and, with the `decentralization` feature,
records with the Reserve state before and after it.

#### Rewards demo

With the `decentralization` feature, registered pools are selected by virtual stake from the
stake snapshot of each Cardano epoch, and their blocks draw block rewards (`pallet-rewards`),
which settle once the Reserve release covers them: each reward address's share is credited to its
unclaimed rewards in the ledger, out of `block_reward_pool`, and claimable with `ClaimRewards`.

`demo-stake` puts one payee of each kind behind the two registered pools, and the pools register
with a fixed cost of 10 NIGHT per Cardano epoch, below what a pool earns in a local-env epoch. A
few Cardano epochs after start-up, report the rewards with:

```sh
python3 src/networks/local-env/configurations/rewards/rewards-report.py
```

It prints the reward Reserve (outstanding, drawn, released and not yet settled), each recent
Cardano epoch's split per pool (operator, delegators, locks) and what each reward address has been
credited: the pools' operators, alice's lock address, the cNIGHT lock's address, and bob's share
once his escrow has an address to go to (it has none here, so it stays in escrow).

#### Bulk stake

A Cardano epoch here is `LOCAL_ENV_CARDANO_EPOCH_SLOTS` one-second slots, 300 by default: five
minutes, 50 Midnight blocks. Behind node-4's and node-5's pools sits about a page and three
quarters of each per-block bound of a stake snapshot, so its paged paths run over several
blocks:

| Variable | Default | What |
|---|---|---|
| `LOCAL_ENV_CARDANO_EPOCH_SLOTS` | 300 | Cardano epoch length, a multiple of 30 |
| `LOCAL_ENV_BULK_DELEGATORS` | 3500 | genesis ADA delegators: 1.75 Phase 2 pages of 2,000 rows |
| `LOCAL_ENV_BULK_KEYED_DELEGATORS` | 100 | how many of them have a stake key |
| `LOCAL_ENV_BULK_LOCKS` | 1750 | locks: 1.75 lock-pass pages of 1,000 |

- **Delegators** are in the Shelley genesis (`configurations/cardano/entrypoint.sh`,
  `add_bulk_delegators`), alternately to node-4's and node-5's pools, so they are in the stake
  distribution from Cardano epoch 0 with no transaction. The keyed ones' stake keys are in
  `runtime-values/bulk-delegators/<i>/`; the others are bare key hashes nobody holds, whose
  rewards stay in escrow.
- **Locks** are created by `bulk-locks` (`configurations/init-night-staking/bulk-locks.sh`) once
  the pools are registered: an address lock for each keyed delegator, a second one naming
  another address for every tenth (its share then goes to escrow), and staking locks of 1 to
  1,000 NIGHT for the rest, owned by eight keys in `runtime-values/bulk-locks/`, each with its
  own reward address. The first lock of each kind is balanced by the node; the rest are built
  offline at its measured cost and submitted as one chain, which takes some minutes.

The Midnight chain starts two Cardano epochs after the contracts are deployed, so about ten
minutes after Cardano does, and snapshot E reads stake as of the end of Cardano epoch E − 4: a
new delegation or lock counts some 20 minutes later. For the old pace, set
`LOCAL_ENV_CARDANO_EPOCH_SLOTS=60 LOCAL_ENV_BULK_DELEGATORS=0 LOCAL_ENV_BULK_LOCKS=0`, as CI's
Earthly targets and `moth-demo/start.sh` do.

#### NIGHT registration set

`init-night-registration` deploys midnight-reserve-contracts' `night_registration` and
`midnight-setup-configs` writes its address to `res/local/night_registrations_addresses.json`,
from which the node derives the Registration Token's policy. `register-night-candidates` then
registers the local pools with `configurations/init-night-registration/create-registration.sh`;
`deregister-registration.sh` next to it deactivates one (`Deactivate`). Both run in
`${CARDANO_IMAGE}`; their headers show the `docker run` invocation. `Init` reserves the
`crch` of nodes 1–3, the permissioned candidates on Cardano. The chain spec starts the
chain with all five nodes of `res/local/permissioned-candidates-config.json`, but
`contract-compiler` posts only the first `CARDANO_PERMISSIONED_CANDIDATES` (3) to Cardano, and
the local D-parameter is 3 permissioned and 2 registered seats. Nodes 4 and 5 hold those seats
as registered pools once their registrations are observed; until then the permissioned nodes fill them,
so the chain starts and finalizes without waiting for the registration.
`sign-night-registrations` signs each registration with the node's own keys, read from its
`seeds/` or `keystore/` (a missing BABE key falls back to AURA, a missing BEEFY key to the
cross-chain key), over the genesis hash of the running chain, so Midnight admits the pools
as active registrations. Without a signatures file, `create-registration.sh` posts
placeholders and Midnight records the registration as invalid.

#### Genesis is built at bring-up, not read from the repo

`midnight-setup-genesis` runs `generate-genesis` on `${TOOLKIT_IMAGE}` instead of using
the committed `res/genesis/genesis_*_local.mn`. Those blobs carry a version-bound
serialization tag (`midnight:ledger-state[v18]:…`) and are rebuilt from the checkout, so
an older `${MIDNIGHT_NODE_IMAGE}` rejects them outright:

```
ChainSpec GenesisState error: Failed to deserialize genesis state:
expected header tag 'midnight:ledger-state[v13]:', got 'midnight:ledger-state[v18]:'
```

Generating genesis with the toolkit that matches the node image removes that coupling, so
local-env boots on released images (verified on `1.0.0` and on the current build) as well
as on a local build. `midnight-setup` then points the node's `chainspec_genesis_state` /
`chainspec_genesis_block` at `/shared/genesis` via env override; on the current image this
produces exactly the same chain spec as before.

Two things to know when pinning an old image:

- Pin `TOOLKIT_IMAGE` to the **same release** as `MIDNIGHT_NODE_IMAGE` (`local-environment/.envrc`
  derives both from `MIDNIGHT_NODE_TAG`). A mismatched pair reintroduces the tag error.
- `res/local/*` tracks the checkout, so an old toolkit can reject a config over a field it
  still requires. `configurations/midnight-setup/genesis-compat/ledger-parameters-legacy-fields.json`
  fills those gaps (currently `cost_model.parallelism_factor`, required up to `node-1.0.x`);
  values in `res/local` always win and newer toolkits ignore the extras. Add a field there if
  an older toolkit rejects the config.

Genesis is generated once per chain: if `/shared/chain-spec.json` already exists, both the
genesis and chainspec steps skip, so in-place node/runtime upgrades keep the chain. Drop the
volume (`docker compose down -v`) for a fresh chain.

The same shadowing applies to the node's own config: `default_cfg()` reads
`res/cfg/default.toml` from disk at runtime, so a node older than the checkout can abort with
`missing field <key>` for a key the current default.toml has dropped.
`configurations/legacy-node-cfg.env` supplies those keys as environment variables (a config
source of their own), and is wired into every service that runs the node binary. It is a no-op
for images built from the checkout — the exported chain spec is byte-identical with and without it.
Across `node-0.22.1` … `node-2.1.0` only `node-1.0.2` needs any (`tblock_correction_offset`,
`tblock_correction_disable_after`); add a key there if an older image reports one missing.

`midnight-node-6` is a non-validator archive node (`--state-pruning=archive
--blocks-pruning=archive`, no keystore): it syncs from `midnight-node-1` and
keeps full state and block history queryable over RPC. It publishes host ports
30338 (p2p), 9945 (RPC), and 9620 (Prometheus), and persists its chain data in
the `midnight-node-6-data` volume. It is labeled `io.midnight.role: archive`
rather than `validator`, so `verify-finality` and the upgrade/consensus
commands skip it.

With `-p withindexer`, `midnight-indexer` (one process on SQLite, GraphQL on `:8088`)
starts alongside the Cardano services. It indexes from `midnight-node-6`, since it
needs an archive node. The image comes from `INDEXER_IMAGE`, which `.envrc` derives
from the `indexer/` submodule's tag.

#### Faucet

`-p withfaucet` (`npm run run:local-env-with-faucet`) adds the
[faucet](https://github.com/midnightntwrk/midnight-faucet-api), dispensing from the
`0x..01` wallet that `init-mnight-faucet` funds (see below). It starts the indexer stack
too, plus `proof-server` (`:6300`), `faucet-postgres` and `faucet` (`:5300` API + UI,
`:9696` metrics). Images come from `FAUCET_IMAGE` and `PROOF_SERVER_IMAGE` in
`.env.default`; override them like any other image.

- **UI:** <http://localhost:5300/?isTesting=true>. `isTesting` swaps in Cloudflare's
  always-pass Turnstile test key; the browser still needs internet access to load it.
- **Scripted drop:**

  ```bash
  curl -s localhost:5300/v1/drips -H 'X-API-Key: local-env' -H 'Content-Type: application/json' \
    -d '{"recipientAddress":"mn_addr_local1…","network":"midnight_local","token":"tNIGHT"}'
  ```

  The key defaults to `local-env`; set `FAUCET_THIRD_PARTY_API_KEY` to change it.

- **Older faucet images:** v1.2.1 and earlier never drip on a fresh chain; drips stay
  `PENDING` ([midnight-wallet#924](https://github.com/midnightntwrk/midnight-wallet/issues/924)).
  Don't override `FAUCET_IMAGE` with one of them.

#### cNIGHT bridge funding

The `local` network ships an **unfunded** genesis (no faucet wallets), so all NIGHT
enters through the real cNIGHT→mNIGHT bridge. Two one-shot services drive this:

- **`mint-cnight-supply`** seeds the Cardano side of the bridge (#1778). It runs after
  the governance contracts are deployed and _before_ `midnight-setup` captures the
  bridge observation checkpoint. In one `cardano-cli` tx it mints the full cNIGHT
  supply and splits it to mirror the Midnight genesis pools — Reserve (`C.R = M.R`),
  ICS (`C.L = M.U`), and the funded/faucet address (`C.U = M.L`) — so the cross-chain
  pool invariants hold from block 0. It then sends a c2m bridge transfer locking 1B
  NIGHT of the circulating cNIGHT to ICS for the dev wallet `0x..01`; because that
  transfer spends the seeding tx's outputs it lands strictly _after_ the checkpoint and
  is observed as a user transfer, and `midnight-setup` pre-approves its tx hash in the
  c2m-bridge genesis config (`approved_txs`), so claiming it needs no governance round.

- **`init-mnight-faucet`** runs once the chain is producing blocks. It claims that
  pre-approved transfer (`claim-rewards --claim-kind cardano-bridge` — feeless and
  self-signed, so the empty wallet needs no starting balance or DUST) and registers the
  wallet's DUST address (`register-dust-address`, self-funded from the claimed NIGHT's
  retroactive DUST), so `0x..01` can generate DUST and transact. It is plain toolkit CLI
  calls on `${TOOLKIT_IMAGE}` (no dedicated image), idempotent via a
  `runtime-values/mnight-faucet-ready` marker.

Starting the environment via Earthly:

```bash
earthly +start-local-env-latest
```

Or specify released node + toolkit images:

```bash
earthly +start-local-env \
  --NODE_IMAGE=ghcr.io/midnight-ntwrk/midnight-node:0.12.0 \
  --TOOLKIT_IMAGE=ghcr.io/midnight-ntwrk/midnight-node-toolkit:0.12.0
```

You can also use npm scripts (these read the image env vars from `.envrc`):

```bash
npm run run:local-env
npm run run:local-env-with-indexer
```

`init-mnight-faucet` runs on the standard toolkit image (no dedicated image), so
`local-environment/.envrc` derives `TOOLKIT_IMAGE` for your checkout the same way as
`MIDNIGHT_NODE_IMAGE`; `earthly +start-local-env-latest` builds both from source
automatically. Export `TOOLKIT_IMAGE` to pin your own.

Stopping the environment:

When stopping, volumes must also be wiped (persistent state is not supported
yet).

```bash
earthly +stop-local-env-latest
```

Or:

```bash
earthly +stop-local-env --NODE-IMAGE=ghcr.io/midnight-ntwrk/midnight-node:0.12.0
```
