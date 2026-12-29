#node #metrics #babe
# BABE block authoring reports proposer metrics

The AURA and BABE authoring workers now share one block proposer factory. Before, each built its own on the same Prometheus registry, so the second failed to register the proposer metrics and BABE block authoring ran without them.

PR: https://github.com/midnightntwrk/midnight-node/pull/2631
