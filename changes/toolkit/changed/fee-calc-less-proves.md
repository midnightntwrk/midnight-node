#toolkit
# Reduce number of proves for transactions contain contract calls

Fee calculation logic now proves the whole tx only once - it first proves the
tx without the fee segment, then calculates the fees via mock-proving, and
merges the result

This is in comparison to the original implementation, which prove txs on each
balancing iteration (between 2-10x for a single tx). The speed-up only affects
transactions that include contract calls.

Pro - simplified fee calculation + faster when contract calls are included.
Con - slight over-calculation of fees, and a slight increase in overall
fees due to the extra segment.

PR: https://github.com/midnightntwrk/midnight-node/pull/2598
