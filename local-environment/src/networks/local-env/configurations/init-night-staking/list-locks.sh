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

# Lists the delegation locks at night_staking: each one's reference, owner, pool, reward
# address, cNIGHT, and whether it is active or unbonding and from when it can be unlocked.
# Owners are named when they are the funded wallet or a delegator under
# /runtime-values/delegators.
#
#   list-locks.sh

set -euo pipefail
source /scripts/night-staking-common.sh

ns_init
NAMES=$(jq -n --arg h "$(cardano-cli latest address key-hash --payment-verification-key-file /keys/funded_address.vkey)" '{($h): "funded wallet"}')
for dir in "$RUNTIME_VALUES"/delegators/*/; do
  [ -f "$dir/stake.vkey" ] || continue
  NAMES=$(jq --arg h "$(cardano-cli latest stake-address key-hash --stake-verification-key-file "$dir/stake.vkey")" \
    --arg n "$(basename "$dir") (OWNER_DIR=${dir%/})" '. + {($h): $n}' <<< "$NAMES")
done

cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --address "$LOCK_ADDR" --output-json \
| jq -r --arg policy "$CNIGHT_POLICY" --arg name "$CNIGHT_ASSET_NAME_HEX" --argjson names "$NAMES" \
    --argjson delay "$UNBONDING_DELAY_MS" '
  to_entries[] | .key as $ref | .value as $u | $u.inlineDatum.fields as $f
  | ($f[0].fields[0].bytes) as $owner
  | ($u.value[$policy][$name] // 0) as $cnight
  | (if $f[4].constructor == 0 then $f[4].fields[0].int else null end) as $unbond_at
  | "\($ref)\n  owner  \($owner[:16])…  \($names[$owner] // "")"
    + "\n  pool \($f[1].bytes[:16])…  reward \($f[2].bytes[:16])…  cNIGHT \($cnight) STAR  \($u.value.lovelace) lovelace"
    + "\n  " + (if $unbond_at == null then
        (if $cnight == 0 then "active; unlock at once: unlock-address-lock.sh"
         else "active; unbond first: unbond-lock.sh" end)
      else "unbonding since \(($unbond_at / 1000) | todate); unlockable from \((($unbond_at + $delay) / 1000) | todate): "
        + (if $cnight == 0 then "unlock-address-lock.sh" else "unlock-cnight-lock.sh" end) end)'
