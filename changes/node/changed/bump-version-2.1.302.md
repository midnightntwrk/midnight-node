#node #toolkit
# Bump node and toolkit crates to 2.1.302

Node and toolkit crates move to `2.1.302`, as does `docs/openrpc.json`. The
runtime is not released this time, so its `spec_version` stays at `002_001_300`
and the runtime and metadata crates stay at `2.1.300` (crate version tracks
`spec_version`): a 2.1.302 node runs the 2.1.300 runtime with unchanged
metadata.
