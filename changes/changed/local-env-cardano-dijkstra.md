#local-env #cardano
# local-env forks to Cardano Dijkstra

local-env now runs cardano-node 12.0.1 and the matching db-sync. The chain starts in Conway,
where Ogmios and Kupo deploy the contracts, and forks to Dijkstra at epoch 5, about five
minutes in. Ogmios 7.0.0 and Kupo 2.12.0 cannot follow the fork and stop there. The new
`cardano-submit-api` service accepts transactions in both eras.

PR: https://github.com/midnightntwrk/midnight-node/pull/2662
Issue: https://github.com/midnightntwrk/midnight-node/issues/2467
