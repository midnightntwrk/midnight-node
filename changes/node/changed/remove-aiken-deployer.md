#cardano #node-image
# Remove aiken-deployer

Removed the `aiken-deployer` tool, which the node image also shipped as `/aiken-deployer`. The
`midnight-reserve-contracts` CLI deploys the governance contracts, and local-env already uses it.

PR: https://github.com/midnightntwrk/midnight-node/pull/2667
