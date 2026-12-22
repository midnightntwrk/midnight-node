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

# Starts local-env from scratch with its Cardano stake pools but no Midnight registrations
# (LOCAL_ENV_MANUAL_REGISTRATION), and waits until it is ready for the demo: blocks produced,
# the pools' registration signatures written, the Reserve releasing NIGHT.
#
#   start.sh            MIDNIGHT_NODE_IMAGE / TOOLKIT_IMAGE default to midnight-node:latest
#
# WITH_INDEXER=1 also runs midnight-indexer (one image, GraphQL on :8088, indexing from the
# archive node midnight-node-6), which the moth TUI's dashboard syncs balances from; start.sh
# then also waits for it to be healthy. Off by default: the demo does not need it, and
# midnight-wallet.sh shows a wallet's NIGHT instead.
#
# Removes local-env's containers and volumes first: the whole chain starts over.

set -euo pipefail
source "$(dirname "$0")/common.sh"

# Decided before the .envrc files are sourced: they set both images from the git commit.
IMAGE=${MIDNIGHT_NODE_IMAGE:-midnight-node:latest}
TOOLKIT=${TOOLKIT_IMAGE:-$IMAGE}
LOG=${LOG:-$DEMO_DIR/local-env.log}
mkdir -p "$DEMO_DIR"

cd "$REPO_ROOT"
source .envrc >/dev/null 2>&1 || true
cd local-environment
source .envrc >/dev/null 2>&1 || true
export MIDNIGHT_NODE_IMAGE=$IMAGE TOOLKIT_IMAGE=$TOOLKIT LOCAL_ENV_MANUAL_REGISTRATION=1
# DEMO.md's timings are for one-minute Cardano epochs, without the bulk stake.
export LOCAL_ENV_CARDANO_EPOCH_SLOTS=${LOCAL_ENV_CARDANO_EPOCH_SLOTS:-60}
export LOCAL_ENV_BULK_DELEGATORS=${LOCAL_ENV_BULK_DELEGATORS:-0} LOCAL_ENV_BULK_LOCKS=${LOCAL_ENV_BULK_LOCKS:-0}

echo "Stopping and removing any previous local-env..."
npm run stop:local-env >/dev/null 2>&1 || true
docker ps -a --filter label=com.docker.compose.project=local-env -q | xargs -r docker rm -f >/dev/null
docker volume ls -q | grep '^local-env' | xargs -r docker volume rm >/dev/null || true

echo "Starting local-env with $MIDNIGHT_NODE_IMAGE (log: $LOG)..."
if [ "${WITH_INDEXER:-0}" = 1 ]; then RUN=run:local-env-with-indexer; else RUN=run:local-env; fi
nohup npm run "$RUN" > "$LOG" 2>&1 &
RUN_PID=$!

exited() { [ "$(docker inspect "$1" --format '{{.State.Status}} {{.State.ExitCode}}' 2>/dev/null)" = "exited 0" ]; }
for i in $(seq 1 90); do
  if exited sign-night-registrations && exited register-night-candidates && exited demo-stake \
     && docker ps --format '{{.Names}}' | grep -qx reserve-release-keeper \
     && { [ "${WITH_INDEXER:-0}" != 1 ] \
       || [ "$(docker inspect midnight-indexer --format '{{.State.Health.Status}}' 2>/dev/null)" = healthy ]; }; then
    echo "local-env is ready: no pool is registered for Midnight yet."
    echo "Signatures for the registrable pools: $LOCAL_ENV/runtime-values/night-registration-signatures-midnight-node-{4,5}.json"
    exit 0
  fi
  # npm returns once compose is up; a failure before that (an image it cannot pull, a port
  # in use) leaves nothing to wait for.
  if [ -n "$RUN_PID" ] && ! kill -0 "$RUN_PID" 2>/dev/null; then
    wait "$RUN_PID" || { echo "ERROR: npm run $RUN failed; see $LOG"; tail -5 "$LOG"; exit 1; }
    RUN_PID=
  fi
  failed=$(docker ps -a --format '{{.Names}} {{.Status}}' | grep -E 'Exited \([1-9]' || true)
  [ -z "$failed" ] || { echo "ERROR: a local-env service failed:"; echo "$failed"; exit 1; }
  sleep 20
done
echo "ERROR: local-env was not ready within 30 minutes; see $LOG"
exit 1
