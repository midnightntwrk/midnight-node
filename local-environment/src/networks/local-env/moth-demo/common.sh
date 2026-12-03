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

# What the moth demo scripts share. Sourced, not run. Every value can be overridden from the
# environment.

LOCAL_ENV=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
REPO_ROOT=$(cd "$LOCAL_ENV/../../../.." && pwd)

# The moth CLI, built from a moth-wallet checkout.
MOTH=${MOTH:-"node $HOME/shielded/moth-wallet/packages/cli/bin/moth"}
# One moth home per persona, so each runs its own TUI.
DEMO_DIR=${DEMO_DIR:-$HOME/.moth-demo}
# The passphrase of every demo wallet.
DEMO_PASSPHRASE=${DEMO_PASSPHRASE:-moth-demo}
# The Midnight seed the operators' rewards are paid to: the local faucet wallet 0x..01.
REWARDS_SEED=${REWARDS_SEED:-0000000000000000000000000000000000000000000000000000000000000001}

PERSONAS=(operator dana carol rewards)

CARDANO_IMAGE=${CARDANO_IMAGE:-$(sed -n 's/^CARDANO_IMAGE=//p' "$LOCAL_ENV/../../../.env.default")}
KUPO_URL=${KUPO_URL:-http://localhost:1442}
CNIGHT_UNIT=d2dbff622e509dda256fedbd31ef6e9fd98ed49ad91d5c0e07f68af1.4e49474854
FUNDED_ADDRESS=$(cat "$LOCAL_ENV/configurations/cardano/keys/funded_address.addr")

# moth as a persona: its own home and the demo passphrase.
moth_as() { # <persona> <moth args...>
  local persona=$1
  shift
  MOTH_HOME="$DEMO_DIR/$persona" MOTH_PASSPHRASE="$DEMO_PASSPHRASE" $MOTH "$@"
}

# A persona's Cardano address.
cardano_address_of() { # <persona>
  moth_as "$1" cardano address -n local -w "$1" -o json 2>/dev/null | sed -n 's/.*"address": "\(addr[^"]*\)".*/\1/p'
}

# cardano-cli in the Cardano image, on local-env's node, with the funded wallet's keys.
cardano_cli() { # <bash script>
  docker run --rm --entrypoint /bin/bash -e CARDANO_NODE_SOCKET_PATH=/data/node.socket \
    -v local-env_cardano-node-1-data:/data \
    -v "$LOCAL_ENV/configurations/cardano/keys:/keys:ro" \
    "$CARDANO_IMAGE" -c "$1"
}
