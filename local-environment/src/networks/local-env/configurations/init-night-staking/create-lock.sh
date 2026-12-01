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

# Creates one delegation lock at night_staking: a `Lock` (MIP rules 1, 2, 5 and 7).
#
#   create-lock.sh POOL_DIR REWARD_ADDRESS [CNIGHT_STARS]   (default 0: a reward-address lock)
#
# POOL_DIR holds the pool's cold.vkey (its hash is the lock's pool_id), as
# configurations/midnight-nodes/midnight-node-N/keys does. REWARD_ADDRESS is the 32-byte
# Midnight address, in hex, that claims the lock's rewards. CNIGHT_STARS of the wallet's
# cNIGHT go into the lock. The funded wallet (/keys/funded_address.*) pays the deposit and fee,
# and is the lock's owner and return address unless OWNER_DIR names a delegator's directory
# (delegate-stake.sh), whose stake key then owns the lock: its ADA delegation is then paid at
# REWARD_ADDRESS. From local-environment/src/networks/local-env:
#
#   docker run --rm --entrypoint /bin/bash -e LANG=C.UTF-8 \
#     -e CARDANO_NODE_SOCKET_PATH=/data/node.socket \
#     -v local-env_cardano-node-1-data:/data -v local-env_shared-volume:/shared \
#     -v "$PWD/runtime-values:/runtime-values" \
#     -v "$PWD/configurations/cardano/keys:/keys:ro" \
#     -v "$PWD/../../../../res:/res:ro" \
#     -v "$PWD/configurations/midnight-nodes/midnight-node-5/keys:/pool:ro" \
#     -v "$PWD/configurations/init-night-registration:/scripts-registration:ro" \
#     -v "$PWD/configurations/init-night-staking:/scripts:ro" \
#     "$CARDANO_IMAGE" -c "bash /scripts/create-lock.sh /pool <reward hex> [stars]"
#
# The pool must hold an active registration: the Lock reads its node as a reference input
# (rule 2, Output).

set -euo pipefail
source /scripts/night-staking-common.sh

POOL_DIR=${1:?POOL_DIR}
REWARD_ADDRESS=${2:?REWARD_ADDRESS}
CNIGHT_STARS=${3:-0}
LOCK_DEPOSIT=2000000 # config.lock_deposit_lovelace, local

[ ${#REWARD_ADDRESS} -eq 64 ] || { echo "ERROR: REWARD_ADDRESS must be 32 bytes of hex"; exit 1; }

ns_init
# The registration set, for the pool's node.
nr_query_set
POOL_ID=$(cardano-cli latest stake-pool id --cold-verification-key-file "$POOL_DIR/cold.vkey" --output-format hex)
REGISTRATION_REF=$(jq -r --arg pool "$POOL_ID" \
  '[.[] | select(.kind == "Registration" and .active and .pool == $pool)][0].ref // empty' /tmp/nodes.json)
[ -n "$REGISTRATION_REF" ] || { echo "ERROR: pool $POOL_ID holds no active registration"; exit 1; }

# DelegationLock { owner, pool_id, reward_address, return_address, unbond_at: None,
# attributes }: the wallet owns it and gets the cNIGHT back.
jq -n --arg owner "$OWNER_HASH" --arg pool "$POOL_ID" --arg reward "$REWARD_ADDRESS" '
  def b: {bytes: .};
  {constructor: 0, fields: [
    {constructor: 0, fields: [($owner | b)]},
    ($pool | b),
    ($reward | b),
    {constructor: 0, fields: [{constructor: 0, fields: [($owner | b)]}, {constructor: 1, fields: []}]},
    {constructor: 1, fields: []},
    {map: []}
  ]}' > /tmp/lock.json
LOCK_ACTION=$(ns_action 0)

LOCK_VALUE="1 ${STAKING_HASH}"
CNIGHT_INPUT=()
if [ "$CNIGHT_STARS" -gt 0 ]; then
  LOCK_VALUE="${LOCK_VALUE} + ${CNIGHT_STARS} ${CNIGHT_UNIT}"
  CNIGHT_INPUT=(--tx-in "$(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
      --address "$WALLET_ADDR" --output-json \
    | jq -r --arg p "$CNIGHT_POLICY" --arg name "$CNIGHT_ASSET_NAME_HEX" --argjson n "$CNIGHT_STARS" \
      '[to_entries[] | select((.value.value[$p][$name] // 0) >= $n)][0].key // error("no cNIGHT UTxO large enough")')")
fi
MIN=$(cardano-cli latest transaction calculate-min-required-utxo \
  --protocol-params-file /tmp/pparams.json --tx-out "${LOCK_ADDR}+0 + ${LOCK_VALUE}" \
  --tx-out-inline-datum-file /tmp/lock.json | "$BUSYBOX" grep -oE '[0-9]+' | "$BUSYBOX" head -1)
LOCK_LOVELACE=$(( MIN > LOCK_DEPOSIT ? MIN : LOCK_DEPOSIT ))

echo "Lock: pool $POOL_ID, reward $REWARD_ADDRESS, cNIGHT $CNIGHT_STARS STAR, $LOCK_LOVELACE lovelace"
read -r FUNDING COLLATERAL < <(nr_wallet_utxos)
cardano-cli latest transaction build \
  --testnet-magic "$NETWORK_MAGIC" \
  --tx-in "$FUNDING" \
  "${CNIGHT_INPUT[@]}" \
  --tx-in-collateral "$COLLATERAL" \
  --read-only-tx-in-reference "$REGISTRATION_REF" \
  --withdrawal "${STAKING_STAKE_ADDR}+0" \
  --withdrawal-script-file "$STAKING_SCRIPT" \
  --withdrawal-redeemer-file "$LOCK_ACTION" \
  --mint "1 ${STAKING_HASH}" \
  --mint-script-file "$STAKING_SCRIPT" \
  --mint-redeemer-file "$LOCK_ACTION" \
  --tx-out "${LOCK_ADDR}+${LOCK_LOVELACE} + ${LOCK_VALUE}" \
  --tx-out-inline-datum-file /tmp/lock.json \
  --required-signer-hash "$OWNER_HASH" \
  --change-address "$WALLET_ADDR" \
  --out-file /tmp/tx.raw

LOCK_TX=$(nr_sign_submit_wait "${OWNER_SIGNING_KEYS[@]}")
echo "=== lock ${LOCK_TX}#0 for pool $POOL_ID ==="
