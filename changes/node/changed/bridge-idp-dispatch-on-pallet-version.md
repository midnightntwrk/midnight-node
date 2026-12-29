#node #bridge
# Bridge inherent data provider selects its format by the pallet version

`TokenBridgeInherentDataProvider::new` now picks the inherent data format from
`TokenBridgeIDPRuntimeApi::get_pallet_version`, as its documentation said, instead of from the
runtime API version. The runtime API version is only used to detect whether the bridge pallet is
present. A node facing a pallet version it does not know now fails with
`UnsupportedPalletVersion` instead of building v1 inherent data for it.

`PALLET_VERSION` now documents that it must be bumped whenever the encoding or meaning of the
inherent data changes, even if the runtime API signatures stay the same.

Additionally, enum indices are now explicit by added annotations.

PR: https://github.com/midnightntwrk/midnight-node/pull/2615
