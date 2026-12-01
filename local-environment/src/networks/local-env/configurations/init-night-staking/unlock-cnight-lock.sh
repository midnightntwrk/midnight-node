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

# Unlocks an unbonding cNIGHT lock: an `Unlock` (MIP rule 4). Its validity interval starts
# no earlier than `unbond_at` plus the unbonding delay (unbonding_delay_ms, four Cardano
# epochs), and its first output returns the cNIGHT to the lock's return address with the
# lock's ADA. Waits for the delay to pass unless NO_WAIT is set.
#
#   unlock-cnight-lock.sh LOCK_REF   (the unbonding lock unbond-lock.sh printed)
#
# The return address is built from the owner's keys and checked against the datum; set
# RETURN_ADDRESS (bech32) for any other. The owner signs, the funded wallet or, with
# OWNER_DIR, a delegator's stake key. Run it as create-lock.sh is run, or through staking.sh.

set -euo pipefail
source /scripts/night-staking-common.sh

ns_init
ns_load_lock "${1:?LOCK_REF}"
[ "$LOCK_CNIGHT" -gt 0 ] || {
  echo "ERROR: $LOCK_REF holds no cNIGHT; unlock it at once with unlock-address-lock.sh"
  exit 1
}
[ -n "$LOCK_UNBOND_AT" ] || { echo "ERROR: $LOCK_REF is not unbonding; run unbond-lock.sh first"; exit 1; }
RETURN_TO=$(ns_return_address)

# The lower bound is a slot start: the first at or after unbond_at + the delay.
EARLIEST_MS=$(( LOCK_UNBOND_AT + UNBONDING_DELAY_MS ))
EARLIEST_SLOT=$(( (EARLIEST_MS + 999) / 1000 - SYSTEM_START ))
TIP=$(ns_tip_slot)
if [ "$TIP" -lt "$EARLIEST_SLOT" ]; then
  [ -z "${NO_WAIT:-}" ] || { echo "ERROR: unlockable in $(( EARLIEST_SLOT - TIP )) s"; exit 1; }
  echo "Waiting $(( EARLIEST_SLOT - TIP )) s for the unbonding delay to pass..."
  while [ "$(ns_tip_slot)" -lt "$EARLIEST_SLOT" ]; do sleep 5; done
fi
LOWER=$(ns_tip_slot)

echo "Unlock: cNIGHT lock $LOCK_REF, $LOCK_CNIGHT STAR and $LOCK_LOVELACE lovelace to $RETURN_TO"
ns_build_unlock \
  --tx-out "${RETURN_TO}+${LOCK_LOVELACE} + ${LOCK_CNIGHT} ${CNIGHT_UNIT}" \
  --invalid-before "$LOWER"
UNLOCK_TX=$(ns_sign_submit_spend_lock "${OWNER_SIGNING_KEYS[@]}")
echo "=== unlocked $LOCK_REF: cNIGHT returned in ${UNLOCK_TX}#0 ==="
