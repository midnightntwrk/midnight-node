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

# Runs a delegation lock script of this directory against a running local-env, from the
# host, in the Cardano image with what the scripts read mounted.
#
#   staking.sh [--owner NAME] [--pool N] SCRIPT [ARGS...]
#
#   staking.sh list-locks.sh
#   staking.sh --pool 4 --owner bob create-lock.sh <reward hex> [stars]
#   staking.sh --owner bob unbond-lock.sh <tx#ix>
#   staking.sh --owner bob unlock-cnight-lock.sh <tx#ix>
#   staking.sh unlock-address-lock.sh <tx#ix>
#
# --owner NAME signs as the delegator in runtime-values/delegators/NAME (demo-stake.sh writes
# alice and bob), the lock's owner; without it the funded wallet owns. --pool N mounts
# midnight-node-N's keys at /pool, which create-lock.sh takes as its POOL_DIR (pass /pool).
# RETURN_ADDRESS and NO_WAIT pass through.

set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
LOCAL_ENV=$(cd "$HERE/../.." && pwd)
CARDANO_IMAGE=${CARDANO_IMAGE:-$(sed -n 's/^CARDANO_IMAGE=//p' "$LOCAL_ENV/../../../.env.default")}

ARGS=(-e LANG=C.UTF-8 -e CARDANO_NODE_SOCKET_PATH=/data/node.socket)
while [ $# -gt 0 ]; do
  case "$1" in
    --owner) ARGS+=(-e "OWNER_DIR=/runtime-values/delegators/$2"); shift 2 ;;
    --pool) ARGS+=(-v "$LOCAL_ENV/configurations/midnight-nodes/midnight-node-$2/keys:/pool:ro"); shift 2 ;;
    *) break ;;
  esac
done
SCRIPT=${1:?SCRIPT}; shift
[ -f "$HERE/$SCRIPT" ] || { echo "ERROR: no $SCRIPT in $HERE"; exit 1; }
for var in RETURN_ADDRESS NO_WAIT; do
  [ -z "${!var:-}" ] || ARGS+=(-e "$var=${!var}")
done

# Positional arguments reach the script as "$@" of bash -c.
exec docker run --rm --network local-env_default --entrypoint /bin/bash "${ARGS[@]}" \
  -v local-env_cardano-node-1-data:/data -v local-env_shared-volume:/shared \
  -v "$LOCAL_ENV/runtime-values:/runtime-values" \
  -v "$LOCAL_ENV/configurations/cardano/keys:/keys:ro" \
  -v "$LOCAL_ENV/../../../../res:/res:ro" \
  -v "$LOCAL_ENV/configurations/init-night-registration:/scripts-registration:ro" \
  -v "$HERE:/scripts:ro" \
  "$CARDANO_IMAGE" -c 'script=$1; shift; bash "/scripts/$script" "$@"' bash "$SCRIPT" "$@"
