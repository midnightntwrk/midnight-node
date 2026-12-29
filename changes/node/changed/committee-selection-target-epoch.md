#node #committee-selection
# Fetch committee selection inputs for the epoch the block selects for

The Ariadne inherent data provider could fetch Cardano inputs (permissioned candidates and epoch
nonce) for a different epoch than the one the block selects a committee for:

- after skipped epochs, it used the epoch before the catch-up rotation;
- in block 1 of a new chain, it used the block's own epoch `E`, while the block selects for
  `E + 1`.

When the two epochs start in different Cardano epochs, the committee was selected from an older
candidate list and nonce. On runtimes with `SessionValidatorManagementApi` version 3 or later,
block proposal and verification now fetch inputs for the epoch returned by
`get_selection_target_epoch`. Older runtimes keep the previous behaviour, so existing blocks
still verify.

Nodes must be upgraded before the runtime upgrade that adds API version 3. Until then, an older
node and an upgraded node can disagree about a block that catches up skipped epochs across a
Cardano epoch boundary.

PR: https://github.com/midnightntwrk/midnight-node/pull/2635
