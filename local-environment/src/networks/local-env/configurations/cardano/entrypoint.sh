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

set -euxo pipefail

# Function to start cardano-node and wait for the socket to be available
start_node() {
  echo "Current time is now: $(date +"%H:%M:%S.%3N"). Starting node..."

  cardano-node run \
    --topology /shared/node-1-topology.json \
    --database-path /data/db \
    --socket-path /data/node.socket \
    --host-addr 0.0.0.0 \
    --port 32000 \
    --config /shared/node-1-config.json \
    --shelley-kes-key /keys/kes.skey \
    --shelley-vrf-key /keys/vrf.skey \
    --shelley-operational-certificate /keys/node.cert \
    > /data/node.log 2>&1 &
  NODE_PID=$!

  set +x
  echo "Waiting for node.socket..."

  for i in {1..60}; do
    if [ -S /data/node.socket ]; then
      echo "Node socket is available."
      break
    fi

    if ! kill -0 $NODE_PID 2>/dev/null; then
      echo "cardano-node process has exited unexpectedly. Dumping logs:"
      cat /data/node.log
      exit 1
    fi

    sleep 1
  done

  if [ ! -S /data/node.socket ]; then
    echo "Timed out waiting for /data/node.socket"
    cat /data/node.log
    exit 1
  fi

  set -x
}

# Adds BULK_DELEGATORS genesis delegators, alternately to node-4's and node-5's pools, so a
# stake snapshot carries pages of Phase 2 rows from Cardano epoch 0 on, with no transaction.
# The first BULK_KEYED_DELEGATORS get a real stake key in /runtime-values/bulk-delegators, which
# bulk-locks.sh uses to own their address locks; the rest are bare key hashes nobody holds,
# whose rewards stay in escrow. Each one's ADA sits at a base address of the funded wallet's
# payment key and its own stake credential.
add_bulk_delegators() {
  local count=${BULK_DELEGATORS:-0} keyed=${BULK_KEYED_DELEGATORS:-0}
  [ "$count" -gt 0 ] || return 0
  # Thousands of iterations: no trace of each.
  local -
  set +x
  [ "$keyed" -le "$count" ] || keyed=$count
  local pools=(eb9a6a32ea722df3f2548e07b16345c3cb40cfa3ab013a508b017ab3 aa23dc01768ddef9238eddf7e63e3389118df762b0308187844d9743)
  local dir=/runtime-values/bulk-delegators payment_hash i hash pool
  payment_hash=$(cardano-cli latest address key-hash --payment-verification-key-file /keys/funded_address.vkey)
  mkdir -p "$dir"
  : > /tmp/bulk-delegators.tsv
  : > "$dir/keyed.tsv"
  for (( i = 0; i < count; i++ )); do
    pool=${pools[$(( i % 2 ))]}
    if (( i < keyed )); then
      mkdir -p "$dir/$i"
      cardano-cli latest stake-address key-gen \
        --verification-key-file "$dir/$i/stake.vkey" --signing-key-file "$dir/$i/stake.skey"
      hash=$(cardano-cli latest stake-address key-hash --stake-verification-key-file "$dir/$i/stake.vkey")
      echo "$i $hash $pool" >> "$dir/keyed.tsv"
    else
      # Any 28 bytes are a key hash; nobody holds a key for these.
      hash=$(printf 'b1%054x' "$i")
    fi
    # 1,000 to 33,000 ADA, near mainnet's average of 16,600 ADA per delegator.
    echo "$hash $pool $(( (1000 + (i * 7919) % 32000) * 1000000 ))" >> /tmp/bulk-delegators.tsv
  done
  jq --rawfile rows /tmp/bulk-delegators.tsv --arg payment "$payment_hash" '
    ($rows | split("\n") | map(select(length > 0) | split(" "))) as $rows
    | .staking.stake += ($rows | map({(.[0]): .[1]}) | add)
    | .initialFunds += ($rows | map({("00" + $payment + .[0]): (.[2] | tonumber)}) | add)' \
    /shared/shelley/genesis.json > /tmp/genesis.json
  mv /tmp/genesis.json /shared/shelley/genesis.json
  echo "Added $count genesis delegators ($keyed with keys) to node-4's and node-5's pools"
}

# Regenerate config files from base templates.
# Copies genesis files, recomputes their hashes, and substitutes them into config files.
# This allows config/genesis changes to be picked up on restart without a full re-init.
regenerate_configs() {
  cp /shared/conway/genesis.conway.json.base /shared/conway/genesis.conway.json
  cp /shared/shelley/genesis.alonzo.json.base /shared/shelley/genesis.alonzo.json

  byron_hash=$(/bin/cardano-cli byron genesis print-genesis-hash --genesis-json /shared/byron/genesis.json)
  shelley_hash=$(/bin/cardano-cli latest genesis hash --genesis /shared/shelley/genesis.json)
  alonzo_hash=$(/bin/cardano-cli latest genesis hash --genesis /shared/shelley/genesis.alonzo.json)
  conway_hash=$(/bin/cardano-cli latest genesis hash --genesis /shared/conway/genesis.conway.json)

  echo "Genesis hashes: byron=$byron_hash shelley=$shelley_hash alonzo=$alonzo_hash conway=$conway_hash"

  /shared/busybox sed "s/\"ByronGenesisHash\": \"[^\"]*\"/\"ByronGenesisHash\": \"$byron_hash\"/" /shared/node-1-config.json.base > /shared/node-1-config.json.base.byron
  /shared/busybox sed "s/\"ByronGenesisHash\": \"[^\"]*\"/\"ByronGenesisHash\": \"$byron_hash\"/" /shared/db-sync-config.json.base > /shared/db-sync-config.json.base.byron
  /shared/busybox sed "s/\"ShelleyGenesisHash\": \"[^\"]*\"/\"ShelleyGenesisHash\": \"$shelley_hash\"/" /shared/node-1-config.json.base.byron > /shared/node-1-config.base.shelley
  /shared/busybox sed "s/\"ShelleyGenesisHash\": \"[^\"]*\"/\"ShelleyGenesisHash\": \"$shelley_hash\"/" /shared/db-sync-config.json.base.byron > /shared/db-sync-config.base.shelley
  /shared/busybox sed "s/\"AlonzoGenesisHash\": \"[^\"]*\"/\"AlonzoGenesisHash\": \"$alonzo_hash\"/" /shared/node-1-config.base.shelley > /shared/node-1-config.json.base.conway
  /shared/busybox sed "s/\"AlonzoGenesisHash\": \"[^\"]*\"/\"AlonzoGenesisHash\": \"$alonzo_hash\"/" /shared/db-sync-config.base.shelley > /shared/db-sync-config.json.base.conway
  /shared/busybox sed "s/\"ConwayGenesisHash\": \"[^\"]*\"/\"ConwayGenesisHash\": \"$conway_hash\"/" /shared/node-1-config.json.base.conway > /shared/node-1-config.json
  /shared/busybox sed "s/\"ConwayGenesisHash\": \"[^\"]*\"/\"ConwayGenesisHash\": \"$conway_hash\"/" /shared/db-sync-config.json.base.conway > /shared/db-sync-config.json
}

# If /shared/cardano.ready exists from a previous run, skip prep work and just start the node.
# This is useful for testing cardano-node image upgrades without re-running genesis setup.
if [ -f /shared/cardano.ready ]; then
  echo "/shared/cardano.ready found. Skipping prep work, starting node with existing config..."
  chmod 600 /keys/*
  rm -f /data/node.socket

  # Regenerate config files from base templates, recomputing genesis hashes
  regenerate_configs

  start_node
  echo "Cardano node restarted with existing chain data."
  echo "Note: cardano-node logs are written to /data/node.log, not stdout."
  echo "  To view: docker exec cardano-node-1 tail -f /data/node.log"
  wait
  exit 0
fi

chmod 600 /keys/*
chmod 777 /shared
chmod 777 /runtime-values

# Clean any existing runtime values to ensure fresh start
if [[ -d "/runtime-values" ]]; then
    echo "Removing existing runtime-values directory..."
    rm -rf /runtime-values/*
    echo "✓ runtime-values directory cleaned"
fi

# Removed: this caused permissions errors on host when running tests locally
# chown -R $(id -u):$(id -g) /shared /runtime-values /keys /data

echo "Calculating target time for synchronised chain start..."

# Local env Partner Chains epochs are 30 seconds long. PC and MC epochs have to align. The following line makes MC epoch 0 start at some PC epoch start.
target_time=$(( ($(date +%s) / 30 + 1) * 30 ))
# A Cardano epoch of EPOCH_SLOTS one-second slots, a whole number of those 30 s epochs.
EPOCH_SLOTS=${EPOCH_SLOTS:-300}
(( EPOCH_SLOTS % 30 == 0 )) || { echo "EPOCH_SLOTS=$EPOCH_SLOTS is not a multiple of 30"; exit 1; }
echo "$target_time" > /shared/cardano.start
byron_startTime=$target_time
shelley_systemStart=$(date --utc +"%Y-%m-%dT%H:%M:%SZ" --date="@$target_time")

/shared/busybox sed "s/\"startTime\": [0-9]*/\"startTime\": $byron_startTime/" /shared/byron/genesis.json.base > /shared/byron/genesis.json
echo "Updated startTime value in Byron genesis.json to: $byron_startTime"

jq --arg start "$shelley_systemStart" --argjson slots "$EPOCH_SLOTS" \
  '.systemStart = $start | .epochLength = $slots' /shared/shelley/genesis.json.base > /shared/shelley/genesis.json
echo "Updated Shelley genesis.json: systemStart $shelley_systemStart, epochLength $EPOCH_SLOTS"
add_bulk_delegators

extract_value() {
    jq -r ".$1" /shared/shelley/genesis.json
}

echo "Parsing vars from Shelley genesis.json..."
mc_epoch_length=$(extract_value "epochLength")
mc_slot_length=$(extract_value "slotLength")
mc_security_param=$(extract_value "securityParam")
mc_active_slots_coeff=$(extract_value "activeSlotsCoeff")

regenerate_configs

MC_ENV_FILE="/tmp/mc.env"
touch "$MC_ENV_FILE"

# Function to add variable to env file
add_env_var() {
    local var_name="$1"
    local value="$2"

    if [ -n "$value" ]; then
        echo "export $var_name=\"$value\"" >> "$MC_ENV_FILE"
        echo "✓ $var_name=$value"
    fi
}

byron_startTimeMillis=$(($byron_startTime * 1000))

# Extract values needed for epoch duration calculation
epoch_duration_millis=$((mc_epoch_length * mc_slot_length * 1000))
slot_duration_millis=$((mc_slot_length * 1000))

add_env_var "CARDANO_SECURITY_PARAMETER" $mc_security_param
add_env_var "CARDANO_ACTIVE_SLOTS_COEFF" $mc_active_slots_coeff
add_env_var "BLOCK_STABILITY_MARGIN" "0"
add_env_var "MC__FIRST_EPOCH_TIMESTAMP_MILLIS" "$byron_startTimeMillis"
add_env_var "MC__FIRST_EPOCH_NUMBER" "0"
add_env_var "MC__EPOCH_DURATION_MILLIS" "$epoch_duration_millis"
add_env_var "MC__FIRST_SLOT_NUMBER" "0"
add_env_var "MC__SLOT_DURATION_MILLIS" "$slot_duration_millis"

cp "$MC_ENV_FILE" /shared/mc.env
cp "$MC_ENV_FILE" /runtime-values/mc.env
echo "Created /shared/mc.env with mainchain env-vars"

start_node

# Wait for genesis time to arrive and node to be ready before submitting transactions
target_time=$(cat /shared/cardano.start)
current_time=$(date +%s)
wait_time=$((target_time - current_time + 10))  # Add 10 seconds buffer after genesis
if [ $wait_time -gt 0 ]; then
  echo "Waiting $wait_time seconds for genesis time and node to be ready..."
  sleep $wait_time
fi

set -x

echo "Preparing native token owned by 'funded_address.skey'"
# Policy requires that mints are signed by the funded_address.skey (key hash is e8c300330fe315531ca89d4a2e7d0c80211bc70b473b1ed4979dff2b)
reward_token_policy_id=$(cardano-cli latest transaction policyid --script-file ./shared/reward_token_policy.script)
# hex of "Reward token"
reward_token_asset_name="52657761726420746f6b656e"
echo "Generating new address and funding it with 2x1000 Ada and 10 Ada + 1000000 reward token ($reward_token_policy_id.$reward_token_asset_name)"

new_address=$(cardano-cli latest address build \
  --payment-verification-key-file /keys/funded_address.vkey \
  --testnet-magic 42)

echo "New address created: $new_address"

dave_address="addr_test1vphpcf32drhhznv6rqmrmgpuwq06kug0lkg22ux777rtlqst2er0r"
eve_address="addr_test1vzzt5pwz3pum9xdgxalxyy52m3aqur0n43pcl727l37ggscl8h7v8"
# An address that will keep an UTXO with script of a test V-function, related to the SPO rewards. See v-function.script file.
vfunction_address="addr_test1vzuasm5nqzh7n909f7wang7apjprpg29l2f9sk6shlt84rqep6nyc"

# Query the genesis UTXO dynamically (the UTXO ID changes when genesis time changes)
genesis_address=$(cat /shared/shelley/genesis-utxo.addr)
echo "Genesis address: $genesis_address"

# Retry loop for genesis UTXO query (node needs time to process genesis)
for i in {1..30}; do
  echo "Querying genesis UTXO (attempt $i/30)..."
  cardano-cli latest query utxo --output-text --testnet-magic 42 --address "${genesis_address}" > /tmp/genesis_utxo.txt
  
  # Check if we got any UTXOs (more than just header lines)
  utxo_count=$(cat /tmp/genesis_utxo.txt | /shared/busybox awk 'NR>2 { count++ } END { print count+0 }')
  if [ "$utxo_count" -gt 0 ]; then
    echo "Found $utxo_count UTXO(s)"
    break
  fi
  
  echo "No UTXOs found yet, waiting 2 seconds..."
  sleep 2
done

cat /tmp/genesis_utxo.txt

# Extract the UTXO (skip header lines)
tx_in1=$(cat /tmp/genesis_utxo.txt | /shared/busybox awk 'NR==3 { print $1 "#" $2 }')
tx_in_amount=$(cat /tmp/genesis_utxo.txt | /shared/busybox awk 'NR==3 { print $3 }')

echo "Using genesis UTXO: $tx_in1 with amount: $tx_in_amount"

if [ -z "$tx_in1" ] || [ "$tx_in1" = "#" ]; then
  echo "ERROR: Failed to find genesis UTXO after 30 attempts"
  echo "DEBUG: Full UTXO set:"
  cardano-cli latest query utxo --testnet-magic 42 --whole-utxo | head -30
  exit 1
fi

# Define output amounts
tx_out1=1000000000 # new_address utxo 1
tx_out2=1000000000 # new_address utxo 2
tx_out3=1000000000 # partner-chains-node-4 (dave)
tx_out4=1000000000 # partner-chains-node-5 (eve)
tx_out5=1000000000 # one-shot-council
tx_out6=1000000000 # one-shot-technical-committee
tx_out8=1000000000 # one-shot-federated-ops
tx_out5_lovelace=10000000
tx_out5_reward_token="1000000 $reward_token_policy_id.$reward_token_asset_name"
tx_out7=10000000

# Total output without fee
total_output=$((tx_out1 + tx_out2 + tx_out3 + tx_out4 + tx_out5_lovelace + tx_out5 + tx_out6 + tx_out7 + tx_out8))

fee=1000000

# Calculate remaining balance to return to the genesis address
change=$((tx_in_amount - total_output - fee))

# Build the raw transaction
cardano-cli latest transaction build-raw \
  --tx-in $tx_in1 \
  --tx-out "$new_address+$tx_out1" \
  --tx-out "$new_address+$tx_out2" \
  --tx-out "$dave_address+$tx_out3" \
  --tx-out "$new_address+$tx_out5" \
  --tx-out "$new_address+$tx_out6" \
  --tx-out "$new_address+$tx_out8" \
  --tx-out "$eve_address+$tx_out4" \
  --tx-out "$new_address+$change" \
  --tx-out "$new_address+$tx_out5_lovelace+$tx_out5_reward_token" \
  --tx-out "$vfunction_address+$tx_out7" \
  --tx-out-reference-script-file /shared/v-function.script \
  --minting-script-file /shared/reward_token_policy.script \
  --mint "$tx_out5_reward_token" \
  --fee $fee \
  --out-file /data/tx.raw

# Sign the transaction
cardano-cli latest transaction sign \
  --tx-body-file /data/tx.raw \
  --signing-key-file /shared/shelley/genesis-utxo.skey \
  --signing-key-file /keys/funded_address.skey \
  --testnet-magic 42 \
  --out-file /data/tx.signed

cat /data/tx.signed

echo "Submitting transaction..."
cardano-cli latest transaction submit \
  --tx-file /data/tx.signed \
  --testnet-magic 42

echo "Transaction submitted to fund registered candidates and governance authority. Waiting 10 seconds for transaction to process..."
sleep 10
echo "Balance:"

# Query UTXOs at new_address, dave_address, and eve_address
echo "Querying UTXO for new_address:"
cardano-cli latest query utxo \
  --testnet-magic 42 \
  --address $new_address

echo "Querying UTXO for Dave address:"
cardano-cli latest query utxo \
  --testnet-magic 42 \
  --address $dave_address

echo "Querying UTXO for Eve address:"
cardano-cli latest query utxo \
  --testnet-magic 42 \
  --address $eve_address

# Save dynamic values to shared config volume for other nodes to use
echo $new_address > /shared/FUNDED_ADDRESS
echo "Created /shared/FUNDED_ADDRESS with value: $new_address"

echo "Querying and saving the first UTXO details for Dave address to /shared/dave.utxo:"
cardano-cli latest query utxo --testnet-magic 42 --address "${dave_address}" | /shared/busybox awk 'NR>2 { print $1 "#" $2; exit }' > /shared/dave.utxo
echo "UTXO details for Dave saved in /shared/dave.utxo."
cat /shared/dave.utxo

echo "Querying and saving the first UTXO details for Eve address to /shared/eve.utxo:"
cardano-cli latest query utxo --testnet-magic 42 --address "${eve_address}" | /shared/busybox awk 'NR>2 { print $1 "#" $2; exit }' > /shared/eve.utxo
echo "UTXO details for Eve saved in /shared/eve.utxo."
cat /shared/eve.utxo


echo "Fixing permissions for generated files..."
chown $(id -u):$(id -g) /runtime-values/mc.env
chmod u+rw /runtime-values/mc.env

touch /shared/cardano.ready
echo "Cardano chain is ready."
echo "Note: cardano-node logs are written to /data/node.log, not stdout."
echo "  To view: docker exec cardano-node-1 tail -f /data/node.log"

wait
