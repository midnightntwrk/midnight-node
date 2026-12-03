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

# Opens the moth TUI as one of the demo personas, on local-env's network. Unlock it with the
# demo passphrase ($DEMO_PASSPHRASE, "moth-demo" by default).
#
#   tui.sh <operator|dana|carol|rewards>

set -euo pipefail
source "$(dirname "$0")/common.sh"

P=${1:?persona: operator, dana, carol or rewards}
echo "Passphrase: $DEMO_PASSPHRASE"
MOTH_HOME="$DEMO_DIR/$P" exec $MOTH tui -n local -w "$P"
