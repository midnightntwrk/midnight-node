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

# Midnight's view of the demo: which local pools it admits as registered for the Cardano epoch
# two on (when a new registration first counts), and what the rewards pallet has credited.
#
#   status.sh

set -euo pipefail
source "$(dirname "$0")/common.sh"

POOL4=eb9a6a32ea722df3f2548e07b16345c3cb40cfa3ab013a508b017ab3
POOL5=aa23dc01768ddef9238eddf7e63e3389118df762b0308187844d9743
EPOCH=$(curl -s -X POST -H 'content-type: application/json' localhost:1337 \
  -d '{"jsonrpc":"2.0","method":"queryLedgerState/epoch"}' | jq -r .result)
for E in "$EPOCH" $((EPOCH + 2)); do
  ARG=$(printf '%08x' "$E" | sed 's/\(..\)\(..\)\(..\)\(..\)/\4\3\2\1/')
  R=$(curl -s -H 'Content-Type: application/json' http://127.0.0.1:9933 -d \
    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"state_call\",\"params\":[\"CandidateRegistrationsApi_active_registrations\",\"0x$ARG\"]}" \
    | jq -r '.result // ""')
  echo "Cardano epoch $E: node-4 pool $([[ $R == *$POOL4* ]] && echo registered || echo -), node-5 pool $([[ $R == *$POOL5* ]] && echo registered || echo -)"
done
echo "(A registration made in epoch $EPOCH shows for epoch $((EPOCH + 2)) once epoch $((EPOCH + 1)) has begun.)"
echo
python3 "$LOCAL_ENV/configurations/rewards/rewards-report.py" --epochs 2
