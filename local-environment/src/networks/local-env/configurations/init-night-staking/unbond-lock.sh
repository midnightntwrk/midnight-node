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

# Unbonds one delegation lock: an `Unbond` (MIP rules 3, 5 and 7). The lock stays at
# night_staking with `unbond_at` set to the end of the transaction's validity interval and
# from then on counts for no stake snapshot; unlock-cnight-lock.sh returns its cNIGHT once
# the unbonding delay (four Cardano epochs) has passed.
#
#   unbond-lock.sh LOCK_REF        (LOCK_REF: tx#ix, as create-lock.sh and list-locks.sh print)
#
# The funded wallet pays the fee; the owner signs, the funded wallet or, with OWNER_DIR, a
# delegator's stake key. A lock without cNIGHT needs no unbond: unlock-address-lock.sh
# unlocks it at once. Run it as create-lock.sh is run, or through staking.sh.

set -euo pipefail
source /scripts/night-staking-common.sh

LOCK_REF=${1:?LOCK_REF}

ns_init
ns_load_lock "$LOCK_REF"
[ -z "$LOCK_UNBOND_AT" ] || { echo "ERROR: $LOCK_REF is already unbonding since $LOCK_UNBOND_AT"; exit 1; }
[ "$LOCK_CNIGHT" -gt 0 ] \
  || echo "Note: $LOCK_REF holds no cNIGHT; unlock-address-lock.sh could unlock it without an unbond."

# unbond_at is exactly the validity interval's upper bound. It stays within the 3k/f = 15
# slots ahead of the tip that slots convert to POSIX time, or no script context is built.
LOWER=$(ns_tip_slot)
UPPER=$(( LOWER + 10 ))
UNBOND_AT=$(ns_slot_ms "$UPPER")
jq --argjson t "$UNBOND_AT" '.fields[4] = {constructor: 0, fields: [{int: $t}]}' <<< "$LOCK_DATUM" > /tmp/unbonding.json

# The longer datum may raise the minimum ADA; only the ADA may change.
ASSETS=$(ns_lock_assets)
MIN=$(cardano-cli latest transaction calculate-min-required-utxo \
  --protocol-params-file /tmp/pparams.json --tx-out "${LOCK_ADDR}+0 + ${ASSETS}" \
  --tx-out-inline-datum-file /tmp/unbonding.json | "$BUSYBOX" grep -oE '[0-9]+' | "$BUSYBOX" head -1)
LOVELACE=$(( MIN > LOCK_LOVELACE ? MIN : LOCK_LOVELACE ))
UNBOND=$(ns_action 2)

echo "Unbond: lock $LOCK_REF (pool $LOCK_POOL, cNIGHT $LOCK_CNIGHT STAR), unbond_at $UNBOND_AT"
read -r FUNDING COLLATERAL < <(nr_wallet_utxos)
cardano-cli latest transaction build \
  --testnet-magic "$NETWORK_MAGIC" \
  --tx-in "$LOCK_REF" \
  --tx-in-script-file "$STAKING_SCRIPT" \
  --tx-in-inline-datum-present \
  --tx-in-redeemer-file "$UNBOND" \
  --tx-in "$FUNDING" \
  --tx-in-collateral "$COLLATERAL" \
  --withdrawal "${STAKING_STAKE_ADDR}+0" \
  --withdrawal-script-file "$STAKING_SCRIPT" \
  --withdrawal-redeemer-file "$UNBOND" \
  --tx-out "${LOCK_ADDR}+${LOVELACE} + ${ASSETS}" \
  --tx-out-inline-datum-file /tmp/unbonding.json \
  --invalid-before "$LOWER" \
  --invalid-hereafter "$UPPER" \
  --required-signer-hash "$OWNER_HASH" \
  --change-address "$WALLET_ADDR" \
  --out-file /tmp/tx.raw

UNBOND_TX=$(nr_sign_submit_wait "${OWNER_SIGNING_KEYS[@]}")
UNLOCKABLE_MS=$(( UNBOND_AT + UNBONDING_DELAY_MS ))
echo "=== unbonding lock ${UNBOND_TX}#0, unlockable from $("$BUSYBOX" date -u -d "@$(( UNLOCKABLE_MS / 1000 ))" +%H:%M:%S) UTC ==="
