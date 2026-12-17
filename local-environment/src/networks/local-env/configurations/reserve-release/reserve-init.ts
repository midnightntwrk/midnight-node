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

/**
 * Local-env only: the Reserve's Init under reserve_logic_v2, which the contracts CLI has no
 * command for. reserve-release-promote.sh copies this file into the contracts' cli/ directory
 * and runs it with vpx, like `just cli`:
 *
 *   vpx cli/reserve-init.ts <fee tx hash> <fee tx index>
 *
 * Init merges the Reserve's forever-NFT UTxO and its NIGHT UTxO into one Reserve UTxO holding
 * both and the initial ReserveRewardState, and burns the "main" init token that
 * reserve-release-register.sh minted into the deployer wallet. It runs under the main
 * governance of the Reserve's two-stage upgrade: the gov_auth its main datum names, as
 * promote-upgrade is authorized. The
 * transaction is signed with the tech-auth and council keys and written to
 * deployments/local/reserve-init-tx.json for `just cli sign-and-submit`.
 */
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  addressFromValidator,
  AssetId,
  AssetName,
  PaymentAddress,
  PlutusData,
  TransactionOutput,
} from "@blaze-cardano/core";
import { serialize } from "@blaze-cardano/data";
import { Effect, Exit, Layer, Option, Result } from "effect";
import { FetchHttpClient } from "effect/http";
import * as Contracts from "../contract_blueprint";
import { deployerUtxo, planningContext, Provider, scriptUtxos } from "./chain";
import {
  DeployedScripts,
  DeployerAddress,
  envLayer,
  environmentOf,
  loggingLayer,
  Profile,
} from "./config";
import { ContractResolver } from "./contracts/resolver";
import { governanceAuthorityPlan, resolveAuthority } from "./governance/multisig";
import { mainUtxoAt, rawUpgradeStateAt } from "./governance/two-stage";
import { parseTxHash, parseTxIndex, txFilePath } from "./input";
import { Keys } from "./keys";
import { Output } from "./output";
import { compileReported, signAndWrite, signerFor, witnessCount } from "./signing";
import { createRewardAccount, type TxPlan } from "./tx";

const network = "local" as const;

const fail = (message: string) => Effect.fail(new Error(`reserve-init: ${message}`));

const program = Effect.gen(function* () {
  const [hashArg = "", indexArg = ""] = process.argv.slice(2);
  const txHash = yield* Effect.fromResult(
    Result.mapError(parseTxHash(hashArg), (e) => new Error(`tx hash: ${e}`)),
  );
  const txIndex = yield* Effect.fromResult(
    Result.mapError(parseTxIndex(indexArg), (e) => new Error(`tx index: ${e}`)),
  );
  const output = yield* Output;
  const signer = yield* signerFor(true, "both");
  const { networkId } = environmentOf(network);
  const resolver = yield* ContractResolver;
  const blueprint = resolver.contracts("actsOn");
  const instances = yield* blueprint.instances;
  const forever = instances.reserveForever.Script;
  const twoStage = instances.reserveTwoStage.Script;
  const utxosAt = yield* scriptUtxos(
    {
      forever,
      twoStage,
      techAuthForever: instances.techAuthForever.Script,
      councilForever: instances.councilForever.Script,
      threshold: instances.mainGovThreshold.Script,
    },
    networkId,
  );

  // The Reserve's main state names its logic, mitigation logic, auth and mitigation auth.
  const main = yield* mainUtxoAt(utxosAt("twoStage"), twoStage, networkId);
  const [logicHash, mitigationLogicHash, authHash, mitigationAuthHash] =
    yield* rawUpgradeStateAt(main);
  if (mitigationLogicHash !== "" || mitigationAuthHash !== "") {
    return yield* fail("a mitigation logic or mitigation auth is set; not supported here");
  }
  if (authHash !== instances.govAuth.Script.hash()) {
    return yield* fail(`the Reserve's main auth is ${authHash}, not gov_auth`);
  }
  const logic = yield* blueprint
    .scriptByHash(logicHash, "")
    .pipe(
      Effect.catchTag("BlueprintError", () =>
        resolver.contracts("creates").scriptByHash(logicHash, `logic ${logicHash} not found`),
      ),
    );

  // Before Init: the forever-NFT UTxO, with no NIGHT, and one NIGHT UTxO, both at the forever
  // address itself.
  const foreverNft = AssetId(forever.hash());
  const reserveUtxos = utxosAt("forever");
  const state = reserveUtxos.find(
    (u) => u.output().amount().multiasset()?.get(foreverNft) === 1n,
  );
  const night = reserveUtxos.filter((u) => u !== state);
  if (state === undefined) return yield* fail("no forever-NFT UTxO at the Reserve");
  if ((state.output().amount().multiasset()?.size ?? 0) !== 1) {
    return yield* fail("the forever-NFT UTxO already holds NIGHT: Init has run");
  }
  const [nightIn, ...others] = night;
  if (nightIn === undefined || others.length > 0) {
    return yield* fail(`expected one Reserve NIGHT UTxO, found ${night.length}`);
  }
  const nightAssets = [...(nightIn.output().amount().multiasset() ?? new Map()).entries()];
  const [nightAsset, ...otherAssets] = nightAssets;
  if (nightAsset === undefined || otherAssets.length > 0) {
    return yield* fail("the Reserve NIGHT UTxO must hold NIGHT and no other token");
  }
  const [nightId, nightAmount] = nightAsset;
  const initialReserve = BigInt(process.env.RELEASE_INITIAL_RESERVE_STAR ?? "");
  const anchorMs = BigInt(process.env.RELEASE_ANCHOR_POSIX_MS ?? "");
  if (nightAmount < initialReserve) {
    return yield* fail(`the Reserve holds ${nightAmount}, Init needs ${initialReserve}`);
  }
  yield* output.log(`\nInit: ${nightAmount} NIGHT, initial reserve ${initialReserve}, anchor ${anchorMs}`);

  const [techAuthForeverUtxo] = utxosAt("techAuthForever");
  const [councilForeverUtxo] = utxosAt("councilForever");
  const [thresholdUtxo] = utxosAt("threshold");
  if (!techAuthForeverUtxo || !councilForeverUtxo || !thresholdUtxo) {
    return yield* fail("the main authority's forevers or threshold are missing");
  }
  const authority = yield* resolveAuthority(
    { techAuthForeverUtxo, councilForeverUtxo, thresholdUtxo },
    "Main",
    instances.govAuth.Script,
    Option.none(),
  );
  const { address: deployer, utxo: feeUtxo } = yield* deployerUtxo(txHash, txIndex);
  const mainTokenHex = "6d61696e"; // "main"
  const mainToken = AssetId(logic.hash() + mainTokenHex);
  const tokenIn = (yield* (yield* Provider).unspentOutputs(deployer)).find(
    (u) => u.output().amount().multiasset()?.get(mainToken) === 1n,
  );
  if (tokenIn === undefined) return yield* fail('no "main" init token in the deployer wallet');
  const { techAuth, council } = authority.requirements;
  const ctx = yield* planningContext({
    command: "reserve-init",
    environment: network,
    wallet: deployer,
    contracts: yield* blueprint.contracts,
    resolved: {},
  });

  const governance = governanceAuthorityPlan(authority, networkId);
  const initialState = serialize(Contracts.ReserveRewardState, {
    curve_remaining_star: initialReserve,
    cumulative_released_star: 0n,
    next_interval_start_ms: anchorMs,
    paused: false,
  });
  const plan: TxPlan = {
    spends: [
      { utxo: state, redeemer: Option.some(PlutusData.newInteger(0n)) },
      { utxo: nightIn, redeemer: Option.some(PlutusData.newInteger(0n)) },
      { utxo: tokenIn, redeemer: Option.none() },
      { utxo: feeUtxo, redeemer: Option.none() },
    ],
    references: [main, ...governance.references],
    scripts: [forever],
    // The witness mints first: with the Plutus burn ahead of them the builder reports the
    // council witness's native policy as a missing script.
    mints: [
      ...governance.mints,
      {
        policy: logic,
        assets: new Map([[AssetName(mainTokenHex), -1n]]),
        redeemer: Option.some(serialize(Contracts.InitTokenAction, "BurnInitToken")),
      },
    ],
    // The Reserve UTxO first: the forever NFT, all the NIGHT, the initial state, and at least
    // the ADA of both inputs.
    outputs: [
      TransactionOutput.fromCore({
        address: PaymentAddress(addressFromValidator(networkId, forever).toBech32()),
        value: {
          coins: state.output().amount().coin() + nightIn.output().amount().coin(),
          assets: new Map([
            [foreverNft, 1n],
            [nightId, nightAmount],
          ]),
        },
        datum: initialState.toCore(),
      }),
    ],
    withdrawals: [
      {
        rewardAccount: createRewardAccount(logic.hash(), networkId),
        script: logic,
        redeemer: serialize(Contracts.ReserveAction, "Init"),
      },
      ...governance.withdrawals,
    ],
    registrations: [],
    collateral: [],
    metadata: Option.some("reserve-init"),
    feePadding: 50_000n,
    expectedWitnesses: witnessCount(signer, techAuth.required + council.required),
  };
  const tx = yield* compileReported(plan, ctx);
  yield* signAndWrite(
    tx,
    txFilePath({ outputDir: "./deployments", network, outputFile: "reserve-init-tx.json" }),
    signer,
    "Reserve Init Transaction",
  );
});

program.pipe(
  Effect.provide(
    Layer.mergeAll(
      Provider.layer(network, "kupmios"),
      ContractResolver.layer(network),
      Profile.layer(network),
      DeployerAddress.layer(network),
    ),
  ),
  Effect.provide(
    Layer.provideMerge(loggingLayer, Layer.provideMerge(envLayer(".env"), NodeServices.layer)),
  ),
  Effect.provide(
    Layer.mergeAll(FetchHttpClient.layer, Keys.layer, Output.layer, DeployedScripts.layer),
  ),
  Effect.tapCause((cause) => Effect.sync(() => console.error(String(cause)))),
  NodeRuntime.runMain({
    disableErrorReporting: true,
    teardown: (exit, onExit) => onExit(Exit.isSuccess(exit) ? 0 : 1),
  }),
);
