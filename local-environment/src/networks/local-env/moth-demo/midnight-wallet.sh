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

# A Midnight wallet's unshielded NIGHT outputs and what it can still claim, replayed by the
# node toolkit from the archive node: proof that a claim arrived, without the indexer.
#
#   midnight-wallet.sh <persona>       (operator, dana, carol or rewards)

set -euo pipefail
source "$(dirname "$0")/common.sh"

P=${1:?persona}
ADDRESS=$(moth_as "$P" wallet list -o json 2>/dev/null | jq -r --arg n "$P" '.[] | select(.name == $n) | .address')
IMAGE=${MIDNIGHT_NODE_IMAGE:-midnight-node:latest-registrations}
echo "$P: $ADDRESS"
docker run --rm --network local-env_default --entrypoint /midnight-node-toolkit "$IMAGE" \
  show-wallet -q --src-url ws://midnight-node-6:9945 --address "$ADDRESS" 2>/dev/null \
  | jq '{night_utxos: [.utxos[] | {value: (.value / 1000000), id}], claimable_block_rewards: (.claimable_block_rewards / 1000000)}'
