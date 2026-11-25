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

# Creates an ADA delegator of a local stake pool: a new payment and stake key pair, a base
# address funded from the funded wallet, and the stake key registered and delegated to the
# pool, all in one transaction. The delegation enters the stake distribution at the next
# epoch boundary and Cardano's epoch_stake (the input of a NIGHT stake snapshot) from then on.
#
#   delegate-stake.sh NAME POOL_DIR LOVELACE
#
# NAME names the delegator: its keys go to /runtime-values/delegators/NAME, and a NAME that
# exists is reused, so the script can run again to top it up (it re-delegates, which is a
# no-op for the same pool). POOL_DIR holds the pool's cold.vkey, as
# configurations/midnight-nodes/midnight-node-N/keys does. LOVELACE goes to the delegator's
# base address. The funded wallet (/keys/funded_address.*) pays it, the stake key deposit
# and the fee. From local-environment/src/networks/local-env:
#
#   docker run --rm --entrypoint /bin/bash -e LANG=C.UTF-8 \
#     -e CARDANO_NODE_SOCKET_PATH=/data/node.socket \
#     -v local-env_cardano-node-1-data:/data -v local-env_shared-volume:/shared \
#     -v "$PWD/runtime-values:/runtime-values" \
#     -v "$PWD/configurations/cardano/keys:/keys:ro" \
#     -v "$PWD/configurations/midnight-nodes/midnight-node-5/keys:/pool:ro" \
#     -v "$PWD/configurations/cardano-utils:/scripts:ro" \
#     "$CARDANO_IMAGE" -c "bash /scripts/delegate-stake.sh alice /pool 900000000"

set -euo pipefail

NAME=${1:?NAME}
POOL_DIR=${2:?POOL_DIR}
LOVELACE=${3:?LOVELACE}
NETWORK_MAGIC=42
BUSYBOX=/shared/busybox
DIR=/runtime-values/delegators/$NAME

mkdir -p "$DIR"
if [ ! -f "$DIR/payment.skey" ]; then
  cardano-cli latest address key-gen \
    --verification-key-file "$DIR/payment.vkey" --signing-key-file "$DIR/payment.skey"
  cardano-cli latest stake-address key-gen \
    --verification-key-file "$DIR/stake.vkey" --signing-key-file "$DIR/stake.skey"
fi
ADDR=$(cardano-cli latest address build --testnet-magic "$NETWORK_MAGIC" \
  --payment-verification-key-file "$DIR/payment.vkey" --stake-verification-key-file "$DIR/stake.vkey")
STAKE_ADDR=$(cardano-cli latest stake-address build --testnet-magic "$NETWORK_MAGIC" \
  --stake-verification-key-file "$DIR/stake.vkey")
STAKE_HASH=$(cardano-cli latest stake-address key-hash --stake-verification-key-file "$DIR/stake.vkey")
echo "$ADDR" > "$DIR/address"
echo "$STAKE_ADDR" > "$DIR/stake.addr"
POOL_ID=$(cardano-cli latest stake-pool id --cold-verification-key-file "$POOL_DIR/cold.vkey" --output-format hex)
WALLET_ADDR=$(cardano-cli latest address build \
  --payment-verification-key-file /keys/funded_address.vkey --testnet-magic "$NETWORK_MAGIC")
echo "Delegator $NAME: stake key $STAKE_HASH, address $ADDR"
echo "Pool:      $POOL_ID"

registered() {
  cardano-cli latest query stake-address-info --testnet-magic "$NETWORK_MAGIC" \
    --address "$STAKE_ADDR" | "$BUSYBOX" grep -q '"address"'
}

# A registered key is only re-delegated; a new one is registered and delegated at once.
if registered; then
  cardano-cli latest stake-address stake-delegation-certificate \
    --stake-verification-key-file "$DIR/stake.vkey" --stake-pool-id "$POOL_ID" \
    --out-file /tmp/delegation.cert
else
  cardano-cli latest stake-address registration-and-delegation-certificate \
    --stake-verification-key-file "$DIR/stake.vkey" --stake-pool-id "$POOL_ID" \
    --key-reg-deposit-amt "$(cardano-cli latest query protocol-parameters \
      --testnet-magic "$NETWORK_MAGIC" | jq -r '.stakeAddressDeposit')" \
    --out-file /tmp/delegation.cert
fi

# The wallet's largest pure-ADA UTxO pays.
FUNDING=$(cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --address "$WALLET_ADDR" \
    --output-text \
  | "$BUSYBOX" awk 'NR>2 && $4=="lovelace" && ($6=="NoDatum" || $6=="TxOutDatumNone") {
      v=$3+0; if (v>m) { m=v; u=$1"#"$2 } } END { print u }')
[ -n "$FUNDING" ] || { echo "ERROR: no pure-ADA UTxO at the funded wallet"; exit 1; }

cardano-cli latest transaction build \
  --testnet-magic "$NETWORK_MAGIC" \
  --tx-in "$FUNDING" \
  --tx-out "${ADDR}+${LOVELACE}" \
  --certificate-file /tmp/delegation.cert \
  --change-address "$WALLET_ADDR" \
  --witness-override 2 \
  --out-file /tmp/tx.raw
cardano-cli latest transaction sign --tx-body-file /tmp/tx.raw \
  --signing-key-file /keys/funded_address.skey --signing-key-file "$DIR/stake.skey" \
  --testnet-magic "$NETWORK_MAGIC" --out-file /tmp/tx.signed
TX=$(cardano-cli latest transaction txid --tx-file /tmp/tx.signed \
  | "$BUSYBOX" grep -oE '[0-9a-f]{64}' | "$BUSYBOX" head -1)
cardano-cli latest transaction submit --tx-file /tmp/tx.signed --testnet-magic "$NETWORK_MAGIC"

for i in {1..60}; do
  if cardano-cli latest query utxo --testnet-magic "$NETWORK_MAGIC" --tx-in "${TX}#0" \
       --output-text | "$BUSYBOX" grep -q "$TX"; then
    echo "=== $NAME delegates $LOVELACE lovelace to pool $POOL_ID (tx $TX) ==="
    cardano-cli latest query stake-address-info --testnet-magic "$NETWORK_MAGIC" --address "$STAKE_ADDR"
    exit 0
  fi
  sleep 2
done
echo "ERROR: $TX submitted but not confirmed within the budget"
exit 1
