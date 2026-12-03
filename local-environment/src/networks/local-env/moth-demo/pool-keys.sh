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

# What registering a local stake pool for Midnight needs, for midnight-node-N's pool: its id, its
# node's signatures file (written by sign-night-registrations) and its cold key, to paste at the
# moth prompt. Only nodes 4 and 5 can register: the cross-chain keys of nodes 1 to 3 are reserved
# for the permissioned candidates.
#
#   pool-keys.sh <4|5>

set -euo pipefail
source "$(dirname "$0")/common.sh"

N=${1:?node number, 4 or 5}
KEYS="$LOCAL_ENV/configurations/midnight-nodes/midnight-node-$N/keys"
POOL=$(docker run --rm -v "$KEYS:/k:ro" --entrypoint cardano-cli "$CARDANO_IMAGE" \
  latest stake-pool id --cold-verification-key-file /k/cold.vkey --output-format hex)
echo "Pool (midnight-node-$N):  $POOL"
echo "Signatures file:        $LOCAL_ENV/runtime-values/night-registration-signatures-midnight-node-$N.json"
echo "Cold key (paste at the moth prompt; a test key of local-env, never print a real one):"
echo "  $(jq -r '.cborHex[4:]' "$KEYS/cold.skey")"
