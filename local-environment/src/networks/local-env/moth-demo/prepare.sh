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

# Prepares the demo's moth wallets, one moth home each under $DEMO_DIR, on local-env's
# network, and funds their Cardano addresses:
#
#   operator  registers the stake pools for Midnight block production   100 ADA
#   dana      stakes ADA with a pool and names where Midnight pays her   500 ADA
#   carol     locks cNIGHT for a pool                                     20 ADA, 1,000,000 cNIGHT
#   rewards   the Midnight wallet of seed 0x..01, paid the pools' rewards (no Cardano keys)
#
# Wallets that exist are kept; funding runs every time, since a restarted local-env is a new
# chain. Run it after start.sh.

set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
source "$HERE/common.sh"

for p in "${PERSONAS[@]}"; do
  mkdir -p "$DEMO_DIR/$p"
  moth_as "$p" config set default-network local >/dev/null
  # local-env compiles its contracts on every start, at this path.
  moth_as "$p" config set cardano-blueprint "$LOCAL_ENV/runtime-values/plutus-local.json" >/dev/null
  # An empty moth home lists no JSON at all, which reads as "not there".
  if moth_as "$p" wallet list -o json 2>/dev/null | jq -e --arg n "$p" 'any(.[]; .name == $n)' >/dev/null 2>&1; then
    echo "$p: wallet exists"
  elif [ "$p" = rewards ]; then
    echo "$REWARDS_SEED" | moth_as "$p" wallet import --seed-hex -n local --name "$p" >/dev/null
    echo "$p: imported seed ${REWARDS_SEED:0:4}…${REWARDS_SEED: -4}"
  else
    # moth shows a new wallet's recovery phrase on the terminal; these are throwaway local-env
    # wallets, and `moth wallet export-phrase` shows it again if ever needed.
    moth_as "$p" wallet generate -n local --name "$p" >/dev/null 2>&1
    echo "$p: wallet created"
  fi
done

"$HERE/fund.sh" "$(cardano_address_of operator)" 100
"$HERE/fund.sh" "$(cardano_address_of dana)" 500
"$HERE/fund.sh" "$(cardano_address_of carol)" 20 1000000

echo
echo "Rewards address (Midnight, seed 0x..01):"
moth_as rewards wallet list -o json 2>/dev/null | jq -r '.[] | select(.name == "rewards") | "  " + .address'
echo "Start each persona's TUI with: $HERE/tui.sh <operator|dana|carol|rewards>"
