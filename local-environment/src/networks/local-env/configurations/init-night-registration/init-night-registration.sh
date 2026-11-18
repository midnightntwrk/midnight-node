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

# Deploy the NIGHT registration set: midnight-reserve-contracts' night_registration, one
# script that is the nodes' address, the token's policy and a stake credential. The
# contracts CLI's `deploy` does not cover it, so this step does, in two transactions:
#
#   1. register the script's stake credential: every transaction at the set withdraws 0
#      from it, and that withdrawal is where the validator checks the transaction;
#   2. Init: spend the initialization UTxO the script is compiled with (simple-tx output
#      16, see compile-contracts.sh), mint one token per node, and create one Reserved
#      node per permissioned candidate, then the Tail (MIP rule 9, Nodes).
#
# The permissioned candidates are the nodes NIGHT_RESERVED_NODES names under /pools
# (configurations/midnight-nodes); each one's crch is its sidechain.vkey, the 33-byte
# cross-chain key, which no registration can take after this. The Reserved nodes come
# first, in rising crch order, each linking to the one before it; the Tail comes last,
# linking to the last of them, with the pool list empty. The validator address goes to
# /runtime-values/night-registration-address, which patch-configs.sh writes into
# res/local/night_registrations_addresses.json for the chain spec.
#
# Runs after contract-compiler and before mint-cnight-supply, which spends the largest
# pure-ADA UTxOs of the same wallet.

set -euo pipefail

NETWORK_MAGIC=42
RUNTIME_VALUES=/runtime-values
ADDRESS_FILE="${RUNTIME_VALUES}/night-registration-address"
ONE_SHOT_FILE="${RUNTIME_VALUES}/night-registration-one-shot"
PLUTUS_JSON="${RUNTIME_VALUES}/plutus-local.json"
TITLE="night_registration.night_registration.else"
SCRIPT=/tmp/night_registration.plutus
BUSYBOX=/shared/busybox
# Script data in cardano-cli's detailed JSON schema: only the `--*-file` flags read it,
# the `--*-value` flags take schema-less JSON, which would turn these into maps.
# RegistrationAction::Init, and the redeemer of the purposes that read none.
INIT_REDEEMER=/tmp/init-redeemer.json
echo '{"constructor": 0, "fields": []}' > "$INIT_REDEEMER"

if [ -f "$ADDRESS_FILE" ]; then
  echo "night_registration already deployed ($(cat "$ADDRESS_FILE")); skipping."
  exit 0
fi

echo "=== night_registration deployment ==="
[ -s "$PLUTUS_JSON" ] || { echo "ERROR: $PLUTUS_JSON missing"; exit 1; }
[ -s "$ONE_SHOT_FILE" ] || { echo "ERROR: $ONE_SHOT_FILE missing"; exit 1; }
ONE_SHOT=$(cat "$ONE_SHOT_FILE")

jq --arg title "$TITLE" \
  '{type: "PlutusScriptV3", description: "", cborHex: (.validators[] | select(.title == $title) | .compiledCode)}' \
  "$PLUTUS_JSON" > "$SCRIPT"
POLICY_ID=$(jq -r --arg title "$TITLE" '.validators[] | select(.title == $title) | .hash' "$PLUTUS_JSON")
[ -n "$POLICY_ID" ] && [ "$POLICY_ID" != "null" ] || { echo "ERROR: $TITLE not in $PLUTUS_JSON"; exit 1; }

VALIDATOR_ADDR=$(cardano-cli latest address build \
  --payment-script-file "$SCRIPT" --testnet-magic "$NETWORK_MAGIC")
STAKE_ADDR=$(cardano-cli latest stake-address build \
  --stake-script-file "$SCRIPT" --testnet-magic "$NETWORK_MAGIC")
WALLET_ADDR=$(cardano-cli latest address build \
  --payment-verification-key-file /keys/funded_address.vkey --testnet-magic "$NETWORK_MAGIC")
echo "Script hash (policy id): $POLICY_ID"
echo "Validator address:       $VALIDATOR_ADDR"
echo "Stake address:           $STAKE_ADDR"
echo "Initialization UTxO:     $ONE_SHOT"

# The two largest pure-ADA UTxOs of the wallet other than the initialization UTxO:
# "<funding> <collateral>". The deploy transactions can still be settling when this runs,
# so callers re-query on every attempt.
pure_ada_utxos() {
  cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
    --address "$WALLET_ADDR" --output-text > /tmp/wallet_utxos.txt || true
  "$BUSYBOX" awk -v skip="$ONE_SHOT" '
    NR>2 && $4=="lovelace" && ($6=="NoDatum" || $6=="TxOutDatumNone") && ($1"#"$2) != skip {
      v=$3+0; ref=$1"#"$2;
      if (v>m1) { m2=m1; u2=u1; m1=v; u1=ref }
      else if (v>m2) { m2=v; u2=ref }
    }
    END { print u1, u2 }' /tmp/wallet_utxos.txt
}

# Signs and submits /tmp/$1.raw, printing the transaction id.
sign_and_submit() {
  cardano-cli latest transaction sign \
    --tx-body-file "/tmp/$1.raw" \
    --signing-key-file /keys/funded_address.skey \
    --testnet-magic "$NETWORK_MAGIC" \
    --out-file "/tmp/$1.signed" >&2
  cardano-cli latest transaction submit --tx-file "/tmp/$1.signed" --testnet-magic "$NETWORK_MAGIC" >&2
  # `transaction txid` may print a bare hash or JSON; extract the 64-hex id either way.
  cardano-cli latest transaction txid --tx-file "/tmp/$1.signed" \
    | "$BUSYBOX" grep -oE '[0-9a-f]{64}' | "$BUSYBOX" head -1
}

stake_registered() {
  cardano-cli latest query stake-address-info --testnet-magic "$NETWORK_MAGIC" \
    --address "$STAKE_ADDR" 2>/dev/null | "$BUSYBOX" grep -q '"address"'
}

# --- 1. Register the stake credential ------------------------------------------------
# A Conway registration certificate with its deposit; the validator accepts it under
# Publishing without reading the redeemer.
if stake_registered; then
  echo "Stake credential already registered."
else
  DEPOSIT=$(cardano-cli latest query protocol-parameters --testnet-magic "$NETWORK_MAGIC" \
    | jq -r '.stakeAddressDeposit')
  cardano-cli latest stake-address registration-certificate \
    --stake-script-file "$SCRIPT" \
    --key-reg-deposit-amt "$DEPOSIT" \
    --out-file /tmp/registration.cert

  registered=false
  for attempt in {1..15}; do
    read -r TX_IN COLLATERAL < <(pure_ada_utxos)
    if [ -z "$TX_IN" ] || [ -z "$COLLATERAL" ]; then
      echo "No two pure-ADA UTxOs at the wallet yet (attempt $attempt/15); waiting..."
      sleep 4
      continue
    fi
    echo "Attempt $attempt/15: registering the stake credential (deposit $DEPOSIT)"
    if cardano-cli latest transaction build \
        --testnet-magic "$NETWORK_MAGIC" \
        --tx-in "$TX_IN" \
        --tx-in-collateral "$COLLATERAL" \
        --certificate-file /tmp/registration.cert \
        --certificate-script-file "$SCRIPT" \
        --certificate-redeemer-file "$INIT_REDEEMER" \
        --change-address "$WALLET_ADDR" \
        --out-file /tmp/registration.raw \
      && REGISTRATION_TX=$(sign_and_submit registration); then
      echo "  submitted $REGISTRATION_TX"
      registered=true
      break
    fi
    echo "  build or submit failed (stale UTxO?); retrying..."
    sleep 4
  done
  [ "$registered" = true ] || { echo "ERROR: could not register the stake credential"; exit 1; }

  for i in {1..60}; do
    stake_registered && break
    echo "Waiting for the stake registration (attempt $i/60)..."
    sleep 2
  done
  stake_registered || { echo "ERROR: stake credential not registered within the budget"; exit 1; }
  echo "Stake credential registered."
fi

# --- 2. Init --------------------------------------------------------------------------
# Spends the initialization UTxO, withdraws 0 under the Init redeemer (where the
# validator checks the transaction), mints one token with the empty name per node, and
# puts the Reserved nodes and then the Tail first among the outputs; `transaction build`
# appends the change after them, where the validator allows other outputs.
cardano-cli latest query protocol-parameters --testnet-magic "$NETWORK_MAGIC" \
  --out-file /tmp/pparams.json

# Node outputs, in order: "--tx-out <value> --tx-out-inline-datum-file <datum>" pairs.
NODE_OUTPUTS=()
add_node() { # <datum json>
  local file="/tmp/node-${#NODE_OUTPUTS[@]}.json" lovelace
  echo "$1" > "$file"
  lovelace=$(cardano-cli latest transaction calculate-min-required-utxo \
    --protocol-params-file /tmp/pparams.json \
    --tx-out "${VALIDATOR_ADDR}+0 + 1 ${POLICY_ID}" \
    --tx-out-inline-datum-file "$file" | "$BUSYBOX" grep -oE '[0-9]+' | "$BUSYBOX" head -1)
  NODE_OUTPUTS+=(--tx-out "${VALIDATOR_ADDR}+${lovelace} + 1 ${POLICY_ID}" --tx-out-inline-datum-file "$file")
}

# Node::Reserved { crch, prev_crch }, ascending. Every crch is 33 bytes, so lowercase hex
# sorts as the validator's crch order (by length, then by bytes) does.
PREV_CRCH=""
NODES=0
for crch in $(for node in ${NIGHT_RESERVED_NODES:-}; do
                tr -d '[:space:]' < "/pools/${node}/keys/sidechain.vkey"; echo
              done | "$BUSYBOX" sort -u); do
  echo "Reserved crch:           $crch"
  add_node "$(jq -nc --arg crch "$crch" --arg prev "$PREV_CRCH" \
    '{constructor: 1, fields: [{bytes: $crch}, {bytes: $prev}]}')"
  PREV_CRCH=$crch
  NODES=$((NODES + 1))
done
# Node::Tail { prev_crch: the last Reserved crch, prev_pool: #"" }
add_node "$(jq -nc --arg prev "$PREV_CRCH" '{constructor: 0, fields: [{bytes: $prev}, {bytes: ""}]}')"
NODES=$((NODES + 1))

initialized=false
for attempt in {1..15}; do
  read -r FUNDING COLLATERAL < <(pure_ada_utxos)
  if [ -z "$FUNDING" ] || [ -z "$COLLATERAL" ]; then
    echo "No two pure-ADA UTxOs at the wallet yet (attempt $attempt/15); waiting..."
    sleep 4
    continue
  fi
  echo "Attempt $attempt/15: Init with $NODES nodes"
  if cardano-cli latest transaction build \
      --testnet-magic "$NETWORK_MAGIC" \
      --tx-in "$ONE_SHOT" \
      --tx-in "$FUNDING" \
      --tx-in-collateral "$COLLATERAL" \
      --withdrawal "${STAKE_ADDR}+0" \
      --withdrawal-script-file "$SCRIPT" \
      --withdrawal-redeemer-file "$INIT_REDEEMER" \
      --mint "${NODES} ${POLICY_ID}" \
      --mint-script-file "$SCRIPT" \
      --mint-redeemer-file "$INIT_REDEEMER" \
      "${NODE_OUTPUTS[@]}" \
      --change-address "$WALLET_ADDR" \
      --out-file /tmp/init.raw \
    && INIT_TX=$(sign_and_submit init); then
    echo "  submitted $INIT_TX"
    initialized=true
    break
  fi
  echo "  build or submit failed; retrying..."
  sleep 4
done
[ "$initialized" = true ] || { echo "ERROR: could not submit Init"; exit 1; }

for i in {1..60}; do
  if cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
       --address "$VALIDATOR_ADDR" --output-text 2>/dev/null \
       | "$BUSYBOX" grep -q "$POLICY_ID"; then
    # Written last, so it marks only a complete deployment.
    echo "$VALIDATOR_ADDR" > "$ADDRESS_FILE"
    echo "=== night_registration deployed at $VALIDATOR_ADDR (Init $INIT_TX) ==="
    exit 0
  fi
  echo "Waiting for the set's nodes (attempt $i/60)..."
  sleep 2
done
echo "ERROR: Init $INIT_TX submitted but the set's nodes did not appear within the budget"
exit 1
