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

# Loads synthetic ADA delegators into local-env's db-sync, so that a stake snapshot carries
# mainnet's volume of Phase 2 rows. Run it on the host; it talks to the `postgres` container.
#
#   snapshot-load.sh [--rows N] [--pools HEX,HEX] [--epoch E] [--force]
#   snapshot-load.sh --watch [--rows N] [--pools HEX,HEX]
#   snapshot-load.sh --remove
#
# --rows    delegators to add per epoch; default 1,290,949, mainnet's at epoch 674
# --pools   cold key hashes of the pools that get them, round robin; default every pool
#           with stake in the epoch. Only a snapshot's registered candidates' rows are read,
#           so other pools' rows add nothing but database size.
# --epoch   the `epoch_stake` epoch to add them to; default the newest one db-sync wrote
# --watch   add them to every new `epoch_stake` epoch as db-sync writes it, until stopped
# --remove  delete every synthetic delegator and its stake, in every epoch
#
# Snapshot S reads the `epoch_stake` of epoch S - 2, and the node counts a pool's delegators
# when it builds S's headers, once S - 2 has ended. Rows added to an epoch after that are
# not in the headers, so the runtime refuses them and S's Phase 2 stalls: hence the newest
# epoch only, unless --force.
#
# A local-env Cardano epoch is 300 one-second slots by default, 50 Midnight blocks or 100,000
# rows of Phase 2. One epoch of mainnet volume takes about 646 blocks to load, and the snapshots after
# it wait behind it; --watch at that volume makes the backlog grow without end.
#
# Each synthetic credential is a key stake address, `e0` and 28 bytes of md5 of its index,
# with the view `snapshot_load_<index>`; its stake is 1 to 33,000 ADA, about mainnet's
# average of 16,600 ADA per delegator.

set -euo pipefail

ROWS=1290949
POOLS=""
EPOCH=""
FORCE=0
MODE=load

while [ $# -gt 0 ]; do
  case "$1" in
    --rows) ROWS="$2"; shift 2 ;;
    --pools) POOLS="$2"; shift 2 ;;
    --epoch) EPOCH="$2"; shift 2 ;;
    --force) FORCE=1; shift ;;
    --watch) MODE=watch; shift ;;
    --remove) MODE=remove; shift ;;
    -h|--help) sed -n '16,41p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

[[ "$ROWS" =~ ^[0-9]+$ ]] || { echo "--rows must be a number" >&2; exit 2; }
[ -z "$EPOCH" ] || [[ "$EPOCH" =~ ^[0-9]+$ ]] || { echo "--epoch must be a number" >&2; exit 2; }
[ -z "$POOLS" ] || [[ "$POOLS" =~ ^[0-9a-fA-F,]+$ ]] || { echo "--pools takes hex hashes" >&2; exit 2; }

psql_() {
  docker exec -i postgres psql -X -q -v ON_ERROR_STOP=1 -U postgres -d cexplorer "$@"
}

newest_epoch() {
  psql_ -At -c "SELECT COALESCE(MAX(epoch_no), -1) FROM epoch_stake"
}

if [ "$MODE" = remove ]; then
  psql_ <<'SQL'
BEGIN;
DELETE FROM epoch_stake
  WHERE addr_id IN (SELECT id FROM stake_address WHERE view LIKE 'snapshot_load_%');
DELETE FROM stake_address WHERE view LIKE 'snapshot_load_%';
COMMIT;
SQL
  echo "Removed the synthetic delegators. A snapshot whose headers counted them stalls."
  exit 0
fi

# Credentials first, once, so every epoch reuses them, as mainnet delegators persist.
ensure_credentials() {
  psql_ -v rows="$ROWS" <<'SQL'
INSERT INTO stake_address (hash_raw, view, script_hash)
SELECT decode('e0' || substr(md5('snapshot-load-a-' || i) || md5('snapshot-load-b-' || i), 1, 56), 'hex'),
       'snapshot_load_' || i,
       NULL
FROM generate_series(1, :rows) AS i
ON CONFLICT DO NOTHING;
SQL
}

# Prints how many rows it added.
load_epoch() {
  local epoch="$1" pools_array="{}"
  if [ -n "$POOLS" ]; then
    pools_array="{$(echo "$POOLS" | tr ',' '\n' | sed 's/^/"\\\\x/; s/$/"/' | paste -sd,)}"
  fi
  psql_ -At -v rows="$ROWS" -v epoch="$epoch" -v pools="$pools_array" <<'SQL'
WITH chosen AS (
  SELECT id FROM pool_hash WHERE hash_raw = ANY(:'pools'::bytea[])
  UNION
  SELECT DISTINCT pool_id FROM epoch_stake
    WHERE epoch_no = :epoch AND cardinality(:'pools'::bytea[]) = 0
    AND addr_id NOT IN (SELECT id FROM stake_address WHERE view LIKE 'snapshot_load_%')
),
pools AS (
  SELECT id, row_number() OVER (ORDER BY id) - 1 AS k, count(*) OVER () AS n FROM chosen
),
credentials AS (
  SELECT id, substring(view from 15)::bigint AS i
  FROM stake_address WHERE view LIKE 'snapshot_load_%'
),
added AS (
  INSERT INTO epoch_stake (addr_id, pool_id, amount, epoch_no)
  SELECT c.id,
         p.id,
         (('x' || substr(md5('snapshot-load-amount-' || c.i), 1, 8))::bit(32)::bigint % 33000 + 1)
           * 1000000,
         :epoch
  FROM credentials c
  JOIN pools p ON p.k = c.i % p.n
  WHERE c.i <= :rows
  ON CONFLICT DO NOTHING
  RETURNING 1
)
SELECT count(*) FROM added;
SQL
}

if [ "$MODE" = load ]; then
  newest=$(newest_epoch)
  [ "$newest" -ge 0 ] || { echo "db-sync has written no epoch_stake yet" >&2; exit 1; }
  epoch="${EPOCH:-$newest}"
  if [ "$epoch" -lt "$newest" ] && [ "$FORCE" -eq 0 ]; then
    echo "Epoch $epoch is older than the newest, $newest: snapshot $((epoch + 2)) may already" \
      "have counted its delegators. Pass --force to add them anyway." >&2
    exit 1
  fi
  ensure_credentials
  added=$(load_epoch "$epoch")
  echo "Added $added synthetic delegators to epoch $epoch: snapshot $((epoch + 2))'s Phase 2" \
    "carries them, about $(( (added + 1999) / 2000 )) blocks of rows."
  exit 0
fi

ensure_credentials
loaded=-1
echo "Adding $ROWS synthetic delegators to each new epoch_stake epoch; Ctrl-C to stop."
while true; do
  newest=$(newest_epoch)
  if [ "$newest" -gt "$loaded" ]; then
    added=$(load_epoch "$newest")
    echo "$(date +%T) epoch $newest: added $added (snapshot $((newest + 2)))"
    loaded="$newest"
  fi
  sleep 5
done
