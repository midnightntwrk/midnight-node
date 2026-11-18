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

# What the NIGHT registration set scripts share: the script, its address and policy, the
# set as it stands, and building, signing and submitting a transaction against it. Sourced
# by create-registration.sh and deregister-registration.sh, which run in the Cardano image
# with the node socket, /runtime-values, /shared (busybox) and the funded wallet's keys in
# /keys.
#
# The set (midnight-reserve-contracts, lib/registration/types.ak) is two sorted linked lists
# over nodes at one address, each holding one token of the script's policy:
#
#   Tail         { prev_crch, prev_pool }   -- constructor 0
#   Reserved     { crch, prev_crch }        -- constructor 1
#   Registration { active, crch, prev_crch, pool_id, prev_pool, owner, crch_signature,
#                  keys, signatures, reward_address, fixed_cost, attributes }  -- constructor 2
#
# The crch list runs over every node; the pool list over the active Registrations and the
# Tail. Each link names the key of the node before its own, #"" on the first node; the
# Tail is the last node of both lists and has no key of its own. crch keys sort by length,
# then by bytes; pool ids by bytes. Lowercase hex of equal length compares as the bytes
# do, so the scripts compare hex strings.

NETWORK_MAGIC=42
RUNTIME_VALUES=/runtime-values
PLUTUS_JSON="${RUNTIME_VALUES}/plutus-local.json"
TITLE="night_registration.night_registration.else"
SCRIPT=/tmp/night_registration.plutus
BUSYBOX=/shared/busybox

# Loads the script and what follows from it, and the protocol parameters.
nr_init() {
  jq --arg title "$TITLE" \
    '{type: "PlutusScriptV3", description: "", cborHex: (.validators[] | select(.title == $title) | .compiledCode)}' \
    "$PLUTUS_JSON" > "$SCRIPT"
  POLICY_ID=$(jq -r --arg title "$TITLE" '.validators[] | select(.title == $title) | .hash' "$PLUTUS_JSON")
  VALIDATOR_ADDR=$(cardano-cli latest address build --payment-script-file "$SCRIPT" --testnet-magic "$NETWORK_MAGIC")
  STAKE_ADDR=$(cardano-cli latest stake-address build --stake-script-file "$SCRIPT" --testnet-magic "$NETWORK_MAGIC")
  WALLET_ADDR=$(cardano-cli latest address build \
    --payment-verification-key-file /keys/funded_address.vkey --testnet-magic "$NETWORK_MAGIC")
  cardano-cli latest query protocol-parameters --testnet-magic "$NETWORK_MAGIC" --out-file /tmp/pparams.json
  # Script data, in cardano-cli's detailed JSON schema: only the --*-file flags read it.
  echo '{"constructor": 0, "fields": []}' > /tmp/unit.json
}

# jq definitions the queries share.
NR_JQ='
  def crch_less(a; b):
    if (a | length) == (b | length) then a < b else (a | length) < (b | length) end;
'

# Writes /tmp/nodes.json: one entry per node of the set, its datum and its place in the lists.
#   ref, lovelace, datum, kind, crch (the crch-list key, "" for the Tail), prev_crch,
#   in_pool_list, pool (the pool-list key, "" for the Tail), prev_pool, active
nr_query_set() {
  cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
    --address "$VALIDATOR_ADDR" --output-json > /tmp/set.json
  jq --arg policy "$POLICY_ID" '
    to_entries
    | map(select(.value.value[$policy][""] == 1))
    | map(.value.inlineDatum as $d
      | {ref: .key, lovelace: .value.value.lovelace, datum: $d}
      + if $d.constructor == 0 then
          {kind: "Tail", crch: "", prev_crch: $d.fields[0].bytes,
           in_pool_list: true, pool: "", prev_pool: $d.fields[1].bytes, active: true}
        elif $d.constructor == 1 then
          {kind: "Reserved", crch: $d.fields[0].bytes, prev_crch: $d.fields[1].bytes,
           in_pool_list: false, active: false}
        else
          ($d.fields[0].constructor == 1) as $active
          | {kind: "Registration", crch: $d.fields[1].bytes, prev_crch: $d.fields[2].bytes,
             in_pool_list: $active, pool: $d.fields[3].bytes, prev_pool: $d.fields[4].bytes,
             active: $active}
        end)' /tmp/set.json > /tmp/nodes.json
}

# Prints a node's datum with its crch-list link set to $2.
nr_with_prev_crch() { # <node json> <link>
  jq -c --arg link "$2" '.datum
    | if .constructor == 0 then .fields[0].bytes = $link
      elif .constructor == 1 then .fields[1].bytes = $link
      else .fields[2].bytes = $link end' <<< "$1"
}

# Prints a datum with its pool-list link set to $2 (the Tail or a Registration).
nr_with_prev_pool() { # <datum json> <link>
  jq -c --arg link "$2" 'if .constructor == 0 then .fields[1].bytes = $link
    else .fields[4].bytes = $link end' <<< "$1"
}

# The ledger's minimum lovelace for a node output with this datum file.
nr_min_lovelace() { # <datum file>
  cardano-cli latest transaction calculate-min-required-utxo \
    --protocol-params-file /tmp/pparams.json \
    --tx-out "${VALIDATOR_ADDR}+0 + 1 ${POLICY_ID}" \
    --tx-out-inline-datum-file "$1" | "$BUSYBOX" grep -oE '[0-9]+' | "$BUSYBOX" head -1
}

# A node output's lovelace: its datum's minimum, and never less than $2, what the node
# held before (an anchor's ADA may rise but not fall, rule 10, Changes).
nr_node_lovelace() { # <datum file> <floor>
  local min
  min=$(nr_min_lovelace "$1")
  if [ "$min" -ge "$2" ]; then echo "$min"; else echo "$2"; fi
}

# The two largest pure-ADA UTxOs of the funded wallet: "<funding> <collateral>".
nr_wallet_utxos() {
  cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --address "$WALLET_ADDR" --output-text \
  | "$BUSYBOX" awk 'NR>2 && $4=="lovelace" && ($6=="NoDatum" || $6=="TxOutDatumNone") {
      v=$3+0; ref=$1"#"$2;
      if (v>m1) { m2=m1; u2=u1; m1=v; u1=ref } else if (v>m2) { m2=v; u2=ref } }
    END { print u1, u2 }'
}

# Signs /tmp/tx.raw with the given keys, submits it and waits for output #0 on chain.
# Prints the transaction id last.
nr_sign_submit_wait() { # <signing key files...>
  local keys=() key
  for key in "$@"; do keys+=(--signing-key-file "$key"); done
  cardano-cli latest transaction sign --tx-body-file /tmp/tx.raw "${keys[@]}" \
    --testnet-magic "$NETWORK_MAGIC" --out-file /tmp/tx.signed
  local tx
  tx=$(cardano-cli latest transaction txid --tx-file /tmp/tx.signed \
    | "$BUSYBOX" grep -oE '[0-9a-f]{64}' | "$BUSYBOX" head -1)
  cardano-cli latest transaction submit --tx-file /tmp/tx.signed --testnet-magic "$NETWORK_MAGIC" >&2
  local i
  for i in {1..60}; do
    if cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
         --tx-in "${tx}#0" --output-text 2>/dev/null | "$BUSYBOX" grep -q "$tx"; then
      echo "$tx"
      return 0
    fi
    sleep 2
  done
  echo "ERROR: $tx submitted but not confirmed within the budget" >&2
  return 1
}
