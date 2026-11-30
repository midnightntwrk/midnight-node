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
#   create-registration.sh [POOL_DIR [SIGNATURES]]   (default /pool, no signatures)
#
# POOL_DIR holds the pool's cold, stake and payment keys and its node's session keys, as
# configurations/midnight-nodes/midnight-node-N/keys does. SIGNATURES is the JSON
# `midnight-node night-registration-signatures` prints for the pool, as
# sign-night-registrations.sh writes it; it gives the node's crch_signature, session keys
# and their proofs of possession. The funded wallet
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
# The new node goes before its anchors in both lists: the crch anchor (the node with the
# smallest crch above the new one, or the Tail) and the pool anchor (the active
# Registration with the smallest pool_id above the new one, or the Tail). The new node
# takes over each anchor's old link, and each anchor links to the new node. When one node
# is both, the Create spends it once (CreateOneAnchor); otherwise it spends both
# (CreateTwoAnchors). The outputs come in the order the validator checks: the new node, the
# crch anchor, the pool anchor. The pool's cold key signs (its hash is pool_id), and the
# transaction delegates the pool's stake credential to the pool, registering it first if
# it is not.
#
# A pool that already has an active node is skipped, so the script can run again.
#
# crch is the node's 33-byte cross-chain key. Without SIGNATURES, `crch_signature` and the
# session keys' signatures are placeholders over the public keys in POOL_DIR, and Midnight
# records the registration as invalid.

set -euo pipefail
source "$(dirname "$0")/night-registration-common.sh"

POOL_DIR=${1:-/pool}
SIGNATURES=${2:-}
REWARD_ADDRESS_ARG=${3:-}
# STAR per Cardano epoch, below what a pool earns in local-env's one-minute epochs, so the
# demo's delegators and locks are paid too.
FIXED_COST=10000000

nr_init
POOL_ID=$(cardano-cli latest stake-pool id --cold-verification-key-file "$POOL_DIR/cold.vkey" --output-format hex)
OWNER_HASH=$(cardano-cli latest address key-hash --payment-verification-key-file "$POOL_DIR/payment.vkey")
CROSS_CHAIN_KEY=$(tr -d '[:space:]' < "$POOL_DIR/sidechain.vkey")
CRCH=$CROSS_CHAIN_KEY
PLACEHOLDER_SIGNATURE=$(printf '00%.0s' $(seq 64))
if [ -n "$SIGNATURES" ]; then
  SIGNED_CRCH=$(jq -r '.cross_chain_pub_key' "$SIGNATURES")
  [ "$SIGNED_CRCH" = "$CRCH" ] \
    || { echo "ERROR: $SIGNATURES signs crch $SIGNED_CRCH, not the pool's $CRCH"; exit 1; }
fi
# The pool's Midnight reward address: the one given, else a synthetic one, four zero bytes and
# then the pool id, whose rewards nobody can claim.
REWARD_ADDRESS=${REWARD_ADDRESS_ARG:-00000000${POOL_ID}}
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

CRCH_ANCHOR=$(jq -c --arg c "$CRCH" "$NR_JQ"'
  [.[] | select(crch_less(.prev_crch; $c) and (.kind == "Tail" or crch_less($c; .crch)))]' /tmp/nodes.json)
POOL_ANCHOR=$(jq -c --arg p "$POOL_ID" '
  [.[] | select(.in_pool_list and .prev_pool < $p and (.kind == "Tail" or $p < .pool))]' /tmp/nodes.json)
[ "$(jq length <<< "$CRCH_ANCHOR")" = 1 ] && [ "$(jq length <<< "$POOL_ANCHOR")" = 1 ] \
  || { echo "ERROR: no single crch and pool anchor"; jq . /tmp/nodes.json; exit 1; }
CRCH_ANCHOR=$(jq -c '.[0]' <<< "$CRCH_ANCHOR")
POOL_ANCHOR=$(jq -c '.[0]' <<< "$POOL_ANCHOR")

# The `keys` and `signatures` maps from SIGNATURES: each key's `public` or `proof`.
signed_key_map() { # <field>
  jq -c --arg field "$1" '{map: [.keys[] | {k: {bytes: .id}, v: {bytes: .[$field]}}]}' "$SIGNATURES"
}
# Without SIGNATURES, the maps over the session keys the node has a public key file for;
# with an argument, every value is that argument (the placeholder signatures).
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

if [ -n "$SIGNATURES" ]; then
  CRCH_SIGNATURE=$(jq -r '.cross_chain_signature' "$SIGNATURES")
  KEYS=$(signed_key_map public)
  KEY_SIGNATURES=$(signed_key_map proof)
else
  CRCH_SIGNATURE=$PLACEHOLDER_SIGNATURE
  KEYS=$(session_key_map)
  KEY_SIGNATURES=$(session_key_map "$PLACEHOLDER_SIGNATURE")
fi

# The new node takes over its anchors' old links.
jq -n --arg crch "$CRCH" --arg pool "$POOL_ID" --arg owner "$OWNER_HASH" \
  --arg prev_crch "$(jq -r '.prev_crch' <<< "$CRCH_ANCHOR")" \
  --arg prev_pool "$(jq -r '.prev_pool' <<< "$POOL_ANCHOR")" \
  --arg sig "$CRCH_SIGNATURE" --arg reward "$REWARD_ADDRESS" --argjson cost "$FIXED_COST" \
  --argjson keys "$KEYS" --argjson signatures "$KEY_SIGNATURES" '
  def b: {bytes: .};
  {constructor: 2, fields: [
    {constructor: 1, fields: []},              # active: True
    ($crch | b), ($prev_crch | b),             # crch, prev_crch
    ($pool | b), ($prev_pool | b),             # pool_id, prev_pool
    {constructor: 0, fields: [($owner | b)]},  # owner: VerificationKey(payment key hash)
    ($sig | b),                                # crch_signature
    $keys, $signatures,                        # session keys, their signatures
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
    "$(nr_with_prev_pool "$(nr_with_prev_crch "$CRCH_ANCHOR" "$CRCH")" "$POOL_ID")" /tmp/anchor.json
else
  echo "Anchors: crch $(jq -r '.kind + " " + .ref' <<< "$CRCH_ANCHOR"), pool $(jq -r '.kind + " " + .ref' <<< "$POOL_ANCHOR") (CreateTwoAnchors)"
  echo '{"constructor": 1, "fields": []}' > /tmp/action.json
  anchor_input "$CRCH_ANCHOR"
  anchor_input "$POOL_ANCHOR"
  anchor_output "$CRCH_ANCHOR" "$(nr_with_prev_crch "$CRCH_ANCHOR" "$CRCH")" /tmp/crch-anchor.json
  anchor_output "$POOL_ANCHOR" \
    "$(nr_with_prev_pool "$(jq -c '.datum' <<< "$POOL_ANCHOR")" "$POOL_ID")" /tmp/pool-anchor.json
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
