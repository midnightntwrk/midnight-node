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

# Sends ADA, and optionally cNIGHT, from local-env's funded wallet to a Cardano address.
#
#   fund.sh <address> <ADA> [cNIGHT]        e.g. fund.sh addr_test1… 100 1000000
#
# The ADA comes from the funded wallet's largest ADA-only UTxO; cNIGHT from its largest cNIGHT
# UTxO, the rest of which returns to it. reserve-release-keeper spends from the same wallet every
# minute, so a step that loses an input to it is retried.

set -euo pipefail
source "$(dirname "$0")/common.sh"

TO=${1:?address}
ADA=${2:?ADA}
CNIGHT=${3:-0}
LOVELACE=$((ADA * 1000000))
STARS=$((CNIGHT * 1000000))

for attempt in 1 2 3 4 5 6; do
  UTXOS=$(curl -sf "$KUPO_URL/matches/$FUNDED_ADDRESS?unspent" || echo '[]')
  ADA_IN=$(jq -r '[.[] | select(.value.assets == {})] | max_by(.value.coins)
    | .transaction_id + "#" + (.output_index | tostring)' <<< "$UTXOS")
  CNIGHT_IN=$(jq -r --arg u "$CNIGHT_UNIT" '[.[] | select((.value.assets[$u] // 0) > 0)] | max_by(.value.assets[$u])
    | .transaction_id + "#" + (.output_index | tostring)' <<< "$UTXOS")
  if [ -n "$ADA_IN" ] && [ "$ADA_IN" != "null#null" ] && cardano_cli "
    set -e
    INS=(--tx-in $ADA_IN)
    OUTS=(--tx-out '$TO+$LOVELACE')
    if [ $STARS -gt 0 ]; then
      TOTAL=\$(cardano-cli latest query utxo --testnet-magic 42 --tx-in $CNIGHT_IN --output-json \
        | jq -r '.[].value[\"${CNIGHT_UNIT%%.*}\"][\"${CNIGHT_UNIT#*.}\"]')
      [ \"\$TOTAL\" -ge $STARS ] || { echo 'The funded wallet holds too little cNIGHT in one UTxO.' >&2; exit 1; }
      INS+=(--tx-in $CNIGHT_IN)
      OUTS=(--tx-out '$TO+$LOVELACE + $STARS $CNIGHT_UNIT'
        --tx-out \"$FUNDED_ADDRESS+2000000 + \$((TOTAL - $STARS)) $CNIGHT_UNIT\")
    fi
    cardano-cli latest transaction build --testnet-magic 42 \"\${INS[@]}\" \"\${OUTS[@]}\" \
      --change-address $FUNDED_ADDRESS --out-file /tmp/tx.raw >/dev/null
    cardano-cli latest transaction sign --tx-body-file /tmp/tx.raw \
      --signing-key-file /keys/funded_address.skey --testnet-magic 42 --out-file /tmp/tx.signed
    cardano-cli latest transaction submit --testnet-magic 42 --tx-file /tmp/tx.signed >/dev/null 2>&1
  "; then
    if [ "$STARS" -gt 0 ]; then echo "Sent $ADA ADA and $CNIGHT cNIGHT to $TO"; else echo "Sent $ADA ADA to $TO"; fi
    exit 0
  fi
  echo "  funding failed (attempt $attempt/6), the input was probably spent; retrying..." >&2
  sleep 8
done
echo "ERROR: could not fund $TO" >&2
exit 1
