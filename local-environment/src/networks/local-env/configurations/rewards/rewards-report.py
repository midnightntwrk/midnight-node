#!/usr/bin/env python3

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

"""Block rewards of a local-env chain built with the `decentralization` feature.

Reads pallet-rewards' RewardsApi and pallet-c2m-bridge's ReserveReleaseApi over a node's RPC
and prints the reward Reserve, each Cardano epoch's split, and what every reward address has
been credited. Amounts are in NIGHT.

    python3 rewards-report.py [--url http://127.0.0.1:9933] [--epochs N]
"""

import argparse
import json
import urllib.request

STAR_PER_NIGHT = 1_000_000

# The local-env demo's reward addresses (create-registration.sh, demo-stake.sh).
NAMES = {
    "cf18e9ae9634e06bc661f615e18a9e1b2db35ef7d9a3b46b00b147a5008a30d1": "alice (seed 0x…a1), delegator of node-5",
    "cb8dd4113280370f5a727f92d9ba574097f4efbd8a641d77e92d275a27f61f83": "bob (seed 0x…b0), delegator of node-4",
    "48f5b6e9efefdc9ccb330174ba5f07a142e1574dab3435788cc886a1fd5d2f98": "cNIGHT lock on node-4 (seed 0x…c0)",
    "cedf5ee023d7a4590ea94b112ded9c355f52f9addb0280b95916c3d50e4f5ffa": "operator of node-5 (seed 0x…05)",
}


class Reader:
    def __init__(self, data):
        self.b, self.i = data, 0

    def take(self, n):
        out = self.b[self.i : self.i + n]
        self.i += n
        return out

    def int(self, n):
        return int.from_bytes(self.take(n), "little")

    def compact(self):
        mode = self.b[self.i] & 3
        if mode == 0:
            return self.int(1) >> 2
        if mode == 1:
            return self.int(2) >> 2
        if mode == 2:
            return self.int(4) >> 2
        return self.int((self.int(1) >> 2) + 4)

    def option(self, read):
        return read() if self.int(1) else None

    def vec(self, read):
        return [read() for _ in range(self.compact())]


def call(url, method, params=""):
    body = json.dumps(
        {"jsonrpc": "2.0", "id": 1, "method": "state_call", "params": [method, "0x" + params]}
    ).encode()
    request = urllib.request.Request(url, body, {"Content-Type": "application/json"})
    response = json.load(urllib.request.urlopen(request))
    if "error" in response:
        raise SystemExit(f"{method}: {response['error']}")
    return Reader(bytes.fromhex(response["result"][2:]))


def night(star):
    return f"{star / STAR_PER_NIGHT:,.6f}"


def split(r):
    fields = ["producer_total", "fixed_cost"]
    out = {f: r.int(16) for f in fields}
    out["margin"] = (r.int(8), r.int(8))
    for f in ["operator_cut", "shared", "stake", "pledge", "delegators", "locks", "remainder", "operator"]:
        out[f] = r.int(16)
    return out


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", default="http://127.0.0.1:9933")
    parser.add_argument("--epochs", type=int, default=5, help="how many recent epochs to show")
    args = parser.parse_args()

    r = call(args.url, "RewardsApi_rewards_state")
    outstanding, drawn, treasury_paid = r.int(16), r.int(16), r.int(16)
    open_epoch = r.option(lambda: r.int(4))
    closed = r.vec(lambda: r.int(4))
    unassigned = call(args.url, "ReserveReleaseApi_unassigned_released").int(16)

    print("Reward Reserve")
    print(f"  outstanding (B_o)        {night(outstanding)}")
    print(f"  drawn by blocks (D)      {night(drawn)}")
    print(f"  released, not settled    {night(unassigned)}")
    print(f"  paid to the treasury     {night(treasury_paid)}")
    print(f"  open epoch {open_epoch}, closed awaiting settlement {closed}")

    if open_epoch is not None:
        first = max(0, open_epoch - args.epochs)
        for epoch in range(first, open_epoch + 1):
            r = call(args.url, "RewardsApi_epoch_rewards", epoch.to_bytes(4, "little").hex())
            treasury = r.int(16)
            pools = r.vec(lambda: (r.take(28).hex(), r.int(16), r.option(lambda: split(r))))
            if not pools and not treasury:
                continue
            print(f"\nCardano epoch {epoch}: treasury {night(treasury)}")
            for pool, total, s in pools:
                print(f"  pool {pool[:8]}…  produced {night(total)}")
                if s:
                    print(
                        f"    fixed cost {night(s['fixed_cost'])}, margin {s['margin'][0]}/{s['margin'][1]}: "
                        f"operator {night(s['operator'])} (cut {night(s['operator_cut'])}, "
                        f"remainder {night(s['remainder'])}), delegators {night(s['delegators'])}, "
                        f"locks {night(s['locks'])}; stake {s['stake']:,} of which pledge {s['pledge']:,}"
                    )
                elif epoch != open_epoch:
                    print("    not split yet")

    r = call(args.url, "RewardsApi_credited_rewards")
    credited = r.vec(lambda: (r.take(32).hex(), r.int(16)))
    print("\nCredited by settlement")
    for address, amount in sorted(credited, key=lambda c: -c[1]):
        name = NAMES.get(address)
        if name is None and address.startswith("00000000"):
            name = f"operator of pool {address[8:16]}…"
        print(f"  {address[:16]}…  {night(amount):>20}  {name or ''}")


if __name__ == "__main__":
    main()
