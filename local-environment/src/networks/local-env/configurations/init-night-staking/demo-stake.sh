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

# The stake behind the two registered pools that the rewards demo pays, one payee of each kind
# (rewards MIP, Epoch reward split):
#   - alice delegates 900 ADA to node-5 and owns a lock naming node-5: her delegation is paid at
#     the lock's reward address;
#   - bob delegates 500 ADA to node-4 and owns no lock: his delegation is paid into escrow;
#   - a lock of 1,000,000 cNIGHT names node-4: it is paid at its own reward address.
# Runs once register-night-candidates has registered the pools: a lock reads its pool's
# registration node.

set -euo pipefail

# With the pools left unregistered (LOCAL_ENV_MANUAL_REGISTRATION) there is nothing to lock for.
if [ -n "${LOCAL_ENV_MANUAL_REGISTRATION:-}" ]; then
  echo "LOCAL_ENV_MANUAL_REGISTRATION is set: creating no demo stake."
  exit 0
fi

MARKER=/runtime-values/demo-stake-created
NODE4=/pools/midnight-node-4/keys
NODE5=/pools/midnight-node-5/keys
# The unshielded addresses of seeds 0x…a1 and 0x…c0 (toolkit show-address
# --unshielded-user-address-untagged), so their rewards can be claimed.
ALICE_REWARD=cf18e9ae9634e06bc661f615e18a9e1b2db35ef7d9a3b46b00b147a5008a30d1
LOCK_REWARD=48f5b6e9efefdc9ccb330174ba5f07a142e1574dab3435788cc886a1fd5d2f98
LOCK_CNIGHT_STARS=1000000000000

if [ -f "$MARKER" ]; then
  echo "Demo stake already created; skipping."
  exit 0
fi

# The reserve release keeper spends from the same wallet every minute, so a step can lose its
# UTxOs to it and is retried.
retry() {
  for attempt in 1 2 3 4 5; do
    "$@" && return 0
    echo "  failed (attempt $attempt/5); retrying..."
    sleep 10
  done
  return 1
}

retry bash /scripts-utils/delegate-stake.sh alice "$NODE5" 900000000
retry bash /scripts-utils/delegate-stake.sh bob "$NODE4" 500000000
retry env OWNER_DIR=/runtime-values/delegators/alice \
  bash /scripts/create-lock.sh "$NODE5" "$ALICE_REWARD"
retry bash /scripts/create-lock.sh "$NODE4" "$LOCK_REWARD" "$LOCK_CNIGHT_STARS"

touch "$MARKER"
echo "=== Demo stake created ==="
