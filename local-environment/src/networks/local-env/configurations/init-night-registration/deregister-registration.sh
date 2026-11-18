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

# Deregisters one local stake pool from the NIGHT registration set: a `Deactivate`
# (midnight-reserve-contracts, docs/transactions/registration.typ, 9).
#
#   deregister-registration.sh [POOL_DIR]   (default /pool)
#
# Run it like create-registration.sh (see there), with /scripts/deregister-registration.sh.
# Only the pool's cold key is needed from POOL_DIR; the funded wallet pays the fee.
#
# The transaction spends the pool's active node and the node after it in the pool list, the
# pool anchor (an active Registration or the Tail), whose prev_pool is the pool's id. Its
# outputs, in the order the validator checks: the node, deactivated for good, keeping only
# its crch and prev_crch; then the pool anchor, linking past it to the node's old
# prev_pool. The deactivated node holds the
# ledger's minimum for its short datum, and the rest of its ADA comes back as change.
#
# On Midnight the deactivated node names its registration by crch alone, and the pallet
# finds the pool from it: the pool's record becomes Inactive.

set -euo pipefail
source "$(dirname "$0")/night-registration-common.sh"

POOL_DIR=${1:-/pool}

nr_init
POOL_ID=$(cardano-cli latest stake-pool id --cold-verification-key-file "$POOL_DIR/cold.vkey" --output-format hex)
echo "=== Deactivate: pool $POOL_ID ==="

nr_query_set
NODE=$(jq -c --arg p "$POOL_ID" '[.[] | select(.active and .kind == "Registration" and .pool == $p)]' /tmp/nodes.json)
ANCHOR=$(jq -c --arg p "$POOL_ID" '[.[] | select(.in_pool_list and .prev_pool == $p)]' /tmp/nodes.json)
[ "$(jq length <<< "$NODE")" = 1 ] || { echo "ERROR: pool $POOL_ID has no active node"; exit 1; }
[ "$(jq length <<< "$ANCHOR")" = 1 ] || { echo "ERROR: no pool anchor for $POOL_ID"; jq . /tmp/nodes.json; exit 1; }
NODE=$(jq -c '.[0]' <<< "$NODE")
ANCHOR=$(jq -c '.[0]' <<< "$ANCHOR")
echo "Node:   $(jq -r '.ref + ", crch " + .crch' <<< "$NODE")"
echo "Anchor: $(jq -r '.kind + " " + .ref' <<< "$ANCHOR")"

# The deactivated node: active False, crch and prev_crch kept, everything else cleared
# (rule 10, Changes).
jq -c '.datum | {constructor: 2, fields: [
    {constructor: 0, fields: []},          # active: False
    .fields[1], .fields[2],                # crch, prev_crch
    {bytes: ""}, {bytes: ""},              # pool_id, prev_pool
    {constructor: 0, fields: [{bytes: ""}]},  # owner: VerificationKey(#"")
    {bytes: ""},                           # crch_signature
    {map: []}, {map: []},                  # keys, signatures
    {bytes: ""}, {int: 0}, {map: []}       # reward_address, fixed_cost, attributes
  ]}' <<< "$NODE" > /tmp/deactivated.json
nr_with_prev_pool "$(jq -c '.datum' <<< "$ANCHOR")" "$(jq -r '.prev_pool' <<< "$NODE")" > /tmp/anchor.json
echo '{"constructor": 4, "fields": []}' > /tmp/action.json

read -r FUNDING COLLATERAL < <(nr_wallet_utxos)
cardano-cli latest transaction build \
  --testnet-magic "$NETWORK_MAGIC" \
  --tx-in "$FUNDING" \
  --tx-in "$(jq -r '.ref' <<< "$NODE")" \
  --tx-in-script-file "$SCRIPT" --tx-in-inline-datum-present --tx-in-redeemer-file /tmp/unit.json \
  --tx-in "$(jq -r '.ref' <<< "$ANCHOR")" \
  --tx-in-script-file "$SCRIPT" --tx-in-inline-datum-present --tx-in-redeemer-file /tmp/unit.json \
  --tx-in-collateral "$COLLATERAL" \
  --withdrawal "${STAKE_ADDR}+0" \
  --withdrawal-script-file "$SCRIPT" \
  --withdrawal-redeemer-file /tmp/action.json \
  --tx-out "${VALIDATOR_ADDR}+$(nr_min_lovelace /tmp/deactivated.json) + 1 ${POLICY_ID}" \
  --tx-out-inline-datum-file /tmp/deactivated.json \
  --tx-out "${VALIDATOR_ADDR}+$(nr_node_lovelace /tmp/anchor.json "$(jq -r '.lovelace' <<< "$ANCHOR")") + 1 ${POLICY_ID}" \
  --tx-out-inline-datum-file /tmp/anchor.json \
  --required-signer-hash "$POOL_ID" \
  --change-address "$WALLET_ADDR" \
  --witness-override 2 \
  --out-file /tmp/tx.raw

DEACTIVATE_TX=$(nr_sign_submit_wait /keys/funded_address.skey "$POOL_DIR/cold.skey")
echo "=== pool $POOL_ID deactivated (Deactivate $DEACTIVATE_TX) ==="
