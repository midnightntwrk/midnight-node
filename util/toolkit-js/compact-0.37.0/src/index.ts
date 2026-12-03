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

import {Effect, Layer, Logger, LogLevel} from 'effect';
import {Command, CliConfig} from '@effect/cli';
import {NodeContext, NodeRuntime} from "@effect/platform-node";
import {
    ConfigCompiler,
    deployCommand,
    circuitCommand,
    maintainCommand
} from '@midnightntwrk/compact-js-command/effect';
import Package from '../package.json' with {type: 'json'};

const cli = Command.run(
    Command.make('midnight-node-toolkit-js').pipe(
        Command.withDescription('Provides utilities to execute Compact compiled contracts from the command line.'),
        Command.withSubcommands([
            deployCommand,
            circuitCommand,
            maintainCommand
        ])
    ),
    {
        name: 'Midnight Node Toolkit',
        version: `(with Compact.js version ${Package.dependencies['@midnightntwrk/compact-js']})`,
        executable: 'midnight-node-toolkit-js'
    }
);

// compact-js selects its ledger era per command and defaults to ledger 9. This variant is the ledger 10
// one, so name the era unless the caller already has. The option belongs to the leaf command, hence the
// insertion point after `maintain contract` / `maintain circuit` rather than after `maintain`.
const LEDGER_ERA = String(Package.toolkit.ledgerEra);
const withLedgerEra = (argv: readonly string[]): string[] => {
    const args = [...argv];
    if (args.some((arg) => arg === '--ledger-era' || arg.startsWith('--ledger-era='))) return args;
    const command = args.findIndex((arg, i) => i >= 2 && ['deploy', 'circuit', 'maintain'].includes(arg));
    if (command < 0) return args;
    const leaf = args[command] === 'maintain' && ['contract', 'circuit'].includes(args[command + 1]) ? command + 1 : command;
    args.splice(leaf + 1, 0, '--ledger-era', LEDGER_ERA);
    return args;
};

export const run = () => {
    cli(withLedgerEra(process.argv)).pipe(
        Logger.withMinimumLogLevel(LogLevel.None),
        Effect.provide(Layer.mergeAll(
            ConfigCompiler.layer.pipe(Layer.provideMerge(NodeContext.layer)),
            CliConfig.layer({showBuiltIns: false})
        )),
        NodeRuntime.runMain({disableErrorReporting: false})
    );
};
