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

# Reserve release, step 2: stages reserve_logic_v2 as the
# Reserve's logic and promotes it to main through the contracts CLI, signed by the local
# technical authority and council keys in .env. From then on every spend of the Reserve
# forever withdraws from reserve_logic_v2, so the old reserve_logic stops. Then runs the
# Reserve's Init under the same main governance (reserve-init.ts, which the CLI has no
# command for), merging the forever NFT and the Reserve's NIGHT into one UTxO.

set -euo pipefail

CONTRACTS_DIR=/tmp/contracts
RUNTIME_VALUES=/runtime-values
PROMOTED_MARKER="${RUNTIME_VALUES}/reserve-logic-v2-promoted"
INITIALIZED_MARKER="${RUNTIME_VALUES}/reserve-logic-v2-initialized"

if [ -f "$INITIALIZED_MARKER" ]; then
  echo "reserve_logic_v2 already promoted and the Reserve initialized; skipping."
  exit 0
fi
[ -f "${RUNTIME_VALUES}/reserve-logic-v2-registered" ] \
  || { echo "ERROR: reserve_logic_v2 is not registered yet"; exit 1; }

rm -rf "${CONTRACTS_DIR}"
cp -r /contracts /tmp
cp /.env "${CONTRACTS_DIR}"
cp "${RUNTIME_VALUES}"/{aiken.toml,plutus-local.json,contract_blueprint.ts,contract_blueprint_local.ts} \
  "${CONTRACTS_DIR}"
cd "${CONTRACTS_DIR}"
rm -rf node_modules
pnpm install --frozen-lockfile
export PATH="${CONTRACTS_DIR}/node_modules/.bin:${PATH}"
set -a; source .env; set +a

V2_HASH=$(jq -r '.validators[] | select(.title == "reserve_v2.reserve_logic_v2.else") | .hash' plutus-local.json)
[ -n "$V2_HASH" ] && [ "$V2_HASH" != "null" ] || { echo "ERROR: reserve_logic_v2 not in the build"; exit 1; }
echo "=== Promoting reserve_logic_v2 ($V2_HASH) to the Reserve's main logic ==="

# The largest pure-ADA UTxO of the deployer, which pays the fee.
fee_utxo() {
  curl -sf "${KUPO_URL}/matches/${DEPLOYER_ADDRESS}?unspent" \
    | jq -r '[.[] | select(.value.assets == {})] | max_by(.value.coins)
             | "\(.transaction_id) \(.output_index)"'
}

# Runs `just cli $1 ... ` and submits its transaction, retrying on a stale fee UTxO.
governance_tx() {
  local command="$1"; shift
  for attempt in {1..10}; do
    read -r TX_HASH TX_INDEX < <(fee_utxo)
    if [ -n "${TX_HASH}" ] \
      && just cli "$command" -p kupmios --tx-hash "${TX_HASH}" --tx-index "${TX_INDEX}" "$@" \
      && just cli sign-and-submit -p kupmios "deployments/local/${command}-tx.json"; then
      return 0
    fi
    echo "  ${command} failed (attempt $attempt/10); retrying..."
    sleep 6
  done
  return 1
}

if [ ! -f "$PROMOTED_MARKER" ]; then
  governance_tx stage-upgrade -v reserve --new-logic-hash "$V2_HASH" \
    || { echo "ERROR: stage-upgrade failed"; exit 1; }
  governance_tx promote-upgrade -v reserve \
    || { echo "ERROR: promote-upgrade failed"; exit 1; }
  touch "$PROMOTED_MARKER"
  echo "=== reserve_logic_v2 is the Reserve's main logic ==="
fi

echo "=== Init: one Reserve UTxO with the forever NFT and the NIGHT ==="
cp /reserve-init.ts cli/reserve-init.ts
RELEASE_INITIAL_RESERVE_STAR=$(toml get aiken.toml config.local.release_initial_reserve_star)
RELEASE_ANCHOR_POSIX_MS=$(toml get aiken.toml config.local.release_anchor_posix_ms)
export RELEASE_INITIAL_RESERVE_STAR RELEASE_ANCHOR_POSIX_MS
initialized=false
for attempt in {1..10}; do
  read -r TX_HASH TX_INDEX < <(fee_utxo)
  if [ -n "${TX_HASH}" ] \
    && vpx cli/reserve-init.ts "${TX_HASH}" "${TX_INDEX}" \
    && just cli sign-and-submit -p kupmios deployments/local/reserve-init-tx.json; then
    initialized=true
    break
  fi
  echo "  reserve-init failed (attempt $attempt/10); retrying..."
  sleep 6
done
[ "$initialized" = true ] || { echo "ERROR: Init failed"; exit 1; }

# Written last, so it marks only a complete step.
touch "$INITIALIZED_MARKER"
echo "=== The Reserve is initialized ==="
