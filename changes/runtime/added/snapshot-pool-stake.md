#runtime #node #decentralization #staking

# Stake snapshot, Phase 1: each candidate's ADA stake and Cardano certificate

Behind the `decentralization` feature, adds `pallet-snapshot` (pallet index 25) and
`midnight-primitives-snapshot`, which build the NIGHT stake snapshot of each Cardano epoch
(NIGHT Staking on Cardano MIP, revision 774a050, rules 16 to 23). This change adds Phase 1.

Once snapshot `S`'s registration point is final, one inherent carries a `PoolStakeHeader`
for each registered candidate of `S`:

- its ADA stake and number of delegators in the `epoch_stake` of Cardano epoch `S - 2`,
  the stake distribution Ariadne reads for `S`;
- the margin and owners of its latest certificate at the snapshot point, the end of
  `S - 4`, and whether Cardano no longer held it as registered there.

The runtime accepts the headers only for the next snapshot, taken in order without gaps
from the first complete one, and only if they name exactly that snapshot's registered
candidates. The stake and certificates are checked by every node against its own db-sync,
which must hold the Cardano block the Midnight block names. db-sync stores a margin as a
`float8`; the node reads it back as the reduced fraction of PostgreSQL's shortest decimal.

The headers are stored per snapshot and pool and served by `SnapshotApi::pool_stake`.
Committee selection does not read them yet, and the delegators' rows (Phase 2) follow
separately. Weights are placeholders until the pallet is benchmarked.
