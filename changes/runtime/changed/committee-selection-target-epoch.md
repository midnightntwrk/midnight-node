#runtime #committee-selection
# Add a runtime API for the committee selection target epoch

`SessionValidatorManagementApi` moves to version 3 and adds `get_selection_target_epoch(slot)`.
It returns the epoch that a block at `slot` selects a committee for. Two cases differ from
`get_next_unset_epoch_number`:

- after skipped epochs, the catch-up session rotation at the start of the block moves the
  target forward;
- block 1 re-stamps the genesis committees with its own epoch `E`, so it selects for `E + 1`.

PR: https://github.com/midnightntwrk/midnight-node/pull/2635
