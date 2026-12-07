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

# Reserve release, step 3: the release keeper. Submits Init once, which writes the
# Reserve's initial ReserveRewardState, then one Release per ended interval, each moving
# release_delta NIGHT from the Reserve to the ICS. Midnight's bridge mirrors every Release
# with DistributeReserve. Runs until stopped.

set -euo pipefail
source /reserve-release/reserve-release-common.sh

for i in {1..300}; do
  [ -f "$PROMOTED_MARKER" ] && break
  echo "Waiting for reserve_logic_v2 to be promoted ($i/300)..."
  sleep 5
done
[ -f "$PROMOTED_MARKER" ] || { echo "ERROR: reserve_logic_v2 was not promoted"; exit 1; }

FACTOR_N=$(local_config release_factor_n)
FACTOR_D=$(local_config release_factor_d)
INTERVAL_MS=$(local_config release_interval_ms)
ANCHOR_MS=$(local_config release_anchor_posix_ms)
INITIAL_STAR=$(local_config release_initial_reserve_star)
SYSTEM_START=$("$BUSYBOX" date -u -D '%Y-%m-%dT%H:%M:%SZ' \
  -d "$(jq -r .systemStart /shared/shelley/genesis.json)" +%s)
echo "=== Reserve release keeper ==="
echo "Reserve: $RESERVE_ADDR   ICS: $ICS_ADDR"
echo "Release: c * $FACTOR_N / $FACTOR_D every $INTERVAL_MS ms from $ANCHOR_MS; initial $INITIAL_STAR"

STATE_IN= STATE_LOVELACE= STATE_DATUM= NIGHT_IN= NIGHT_LOVELACE= NIGHT_STAR= MAIN_REF=
NIGHT_IN_DATUM=()
# Reads the two-stage main UTxO, the Reserve state UTxO and the Reserve NIGHT UTxO.
read_reserve() {
  local two_stage reserve
  two_stage=$(utxos_at "$TWO_STAGE_ADDR")
  MAIN_REF=$(jq -r --arg p "$TWO_STAGE_HASH" --arg n "$MAIN_HEX" \
    'to_entries[] | select(.value.value[$p][$n] == 1) | .key' <<< "$two_stage")
  local logic mitigation
  logic=$(jq -r --arg r "$MAIN_REF" '.[$r].inlineDatum.list[0].bytes' <<< "$two_stage")
  mitigation=$(jq -r --arg r "$MAIN_REF" '.[$r].inlineDatum.list[1].bytes' <<< "$two_stage")
  [ "$logic" = "$V2_HASH" ] || { echo "ERROR: the Reserve's main logic is $logic, not reserve_logic_v2"; exit 1; }
  # A mitigation logic would need a withdrawal of its own in every Reserve spend.
  [ -z "$mitigation" ] || { echo "ERROR: mitigation logic $mitigation is set; not supported here"; exit 1; }

  reserve=$(utxos_at "$RESERVE_ADDR")
  STATE_IN=$(jq -r --arg p "$FOREVER_HASH" 'to_entries[] | select(.value.value[$p][""] == 1) | .key' <<< "$reserve")
  STATE_LOVELACE=$(jq -r --arg r "$STATE_IN" '.[$r].value.lovelace' <<< "$reserve")
  STATE_DATUM=$(jq -c --arg r "$STATE_IN" '.[$r].inlineDatum' <<< "$reserve")
  local night
  night=$(jq -r --arg p "$CNIGHT_POLICY" --arg n "$CNIGHT_NAME_HEX" --arg f "$FOREVER_HASH" \
    '[to_entries[] | select(.value.value[$p][$n] != null and .value.value[$f] == null)] | map(.key) | join(" ")' \
    <<< "$reserve")
  [ "$("$BUSYBOX" wc -w <<< "$night")" -eq 1 ] \
    || { echo "ERROR: expected one Reserve NIGHT UTxO, found: ${night:-none}"; exit 1; }
  NIGHT_IN=$night
  NIGHT_LOVELACE=$(jq -r --arg r "$NIGHT_IN" '.[$r].value.lovelace' <<< "$reserve")
  NIGHT_STAR=$(jq -r --arg r "$NIGHT_IN" --arg p "$CNIGHT_POLICY" --arg n "$CNIGHT_NAME_HEX" \
    '.[$r].value[$p][$n]' <<< "$reserve")
  # The minted NIGHT UTxO has an inline datum; the NIGHT output of a release has none (Reserve
  # MIP, rule 5), and a Plutus V3 script spends it without one.
  if [ "$(jq -r --arg r "$NIGHT_IN" '.[$r].inlineDatum != null' <<< "$reserve")" = true ]; then
    NIGHT_IN_DATUM=(--tx-in-inline-datum-present)
  else
    NIGHT_IN_DATUM=()
  fi
}

# A ReserveRewardState datum: curve_remaining_star, cumulative_released_star,
# next_interval_start_ms, paused (Constr 0 [] for False).
state_datum() {
  printf '{"constructor": 0, "fields": [{"int": %s}, {"int": %s}, {"int": %s}, {"constructor": 0, "fields": []}]}' \
    "$1" "$2" "$3"
}

# ADA for a Reserve output: at least what its input held (the contract's rule) and at least
# 2 ADA, which covers the minimum UTxO of the larger ReserveRewardState datum.
at_least_2_ada() { [ "$1" -gt 2000000 ] && echo "$1" || echo 2000000; }

tip_slot() { cardano-cli latest query tip --testnet-magic "$NETWORK_MAGIC" | jq -r .slot; }

init() {
  echo "--- Init ---"
  [ "$NIGHT_STAR" = "$INITIAL_STAR" ] \
    || { echo "ERROR: the Reserve holds $NIGHT_STAR, Init needs exactly $INITIAL_STAR"; exit 1; }
  local token_in
  token_in=$(utxos_at "$WALLET_ADDR" | jq -r --arg p "$V2_HASH" --arg n "$MAIN_HEX" \
    'to_entries[] | select(.value.value[$p][$n] == 1) | .key')
  [ -n "$token_in" ] || { echo "ERROR: no \"main\" init token in the wallet"; exit 1; }
  state_datum "$INITIAL_STAR" 0 "$ANCHOR_MS" > "$WORK/state-init.json"
  read -r TX_IN COLLATERAL < <(pure_ada_utxos)
  cardano-cli latest transaction build \
    --testnet-magic "$NETWORK_MAGIC" \
    --tx-in "$STATE_IN" \
    --tx-in-script-file "$FOREVER_PLUTUS" --tx-in-inline-datum-present --tx-in-redeemer-file "$UNIT" \
    --tx-in "$token_in" \
    --tx-in "$TX_IN" \
    --tx-in-collateral "$COLLATERAL" \
    --read-only-tx-in-reference "$MAIN_REF" \
    --read-only-tx-in-reference "$NIGHT_IN" \
    --mint "-1 ${V2_HASH}.${MAIN_HEX}" \
    --mint-script-file "$V2_PLUTUS" --mint-redeemer-file "$WORK/burn-init-token.json" \
    --withdrawal "$V2_STAKE_ADDR+0" \
    --withdrawal-script-file "$V2_PLUTUS" --withdrawal-redeemer-file "$WORK/init.json" \
    --tx-out "$RESERVE_ADDR+$(at_least_2_ada "$STATE_LOVELACE") + 1 $FOREVER_HASH" \
    --tx-out-inline-datum-file "$WORK/state-init.json" \
    --change-address "$WALLET_ADDR" \
    --out-file "$WORK/init.raw" \
  && sign_and_submit "$WORK/init.raw" \
  && wait_spent "$STATE_IN"
}

release() {
  local c q s paused
  c=$(jq -r '.fields[0].int' <<< "$STATE_DATUM")
  q=$(jq -r '.fields[1].int' <<< "$STATE_DATUM")
  s=$(jq -r '.fields[2].int' <<< "$STATE_DATUM")
  paused=$(jq -r '.fields[3].constructor' <<< "$STATE_DATUM")
  if [ "$paused" != 0 ]; then
    echo "Releases are paused; waiting."
    sleep 30
    return 0
  fi
  if [ "$c" = 0 ]; then
    echo "The release curve is exhausted; nothing left to release."
    sleep 300
    return 0
  fi
  # The interval [s, s + interval) must have ended by the validity range's lower bound, the
  # start of slot `lower`. Slots are 1 s from systemStart in every era here. The upper bound
  # stays within the 3k/f = 15 slots ahead of the tip that slots convert to POSIX time;
  # beyond them the script context cannot be built and every script fails.
  local ends_ms lower
  ends_ms=$(( s + INTERVAL_MS ))
  lower=$(tip_slot)
  if [ $(( (SYSTEM_START + lower) * 1000 )) -lt "$ends_ms" ]; then
    sleep $(( (ends_ms / 1000) - SYSTEM_START - lower + 1 ))
    return 0
  fi
  local delta night_left
  delta=$(echo "d = ($c * $FACTOR_N + $FACTOR_D - 1) / $FACTOR_D; if (d > $c) d = $c; d" | "$BUSYBOX" bc)
  night_left=$(echo "$NIGHT_STAR - $delta" | "$BUSYBOX" bc)
  state_datum "$(echo "$c - $delta" | "$BUSYBOX" bc)" "$(echo "$q + $delta" | "$BUSYBOX" bc)" \
    "$ends_ms" > "$WORK/state-next.json"
  local night_value="$RESERVE_ADDR+$(at_least_2_ada "$NIGHT_LOVELACE")"
  [ "$night_left" = 0 ] || night_value="$night_value + $night_left $CNIGHT_UNIT"
  echo "--- Release of the interval from $s: $delta STAR (curve $c -> $((c - delta))) ---"
  read -r TX_IN COLLATERAL < <(pure_ada_utxos)
  cardano-cli latest transaction build \
    --testnet-magic "$NETWORK_MAGIC" \
    --tx-in "$STATE_IN" \
    --tx-in-script-file "$FOREVER_PLUTUS" --tx-in-inline-datum-present --tx-in-redeemer-file "$UNIT" \
    --tx-in "$NIGHT_IN" \
    --tx-in-script-file "$FOREVER_PLUTUS" "${NIGHT_IN_DATUM[@]}" --tx-in-redeemer-file "$UNIT" \
    --tx-in "$TX_IN" \
    --tx-in-collateral "$COLLATERAL" \
    --read-only-tx-in-reference "$MAIN_REF" \
    --withdrawal "$V2_STAKE_ADDR+0" \
    --withdrawal-script-file "$V2_PLUTUS" --withdrawal-redeemer-file "$WORK/release.json" \
    --tx-out "$ICS_ADDR+2000000 + $delta $CNIGHT_UNIT" \
    --tx-out-inline-datum-file "$UNIT" \
    --tx-out "$night_value" \
    --tx-out "$RESERVE_ADDR+$(at_least_2_ada "$STATE_LOVELACE") + 1 $FOREVER_HASH" \
    --tx-out-inline-datum-file "$WORK/state-next.json" \
    --invalid-before "$lower" \
    --invalid-hereafter $(( lower + 10 )) \
    --change-address "$WALLET_ADDR" \
    --out-file "$WORK/release.raw" \
  && sign_and_submit "$WORK/release.raw" \
  && wait_spent "$STATE_IN"
}

# Each release pays its fee from the wallet's largest ADA-only UTxO and returns the change to it,
# so that UTxO shrinks by a fee a minute. The wallet's ADA sits mostly in the UTxO holding the
# faucet's cNIGHT, which pure_ada_utxos leaves alone: split some off when it runs low.
KEEPER_FUNDS_LOVELACE=5000000000 # 5,000 ADA, days of releases
KEEPER_LOW_LOVELACE=100000000
ensure_funds() {
  local wallet largest richest
  wallet=$(utxos_at "$WALLET_ADDR")
  largest=$(jq '[.[] | select((.value | length) == 1 and .inlineDatum == null and .datumhash == null)
    | .value.lovelace] | max // 0' <<< "$wallet")
  [ "$largest" -ge "$KEEPER_LOW_LOVELACE" ] && return 0
  richest=$(jq -r '[to_entries[] | select(.value.inlineDatum == null and .value.datumhash == null)]
    | max_by(.value.value.lovelace) | .key' <<< "$wallet")
  echo "--- Splitting $KEEPER_FUNDS_LOVELACE lovelace for release fees off $richest ---"
  cardano-cli latest transaction build \
    --testnet-magic "$NETWORK_MAGIC" \
    --tx-in "$richest" \
    --tx-out "$WALLET_ADDR+$KEEPER_FUNDS_LOVELACE" \
    --tx-out "$WALLET_ADDR+20000000" \
    --change-address "$WALLET_ADDR" \
    --out-file "$WORK/funds.raw" \
  && sign_and_submit "$WORK/funds.raw" \
  && wait_spent "$richest"
}

while true; do
  ensure_funds || { echo "  Splitting funds failed; retrying..."; sleep 6; continue; }
  read_reserve
  if [ "$(jq -r '.fields | length' <<< "$STATE_DATUM")" != 4 ]; then
    init || { echo "  Init failed; retrying..."; sleep 6; }
  else
    release || { echo "  Release failed; retrying..."; sleep 6; }
  fi
done
