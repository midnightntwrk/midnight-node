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

# Registers the local pools in the NIGHT registration set, one Create each, after the chain
# has started with its permissioned candidates. Midnight reads the set from Cardano's start,
# so when this runs only decides when the registrations appear, not whether.
#
# NIGHT_REGISTRATION_POOLS names the pools by their node directory under /pools
# (configurations/midnight-nodes). Pools already registered are skipped. Each pool's
# signatures come from sign-night-registrations.sh, which ran before.

set -euo pipefail

for node in ${NIGHT_REGISTRATION_POOLS:-midnight-node-3 midnight-node-4 midnight-node-5}; do
  bash /scripts/create-registration.sh "/pools/${node}/keys" \
    "/runtime-values/night-registration-signatures/${node}.json"
done
echo "=== NIGHT registration candidates registered ==="
