#runtime #consensus #governance
# Check committee and governance inherents the same way they are authored

Inherent verification runs on the parent state, before the block's `on_initialize`, while
the author builds inherents after it. Checks that depend on chain state now run in dispatch
or `on_finalize` instead.

- Committee selection: new `keep_committee` inherent stores the queued committee when no
  committee can be selected. `check_inherent` checks only the inherent data. A block that
  ends without a next committee panics in `on_finalize`, replacing `is_inherent_required`.
- `update_d_parameter` takes effect at the end of the block (`PendingDParameter`).
- Federated authority: `reset_members` ignores duplicated members, like `create_inherent`,
  and is required whenever the inherent data holds a valid observation.

PR: https://github.com/midnightntwrk/midnight-node/pull/2604
