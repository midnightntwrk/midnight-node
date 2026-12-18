#node #breaking
# Remove the `--filter-deploy-txs` flag and filtering transaction pool

The `--filter-deploy-txs` switch and the `FilteringTransactionPool` wrapper it enabled have been
removed. The node now uses the Substrate transaction pool directly. Passing `--filter-deploy-txs`
is now a CLI error, so drop it from any node invocations before upgrading.

The `gateway_tx_received_total`, `gateway_tx_forwarded_total` and `gateway_tx_denied_total`
Prometheus metrics are no longer exported.

PR: https://github.com/midnightntwrk/midnight-node/pull/2558
