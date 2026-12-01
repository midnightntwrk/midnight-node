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

# Unlocks a reward-address lock, one that holds no cNIGHT and only names where an ADA
# delegator's share is paid: an `Unlock` (MIP rule 4). It needs no unbond and no wait, and
# its ADA returns to the funded wallet, which paid it. Midnight stops paying the owner's
# delegation to the lock's reward address once the snapshots no longer see the lock; until
# a new lock names an address, the share goes to escrow.
#
#   unlock-address-lock.sh LOCK_REF
#
# The owner signs, the funded wallet or, with OWNER_DIR, a delegator's stake key. Run it as
# create-lock.sh is run, or through staking.sh.

set -euo pipefail
source /scripts/night-staking-common.sh

ns_init
ns_load_lock "${1:?LOCK_REF}"
[ "$LOCK_CNIGHT" -eq 0 ] || {
  echo "ERROR: $LOCK_REF holds $LOCK_CNIGHT STAR of cNIGHT; unbond it (unbond-lock.sh), then"
  echo "       unlock it with unlock-cnight-lock.sh after the unbonding delay"
  exit 1
}

echo "Unlock: address lock $LOCK_REF (pool $LOCK_POOL, reward $LOCK_REWARD)"
ns_build_unlock
UNLOCK_TX=$(ns_sign_submit_spend_lock "${OWNER_SIGNING_KEYS[@]}")
echo "=== unlocked $LOCK_REF in $UNLOCK_TX ==="
