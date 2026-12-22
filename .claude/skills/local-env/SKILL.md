---
name: local-env
description: Run and inspect midnight-node's local-environment (docker compose network of a Cardano devnet plus Midnight nodes) — starting it with a locally built node image, resetting it, funding Cardano wallets, running the NIGHT staking, registration, reserve-release and rewards demo, and checking results through Kupo, Ogmios, node RPC and the toolkit. Use when asked to start, restart, reset or test on local-env, check rewards, escrow, locks, snapshots or claims there, fund a local Cardano address, or point a wallet (moth) at it.
---

# local-environment

What the stack is, phase by phase, and how the staking, registration, Reserve release and
rewards demo work, is in `local-environment/README.md` (sections "NIGHT staking", "Reserve
release", "Rewards demo", "NIGHT registration set"). Read those first; this skill covers
operating it.

Paths below are relative to `local-environment/src/networks/local-env/` unless absolute.

## Start, stop, reset

The node and toolkit images come from env vars. To run a locally built image, export both
(the node image contains the toolkit at `/midnight-node-toolkit`):

```bash
cd <repo>/local-environment
source ../.envrc >/dev/null 2>&1; source .envrc >/dev/null 2>&1
export MIDNIGHT_NODE_IMAGE=<tag> TOOLKIT_IMAGE=<tag>
npm run stop:local-env
# full reset: containers and volumes of the compose project
docker ps -a --filter label=com.docker.compose.project=local-env -q | xargs -r docker rm -f
docker volume ls -q | grep '^local-env' | xargs -r docker volume rm
nohup npm run run:local-env > <log> 2>&1 &
```

- Before testing a rebuilt image, check it is the build you think:
  `docker run --rm --entrypoint sha256sum <tag> /midnight-node` against
  `sha256sum target/release/midnight-node`.
- `runtime-values/` holds per-run state (keys, markers, `plutus-local.json`). Markers such as
  `demo-stake-created` make a step skip on restart; a full reset is the way to rerun it.
- `run:local-env-with-indexer` adds the Midnight indexer (port 8088); the default stack has
  none, so indexer-based tools report nothing on Midnight's side.
- A container elsewhere publishing 9944 (e.g. a `metadata-node`) keeps `midnight-node-5` from
  starting. Ask the user to stop it.

## Ports and endpoints

| What | Host | From another container (`--network local-env_default`) |
|---|---|---|
| Midnight node RPC (HTTP and WS) | `9933`–`9936` nodes 1–4, `9944` node 5, `9945` node 6 | `midnight-node-N:<same port>` |
| Archive node (full state) | `9945` | `ws://midnight-node-6:9945` |
| Ogmios v7 | `1337` | `ogmios:1337` |
| Kupo (`--match=*`, from origin) | `1442` | `kupo:1442` |
| Cardano node | socket in volume `local-env_cardano-node-1-data` at `/data/node.socket`; TCP `30000` via socat | |

Cardano devnet: `--testnet-magic 42`, one-second slots, `LOCAL_ENV_CARDANO_EPOCH_SLOTS`-slot
epochs (300 by default, five minutes; CI and the moth demo use 60), k = 5, every slot a block.
Ogmios `queryNetwork/genesisConfiguration` confirms it. By default the genesis holds 3,500 ADA
delegators and `bulk-locks` creates 1,750 locks (README, "Bulk stake").

## Doing things on Cardano

What containers create in `runtime-values/` (the delegators' keys, for one) is owned by root:
change it from a container, e.g.
`docker run --rm -v "$PWD/runtime-values:/rv" --entrypoint /bin/bash ghcr.io/intersectmbo/cardano-node:11.2.0 -c '...'`.

Run `cardano-cli` in the Cardano image with the node socket and keys mounted:

```bash
docker run --rm --entrypoint /bin/bash -e CARDANO_NODE_SOCKET_PATH=/data/node.socket \
  -v local-env_cardano-node-1-data:/data -v "$PWD/configurations/cardano/keys:/keys:ro" \
  ghcr.io/intersectmbo/cardano-node:11.2.0 -c '<cardano-cli latest … --testnet-magic 42>'
```

- `configurations/cardano/keys/funded_address.{addr,skey}` is the funded wallet: plenty of ADA
  and the faucet's cNIGHT (unit `d2dbff622e509dda256fedbd31ef6e9fd98ed49ad91d5c0e07f68af1`
  + `4e49474854`). Take a cNIGHT input from Kupo
  (`curl -s localhost:1442/matches/<addr>?unspent`) and send the rest back to it.
- `reserve-release-keeper` spends from that wallet every minute, so a build can pick a UTxO
  that is gone by submission. Retry; the scripts here do.
- The lock, unbond and unlock scripts run from the host via
  `configurations/init-night-staking/staking.sh` (README, "NIGHT staking").
- A delegator's keys are in `runtime-values/delegators/<name>/` and are new on every run, so
  anything keyed by its stake key hash changes too:
  `cardano-cli latest stake-address key-hash --stake-verification-key-file …/stake.vkey`.

## The rewards demo's actors

Fixed by the repo (node keys and seeds are checked in), except the delegators' stake keys:

| Actor | Pool / role | Midnight reward address (seed) |
|---|---|---|
| node-4 | pool `eb9a6a32ea722df3f2548e07b16345c3cb40cfa3ab013a508b017ab3`, margin 1/4 | operator `00000000eb9a6a32…`, no known key |
| node-5 | pool `aa23dc01768ddef9238eddf7e63e3389118df762b0308187844d9743`, margin 1/100 | operator `cedf5ee0…` (seed `0x…05`) |
| alice | 900 ADA to node-5, lock naming node-5 | `cf18e9ae…` (seed `0x…a1`) |
| bob | 500 ADA to node-4, no lock: paid into escrow | none until he locks; `cb8dd411…` is seed `0x…b0`'s |
| cNIGHT lock | 1,000,000 cNIGHT on node-4 | `48f5b6e9…` (seed `0x…c0`) |

A seed `0x…a1` is 31 zero bytes then `a1`: `$(printf '%062d%s' 0 a1)`. The full reward
addresses are in `configurations/rewards/rewards-report.py` (`NAMES`) and `demo-stake.sh`.
Node-1 to node-3 are permissioned and draw no rewards.

## Timing

In Cardano epochs, so multiply by the epoch length (five minutes by default, one with 60 slots):

- The Midnight chain starts two epochs after the contracts deploy.
- First settlement into the ledger: about four epochs after the chain starts.
- The stake snapshot for Cardano epoch E reads stake as of the end of E−4, so a new
  delegation or lock counts four to five epochs later.
- Bob's escrow drains to a lock's reward address about six epochs after the lock is created.
- A cNIGHT lock unlocks four epochs after its unbond; a lock without cNIGHT at once.

## Mainnet-sized stake snapshots

`configurations/snapshot-load/snapshot-load.sh` (run on the host) adds synthetic delegators to
db-sync's `epoch_stake`: by default mainnet's 1,290,949, to the newest epoch only, which
snapshot `epoch + 2` then loads in about 646 blocks while later snapshots queue behind it.
`--rows N` scales it, `--watch` repeats it every epoch, `--remove` undoes it. Rows added to an
epoch whose snapshot already counted its delegators stall that snapshot.

## Checking results

- Rewards: `python3 configurations/rewards/rewards-report.py [--url http://127.0.0.1:9933]`
  (Reserve, per-epoch split per pool, credited per address).
- Runtime APIs over `state_call` (SCALE): `RewardsApi_*`, `ReserveReleaseApi_*`,
  `SnapshotApi_escrow_balance` with `0x00` + the 28-byte stake key hash (tag 0 is a key
  credential).
- What the ledger did: `docker logs midnight-node-1 | grep 'Processing SystemTx'` shows each
  `DistributeReserve`, `DistributeNight(Reward, …)` and `PayBlockRewardsToTreasury`.
- Claimable rewards and claims, with the toolkit against the archive node:

```bash
T="docker run --rm --network local-env_default --entrypoint /midnight-node-toolkit <tag>"
$T show-wallet -q --src-url ws://midnight-node-6:9945 --seed <seed>   # claimable_block_rewards
$T generate-txs --src-url ws://midnight-node-6:9945 --dest-url ws://midnight-node-6:9945 \
  claim-rewards --funding-seed <seed> --amount <claimable> --claim-kind reward
```

  The toolkit replays the chain from genesis and panics with `StateRootMismatch` if its replay
  of a block differs from the node's; that is a node or toolkit bug to report, not a flaky run.

## Wallets

moth (`~/shielded/moth-wallet`) supports `--network local`: Cardano through Kupo and Ogmios
on the ports above, with `cardano-blueprint` set to `runtime-values/plutus-local.json`, which
changes on every run. Use a throwaway `MOTH_HOME` for tests so the user's `~/.moth` stays
untouched.

Ogmios here is v7. Lucid's Kupmios provider (lucid-evolution 0.4.x) parses the v6 schema:
it rejects v7's protocol parameters and reward-account summaries, so read those through
Ogmios directly.
