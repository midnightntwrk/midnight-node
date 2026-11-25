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

# Deploy NIGHT staking: midnight-reserve-contracts' night_staking, one script that is the
# locks' address, the lock token's policy and a stake credential. contract-compiler builds
# it with this network's night_registration hash and cNIGHT policy; the contracts CLI's
# `deploy` does not cover it, and it needs no initialization, so deploying it is one
# transaction: registering the script's stake credential. Every lock transaction withdraws
# 0 from that credential, and the withdrawal is where the validator checks it (MIP rules 6
# and 7).
#
# The validator address goes to /runtime-values/night-staking-address, which
# patch-configs.sh writes into res/local/night_registrations_addresses.json
# (staking_validator_address) for the chain spec.
#
# Runs after init-night-registration and before mint-cnight-supply, which spend UTxOs of
# the same wallet.

set -euo pipefail

NETWORK_MAGIC=42
RUNTIME_VALUES=/runtime-values
ADDRESS_FILE="${RUNTIME_VALUES}/night-staking-address"
PLUTUS_JSON="${RUNTIME_VALUES}/plutus-local.json"
TITLE="night_staking.night_staking.else"
SCRIPT=/tmp/night_staking.plutus
BUSYBOX=/shared/busybox
# The validator accepts the registration certificate under Publishing without reading the
# redeemer; cardano-cli still needs one. Detailed JSON schema, read by the --*-file flag.
REDEEMER=/tmp/unit-redeemer.json
echo '{"constructor": 0, "fields": []}' > "$REDEEMER"

if [ -f "$ADDRESS_FILE" ]; then
  echo "night_staking already deployed ($(cat "$ADDRESS_FILE")); skipping."
  exit 0
fi

echo "=== night_staking deployment ==="
[ -s "$PLUTUS_JSON" ] || { echo "ERROR: $PLUTUS_JSON missing"; exit 1; }

jq --arg title "$TITLE" \
  '{type: "PlutusScriptV3", description: "", cborHex: (.validators[] | select(.title == $title) | .compiledCode)}' \
  "$PLUTUS_JSON" > "$SCRIPT"
SCRIPT_HASH=$(jq -r --arg title "$TITLE" '.validators[] | select(.title == $title) | .hash' "$PLUTUS_JSON")
[ -n "$SCRIPT_HASH" ] && [ "$SCRIPT_HASH" != "null" ] || { echo "ERROR: $TITLE not in $PLUTUS_JSON"; exit 1; }

VALIDATOR_ADDR=$(cardano-cli latest address build \
  --payment-script-file "$SCRIPT" --testnet-magic "$NETWORK_MAGIC")
STAKE_ADDR=$(cardano-cli latest stake-address build \
  --stake-script-file "$SCRIPT" --testnet-magic "$NETWORK_MAGIC")
WALLET_ADDR=$(cardano-cli latest address build \
  --payment-verification-key-file /keys/funded_address.vkey --testnet-magic "$NETWORK_MAGIC")
echo "Script hash (policy id): $SCRIPT_HASH"
echo "Validator address:       $VALIDATOR_ADDR"
echo "Stake address:           $STAKE_ADDR"

# The two largest pure-ADA UTxOs of the wallet: "<funding> <collateral>". Earlier
# deployment transactions can still be settling, so callers re-query on every attempt.
pure_ada_utxos() {
  cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
    --address "$WALLET_ADDR" --output-text > /tmp/wallet_utxos.txt || true
  "$BUSYBOX" awk '
    NR>2 && $4=="lovelace" && ($6=="NoDatum" || $6=="TxOutDatumNone") {
      v=$3+0; ref=$1"#"$2;
      if (v>m1) { m2=m1; u2=u1; m1=v; u1=ref }
      else if (v>m2) { m2=v; u2=ref }
    }
    END { print u1, u2 }' /tmp/wallet_utxos.txt
}

stake_registered() {
  cardano-cli latest query stake-address-info --testnet-magic "$NETWORK_MAGIC" \
    --address "$STAKE_ADDR" 2>/dev/null | "$BUSYBOX" grep -q '"address"'
}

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
        --certificate-redeemer-file "$REDEEMER" \
        --change-address "$WALLET_ADDR" \
        --out-file /tmp/registration.raw \
      && cardano-cli latest transaction sign \
        --tx-body-file /tmp/registration.raw \
        --signing-key-file /keys/funded_address.skey \
        --testnet-magic "$NETWORK_MAGIC" \
        --out-file /tmp/registration.signed \
      && cardano-cli latest transaction submit \
        --tx-file /tmp/registration.signed --testnet-magic "$NETWORK_MAGIC"; then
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

# Written last, so it marks only a complete deployment.
echo "$VALIDATOR_ADDR" > "$ADDRESS_FILE"
echo "=== night_staking deployed at $VALIDATOR_ADDR ==="
