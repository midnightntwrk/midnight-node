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

# What the delegation lock scripts share: night_staking's script, address, policy and
# withdrawal credential, the lock's owner and its keys, reading a lock, and slots as the
# POSIX times a script sees. Sourced by create-lock.sh, unbond-lock.sh, unlock-*.sh and
# list-locks.sh, which run in the Cardano image with the node socket, /runtime-values,
# /shared (busybox), /res and the funded wallet's keys in /keys.
#
# A lock (midnight-reserve-contracts, validators/night_staking.ak) is one UTxO at the
# script's address holding its token, ADA and maybe cNIGHT, with an inline datum
#
#   DelegationLock { owner, pool_id, reward_address, return_address, unbond_at, attributes }
#
# and every transaction on it withdraws zero from the script's stake credential with a
# StakingAction redeemer: Lock 0, Update 1, Unbond 2, Unlock 3.

source /scripts-registration/night-registration-common.sh

STAKING_TITLE="night_staking.night_staking.else"
STAKING_SCRIPT=/tmp/night_staking.plutus
AIKEN_TOML="${RUNTIME_VALUES}/aiken.toml"

# A value of the local network's config in aiken.toml.
ns_local_config() { # <key>
  "$BUSYBOX" awk -v key="$1" '
    /^\[config\.local\]$/ { in_local = 1; next }
    /^\[/ { in_local = 0 }
    in_local && $1 == key && $2 == "=" { print $3; exit }' "$AIKEN_TOML"
}

# Loads night_staking, cNIGHT's unit, the owner and the time base, after nr_init.
ns_init() {
  nr_init
  jq --arg title "$STAKING_TITLE" \
    '{type: "PlutusScriptV3", description: "", cborHex: (.validators[] | select(.title == $title) | .compiledCode)}' \
    "$PLUTUS_JSON" > "$STAKING_SCRIPT"
  STAKING_HASH=$(jq -r --arg title "$STAKING_TITLE" '.validators[] | select(.title == $title) | .hash' "$PLUTUS_JSON")
  LOCK_ADDR=$(cardano-cli latest address build --payment-script-file "$STAKING_SCRIPT" --testnet-magic "$NETWORK_MAGIC")
  STAKING_STAKE_ADDR=$(cardano-cli latest stake-address build --stake-script-file "$STAKING_SCRIPT" --testnet-magic "$NETWORK_MAGIC")
  CNIGHT_POLICY=$(jq -r '.validators[] | select(.title == "test_cnight_no_audit.tcnight_mint_infinite.else") | .hash' "$PLUTUS_JSON")
  # cNIGHT's asset name is whatever res/local/cnight-config.json says the node observes, as
  # mint-cnight-supply.sh mints it.
  CNIGHT_ASSET_NAME_HEX=$(jq -r '
    # Keep in sync with the copy in mint-cnight-supply/mint-cnight-supply.sh.
    def hexdigit: "0123456789abcdef"[.:.+1];
    .addresses.cnight_asset_name | explode
    | if any(. > 127) then error("cnight_asset_name must be ASCII") else . end
    | map((. / 16 | floor | hexdigit) + (. % 16 | hexdigit)) | join("")' /res/local/cnight-config.json)
  CNIGHT_UNIT="${CNIGHT_POLICY}.${CNIGHT_ASSET_NAME_HEX}"
  UNBONDING_DELAY_MS=$(ns_local_config unbonding_delay_ms)
  [ -n "$UNBONDING_DELAY_MS" ] || { echo "ERROR: no unbonding_delay_ms in $AIKEN_TOML"; exit 1; }
  SYSTEM_START=$("$BUSYBOX" date -u -D '%Y-%m-%dT%H:%M:%SZ' \
    -d "$(jq -r .systemStart /shared/shelley/genesis.json)" +%s)
  ns_owner
}

# The lock's owner: the funded wallet's payment key, or with OWNER_DIR a delegator's stake
# key (demo-stake.sh writes them under /runtime-values/delegators). OWNER_SIGNING_KEYS also
# holds the funded wallet's key, which pays the fee.
ns_owner() {
  OWNER_SIGNING_KEYS=(/keys/funded_address.skey)
  if [ -n "${OWNER_DIR:-}" ]; then
    OWNER_HASH=$(cardano-cli latest stake-address key-hash --stake-verification-key-file "$OWNER_DIR/stake.vkey")
    OWNER_SIGNING_KEYS+=("$OWNER_DIR/stake.skey")
  else
    OWNER_HASH=$(cardano-cli latest address key-hash --payment-verification-key-file /keys/funded_address.vkey)
  fi
}

# A StakingAction redeemer file: Lock 0, Update 1, Unbond 2, Unlock 3.
ns_action() { # <index> -> file
  echo "{\"constructor\": $1, \"fields\": []}" > "/tmp/staking-action-$1.json"
  echo "/tmp/staking-action-$1.json"
}

# The tip's slot, and a slot's start as the POSIX milliseconds a script's validity range
# holds. Slots are 1 s from systemStart in every era here.
ns_tip_slot() { cardano-cli latest query tip --testnet-magic "$NETWORK_MAGIC" | jq -r .slot; }
ns_slot_ms() { echo $(( (SYSTEM_START + $1) * 1000 )); }

# Reads the lock at LOCK_REF into LOCK_VALUE_JSON, LOCK_DATUM (detailed schema JSON),
# LOCK_LOVELACE, LOCK_CNIGHT, LOCK_UNBOND_AT (empty for None) and LOCK_OWNER, and checks it
# is a lock and that the owner's key is the one this run signs with.
ns_load_lock() { # <tx#ix>
  LOCK_REF=$1
  local utxo
  utxo=$(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --tx-in "$LOCK_REF" --output-json \
    | jq --arg ref "$LOCK_REF" '.[$ref] // empty')
  [ -n "$utxo" ] || { echo "ERROR: $LOCK_REF is not an unspent output"; exit 1; }
  [ "$(jq -r .address <<< "$utxo")" = "$LOCK_ADDR" ] \
    || { echo "ERROR: $LOCK_REF is not at night_staking's address $LOCK_ADDR"; exit 1; }
  LOCK_VALUE_JSON=$(jq -c .value <<< "$utxo")
  [ "$(jq -r --arg p "$STAKING_HASH" '.[$p][""] // 0' <<< "$LOCK_VALUE_JSON")" = 1 ] \
    || { echo "ERROR: $LOCK_REF holds no lock token"; exit 1; }
  LOCK_DATUM=$(jq -c '.inlineDatum // empty' <<< "$utxo")
  [ -n "$LOCK_DATUM" ] || { echo "ERROR: $LOCK_REF has no inline datum"; exit 1; }
  LOCK_LOVELACE=$(jq -r .lovelace <<< "$LOCK_VALUE_JSON")
  LOCK_CNIGHT=$(jq -r --arg p "$CNIGHT_POLICY" --arg n "$CNIGHT_ASSET_NAME_HEX" '.[$p][$n] // 0' <<< "$LOCK_VALUE_JSON")
  LOCK_UNBOND_AT=$(jq -r '.fields[4] | if .constructor == 0 then .fields[0].int else empty end' <<< "$LOCK_DATUM")
  LOCK_POOL=$(jq -r '.fields[1].bytes' <<< "$LOCK_DATUM")
  LOCK_REWARD=$(jq -r '.fields[2].bytes' <<< "$LOCK_DATUM")
  [ "$(jq -r '.fields[0].constructor' <<< "$LOCK_DATUM")" = 0 ] \
    || { echo "ERROR: $LOCK_REF is owned by a script; these scripts sign with keys only"; exit 1; }
  LOCK_OWNER=$(jq -r '.fields[0].fields[0].bytes' <<< "$LOCK_DATUM")
  [ "$LOCK_OWNER" = "$OWNER_HASH" ] || {
    echo "ERROR: $LOCK_REF is owned by key $LOCK_OWNER, not $OWNER_HASH;"
    echo "       set OWNER_DIR to the owner's delegator directory, or unset it for the funded wallet"
    exit 1
  }
}

# The lock's value in cardano-cli's --tx-out syntax, without its lovelace.
ns_lock_assets() {
  jq -r 'del(.lovelace) | to_entries
    | map(.key as $p | .value | to_entries[] | "\(.value) \($p)\(if .key == "" then "" else "." + .key end)")
    | join(" + ")' <<< "$LOCK_VALUE_JSON"
}

# The address bytes, in hex, of a Plutus Address in the detailed schema on testnet:
# Address { payment_credential, stake_credential: Option<Inline(credential)> }.
ns_address_hex() { # <address json>
  jq -r '
    def cred: {kind: .constructor, hash: .fields[0].bytes};
    (.fields[0] | cred) as $pay
    | .fields[1] as $stake
    | if $stake.constructor == 1 then
        {header: (if $pay.kind == 0 then "60" else "70" end), rest: $pay.hash}
      elif $stake.fields[0].constructor == 0 then
        ($stake.fields[0].fields[0] | cred) as $s
        | {header: ([["00", "20"], ["10", "30"]][$pay.kind][$s.kind]), rest: ($pay.hash + $s.hash)}
      else error("a pointer stake credential is not supported") end
    | .header + .rest' <<< "$1"
}

# The bech32 return address of the loaded lock, which an Unlock must pay its cNIGHT to.
# cardano-cli cannot build an address from a key hash, so it is RETURN_ADDRESS if set, or
# built from the keys this run knows (the owner's, the funded wallet's), and in either case
# checked byte for byte against the datum.
ns_return_address() {
  local want candidates=() vkey stake_hash stake_args=() candidate
  want=$(ns_address_hex "$(jq -c '.fields[3]' <<< "$LOCK_DATUM")")
  if [ -n "${RETURN_ADDRESS:-}" ]; then
    candidates=("$RETURN_ADDRESS")
  else
    # A stake key's envelope holds the same 32 bytes a payment key's does.
    for vkey in /keys/funded_address.vkey ${OWNER_DIR:+"$OWNER_DIR/payment.vkey" "$OWNER_DIR/stake.vkey"}; do
      [ -f "$vkey" ] || continue
      jq '.type = "PaymentVerificationKeyShelley_ed25519"' "$vkey" > /tmp/return-payment.vkey
      stake_args=()
      if [ "${want:0:1}" = 0 ]; then
        stake_hash=${want:58:56}
        stake_args=(--stake-key-hash "$stake_hash")
      fi
      candidates+=("$(cardano-cli latest address build --payment-verification-key-file /tmp/return-payment.vkey \
        "${stake_args[@]}" --testnet-magic "$NETWORK_MAGIC")")
    done
  fi
  for candidate in "${candidates[@]}"; do
    if [ "$(cardano-cli latest address info --address "$candidate" | jq -r .base16)" = "$want" ]; then
      echo "$candidate"
      return 0
    fi
  done
  echo "ERROR: cannot build the lock's return address (bytes $want); set RETURN_ADDRESS" >&2
  return 1
}

# Builds the Unlock of the loaded lock into /tmp/tx.raw (MIP rules 4, 5 and 7): spends it,
# burns its token and leaves nothing at the address. The arguments come first in the
# transaction's outputs and options: an Unlock of a lock with cNIGHT passes the payout to
# the return address and the validity lower bound.
ns_build_unlock() { # [cardano-cli transaction build options...]
  local unlock funding collateral
  unlock=$(ns_action 3)
  read -r funding collateral < <(nr_wallet_utxos)
  cardano-cli latest transaction build \
    --testnet-magic "$NETWORK_MAGIC" \
    --tx-in "$LOCK_REF" \
    --tx-in-script-file "$STAKING_SCRIPT" \
    --tx-in-inline-datum-present \
    --tx-in-redeemer-file "$unlock" \
    --tx-in "$funding" \
    --tx-in-collateral "$collateral" \
    --withdrawal "${STAKING_STAKE_ADDR}+0" \
    --withdrawal-script-file "$STAKING_SCRIPT" \
    --withdrawal-redeemer-file "$unlock" \
    --mint "-1 ${STAKING_HASH}" \
    --mint-script-file "$STAKING_SCRIPT" \
    --mint-redeemer-file "$unlock" \
    "$@" \
    --required-signer-hash "$OWNER_HASH" \
    --change-address "$WALLET_ADDR" \
    --out-file /tmp/tx.raw
}

# Signs /tmp/tx.raw, submits it and waits until it has spent the loaded lock; prints the
# transaction id last. An Unlock's outputs may go to the funded wallet, whose UTxOs other
# local-env services spend at once, so waiting for an output (nr_sign_submit_wait) can miss
# it; only the owner's transaction spends the lock.
ns_sign_submit_spend_lock() { # <signing key files...>
  local keys=() key tx i
  for key in "$@"; do keys+=(--signing-key-file "$key"); done
  cardano-cli latest transaction sign --tx-body-file /tmp/tx.raw "${keys[@]}" \
    --testnet-magic "$NETWORK_MAGIC" --out-file /tmp/tx.signed
  tx=$(cardano-cli latest transaction txid --tx-file /tmp/tx.signed \
    | "$BUSYBOX" grep -oE '[0-9a-f]{64}' | "$BUSYBOX" head -1)
  cardano-cli latest transaction submit --tx-file /tmp/tx.signed --testnet-magic "$NETWORK_MAGIC" >&2
  for i in {1..60}; do
    if [ "$(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --tx-in "$LOCK_REF" \
          --output-json | jq length)" = 0 ]; then
      echo "$tx"
      return 0
    fi
    sleep 2
  done
  echo "ERROR: $tx submitted but $LOCK_REF not spent within the budget" >&2
  return 1
}
