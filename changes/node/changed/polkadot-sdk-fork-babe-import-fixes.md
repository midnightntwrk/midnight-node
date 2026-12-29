#node #babe #consensus
# Take two BABE block import fixes into the polkadot-sdk fork

The `midnight-polkadot-stable2611` branch of `shieldedtech/polkadot-sdk` now also carries
paritytech/polkadot-sdk#14305 and paritytech/polkadot-sdk#14325, cherry-picked from upstream master:

- BABE picks the fork choice before it changes its epoch data, and retries reading the best block's
  weight, so a block import no longer fails when finality prunes that weight at the same time.
- BABE restores its epoch data whenever the inner import does not import the block, not only when it
  returns an error. Before, an epoch change from a block that was never imported could stay in the
  epoch tree and make imports of its siblings fail.

Both are node-only fixes: block validity does not change.

PR: https://github.com/midnightntwrk/midnight-node/pull/2624
