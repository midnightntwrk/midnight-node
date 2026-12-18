#node

# Remove unused Partner Chains code and upstream project files

Removes Partner Chains code that the Midnight node never runs:

- the `ariadne-simulator` and `partner-chains-data-sources-cli` binaries;
- the `candidate-source` feature of `partner-chains-db-sync-data-sources`. The node reads
  candidates through its own `CandidatesDataSourceImpl` in `midnight-primitives-mainchain-follower`;
- key parameter types in `cli-commands` that no subcommand parses;
- the constructors in the Db-Sync and mock data source crates that read their configuration
  from environment variables. The node builds those data sources from its own config.

Also removes the upstream project files left in `partner-chains/`: changelog, contribution and
security policies pointing at `input-output-hk/partner-chains`, the Nix flake, release and
license-check scripts, `cargo-deny`, toolchain and formatter configs that the root workspace
overrides, a dead `.envrc` and an unused mock registrations file. The README now describes the
directory as Midnight-maintained code. `docs/` is kept.

The node's CLI and runtime behaviour do not change.

PR:
Issue:
