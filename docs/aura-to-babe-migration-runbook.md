# Runbook: AURA → BABE Consensus Migration

Live migration of a running Midnight network from AURA to BABE block
production. GRANDPA finality is unaffected. The same runtime upgrade disables
BEEFY until governance re-enables it with `set_new_genesis` (see
`runtime/src/migrations.rs`, module `beefy_genesis`).

**Roles.** _Network operator_ — coordinates the phases, drives governance
motions and runtime upgrades. _Validator operators_ — upgrade binaries,
manage keys.

All code paths, storage items, log lines, and tooling referenced below live
in the [midnight-node repository](https://github.com/midnightntwrk/midnight-node).

## Migration at a glance

```
      binary rollout          governance                 governance                    automatic
 Aura ──────────────► Aura ──────────────► Aura ──────────────────► ScheduledFlip ──────────────► Babe
   (all nodes v3)        v3 runtime upgrade   consensusEngine.scheduleFlip()      (last slot of an epoch)
                        (pallet activates)
```

| Phase | Action                                                                                      | Gate to proceed                                              |
| ----- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| 0     | Prerequisites: babe keys generated and permissioned candidates list updated                 | Updated permissioned-candidates list active                  |
| 1     | Binary rollout: source-network checks, 100 % binary rollout, monitoring                     | Exit checklist all green                                     |
| 2     | Verify permissioned candidates with babe keys observed (1.1), then v3 runtime upgrade (1.2) | Upgrade block **finalized**; registered BABE keys active     |
| 3     | Governance: `consensusEngine.scheduleFlip()` — **point of no return**                       | —                                                            |
| 4     | Flip commits automatically at an epoch boundary                                             | Post-flip verification                                       |

---

## Phase 0 — Prerequisites

Complete well ahead of any governance action. Nothing here changes which
engine produces blocks.

### 0.1 Generate, load, and submit BABE keys — every validator

Generate and submit the keys (steps 1 and 3) before the migration-aware
release: the list needs 2 Cardano epochs to become active (0.3). Loading
(step 2) depends on the binary — see the table under step 2.

1. **Generate a fresh, unique sr25519 key pair.** Never reuse any existing
   key, including the validator's AURA key.
2. **Load it into the keystore** (key type `babe`), one of:

- `BABE_SEED_FILE` (config key `babe_seed_file`) pointing at the secret —
  the node inserts it at startup and logs `BABE pubkey: <ss58>`;
- `midnight-node key insert --chain <chainspec> --keystore-path <path>
--scheme sr25519 --key-type babe --suri '<secret>'`.

Either way, the next validator startup logs every BABE key the keystore
actually holds (see Verify below) — a single check that covers both insertion
paths.

| Binary | `BABE_SEED_FILE` | `key insert` | Verify below |
| --- | --- | --- | --- |
| Pre-migration (2.1.x; checked on 2.1.101) | Ignored, no error: nothing is loaded | Writes the key to the keystore | Not available |
| Migration-aware (v3) | Loaded at startup | Writes the key to the keystore | Available |

So with `BABE_SEED_FILE` the key is loaded only when the validator first
starts on the migration-aware binary (1.2): mount the seed in the same
change that rolls out that binary, or earlier (it does nothing on 2.1.x). Either
way, the Verify checks below can pass only on the migration-aware binary;
run them at 1.2.

Do **not** use the `author_insertKey` RPC — unsafe-classified; a
production validator must never expose unsafe RPC methods.

3. **Submit the BABE public key** to the network operator.
   When submitting BABE public key, attach also cross-chain public key,
   so the network operator will be able to attach the BABE key to
   a proper item in permissioned-candidates list.

**Verify (per validator):**

- [ ] On every validator startup (target `session-key-check`):
      ``BABE key(s) (key type `babe`) in keystore: 0x…`` lists the BABE keys
      the keystore actually holds; compare it with the key submitted to the
      network operator. The same line is logged for `aura`, `gran` and `beef`.
- [ ] No ``ERROR … No <TYPE> key (key type `<id>`) in keystore`` line. The
      node logs one per session key type it holds no key of, and keeps
      running. ``No BABE key (key type `babe`)`` means the step above didn't
      take; the line names the seed-file variable and the `key insert`
      command that load the key.
- [ ] Do **not** trust `author_hasKey` / `author_hasSessionKeys` — they
      answer through an AURA fallback.

### 0.2 Update permissioned-candidates list

The network operator prepares the updated `permissioned-candidates-list`
and drives governance motion submit it to Cardano. Two Cardano epoch
boundaries after update operation have to be observed before the list
becomes active.

**Gate — before running `change-federated-ops`:** check the list it will
submit with
[`scripts/verify-permissioned-candidates.sh`](../scripts/verify-permissioned-candidates.sh).
Stop and fix the list on any `ERROR`. It reads the same `PERMISSIONED_CANDIDATES`
file the CLI uses, so check the exact file you will submit.

```bash
scripts/verify-permissioned-candidates.sh new.env --current current.env
```

### 0.3 Gate: permissioned-candidates with BABE keys observed by the Midnight nodes

After the two Cardano epoch boundaries, compare the submitted list with what
the Midnight nodes observed (any RPC node; a 2.1 node works). Do not continue
to Phase 1 until every `ERROR` is fixed or explained.

```bash
scripts/verify-permissioned-candidates.sh new.env --rpc http://<rpc-node>:9944
```

To see the result early, run it right after `change-federated-ops` confirms in Cardano epoch N with
`--epoch <N+2>`: the node already returns the list it will use from that epoch. A later list update
before epoch N ends replaces it, so run the check above again once N+2 starts.

## Phase 1 — Binary rollout

### 1.1 Verify the network you are upgrading from

- [ ] `sessionCommitteeManagement` on-chain storage version is **1** (the
      committee v1→v2 migration is combined in with the migration on this branch -
      it must never ship before).
- [ ] `state_getRuntimeVersion` reports `spec_version` at least **2.1.0**
      (`2_001_000`)
- [ ] The running runtime has **no** `consensusEngine` pallet (metadata lists
      no such pallet; `consensusEngine.engineState()` does not exist). The v3
      upgrade is the pallet's first deployment; a runtime that already carried
      a version of it would reject the dual-digest blocks the upgraded binary
      authors. **Stop and reassess if the pallet is present.**

### 1.2 Roll out the migration-aware binary — every node

1. Upgrade **all** nodes: validators, full, RPC, archive, boot nodes.
2. Confirm each node starts and syncs.
3. On every validator, run the 0.1 Verify checks: a key loaded with
   `BABE_SEED_FILE` reaches the keystore only now.

**Verify:**

- [ ] 100 % of nodes on the migration-aware version. This is a hard gate for
      Phase 1: from the runtime-upgrade a non-upgraded full node cannot
      participate in the network.
- [ ] Blocks authored by upgraded validators carry two pre-runtime digests
      (AURA, then BABE `SecondaryPlain`) — already on the 2.1.0 runtime.
      Cadence unchanged.

### 1.3 Monitor readiness (Grafana)

Two things must be observable across the network throughout the migration:

- [ ] **BABE key readiness** — how many nodes report `1` on
      `midnight_babe_key_registered` (`1` = the keystore holds a BABE key
      registered for a permissioned candidate on Cardano). Every validator
      must report `1` before the Phase 2.1 gate.
- [ ] **Node versions** — the versions of the nodes in the network. 100 %
      must be on the migration-aware version (v3) before Phase 1 (gate 1.4).
- [ ] Additionally, watch the per-session committee-membership log (target
      `committee-membership`, `IS` / `IS NOT in the committee`) for
      unexpected dropouts after key rotations.

### Phase 1 gate:

- [ ] 1.3 source-network checks green.
- [ ] 100 % of all nodes on the migration-aware binary; every validator's
      blocks carry the dual pre-runtime digests.
- [ ] Every validator: a BABE key generated and loaded.
- [ ] Candidate list audited: no session key shared between any two
      candidates, past candidates included.
- [ ] Governance bodies briefed; motion signers available; full sequence
      rehearsed on a lower environment (see
      [Rehearsal](#rehearsal-in-lower-environments)).

---

## Phase 2 — Runtime upgrade to v3 (consensus-engine pallet, babe-pallet, session-keys)

### 2.1 The runtime upgrade

**Pre-flight (mandatory).** Run the upgrade under `try-runtime` against a
snapshot of the target network. Assert
`sessionCommitteeManagement.currentCommittee` and `.queuedCommittee` survive
non-empty and in the new key shape, and that `babe.genesisSlot` holds the
activation sentinel (`18446744073709551615`).

**Action.** Deploy the v3 runtime (adds babe pallet, consensus-engine pallet,
the `babe` session key; runs migrations) through the standard governance
runtime-upgrade flow.

The first block executed by the new runtime is the **activation block**.
From it on, runtime rejects any block from a non-upgraded author.

**Verify:**

- [ ] Runtime log on the upgrade block: `translating committee & session
 keys and initializing QueuedCommittee` and `Consensus-engine pallet
 activated: pre-seeded pallet-babe GenesisSlot…` (target
      `consensus-engine`).
- [ ] `consensusEngine.engineState()` is present and returns `Aura`;
      `babe.genesisSlot()` is `18446744073709551615`; cadence unchanged.
- [ ] Every validator has authored at least one **finalized** block since
      the upgrade; no spike in rejected blocks.
- [ ] After the next committee rotation (session boundary, 300 blocks on mainnet):
      `babe.authorities()` is non-empty and BABE `NextEpochData` consensus
      digests appear at session boundaries. It still holds the copied AURA
      keys; the registered BABE keys reach it two or three rotations after
      the upgrade.

### 2.2 Check a BABE set against the committee

Every committee rotation rebuilds both BABE sets from the session keys of
the committee pallet: `babe.authorities()` from
`sessionCommitteeManagement.currentCommittee`, `babe.nextAuthorities()` from
`sessionCommitteeManagement.queuedCommittee` (the incoming committee;
`nextCommittee` is the one after it and is not in any BABE set yet). One
`[babeKey, 1]` entry per seat, in committee order: a candidate with two
seats appears twice, and the weight is always `1`.

1. Read `queuedCommittee()` (`currentCommittee()` for `babe.authorities()`):
   `{ epoch, committee }`, each seat `Permissioned { id, keys: { aura,
   grandpa, babe, beefy } }`; `id` is the candidate's sidechain public key.
2. `babe.nextAuthorities()` has as many entries as `committee`, and entry
   `i` is `[committee[i].keys.babe, 1]`. Otherwise the last rotation did
   not hand this committee over (`aborting committee hand-off` in the log).
3. No seat has `keys.babe` equal to its `keys.aura`: that is the
   placeholder the upgrade copied, not a registered key.
4. Each `keys.babe` is the registered key: take `mainchain.epoch` from
   `sidechain_getStatus`, call
   `systemParameters_getAriadneParameters(<epoch>)`, and find the
   `permissionedCandidates` entry whose `sidechainPublicKey` is `id`. It
   must have `isValid: true` and the same `keys.babe`. A list change
   observed after this committee was selected shows here first and reaches
   the BABE set with a later committee.
5. Every member's validator reports `midnight_babe_key_registered == 1`.

### Phase 2 gate:

- [ ] The activation block (the block that executed the runtime upgrade)
      is **finalized** by GRANDPA. The runtime cannot check this itself.
      Network operator has to verify it.
- [ ] `babe.authorities()` passes [2.2](#22-check-a-babe-set-against-the-committee)
      against `currentCommittee` (two or three committee rotations since
      the upgrade). Copied AURA keys after the third rotation, or a missing
      member, mean the committee did not rotate onto the registered keys —
      do not schedule the flip.
- [ ] Immediately before the Phase 3 motion: `babe.nextAuthorities()`
      passes [2.2](#22-check-a-babe-set-against-the-committee). The flip
      seeds BABE epoch 0 from this set, not from `babe.authorities()`. The
      set changes at every committee rotation, so Phase 3 checks it again.

---

## Phase 3 — Schedule the flip (`Aura` → `ScheduledFlip`)

**This is the point of no return** — the action that triggers the flip
itself. No further governance call follows: block production continues on
AURA until the runtime commits the flip at the next last-slot-of-an-epoch
it reaches with `babe.nextAuthorities()` non-empty and no committee
rotation due in that block.

**Action.** Drive a federated-authority motion for
`consensusEngine.scheduleFlip()`:

1. Council: propose, vote (2/3), close.
2. Technical Committee: same, for the identical call.
3. Anyone: `federatedAuthority.motionClose(motion_hash,
  proposal_weight_bound)` (a too-low bound fails with
   `MotionWeightBoundTooLow`).

**Verify:**

- [ ] `MotionDispatched.motion_result` is success **and**
      `consensusEngine.engineState()` returns `ScheduledFlip` (the pallet
      emits no events — always re-read the state).
- [ ] Right after `MotionDispatched`: `babe.nextAuthorities()` passes
      [2.2](#22-check-a-babe-set-against-the-committee).
- [ ] After every epoch boundary that passes without the flip, repeat
      [2.2](#22-check-a-babe-set-against-the-committee). A missed last slot
      postpones the flip without a log line; an empty set or a due rotation
      logs `Scheduled flip at last slot … postponed` (target
      `consensus-engine`).
- [ ] A failed check does not stop the flip: it commits with whatever
      `babe.nextAuthorities()` holds. That set signs BABE epoch 0 only; the
      rotation in the first BABE block announces epoch 1 from the committee
      it queues, and every later rotation rebuilds the set from committee
      keys. During epoch 0:
  - copied AURA keys: validators still author, BABE signs with the AURA
    key when the keystore holds no matching BABE key (WARN from
    `aura-to-babe-migration-keystore`);
  - keys no node holds: their secondary slots stay empty unless another
    authority wins the slot as primary. Fewer blocks; GRANDPA votes with
    its own keys and keeps finalizing;
  - no key held by any node: no blocks, so no rotation and no governance.
    BABE carries the epoch-0 set into the skipped epochs, so production
    resumes only when validators load keys of that set (0.1). If those
    keys do not exist, recovery is off-chain and outside this runbook.

  A registered key nobody holds returns with every committee that selects
  its candidate, until the operator loads it or a corrected list is
  observed (0.2). A runtime upgrade does not help: nodes check blocks
  against the sets already announced in `NextEpochData` digests, so the
  running epoch and the announced next one cannot be changed on-chain, and
  the motion itself needs blocks.

---

## Phase 4 — The flip (automatic, `ScheduledFlip` → `Babe`)

No action — watch. At the last slot of the epoch the runtime commits the
flip; if no block lands in that exact slot, `babe.nextAuthorities()` is
empty, or a committee rotation is due in that block, it fires at a later
epoch's last slot. The flip block is the last AURA block; its child is the first
BABE block. No restarts anywhere.

**Watch for**, in order:

```
Consensus engine flip at the last slot (<slot>) of the epoch; BABE genesis slot <slot+1>, entering Babe state.
                                                             (runtime, target consensus-engine)
seeded BABE epoch tree at flip block #N (<hash>): epochs <X> and <Y>
                                                             (target babe-authoring)
handing block authoring over from AURA to BABE at <hash>      (validators only)
```

**Verify:**

- [ ] `consensusEngine.engineState()` returns `Babe`.
- [ ] New blocks do not carry a AURA pre-digest.
- [ ] Cadence holds ~6 s; GRANDPA finality advances across the boundary.
- [ ] All validators author over the next epoch.
- [ ] Sidechain and BABE epoch boundaries coincide.
- [ ] Downstream consumers (indexer, RPC clients, explorers) ingest
      post-flip blocks.

**Post-flip notes:** a validator authors with the engine the best block's
state selects, checked every slot, so a node restarted after the flip
authors with BABE straight away, and authoring returns to AURA (`handing
block authoring back from BABE to AURA`) if the best chain moves to a branch
that has not flipped. Nodes interpret BABE pre-runtime
digests only in blocks whose `pallet-version` digest does not report a
runtime older than `3.0.0` (the one that introduced `consensusEngine`); any
block executed by an older runtime is treated as a plain AURA block whatever
its header carries, so pre-upgrade history syncs the same way it always did,
including over warp sync. BABE RPC is not wired (no
`babe_epochAuthorship`) — query storage instead; no BABE import-queue
metrics; BABE equivocation reporting is disabled.

---

## Troubleshooting

| Symptom                                                                                                                                                    | Cause                                                                                                                                                     | Action                                                                                                                                                                                                                                                                                                                     |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Motion closes but `MotionDispatched.motion_result` carries `InvalidEngineState`; `engineState` unchanged                                                   | Call dispatched from the wrong state (e.g. `scheduleFlip` twice)                                                                                          | Check `engineState` before opening motions; the rehearsal tooling refuses wrong-state motions for this reason                                                                                                                                                                                                              |
| After the runtime upgrade: a validator authors nothing; its own log shows `…BABE pre-runtime digest required in state 'Aura'` | That validator runs a pre-migration binary (or otherwise doesn't emit the digest)                                                                         | Upgrade the binary. The chain loses that validator's slots until fixed; other validators are unaffected                                                                                                                                                                                                                    |
| After the runtime upgrade: a full / RPC / archive node stalls at the block before the activation block; log shows `Verification failed … Error checking block inherents … check_extrinsics(): Unable to decode extrinsic` | The node runs a pre-migration binary, which cannot call the v3 runtime's block-verification API | Upgrade the binary; the node resumes syncing from where it stalled |
| `failed to seed BABE epoch tree at …: …; not authoring in this slot` or `… on the import path: …; BABE import may stall` (ERROR, target `babe-authoring`) | Seeding the BABE epoch tree at the flip block failed on that node | A validator retries every slot and authors once it succeeds; investigate the node if the error persists |
| A validator stops authoring after the flip; earlier `WARN … none match the requested public … falling back to AURA` from `aura-to-babe-migration-keystore` | On-chain BABE key matches neither the keystore's BABE key nor its AURA key (e.g. registered one key, loaded a different one)                              | Load the registered key into the keystore, or fix the registration and wait for a rotation. `midnight_babe_key_registered` catches this **before** the flip — keep it green                                                                                                                                                |
| `midnight_babe_key_registered == 0` on a validator at the Phase 1 gate                                                                                     | Keystore key missing or not registered on Cardano, registration not yet observed, or key mismatch                                                         | Complete 0.1 for that validator, or wait out the observation lag; re-check before 2.1                                                                                                                                                                                                                                      |
| Committee stops rotating; every session logs `Could not set_keys for … DuplicatedKey`, then `aborting committee hand-off … keeping previous validator set` | The permissioned-candidates list published on Cardano contains a session key already owned by another — possibly former — candidate                       | Chain stays live on the previous committee, but no list change applies until fixed (key rotations included). Publish a corrected list (0.2); rotation resumes once it is observed (two Cardano epochs). Prevention: the 0.3 gate before every list change                                                                  |
| `author_hasKey`/`author_hasSessionKeys` report a BABE key that isn't there                                                                                 | These RPCs answer through the migration keystore's AURA fallback                                                                                          | Use the metric, the ``BABE key(s) (key type `babe`) in keystore: …`` validator startup log (target `session-key-check`), or the `62616265…` keystore file instead                                                                                                                                                                                                                                   |
| Node panics importing a block with an unexpected digest combination (e.g. `AURA pre-runtime digest present in state 'Babe'`)                               | An author emitted digests inconsistent with the on-chain state — misconfigured or malicious author                                                        | The block is invalid and rejected network-wide; identify the author and follow up                                                                                                                                                                                                                                          |
| `Scheduled flip at last slot … postponed` (WARN, target `consensus-engine`), epoch after epoch | `babe.nextAuthorities()` is empty, or a committee rotation is due in every last-slot block | An empty set fills at the next committee rotation after the upgrade; a due rotation clears once the rotation lands. If it persists, check in the session logs when committee rotations land |
| Need to abort the migration                                                                                                                                | —                                                                                                                                                         | Before `scheduleFlip` nothing is committed: the network runs AURA with dual digests indefinitely. The consequential action is `scheduleFlip`; once in `ScheduledFlip` the flip commits automatically at an epoch boundary. Reverting any state requires an emergency runtime upgrade via governance                        |

---

## Rehearsal in lower environments

`local-environment/` in the midnight-node repository drives the full flow
against a local or forked network:

```bash
# Aura -> ScheduledFlip (only after the runtime-upgrade block is finalized)
npm run consensus-upgrade-schedule-flip:local-env -- \
 --technical-uris //One //Two //Three \
 --council-uris //Four //Five //Six \
 --executor-uri //One
```

The command refuses wrong-state motions and verifies the transition
afterwards. Combine with `image-upgrade` / `governance-runtime-upgrade` /
`full-upgrade` to rehearse the complete sequence (binary rollout → runtime
upgrade → schedule → flip) against forked network state. The
local environment's validators are deliberately configured as a key-setup
test matrix (fully configured, missing keystore key, unregistered key, …) —
use it to observe every failure mode above before the real run. See
[local-environment/README.md](https://github.com/midnightntwrk/midnight-node/blob/main/local-environment/README.md)
and [fork-testing.md](https://github.com/midnightntwrk/midnight-node/blob/main/docs/fork-testing.md).

---

## Quick reference

| What                       | Where                                                                                                                                                                                                                                                                       |
| -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Rollout staging            | binary rollout (dual digests appear) → **all registrations observed** (1.1 green) → v3 runtime upgrade → **activation block finalized** → ≥ 1 rotation → schedule → flip                                                                                                    |
| Engine state               | `consensusEngine.engineState()` → `Aura` / `ScheduledFlip` / `Babe` (storage query; no runtime API or RPC exposes all three states)                                                                                                                                         |
| Governance call            | `consensusEngine.scheduleFlip()` (root, via `federatedAuthority.motionApprove` × 2 bodies + `motionClose`)                                                                                                                                                                  |
| BABE authorities           | `babe.authorities()`                                                                                                                                                                                                                                                        |
| Activation sentinel        | `babe.genesisSlot()` == `u64::MAX` between the runtime upgrade and the flip                                                                                                                                                                                                 |
| Validator readiness metric | `midnight_babe_key_registered` (validators with Prometheus; 1 = keystore key registered on Cardano)                                                                                                                                                                         |
| BABE key type              | `babe` (keystore file prefix `62616265`), sr25519; loaded via `BABE_SEED_FILE` or `midnight-node key insert` (never `author_insertKey`)                                                                                                                                     |
| Cardano registration       | permissioned-candidates list `babe_pub_key` (all candidates are permissioned)                                                                                                                                                                                               |
| Flip timing                | Last slot of an epoch while in `ScheduledFlip`, `babe.nextAuthorities()` non-empty and no committee rotation due; BABE genesis = first slot of next epoch                                                                                                                                                  |
| Log targets                | `consensus-engine` (activation, flip, postponement), `babe-authoring` (flip, epoch-tree seed, handover), `babe-predigest` (digest attachment), `aura-to-babe-migration-keystore` (key fallbacks), `babe-key-readiness` (periodic probe), `session-key-check` (validator startup: public keys per session key type, ERROR per missing type), `committee-membership` (session membership) |
