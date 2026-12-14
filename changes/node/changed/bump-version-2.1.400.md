#node #runtime #toolkit #runtime-version
# Bump node, runtime and toolkit to 2.1.400

Node, runtime, metadata and toolkit crates move to `2.1.400`, as does
`docs/openrpc.json`, and the runtime `spec_version` to `002_001_400`. This opens
the 2.1.400 line as a runtime release: the runtime and metadata crates move with
the node so the 2.1.400 wasm ships as a runtime upgrade. The toolkit block
fetcher gains a `2.1.400` runtime with its own subxt metadata and keeps decoding
`2.1.300` blocks.
