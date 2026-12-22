#!/usr/bin/env bash

# This file is part of midnight-node.
# Copyright (C) Midnight Foundation
# SPDX-License-Identifier: Apache-2.0
# Licensed under the Apache License, Version 2.0 (the "License");
# You may not use this file except in compliance with the License.
# You may obtain a copy of the License at
# http://www.apache.org/licenses/LICENSE-2.0
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# Creates BULK_LOCKS locks naming node-4's and node-5's pools, so the lock pass, lock stake and
# settlement of a snapshot run over several pages (README, "Bulk stake"):
#   - an address lock for each keyed genesis delegator (cardano entrypoint.sh,
#     add_bulk_delegators), naming its pool; every tenth gets a second one naming another
#     address, so its share goes to escrow;
#   - staking locks for the rest, owned by OWNER_KEYS generated keys, each with its own reward
#     address and 1 to 1,000 NIGHT.
#
# A Lock is one transaction (staking rule 7). Building each with `transaction build` would take
# an hour, so the first lock of each kind is built that way to measure its scripts, and the rest
# with `build-raw` at those execution units, each spending the change of the one before,
# submitted without waiting for blocks. A wallet of their own keeps the chain clear of the
# reserve release keeper and the demo, which spend the funded wallet.

set -euo pipefail

if [ -n "${LOCAL_ENV_MANUAL_REGISTRATION:-}" ]; then
  echo "LOCAL_ENV_MANUAL_REGISTRATION is set: creating no bulk locks."
  exit 0
fi

COUNT=${BULK_LOCKS:-0}
[ "$COUNT" -gt 0 ] || { echo "BULK_LOCKS is 0: creating no bulk locks."; exit 0; }

MARKER=/runtime-values/bulk-locks-created
if [ -f "$MARKER" ]; then
  echo "Bulk locks already created; skipping."
  exit 0
fi

source /scripts/night-staking-common.sh

OWNER_KEYS=8
LOCK_DEPOSIT=2000000 # config.lock_deposit_lovelace, local
STARS_PER_NIGHT=1000000
DIR=/runtime-values/bulk-locks
DELEGATORS=/runtime-values/bulk-delegators
POOLS=(eb9a6a32ea722df3f2548e07b16345c3cb40cfa3ab013a508b017ab3 aa23dc01768ddef9238eddf7e63e3389118df762b0308187844d9743)

ns_init
nr_query_set
declare -A REGISTRATION_REF
for pool in "${POOLS[@]}"; do
  REGISTRATION_REF[$pool]=$(jq -r --arg pool "$pool" \
    '[.[] | select(.kind == "Registration" and .active and .pool == $pool)][0].ref // empty' /tmp/nodes.json)
  [ -n "${REGISTRATION_REF[$pool]}" ] || { echo "ERROR: pool $pool holds no active registration"; exit 1; }
done

mkdir -p "$DIR"
# A rerun after a failure keeps the wallet, and the funds it may already hold.
[ -f "$DIR/wallet.skey" ] \
  || cardano-cli latest address key-gen --verification-key-file "$DIR/wallet.vkey" --signing-key-file "$DIR/wallet.skey"
BULK_ADDR=$(cardano-cli latest address build --payment-verification-key-file "$DIR/wallet.vkey" --testnet-magic "$NETWORK_MAGIC")
for (( k = 0; k < OWNER_KEYS; k++ )); do
  cardano-cli latest address key-gen --verification-key-file "$DIR/owner-$k.vkey" --signing-key-file "$DIR/owner-$k.skey"
  OWNER_HASHES[$k]=$(cardano-cli latest address key-hash --payment-verification-key-file "$DIR/owner-$k.vkey")
done

# The plan, one lock per line: owner hash, owner signing key, pool, reward address, cNIGHT.
PLAN="$DIR/plan.tsv"
: > "$PLAN"
if [ -f "$DELEGATORS/keyed.tsv" ]; then
  while read -r i hash pool; do
    echo "$hash $DELEGATORS/$i/stake.skey $pool $(printf 'a1%062x' "$i") 0" >> "$PLAN"
    if (( i % 10 == 0 )); then
      echo "$hash $DELEGATORS/$i/stake.skey $pool $(printf 'a2%062x' "$i") 0" >> "$PLAN"
    fi
  done < "$DELEGATORS/keyed.tsv"
fi
for (( j = 0; $("$BUSYBOX" wc -l < "$PLAN") < COUNT; j++ )); do
  k=$(( j % OWNER_KEYS ))
  echo "${OWNER_HASHES[$k]} $DIR/owner-$k.skey ${POOLS[$(( j % 2 ))]} $(printf 'c1%062x' "$j") $(( (1 + (j * 37) % 1000) * STARS_PER_NIGHT ))" >> "$PLAN"
done
"$BUSYBOX" head -n "$COUNT" "$PLAN" > "$PLAN.tmp" && mv "$PLAN.tmp" "$PLAN"
ADDRESS_LOCKS=$("$BUSYBOX" awk '$5 == 0' "$PLAN" | "$BUSYBOX" wc -l)
# Summed here rather than in busybox awk, whose %d is 32-bit.
TOTAL_CNIGHT=0
while read -r _ _ _ _ cnight; do TOTAL_CNIGHT=$(( TOTAL_CNIGHT + cnight )); done < "$PLAN"
echo "Plan: $COUNT locks, $ADDRESS_LOCKS address locks, $TOTAL_CNIGHT STAR of cNIGHT in the rest"

# DelegationLock { owner, pool_id, reward_address, return_address: the owner's key, unbond_at:
# None, attributes: {} }, as create-lock.sh writes it.
datum() { # <owner> <pool> <reward> <file>
  printf '{"constructor":0,"fields":[{"constructor":0,"fields":[{"bytes":"%s"}]},{"bytes":"%s"},{"bytes":"%s"},{"constructor":0,"fields":[{"constructor":0,"fields":[{"bytes":"%s"}]},{"constructor":1,"fields":[]}]},{"constructor":1,"fields":[]},{"map":[]}]}' \
    "$1" "$2" "$3" "$1" > "$4"
}

# The lock's value without its lovelace, and its lovelace: the deposit or the ledger's minimum
# for the largest such output.
lock_assets() { # <cnight>
  if [ "$1" -gt 0 ]; then echo "1 ${STAKING_HASH} + $1 ${CNIGHT_UNIT}"; else echo "1 ${STAKING_HASH}"; fi
}
datum "${OWNER_HASHES[0]}" "${POOLS[0]}" "$(printf 'c1%062x' 0)" /tmp/datum-sample.json
LARGEST_CNIGHT=0
while read -r _ _ _ _ cnight; do (( cnight > LARGEST_CNIGHT )) && LARGEST_CNIGHT=$cnight; done < "$PLAN"
MIN=$(cardano-cli latest transaction calculate-min-required-utxo \
  --protocol-params-file /tmp/pparams.json \
  --tx-out "${LOCK_ADDR}+0 + $(lock_assets "$(( LARGEST_CNIGHT > 1 ? LARGEST_CNIGHT : 1 ))")" \
  --tx-out-inline-datum-file /tmp/datum-sample.json | "$BUSYBOX" grep -oE '[0-9]+' | "$BUSYBOX" head -1)
LOCK_LOVELACE=$(( MIN > LOCK_DEPOSIT ? MIN : LOCK_DEPOSIT ))

# Funds the wallet from the funded one: ADA for every lock and its fee, all of the plan's
# cNIGHT, and a separate UTxO for collateral. Retried: the keeper may take an input first.
# It runs in a `&&` list, where `set -e` does not stop it, so each step returns on failure.
fund_wallet() {
  local funding collateral cnight_in
  read -r funding collateral < <(nr_wallet_utxos) || return 1
  cnight_in=$(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --address "$WALLET_ADDR" --output-json \
    | jq -r --arg p "$CNIGHT_POLICY" --arg name "$CNIGHT_ASSET_NAME_HEX" --argjson n "$TOTAL_CNIGHT" \
      '[to_entries[] | select((.value.value[$p][$name] // 0) >= $n)][0].key // error("no cNIGHT UTxO large enough")') \
    || return 1
  cardano-cli latest transaction build \
    --testnet-magic "$NETWORK_MAGIC" \
    --tx-in "$funding" \
    --tx-in "$cnight_in" \
    --tx-out "${BULK_ADDR}+$(( COUNT * (LOCK_LOVELACE + 2000000) + 100000000 )) + ${TOTAL_CNIGHT} ${CNIGHT_UNIT}" \
    --tx-out "${BULK_ADDR}+20000000" \
    --change-address "$WALLET_ADDR" \
    --out-file /tmp/tx.raw || return 1
  FUNDING_TX=$(nr_sign_submit_wait /keys/funded_address.skey) || return 1
}
# A wallet funded by an earlier run: its cNIGHT UTxO is the change, and a pure-ADA one the
# collateral.
read -r CHANGE COLLATERAL < <(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
  --address "$BULK_ADDR" --output-json \
  | jq -r --arg p "$CNIGHT_POLICY" --arg n "$CNIGHT_ASSET_NAME_HEX" --argjson total "$TOTAL_CNIGHT" '
    to_entries
    | ([.[] | select((.value.value[$p][$n] // 0) >= $total)][0].key // "") as $change
    | ([.[] | select(.value.value | keys == ["lovelace"])][0].key // "") as $collateral
    | if $change != "" and $collateral != "" then "\($change) \($collateral)" else "" end')
if [ -z "$CHANGE" ]; then
  for attempt in 1 2 3 4 5; do
    fund_wallet && break
    [ "$attempt" -lt 5 ] || { echo "ERROR: could not fund the bulk wallet"; exit 1; }
    echo "  funding failed (attempt $attempt/5); retrying..."
    sleep 10
  done
  CHANGE="${FUNDING_TX}#0"
  COLLATERAL="${FUNDING_TX}#1"
fi
read -r CHANGE_LOVELACE CHANGE_CNIGHT < <(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
  --tx-in "$CHANGE" --output-json \
  | jq -r --arg p "$CNIGHT_POLICY" --arg n "$CNIGHT_ASSET_NAME_HEX" '.[] | "\(.value.lovelace) \(.value[$p][$n] // 0)"')
echo "Bulk wallet $BULK_ADDR funded: $CHANGE_LOVELACE lovelace, $CHANGE_CNIGHT STAR"

LOCK_ACTION=$(ns_action 0)

change_out() { # <lovelace> <cnight>
  if [ "$2" -gt 0 ]; then echo "${BULK_ADDR}+$1 + $2 ${CNIGHT_UNIT}"; else echo "${BULK_ADDR}+$1"; fi
}

# The common arguments of a Lock spending CHANGE.
lock_args() { # <owner> <pool> <cnight> <datum file>
  echo --tx-in "$CHANGE" --tx-in-collateral "$COLLATERAL" \
    --read-only-tx-in-reference "${REGISTRATION_REF[$2]}" \
    --withdrawal "${STAKING_STAKE_ADDR}+0" --withdrawal-script-file "$STAKING_SCRIPT" \
    --withdrawal-redeemer-file "$LOCK_ACTION"
}

sign_submit() { # <owner skey> -> txid
  cardano-cli latest transaction sign --tx-body-file /tmp/tx.raw \
    --signing-key-file "$DIR/wallet.skey" --signing-key-file "$1" \
    --testnet-magic "$NETWORK_MAGIC" --out-file /tmp/tx.signed
  local tx out
  tx=$(cardano-cli latest transaction txid --tx-file /tmp/tx.signed | "$BUSYBOX" grep -oE '[0-9a-f]{64}' | "$BUSYBOX" head -1)
  # The mempool holds about two blocks: wait for room while it is full.
  until out=$(cardano-cli latest transaction submit --tx-file /tmp/tx.signed --testnet-magic "$NETWORK_MAGIC" 2>&1); do
    if [[ "$out" == *[Mm]empool* || "$out" == *"full"* ]]; then
      sleep 1
      continue
    fi
    echo "ERROR: lock $tx was refused: $out" >&2
    return 1
  done
  echo "$tx"
}

wait_for() { # <txid>
  local i
  for i in {1..120}; do
    cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --tx-in "${1}#0" --output-text 2>/dev/null \
      | "$BUSYBOX" grep -q "$1" && return 0
    sleep 2
  done
  echo "ERROR: $1 was not confirmed in time" >&2
  return 1
}

# The first address lock and the first staking lock are balanced by the node, which evaluates
# their scripts; the largest memory and steps any redeemer of theirs took, plus a third, budget
# every later lock, and the larger fee of the two, plus a tenth, pays for it.
STEPS=0
MEMORY=0
calibrate() { # <plan line>
  local owner skey pool reward cnight tx units
  read -r owner skey pool reward cnight <<< "$1"
  datum "$owner" "$pool" "$reward" /tmp/lock.json
  # shellcheck disable=SC2046
  cardano-cli latest transaction build --testnet-magic "$NETWORK_MAGIC" \
    $(lock_args "$owner" "$pool" "$cnight" /tmp/lock.json) \
    --mint "1 ${STAKING_HASH}" --mint-script-file "$STAKING_SCRIPT" --mint-redeemer-file "$LOCK_ACTION" \
    --tx-out "${LOCK_ADDR}+${LOCK_LOVELACE} + $(lock_assets "$cnight")" \
    --tx-out-inline-datum-file /tmp/lock.json \
    --required-signer-hash "$owner" \
    --change-address "$BULK_ADDR" \
    --out-file /tmp/tx.raw
  units=$(cardano-cli debug transaction view --output-json --tx-body-file /tmp/tx.raw \
    | jq -c '[.. | objects | select(has("memory") and has("steps"))]
             | {memory: (map(.memory) | max), steps: (map(.steps) | max)}')
  STEPS=$(jq -r --argjson s "$STEPS" '[.steps, $s] | max' <<< "$units")
  MEMORY=$(jq -r --argjson m "$MEMORY" '[.memory, $m] | max' <<< "$units")
  FEE=$(cardano-cli debug transaction view --output-json --tx-body-file /tmp/tx.raw \
    | jq -r '.fee | tostring | gsub("[^0-9]"; "")')
  CALIBRATION_FEE=$(( ${CALIBRATION_FEE:-0} > FEE ? ${CALIBRATION_FEE:-0} : FEE ))
  tx=$(sign_submit "$skey")
  wait_for "$tx"
  echo "Calibrated on lock ${tx}#0: up to $units"
  # The rest of the wallet's ADA and cNIGHT is the change, after the lock.
  read -r CHANGE CHANGE_LOVELACE CHANGE_CNIGHT < <(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
    --address "$BULK_ADDR" --output-json \
    | jq -r --arg tx "$tx" --arg p "$CNIGHT_POLICY" --arg n "$CNIGHT_ASSET_NAME_HEX" \
      'to_entries | map(select(.key | startswith($tx))) | max_by(.value.value.lovelace)
       | "\(.key) \(.value.value.lovelace) \(.value.value[$p][$n] // 0)"')
}

# `exit`, not `| head -1`: under pipefail, head closing the pipe fails the line.
FIRST_ADDRESS=$("$BUSYBOX" awk '$5 == 0 { print; exit }' "$PLAN")
FIRST_STAKING=$("$BUSYBOX" awk '$5 > 0 { print; exit }' "$PLAN")
DONE=0
for line in "$FIRST_ADDRESS" "$FIRST_STAKING"; do
  [ -n "$line" ] || continue
  calibrate "$line"
  DONE=$(( DONE + 1 ))
done
STEPS=$(( STEPS * 4 / 3 ))
MEMORY=$(( MEMORY * 4 / 3 ))
FEE=$(( CALIBRATION_FEE * 11 / 10 + 50000 ))
echo "Budget per redeemer: $STEPS steps, $MEMORY memory; fee $FEE lovelace"

# The rest, each spending the change of the one before.
START=$(date +%s)
while read -r owner skey pool reward cnight; do
  line="$owner $skey $pool $reward $cnight"
  if [ "$line" = "$FIRST_ADDRESS" ] || [ "$line" = "$FIRST_STAKING" ]; then continue; fi
  datum "$owner" "$pool" "$reward" /tmp/lock.json
  CHANGE_LOVELACE=$(( CHANGE_LOVELACE - LOCK_LOVELACE - FEE ))
  CHANGE_CNIGHT=$(( CHANGE_CNIGHT - cnight ))
  # shellcheck disable=SC2046
  cardano-cli latest transaction build-raw \
    $(lock_args "$owner" "$pool" "$cnight" /tmp/lock.json) \
    --withdrawal-execution-units "($STEPS,$MEMORY)" \
    --mint "1 ${STAKING_HASH}" --mint-script-file "$STAKING_SCRIPT" --mint-redeemer-file "$LOCK_ACTION" \
    --mint-execution-units "($STEPS,$MEMORY)" \
    --tx-out "${LOCK_ADDR}+${LOCK_LOVELACE} + $(lock_assets "$cnight")" \
    --tx-out-inline-datum-file /tmp/lock.json \
    --tx-out "$(change_out "$CHANGE_LOVELACE" "$CHANGE_CNIGHT")" \
    --required-signer-hash "$owner" \
    --fee "$FEE" \
    --protocol-params-file /tmp/pparams.json \
    --out-file /tmp/tx.raw
  tx=$(sign_submit "$skey")
  CHANGE="${tx}#1"
  echo "$tx" > "$DIR/last-tx"
  DONE=$(( DONE + 1 ))
  if (( DONE % 100 == 0 )); then
    echo "  $DONE/$COUNT locks submitted ($(( $(date +%s) - START )) s)"
  fi
done < "$PLAN"

LAST=$(cat "$DIR/last-tx" 2>/dev/null || true)
[ -z "$LAST" ] || wait_for "$LAST"
touch "$MARKER"
echo "=== $COUNT bulk locks created in $(( $(date +%s) - START )) s ==="
