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

# Reserve release, step 1 (reserve.typ diagram 10): registers reserve_logic_v2's stake
# credential, which every Reserve spend withdraws from once it is the Reserve's logic, and
# mints its "main" and "staging" init tokens into the wallet by spending the seed UTxO
# contract-compiler compiled in (simple-tx output 17).

set -euo pipefail
source /reserve-release/reserve-release-common.sh

if [ -f "$REGISTERED_MARKER" ]; then
  echo "reserve_logic_v2 already registered; skipping."
  exit 0
fi

SEED=$(cat "${RUNTIME_VALUES}/reserve-logic-v2-seed")
echo "=== reserve_logic_v2: credential and init tokens ==="
echo "reserve_logic_v2: $V2_HASH"
echo "Stake address:    $V2_STAKE_ADDR"
echo "Seed UTxO:        $SEED"

CERT_ARGS=()
if stake_registered; then
  echo "Stake credential already registered; minting the init tokens only."
else
  DEPOSIT=$(cardano-cli latest query protocol-parameters --testnet-magic "$NETWORK_MAGIC" \
    | jq -r '.stakeAddressDeposit')
  cardano-cli latest stake-address registration-certificate \
    --stake-script-file "$V2_PLUTUS" --key-reg-deposit-amt "$DEPOSIT" \
    --out-file "$WORK/registration.cert"
  CERT_ARGS=(--certificate-file "$WORK/registration.cert"
    --certificate-script-file "$V2_PLUTUS" --certificate-redeemer-file "$UNIT")
fi

INIT_TOKENS="1 ${V2_HASH}.${MAIN_HEX} + 1 ${V2_HASH}.${STAGING_HEX}"
done_=false
for attempt in {1..15}; do
  read -r TX_IN COLLATERAL < <(pure_ada_utxos "$SEED")
  if [ -z "$TX_IN" ] || [ -z "$COLLATERAL" ]; then
    echo "No two pure-ADA UTxOs at the wallet yet (attempt $attempt/15); waiting..."
    sleep 4
    continue
  fi
  echo "Attempt $attempt/15: funding=$TX_IN collateral=$COLLATERAL"
  if cardano-cli latest transaction build \
      --testnet-magic "$NETWORK_MAGIC" \
      --tx-in "$SEED" \
      --tx-in "$TX_IN" \
      --tx-in-collateral "$COLLATERAL" \
      --mint "$INIT_TOKENS" \
      --mint-script-file "$V2_PLUTUS" \
      --mint-redeemer-file "$WORK/mint-init-tokens.json" \
      "${CERT_ARGS[@]}" \
      --tx-out "$WALLET_ADDR+2000000 + $INIT_TOKENS" \
      --change-address "$WALLET_ADDR" \
      --out-file "$WORK/register.raw" \
    && sign_and_submit "$WORK/register.raw"; then
    done_=true
    break
  fi
  echo "  build or submit failed (stale UTxO?); retrying..."
  sleep 4
done
[ "$done_" = true ] || { echo "ERROR: could not register reserve_logic_v2"; exit 1; }
wait_spent "$SEED" || { echo "ERROR: the seed UTxO was not spent in time"; exit 1; }

# Written last, so it marks only a complete step.
touch "$REGISTERED_MARKER"
echo "=== reserve_logic_v2 registered, init tokens minted ==="
