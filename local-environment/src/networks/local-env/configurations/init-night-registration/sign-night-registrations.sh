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

# Signs the local pools' NIGHT registrations: for each node NIGHT_REGISTRATION_POOLS names
# under /pools (configurations/midnight-nodes), `midnight-node night-registration-signatures`
# writes /runtime-values/night-registration-signatures-<node>.json, which
# create-registration.sh posts in the pool's node. The files sit directly in /runtime-values,
# which the local-env stop command clears: a directory this root job created would stop it.
# Runs in ${MIDNIGHT_NODE_IMAGE}, which has bash and curl but no jq, sed or grep.
#
# `crch_signature` names the network by its genesis block hash, read from midnight-node-1.
#
# Each key's secret comes from the node's seeds/<key>.seed, or else from its keystore file
# of the key type (keystore/<hex type id><public key>):
#
#   cross-chain  seeds/cross_chain.seed  keystore/63726368*
#   aura         seeds/aura.seed         keystore/61757261*
#   babe         seeds/babe.seed         keystore/62616265*   else the aura key
#   grandpa      seeds/grandpa.seed      keystore/6772616e*
#   beefy        seeds/beefy.seed        keystore/62656566*   else the cross-chain key
#
# The fallbacks are the node's own: AURA stands in for a missing BABE key, and the BEEFY
# key is meant to be the cross-chain key.

set -euo pipefail

RPC_URL=${RPC_URL:-http://midnight-node-1:9933}

# The seed file of one key: seeds/<name>.seed, or the keystore file of its type id.
seed_file() { # <node dir> <seed name> <hex type id>
  local file="$1/seeds/$2.seed" match
  if [ -f "$file" ]; then echo "$file"; return 0; fi
  for match in "$1"/keystore/"$3"*; do
    if [ -f "$match" ]; then echo "$match"; return 0; fi
  done
  return 1
}

genesis_hash() {
  local response
  response=$(curl -sf -H 'Content-Type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"chain_getBlockHash","params":[0]}' "$RPC_URL") || return 1
  [[ $response =~ \"result\":\"(0x[0-9a-f]{64})\" ]] || return 1
  echo "${BASH_REMATCH[1]}"
}

GENESIS_HASH=""
for i in {1..60}; do
  GENESIS_HASH=$(genesis_hash) && break
  echo "Waiting for $RPC_URL (attempt $i/60)..."
  sleep 5
done
[ -n "$GENESIS_HASH" ] || { echo "ERROR: no genesis hash from $RPC_URL"; exit 1; }
echo "Genesis hash: $GENESIS_HASH"

for node in ${NIGHT_REGISTRATION_POOLS:-midnight-node-5}; do
  dir="/pools/$node"
  pool_id=$(< "$dir/keys/pool.id")
  pool_id=${pool_id//[[:space:]]/}
  cross_chain=$(seed_file "$dir" cross_chain 63726368) \
    || { echo "ERROR: $node has no cross-chain key"; exit 1; }
  aura=$(seed_file "$dir" aura 61757261) || { echo "ERROR: $node has no AURA key"; exit 1; }
  babe=$(seed_file "$dir" babe 62616265) || babe=$aura
  grandpa=$(seed_file "$dir" grandpa 6772616e) || { echo "ERROR: $node has no GRANDPA key"; exit 1; }
  beefy=$(seed_file "$dir" beefy 62656566) || beefy=$cross_chain
  echo "$node: pool $pool_id"
  echo "  cross-chain $cross_chain, aura $aura, babe $babe, grandpa $grandpa, beefy $beefy"

  /midnight-node night-registration-signatures \
    --genesis-hash "$GENESIS_HASH" \
    --pool-id "$pool_id" \
    --cross-chain-seed-file "$cross_chain" \
    --aura-seed-file "$aura" \
    --babe-seed-file "$babe" \
    --grandpa-seed-file "$grandpa" \
    --beefy-seed-file "$beefy" \
    > "/runtime-values/night-registration-signatures-$node.json"
done
echo "=== NIGHT registrations signed into /runtime-values ==="
