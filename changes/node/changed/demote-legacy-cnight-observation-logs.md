#node #logging #cnight
# Quieten cNIGHT observation logs from old runtimes during sync

Released runtimes up to node 1.0.400 (spec `1_000_300`) log ordinary cNIGHT observation data
at `warn` or `error`. Syncing past those blocks floods the node logs, because blocks execute the
runtime stored on chain and a newer node alone did not help.

The node now overrides the `ext_logging_log_version_1` host function. It re-levels these
messages to what current runtimes log, and only when the executing state's
`System::LastRuntimeUpgrade` is at or below `1_000_300`:

- `No valid dust registration for ...` and `No create event for UTXO: ...` go to `trace`.
- `Fatal: Unable to construct CNightGeneratesDustEvent: ...` goes to `debug` for an invalid
  `DustPublicKey` (or a variant hidden by `RuntimeDebug`), and to `warn` otherwise.

Everything else the runtime logs is unchanged. Use `-l pallet_cnight_observation=trace` (or
`pallet_native_token_observation` for 1.0.x blocks) to see them again.

PR: https://github.com/midnightntwrk/midnight-node/pull/2651
Issue: https://github.com/midnightntwrk/midnight-node/issues/1819
