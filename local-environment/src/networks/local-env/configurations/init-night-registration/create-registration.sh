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

# Registers one local stake pool in the NIGHT registration set: a `Create`
# (midnight-reserve-contracts, docs/transactions/registration.typ, 7a and 7b).
#
#   create-registration.sh [POOL_DIR]   (default /pool)
#
# POOL_DIR holds the pool's cold, stake and payment keys and its node's session keys, as
# configurations/midnight-nodes/midnight-node-N/keys does; the funded wallet
# (/keys/funded_address.*) pays the fee and the node's ADA. register-night-candidates.sh
# runs it for the local pools; by hand, from local-environment/src/networks/local-env:
#
#   docker run --rm --entrypoint /bin/bash -e LANG=C.UTF-8 \
#     -e CARDANO_NODE_SOCKET_PATH=/data/node.socket \
#     -v local-env_cardano-node-1-data:/data -v local-env_shared-volume:/shared \
#     -v "$PWD/runtime-values:/runtime-values" \
#     -v "$PWD/configurations/cardano/keys:/keys:ro" \
#     -v "$PWD/configurations/midnight-nodes/midnight-node-3/keys:/pool:ro" \
#     -v "$PWD/configurations/init-night-registration:/scripts:ro" \
#     "$CARDANO_IMAGE" -c "bash /scripts/create-registration.sh"
#
# The new node goes between its predecessors in both lists: the crch anchor (the node with
# the greatest crch below the new one) and the pool anchor (the Head or the active
# Registration with the greatest pool_id below the new one). When one node is both, the
# Create spends it once (CreateOneAnchor); otherwise it spends both (CreateTwoAnchors). The
# outputs come in the order the validator checks: the new node, the crch anchor, the pool
# anchor. The pool's cold key signs (its hash is pool_id), and the transaction delegates the
# pool's stake credential to the pool, registering it first if it is not.
#
# A pool that already has an active node is skipped, so the script can run again.
#
# crch: Midnight reads it as the 33-byte compressed ECDSA cross-chain key (MIP CRCH_LEN), but
# the deployed validator requires 32 bytes, a known contract bug. The node's key is posted
# without its 02/03 prefix byte so Cardano accepts the Create; Midnight then records the
# registration as MalformedDatum. For the same reason `crch_signature` and the session keys'
# signatures are placeholders: nothing verifies them on a malformed node.

set -euo pipefail
source "$(dirname "$0")/night-registration-common.sh"

POOL_DIR=${1:-/pool}
FIXED_COST=340000000

nr_init
POOL_ID=$(cardano-cli latest stake-pool id --cold-verification-key-file "$POOL_DIR/cold.vkey" --output-format hex)
OWNER_HASH=$(cardano-cli latest address key-hash --payment-verification-key-file "$POOL_DIR/payment.vkey")
CROSS_CHAIN_KEY=$(tr -d '[:space:]' < "$POOL_DIR/sidechain.vkey")
CRCH=${CROSS_CHAIN_KEY:2} # without the prefix byte: 32 bytes, as the deployed validator wants
PLACEHOLDER_SIGNATURE=$(printf '00%.0s' $(seq 64))
REWARD_ADDRESS=$(printf '00%.0s' $(seq 32)) # synthetic Midnight reward address
echo "=== Create: pool $POOL_ID, crch $CRCH ==="

nr_query_set
if jq -e --arg p "$POOL_ID" 'any(.[]; .active and .kind == "Registration" and .pool == $p)' /tmp/nodes.json > /dev/null; then
  echo "Pool $POOL_ID already has an active node; skipping."
  exit 0
fi
if jq -e --arg c "$CRCH" 'any(.[]; .crch == $c)' /tmp/nodes.json > /dev/null; then
  echo "ERROR: crch $CRCH is already in the set; a crch is never freed"
  exit 1
fi

CRCH_ANCHOR=$(jq -c --arg c "$CRCH" '[.[] | select(.crch < $c and (.next_crch == "" or $c < .next_crch))]' /tmp/nodes.json)
POOL_ANCHOR=$(jq -c --arg p "$POOL_ID" '[.[] | select(.in_pool_list and .pool < $p and (.next_pool == "" or $p < .next_pool))]' /tmp/nodes.json)
[ "$(jq length <<< "$CRCH_ANCHOR")" = 1 ] && [ "$(jq length <<< "$POOL_ANCHOR")" = 1 ] \
  || { echo "ERROR: no single crch and pool anchor"; jq . /tmp/nodes.json; exit 1; }
CRCH_ANCHOR=$(jq -c '.[0]' <<< "$CRCH_ANCHOR")
POOL_ANCHOR=$(jq -c '.[0]' <<< "$POOL_ANCHOR")

# `keys` and `signatures` maps over the session keys the node has a file for; with an
# argument, every value is that argument (the placeholder signatures).
session_key_map() { # [value]
  local entries=() id file
  for id in aura:61757261 babe:62616265 grandpa:6772616e; do
    file="$POOL_DIR/${id%%:*}.vkey"
    [ -f "$file" ] || continue
    entries+=("$(jq -nc --arg k "${id#*:}" --arg v "${1:-$(tr -d '[:space:]' < "$file")}" \
      '{k: {bytes: $k}, v: {bytes: $v}}')")
  done
  printf '%s\n' "${entries[@]}" | jq -sc '{map: .}'
}

# The new node takes over its anchors' old links.
jq -n --arg crch "$CRCH" --arg pool "$POOL_ID" --arg owner "$OWNER_HASH" \
  --arg next_crch "$(jq -r '.next_crch' <<< "$CRCH_ANCHOR")" \
  --arg next_pool "$(jq -r '.next_pool' <<< "$POOL_ANCHOR")" \
  --arg sig "$PLACEHOLDER_SIGNATURE" --arg reward "$REWARD_ADDRESS" --argjson cost "$FIXED_COST" \
  --argjson keys "$(session_key_map)" --argjson signatures "$(session_key_map "$PLACEHOLDER_SIGNATURE")" '
  def b: {bytes: .};
  {constructor: 2, fields: [
    {constructor: 1, fields: []},              # active: True
    ($crch | b), ($next_crch | b),             # crch, next_crch
    ($pool | b), ($next_pool | b),             # pool_id, next_pool
    {constructor: 0, fields: [($owner | b)]},  # owner: VerificationKey(payment key hash)
    ($sig | b),                                # crch_signature (placeholder)
    $keys, $signatures,                        # session keys, their signatures (placeholders)
    ($reward | b), {int: $cost}, {map: []}     # reward_address, fixed_cost, attributes
  ]}' > /tmp/node.json
NODE_LOVELACE=$(nr_min_lovelace /tmp/node.json)

ANCHOR_INPUTS=()
ANCHOR_OUTPUTS=()
anchor_input() { # <node json>
  ANCHOR_INPUTS+=(--tx-in "$(jq -r '.ref' <<< "$1")" --tx-in-script-file "$SCRIPT"
    --tx-in-inline-datum-present --tx-in-redeemer-file /tmp/unit.json)
}
anchor_output() { # <node json> <datum after> <datum file>
  echo "$2" > "$3"
  ANCHOR_OUTPUTS+=(--tx-out "${VALIDATOR_ADDR}+$(nr_node_lovelace "$3" "$(jq -r '.lovelace' <<< "$1")") + 1 ${POLICY_ID}"
    --tx-out-inline-datum-file "$3")
}
if [ "$(jq -r '.ref' <<< "$CRCH_ANCHOR")" = "$(jq -r '.ref' <<< "$POOL_ANCHOR")" ]; then
  echo "Anchor: $(jq -r '.kind + " " + .ref' <<< "$CRCH_ANCHOR") (CreateOneAnchor)"
  echo '{"constructor": 2, "fields": []}' > /tmp/action.json
  anchor_input "$CRCH_ANCHOR"
  anchor_output "$CRCH_ANCHOR" \
    "$(nr_with_next_pool "$(nr_with_next_crch "$CRCH_ANCHOR" "$CRCH")" "$POOL_ID")" /tmp/anchor.json
else
  echo "Anchors: crch $(jq -r '.kind + " " + .ref' <<< "$CRCH_ANCHOR"), pool $(jq -r '.kind + " " + .ref' <<< "$POOL_ANCHOR") (CreateTwoAnchors)"
  echo '{"constructor": 1, "fields": []}' > /tmp/action.json
  anchor_input "$CRCH_ANCHOR"
  anchor_input "$POOL_ANCHOR"
  anchor_output "$CRCH_ANCHOR" "$(nr_with_next_crch "$CRCH_ANCHOR" "$CRCH")" /tmp/crch-anchor.json
  anchor_output "$POOL_ANCHOR" \
    "$(nr_with_next_pool "$(jq -c '.datum' <<< "$POOL_ANCHOR")" "$POOL_ID")" /tmp/pool-anchor.json
fi

# The validator wants a delegation of some stake credential to the pool: the pool's own,
# registered on the way if it is not.
if cardano-cli latest query stake-address-info --testnet-magic "$NETWORK_MAGIC" \
     --address "$(cat "$POOL_DIR/stake.addr")" | "$BUSYBOX" grep -q '"address"'; then
  cardano-cli latest stake-address stake-delegation-certificate \
    --stake-verification-key-file "$POOL_DIR/stake.vkey" --stake-pool-id "$POOL_ID" \
    --out-file /tmp/delegation.cert
else
  cardano-cli latest stake-address registration-and-delegation-certificate \
    --stake-verification-key-file "$POOL_DIR/stake.vkey" --stake-pool-id "$POOL_ID" \
    --key-reg-deposit-amt "$(jq -r '.stakeAddressDeposit' /tmp/pparams.json)" \
    --out-file /tmp/delegation.cert
fi

read -r FUNDING COLLATERAL < <(nr_wallet_utxos)
cardano-cli latest transaction build \
  --testnet-magic "$NETWORK_MAGIC" \
  --tx-in "$FUNDING" \
  "${ANCHOR_INPUTS[@]}" \
  --tx-in-collateral "$COLLATERAL" \
  --withdrawal "${STAKE_ADDR}+0" \
  --withdrawal-script-file "$SCRIPT" \
  --withdrawal-redeemer-file /tmp/action.json \
  --mint "1 ${POLICY_ID}" \
  --mint-script-file "$SCRIPT" \
  --mint-redeemer-file /tmp/unit.json \
  --tx-out "${VALIDATOR_ADDR}+${NODE_LOVELACE} + 1 ${POLICY_ID}" \
  --tx-out-inline-datum-file /tmp/node.json \
  "${ANCHOR_OUTPUTS[@]}" \
  --certificate-file /tmp/delegation.cert \
  --required-signer-hash "$POOL_ID" \
  --change-address "$WALLET_ADDR" \
  --witness-override 3 \
  --out-file /tmp/tx.raw

CREATE_TX=$(nr_sign_submit_wait /keys/funded_address.skey "$POOL_DIR/cold.skey" "$POOL_DIR/stake.skey")
echo "=== pool $POOL_ID registered (Create $CREATE_TX) ==="
