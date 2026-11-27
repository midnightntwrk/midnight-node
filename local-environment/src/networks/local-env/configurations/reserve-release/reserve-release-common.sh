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

# Shared by the cardano-cli steps of the Reserve release (reserve_logic_v2, midnight-reserve-contracts
# docs/transactions/reserve.typ): script files, addresses and UTxO lookups. Sourced, not run.

NETWORK_MAGIC=42
RUNTIME_VALUES=/runtime-values
PLUTUS_JSON="${RUNTIME_VALUES}/plutus-local.json"
CONTRACTS_INFO="${RUNTIME_VALUES}/contracts-info.json"
AIKEN_TOML="${RUNTIME_VALUES}/aiken.toml"
BUSYBOX=/shared/busybox
WORK=/tmp/reserve-release
"$BUSYBOX" mkdir -p "$WORK"

# Markers in runtime-values, one per completed step.
REGISTERED_MARKER="${RUNTIME_VALUES}/reserve-logic-v2-registered"
PROMOTED_MARKER="${RUNTIME_VALUES}/reserve-logic-v2-promoted"

for f in "$PLUTUS_JSON" "$CONTRACTS_INFO" "$AIKEN_TOML"; do
  [ -s "$f" ] || { echo "ERROR: $f missing"; exit 1; }
done

# Writes the validator titled $1 as a cardano-cli text envelope to $2 and prints its hash.
script_file() {
  jq --arg title "$1" \
    '{type: "PlutusScriptV3", description: "", cborHex: (.validators[] | select(.title == $title) | .compiledCode)}' \
    "$PLUTUS_JSON" > "$2"
  local hash
  hash=$(jq -r --arg title "$1" '.validators[] | select(.title == $title) | .hash' "$PLUTUS_JSON")
  [ -n "$hash" ] && [ "$hash" != "null" ] || { echo "ERROR: $1 not in $PLUTUS_JSON" >&2; exit 1; }
  echo "$hash"
}

V2_PLUTUS="$WORK/reserve_logic_v2.plutus"
FOREVER_PLUTUS="$WORK/reserve_forever.plutus"
TWO_STAGE_PLUTUS="$WORK/reserve_two_stage.plutus"
V2_HASH=$(script_file "reserve_v2.reserve_logic_v2.else" "$V2_PLUTUS")
FOREVER_HASH=$(script_file "reserve.reserve_forever.else" "$FOREVER_PLUTUS")
TWO_STAGE_HASH=$(script_file "reserve.reserve_two_stage_upgrade.else" "$TWO_STAGE_PLUTUS")
CNIGHT_POLICY=$(jq -r '.validators[] | select(.title == "test_cnight_no_audit.tcnight_mint_infinite.else") | .hash' "$PLUTUS_JSON")
CNIGHT_NAME_HEX=4e49474854 # "NIGHT", config.local.cnight_name
CNIGHT_UNIT="${CNIGHT_POLICY}.${CNIGHT_NAME_HEX}"
MAIN_HEX=6d61696e        # "main"
STAGING_HEX=73746167696e67 # "staging"

RESERVE_ADDR=$(jq -r '.[] | select(.name == "Reserve Forever") | .address' "$CONTRACTS_INFO")
ICS_ADDR=$(jq -r '.[] | select(.name == "ICS Forever") | .address' "$CONTRACTS_INFO")
TWO_STAGE_ADDR=$(cardano-cli latest address build \
  --payment-script-file "$TWO_STAGE_PLUTUS" --testnet-magic "$NETWORK_MAGIC")
V2_STAKE_ADDR=$(cardano-cli latest stake-address build \
  --stake-script-file "$V2_PLUTUS" --testnet-magic "$NETWORK_MAGIC")
WALLET_ADDR=$(cardano-cli latest address build \
  --payment-verification-key-file /keys/funded_address.vkey --testnet-magic "$NETWORK_MAGIC")
WALLET_SKEY=/keys/funded_address.skey

# Redeemers and the datum of the outputs that need any, in the detailed JSON schema.
UNIT="$WORK/unit.json"
echo '{"constructor": 0, "fields": []}' > "$UNIT"
constr() { echo "{\"constructor\": $1, \"fields\": []}" > "$2"; }
constr 0 "$WORK/mint-init-tokens.json" # InitTokenAction::MintInitTokens
constr 1 "$WORK/burn-init-token.json"  # InitTokenAction::BurnInitToken
constr 0 "$WORK/init.json"             # ReserveAction::Init
constr 1 "$WORK/release.json"          # ReserveAction::Release

# A key of [config.local] in aiken.toml, an integer.
local_config() {
  "$BUSYBOX" awk -v key="$1" '
    /^\[config\.local\]$/ { in_local = 1; next }
    /^\[/ { in_local = 0 }
    in_local && $1 == key && $2 == "=" { print $3; exit }' "$AIKEN_TOML"
}

# The two largest pure-ADA UTxOs of the wallet other than $1: "<funding> <collateral>".
pure_ada_utxos() {
  cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" \
    --address "$WALLET_ADDR" --output-text > "$WORK/wallet_utxos.txt" || true
  "$BUSYBOX" awk -v skip="${1:-}" '
    NR>2 && $4=="lovelace" && ($6=="NoDatum" || $6=="TxOutDatumNone") {
      v=$3+0; ref=$1"#"$2;
      if (ref == skip) next;
      if (v>m1) { m2=m1; u2=u1; m1=v; u1=ref }
      else if (v>m2) { m2=v; u2=ref }
    }
    END { print u1, u2 }' "$WORK/wallet_utxos.txt"
}

# The UTxOs at $1 as cardano-cli's JSON object, keyed by "<tx>#<ix>".
utxos_at() {
  cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --address "$1" --output-json
}

stake_registered() {
  cardano-cli latest query stake-address-info --testnet-magic "$NETWORK_MAGIC" \
    --address "$V2_STAKE_ADDR" 2>/dev/null | "$BUSYBOX" grep -q '"address"'
}

# Signs $1 (a tx body) with the wallet key and submits it.
sign_and_submit() {
  cardano-cli latest transaction sign --tx-body-file "$1" \
    --signing-key-file "$WALLET_SKEY" --testnet-magic "$NETWORK_MAGIC" --out-file "$1.signed" \
  && cardano-cli latest transaction submit --tx-file "$1.signed" --testnet-magic "$NETWORK_MAGIC"
}

# Waits until UTxO $1 has been spent.
wait_spent() {
  local tx="${1%#*}" ix="${1#*#}"
  for i in {1..60}; do
    cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --tx-in "${tx}#${ix}" --output-json \
      | jq -e 'length == 0' > /dev/null && return 0
    sleep 2
  done
  return 1
}
