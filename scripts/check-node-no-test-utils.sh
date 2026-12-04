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

# Fails if the node's normal (non-dev) build graph enables any ledger test-utilities feature.
# Red = test code reaches production; see ledger/helpers/Cargo.toml.
set -euo pipefail
cd "$(dirname "$0")/.."
tree=$(cargo tree -p midnight-node -e normal,features 2>/dev/null)
if hits=$(grep -E 'feature "(test-utilities|test-utils)"' <<<"$tree"); then
	echo "✗ ERR  test-utilities reached the node's normal build graph:" >&2
	sort -u <<<"$hits" | while IFS= read -r line; do printf '       %s\n' "$line"; done >&2
	exit 1
fi
echo "◈ OK   node normal build graph has no test-utilities feature"
