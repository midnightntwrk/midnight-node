# Partner Chains components

This directory holds the Cardano integration components Midnight took over from the
Partner Chains Toolkit at version 1.8.1. The code is maintained in this repository as part of
the Midnight node; there is no upstream to sync with.

The crates under `toolkit/` are members of the root Cargo workspace and are built and tested
with it:

- `committee-selection` - Ariadne committee selection, its inherents, pallet, runtime API and RPC
- `consensus` - attaches main chain inherent data to block headers and checks it on import
- `sidechain` - sidechain domain types, pallet, slots, main chain hash inherent and RPC
- `bridge` - Cardano to Midnight token bridge pallet and primitives
- `data-sources` - Db-Sync backed and mocked data sources for the components above
- `cli` - the `sidechain-params`, `registration-status`, `ariadne-parameters` and
  `registration-signatures` node subcommands
- `smart-contracts/plutus-data` - Plutus datum types read from Cardano
- `utils` - shared helpers (Plutus encoding, Db-Sync SQL types, Ogmios client, time source)

`docs/` keeps the original Partner Chains design documentation and reports for reference.

## License

Most of the code is distributed under the Apache License 2.0 ([LICENSE](./LICENSE)). Some crates
are distributed under the GPL v3.0 with the "Classpath exception"
([LICENSE-GPL3-with-classpath-exception](./LICENSE-GPL3-with-classpath-exception)); each crate's
`Cargo.toml` states its license.
