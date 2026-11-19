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

# Replaces the permissioned candidates on the running local Cardano with the ones in
# /permissioned-candidates-config.json (res/local/permissioned-candidates-config.json), the
# first CARDANO_PERMISSIONED_CANDIDATES of them as compile-contracts.sh deploys them:
# `change-federated-ops` rewrites the Federated Ops Forever datum, which Midnight reads as
# its permissioned candidates, signed by both governance authorities, and
# `sign-and-submit` submits it. Committees use the new list about two Cardano epochs later.
#
# Runs in the contract-compiler image, on the build the deploy left in /runtime-values
# (there is no deployed-scripts record for local, so the CLI acts on the build). From
# local-environment/src/networks/local-env, with the environment of a local-env run:
#
#   docker compose --env-file ../../../.env.default -f docker-compose.yml run --rm --no-deps \
#     -v ./configurations/contract-compiler/update-permissioned-candidates.sh:/update.sh:ro \
#     --entrypoint /bin/bash contract-compiler /update.sh

set -euo pipefail

CONTRACTS_DIR=/tmp/contracts
RUNTIME_VALUES=/runtime-values

[ -f "${RUNTIME_VALUES}/plutus-local.json" ] \
  || { echo "ERROR: no contracts build in ${RUNTIME_VALUES}; start local-env first"; exit 1; }

# A writable copy of the contracts with the deployed build in place.
rm -rf "${CONTRACTS_DIR}"
cp -r /contracts /tmp
cp /.env "${CONTRACTS_DIR}"
cp "${RUNTIME_VALUES}"/{aiken.toml,plutus-local.json,contract_blueprint.ts,contract_blueprint_local.ts} \
  "${CONTRACTS_DIR}"
cd "${CONTRACTS_DIR}"
rm -rf node_modules
pnpm install --frozen-lockfile
export PATH="${CONTRACTS_DIR}/node_modules/.bin:${PATH}"

# The format the contracts CLI parses, as compile-contracts.sh builds it.
CANDIDATES=$(jq --arg n "${CARDANO_PERMISSIONED_CANDIDATES:-}" \
  '.initial_permissioned_candidates | if $n == "" then . else .[0:($n | tonumber)] end' \
  /permissioned-candidates-config.json)
export PERMISSIONED_CANDIDATES=$(sed 's/"//g' <<< "$CANDIDATES" | sed -E 's/:[[:space:]]*0x/:/g')
echo "New permissioned candidates: $(jq length <<< "$CANDIDATES")"

# The fee: the deployer's largest pure-ADA UTxO.
set -a; source .env; set +a
read -r TX_HASH TX_INDEX < <(curl -sf "${KUPO_URL}/matches/${DEPLOYER_ADDRESS}?unspent" \
  | jq -r '[.[] | select(.value.assets == {})] | max_by(.value.coins)
           | "\(.transaction_id) \(.output_index)"')
[ -n "${TX_HASH}" ] || { echo "ERROR: no pure-ADA UTxO at ${DEPLOYER_ADDRESS}"; exit 1; }
echo "Fee UTxO: ${TX_HASH}#${TX_INDEX}"

just cli change-federated-ops -p kupmios --tx-hash "${TX_HASH}" --tx-index "${TX_INDEX}"
just cli sign-and-submit -p kupmios deployments/local/change-federated-ops-tx.json
echo "=== Permissioned candidates updated ==="
