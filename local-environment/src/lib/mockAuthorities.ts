// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

import fs from "fs";
import path from "path";
import { spawnSync } from "child_process";

export interface MockAuthoritiesConvertOptions {
  /** Host path to one extracted snapshot node dir (must contain chains/<chainId>/...). */
  nodeDir: string;
  /** Host path where mock-registrations.json + seeds/ will be written. */
  outputDir: string;
  /** Substrate chain id; must match chains/<chainId> inside nodeDir. */
  chainId: string;
  /** Number of validators to materialize. */
  numValidators: number;
  /** mock-authorities docker image (e.g. ghcr.io/shieldedtech/mock-authorities:14cee4b). */
  image: string;
}

// Must be a build that carries the GRANDPA client-side aux-storage rewrite
// (mock-authorities PR #77 "grandpa-finality-storage-fix", merged as 4d8d772).
// Older images (e.g. 0f347c5, 368fd98) only rewrite the runtime Grandpa state
// and rotate the client voter via a ForcedChange digest, which deadlocks the
// substrate GRANDPA voter on >=2.0.0 runtimes: the client set-id freezes below
// the runtime's CurrentSetId, no prevotes are ever counted (not even a node's
// own), and finality stalls forever while AURA keeps producing blocks. 4d8d772
// plants the post-rotation voter set directly in aux storage with the client
// set-id == runtime CurrentSetId, so finality resumes immediately after restart.
//
// Must also carry mock-authorities de2122f (merged as f6cbf91): the fork block
// references a mock-follower main-chain hash instead of the snapshot's real
// Cardano hash. On >=2.x nodes the real hash decodes to a far-future mock block
// number, so peers reject every new block as regressing (midnight-node#2307).
// It is also the first build with `convert --node-dir`, used below.
//
// 14cee4b opens node 2.x databases with parity-db 0.5 (midnight-node-ops#127).
// Older images cannot see a long chain's large `grandpa_voters`, so the fork
// never finalizes. Its fork block also carries the parent's MNSV digest and an
// empty body, without which the indexer cannot decode it.
//
// d08e15f also writes BABE and BEEFY keys and seed files (midnight-node-ops#130),
// without which node 3.0 validators exit at start-up.
const DEFAULT_IMAGE = "ghcr.io/shieldedtech/mock-authorities:d08e15f";

export function defaultMockAuthoritiesImage(): string {
  return process.env.MOCK_AUTHORITIES_IMAGE ?? DEFAULT_IMAGE;
}

/**
 * Runs `mock-authorities convert --node-dir` once against an extracted snapshot,
 * writing mock-registrations.json + seeds/validator-N/{aura,grandpa,cross_chain}.seed
 * into outputDir. The converted dir is then replicated to every node, so
 * validators and non-validators (e.g. boot-node) start from the same fork block.
 * Validator keys come from the seed files; no keystore is written.
 */
export function runMockAuthoritiesConvert(
  opts: MockAuthoritiesConvertOptions,
): void {
  const nodeDir = path.resolve(opts.nodeDir);
  const outputDir = path.resolve(opts.outputDir);

  if (!fs.existsSync(nodeDir)) {
    throw new Error(`mock-authorities: nodeDir does not exist: ${nodeDir}`);
  }

  // The mock-authorities container runs as a non-root appuser and needs to
  // write into outputDir. Pre-create with permissive perms so the bind mount
  // is writable regardless of the container uid.
  fs.mkdirSync(outputDir, { recursive: true });
  spawnSync("chmod", ["a+rwX", outputDir], { stdio: "inherit" });

  console.log(
    `Running mock-authorities convert (chain=${opts.chainId}, validators=${opts.numValidators})`,
  );
  const result = spawnSync(
    "docker",
    [
      "run",
      "--rm",
      "-v",
      `${nodeDir}:/data`,
      "-v",
      `${outputDir}:/out`,
      opts.image,
      "convert",
      "--node-dir",
      "/data",
      "--chain-id",
      opts.chainId,
      "--num-validators",
      String(opts.numValidators),
      "--output-dir",
      "/out",
    ],
    { stdio: "inherit" },
  );

  if (result.status !== 0) {
    throw new Error(
      `mock-authorities convert failed (exit ${result.status}). image=${opts.image}`,
    );
  }

  const registrationsFile = path.join(outputDir, "mock-registrations.json");
  if (!fs.existsSync(registrationsFile)) {
    throw new Error(
      `mock-authorities convert produced no mock-registrations.json at ${registrationsFile}`,
    );
  }
  const seedsDir = path.join(outputDir, "seeds");
  if (!fs.existsSync(seedsDir)) {
    throw new Error(
      `mock-authorities convert produced no seeds/ directory at ${seedsDir}`,
    );
  }
}
