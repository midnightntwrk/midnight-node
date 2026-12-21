# Moth TUI demo: Midnight block production and its rewards

What it shows, on local-env, in the moth TUI:

1. An operator registers a Cardano stake pool as a Midnight block producer, its rewards paid
   to the Midnight wallet of seed `00…01`.
2. The operator registers a second pool.
3. An ADA staker (dana) delegates to a registered pool; her share of its rewards is held in
   escrow until she makes an **address lock** naming her Midnight address.
4. A cNIGHT holder (carol) makes a **cNIGHT lock** for a pool.
5. Everyone sees their rewards and escrow, and claims.

Pure Cardano chores (funding wallets) are scripts; everything else happens in the TUI.

## Cast

| Persona | Moth wallet | Role | Funded with |
|---|---|---|---|
| operator | new phrase | registers the pools; its stake key becomes their registrations' owner | 100 ADA |
| rewards | seed `00…01` (no Cardano keys) | the Midnight wallet paid the pools' operator rewards | — |
| dana | new phrase | stakes ADA, then makes an address lock | 500 ADA |
| carol | new phrase | locks cNIGHT | 20 ADA, 1,000,000 cNIGHT |

The pools are local-env's own: **midnight-node-4** (`eb9a6a32…`) and **midnight-node-5**
(`aa23dc01…`). They are Cardano pools from the start, their nodes hold the session keys the
registrations name, and their signatures files are written when local-env starts. Nodes 1–3 are
the permissioned candidates; their cross-chain keys are reserved, so they cannot register. No
new pools are needed.

All scripts are in this directory (`local-environment/src/networks/local-env/moth-demo/`).

## Before recording

1. **Images and builds.**
   - The node image must be built with the `decentralization` feature. Its runtime must export
     `RewardsApi`; `start.sh` uses `midnight-node:latest` unless
     `MIDNIGHT_NODE_IMAGE` says otherwise.
   - Build moth. It pins Yarn 4.14.1 (`packageManager` in its `package.json`), so a system
     Yarn 1.x will not do; without corepack, run the pinned one through npx:
     ```
     cd ~/shielded/moth-wallet
     npx -y @yarnpkg/cli-dist@4.14.1 install --immutable
     npx -y @yarnpkg/cli-dist@4.14.1 build
     ```
     The scripts run `~/shielded/moth-wallet/packages/cli/bin/moth`; set `MOTH` to use another.
   - Nothing else may listen on port 9944 (e.g. a `metadata-node` container): node-5 needs it.
2. **Start local-env with no Midnight registrations** (about 6 minutes):
   ```
   ./start.sh
   ```
   It wipes local-env's containers and volumes and starts it with `LOCAL_ENV_MANUAL_REGISTRATION=1`,
   which keeps `register-night-candidates` and `demo-stake` from registering pools and staking.
   It returns once blocks are produced and the Reserve is releasing NIGHT.
3. **Create and fund the wallets** (about 1 minute; run again after every `start.sh`, since the
   chain is new):
   ```
   ./prepare.sh
   ```
   Wallets live in `~/.moth-demo/<persona>` (override with `DEMO_DIR`); the passphrase of all of
   them is `moth-demo` (`DEMO_PASSPHRASE`). It prints the rewards wallet's address,
   `mn_addr_local1h3ssm5ru…npjtr`: copy it, scene 1 pastes it.
4. **Have the pools' details at hand:**
   ```
   ./pool-keys.sh 4
   ./pool-keys.sh 5
   ```
   Each prints the pool id, its signatures file and its cold key (a local-env test key; a real
   cold key never belongs on screen).
5. Open four terminals, one per persona, and in each run `./tui.sh <persona>`: press Enter on the
   wallet, type `moth-demo`, Enter. In each, `r` opens **Staking & rewards**, `Esc` returns to the
   dashboard, and `r` on the Staking screen refreshes it.
6. Optional: `./status.sh` in a fifth terminal, now and between scenes. It shows which pools
   Midnight admits as registered and what the rewards pallet has credited.

By default the dashboard reads "synced 0/0" and shows no NIGHT balance: local-env runs no
indexer. `WITH_INDEXER=1 ./start.sh` adds `midnight-indexer` (one image, GraphQL on
`localhost:8088`, which moth's `local` network uses) for the dashboard to sync from. The Staking
screen reads the node and Cardano directly and needs no indexer; `./midnight-wallet.sh <persona>`
shows a wallet's NIGHT for the last scene either way.

## Scenes

Times are from a rehearsal; a Cardano epoch here is one minute.

### 1. Register node-4's pool, rewards to `00…01` (operator)

In the operator's TUI, `r`. A fresh account offers *Delegate ADA, Lock, Register pool,
Deregister pool*.

1. ↓↓ to **Register pool**, Enter.
2. **Pool**: paste node-4's pool id (`eb9a6a32ea722df3f2548e07b16345c3cb40cfa3ab013a508b017ab3`), Enter.
3. **Signatures file**: paste the path from `pool-keys.sh 4`, Enter.
4. **Fixed cost**: `10` (NIGHT per Cardano epoch), Enter.
5. **Reward address**: paste the rewards wallet's `mn_addr_local1h3ssm5ru…` address, Enter.
   (Blank would pay the operator's own Midnight address.)
6. The screen shows the registration: pool, cross-chain key, rewards to `bc610dd0…` (the
   address's bytes), fixed cost, owner, the delegation it carries, the anchor. It has written the
   unsigned transaction to `~/.moth-demo/operator/cardano/unsigned/create-eb9a6a32-….json`: worth a
   pause in the recording, since that file is what an operator signs on an offline machine (Esc
   here instead of the key).
7. **Cold key**: paste the key from `pool-keys.sh 4` (masked), Enter. *submitted* with the
   transaction hash. Any key returns to the overview.

### 2. Register node-5's pool (operator)

Same as scene 1 with node 5's pool id, signatures file and cold key, and the same rewards
address. The operator's overview now starts with *Move delegation*, so **Register pool** is ↓↓↓.

Worth saying: a registration must carry a delegation to its pool, made with the operator's stake
key, so registering node-5 moves the operator's 100 ADA from node-4 to node-5. The overview's
*ADA delegation* shows it.

`./status.sh` shows both pools *registered* for the epoch after next once the next epoch has
begun (about a minute).

### 3. Dana stakes ADA with node-5 (dana)

In dana's TUI, `r`: *Delegate ADA* is first, Enter. The pool list shows local-env's four Cardano
pools with their margin, Cardano fixed cost (ADA), Midnight fixed cost (NIGHT) and whether each
is registered on Cardano and admitted by Midnight; the two registered in scenes 1–2 show *yes*
in both (admission once the next Cardano epoch has begun), the others are dimmed. ↓ to
`aa23dc01…` (node-5), Enter, Enter to confirm. The stake key is registered (with a
small refundable deposit) and delegated in one transaction.

### 4. Carol locks cNIGHT for node-4 (carol)

In carol's TUI, `r`: ↓ to **Lock**, Enter. Pick `eb9a6a32…` (node-4), Enter. **cNIGHT to lock**:
`1000000`, Enter. **Reward address**: blank (carol's own), Enter. Enter to confirm. The lock appears
under *Delegation locks* as *staking*.

### 5. Rewards and escrow arrive (about 4–6 minutes; cut here)

- **rewards** (`r` to refresh): operator rewards about **4 minutes** after scene 1, growing every
  Cardano epoch (about 65 NIGHT an epoch in the rehearsal). Its overview offers only
  *Claim rewards*: it has no Cardano keys.
- **carol**: claimable about **5–6 minutes** after scene 4: the stake snapshot reads locks four
  Cardano epochs back.
- **dana**: the same delay, then **In escrow** grows each epoch with *Claimable 0*: her share has
  nowhere to go until a lock names her Midnight address. The screen says so under the escrow line.

### 6. Dana makes an address lock for node-5 (dana)

**Lock** (now second, after *Move delegation*), pick `aa23dc01…` (node-5), **cNIGHT to lock**:
blank (an address lock locks no cNIGHT), **reward address**: blank, Enter to confirm. About **6
minutes** later the escrow is released: *In escrow 0*, and *Claimable* holds it plus that
epoch's share (302 + 50 NIGHT in the rehearsal).

### 7. Claim (rewards, carol, dana)

In each TUI: **Claim rewards** is first, Enter; **NIGHT to claim**: blank for everything, Enter;
Enter to confirm. A claim pays no fee and needs no DUST. *Claimable* drops (to the next epoch's
credit, if one has come in since); then
```
./midnight-wallet.sh dana
```
shows the claimed NIGHT as an unshielded output (for `rewards`, next to the faucet's 950,000,000
NIGHT). It replays the chain with the node toolkit, so it takes up to a minute.

## If something goes wrong

- **A transaction fails with a spent input**: the Reserve keeper and the scripts share local-env's
  funded wallet; run the step again.
- **A lock for a pool fails with "no active registration"**: the pool list shows every Cardano
  pool; only node-4 and node-5 are registered.
- **Registering again after a deregistration**: a cross-chain key is used once. Deregistering
  node-4 or node-5 for good needs `./start.sh` to get them back.
- **Start over**: `./start.sh`, then `./prepare.sh`. The moth wallets stay; their chain state does
  not.

## Scripts

| Script | Does |
|---|---|
| `start.sh` | local-env from scratch with no Midnight registrations; waits until ready |
| `prepare.sh` | the four moth wallets, their config (network `local`, the contracts blueprint) and funding |
| `fund.sh <address> <ADA> [cNIGHT]` | sends from local-env's funded wallet (used by `prepare.sh`) |
| `pool-keys.sh <4\|5>` | a pool's id, signatures file and cold key |
| `tui.sh <persona>` | the moth TUI as that persona |
| `status.sh` | registered pools and the rewards pallet's credits |
| `midnight-wallet.sh <persona>` | a wallet's NIGHT outputs and claimable rewards, from the toolkit |
