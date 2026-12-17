#runtime #node #decentralization #staking

# Stake snapshot: each candidate's ADA stake, certificate, delegators and locks

Behind the `decentralization` feature, adds `pallet-snapshot` (pallet index 25) and
`midnight-primitives-snapshot`, which build the NIGHT stake snapshot of each Cardano epoch
(NIGHT Staking on Cardano MIP, revision 774a050, rules 16 to 23), filled in by one
inherent per block that carries Phase 1, Phase 2 or both.

Phase 1: once snapshot `S`'s registration point is final, the inherent carries a
`PoolStakeHeader` for each registered candidate of `S`:

- its ADA stake and number of delegators in the `epoch_stake` of Cardano epoch `S - 2`,
  the stake distribution Ariadne reads for `S`;
- the margin and owners of its latest certificate at the snapshot point, the end of
  `S - 4`, and its status there: `Registered`, or `PoolRetiredOnCardano` when a retirement
  had taken effect or no certificate registered it. A retired pool keeps its header but is
  not a candidate of the snapshot: it gets no rows and no locks. Its NIGHT registration is
  untouched.

The runtime adds each candidate's reward address and fixed cost from the registrations
pallet, so they outlive that pallet's short history.

The runtime accepts the headers only for the next snapshot, taken in order without gaps
from the first complete one, and only if they name exactly that snapshot's registered
candidates. The stake and certificates are checked by every node against its own db-sync,
which must hold the Cardano block the Midnight block names. db-sync stores a margin as a
`float8`; the node takes the reduced fraction of the double's shortest round-trip decimal,
which is the declared margin when the pool declared a decimal of at most 15 significant
digits, and an approximation when it declared another rational, such as `1/3`.

Phase 2: once a snapshot's headers are in, the inherent carries that distribution's rows
for its candidates, one per delegating stake credential, in pages of at most 2,000 that
follow a cursor the runtime keeps (pool, then credential, keys before scripts). The runtime
accepts a page only if it continues the cursor and fits the headers: each pool's rows must
number its delegator count and add up to its ADA stake. Snapshots' rows come in order, and
a newer snapshot's headers may arrive while an older one's rows are still coming in.

Lock pass: once a snapshot's headers are in, each block walks a bounded number of the NIGHT
staking pallet's lock entries (at most 1,000) as of the snapshot point and fixes each
candidate's counting locks and cNIGHT into the snapshot. Locks count only for a registered
candidate whose NIGHT registration node was active at the snapshot point (MIP rule 14). The
pass waits while lock events are not read through that point.

`cnight_weight`: each snapshot `S` fixes, with its headers, the `cnight_weight` that was in
storage at the start of the first block whose Cardano reading reached the end of epoch
`S - 4` (MIP rule 25). The pallet records that value per epoch as the reading advances; a
snapshot older than every record takes the oldest, and an epoch a catch-up skipped takes the
next record. `ada_weight` is fixed the same way. Phase 2 adds each row's
`floor(lovelace × ada_weight)` to its pool and the lock pass each lock's
`floor(cNIGHT × cnight_weight)`; each candidate's virtual stake is the sum of those terms, each
floored before the sum (rule 19).

Delegator payouts and escrow: the lock pass also records, per snapshot, the address each lock
owner's counting address locks name per pool and across all pools. An address lock holds no
cNIGHT; a staking lock, one with cNIGHT, is a payee of its own and names no address for its
owner's ADA share. `SnapshotApi::pool_payees(S, pool)` gives a pool's ADA delegators with where
each one's share goes: the one address its stake credential's address locks for the pool name,
or escrow when it has no such lock or they disagree (NIGHT block rewards MIP). The rows of the
pool's certificate owners are its pledge, not delegators. Escrow balances are kept per stake
credential and released to the one address all of the credential's address locks in a snapshot
name (`SnapshotApi::escrow_release_address`, `escrow_balance`); settlement (`pallet-rewards`)
credits and releases them.

Ready for selection: a snapshot is ready once its headers, its rows and its lock pass are
all in (rule 17). `SnapshotApi::selection_candidates(E)` returns the registered candidates committee
selection takes for Cardano epoch `E`, the epoch of the selecting block's slot: those of snapshot
`E`, or none while it is not ready, leaving out pools retired on Cardano and pools
whose virtual stake is 0 (rule 24). Each comes with its keys from that snapshot's
registration point and its virtual stake saturated to `u64`, selection's stake type.

The headers and rows are stored per snapshot and pool and served by `SnapshotApi::pool_stake`
and `SnapshotApi::stake_rows`, the locks by `SnapshotApi::snapshot_locks`, the weight by
`SnapshotApi::cnight_weight` and `ada_weight`, and each candidate's virtual stake with its header; `SnapshotApi::next_pool_stake` and `next_stake_rows` tell the
node what is due. Committee selection takes its registered candidates from `selection_candidates`, read from
the parent block's state, weighted by virtual stake, so no node reads candidates' stake from its
own db-sync. The snapshot record's
`snapshot_id` is not computed yet. Pruning follows settlement: once the rewards of Cardano
epoch `E` are settled (`pallet-rewards`), every snapshot up to `E` stops being selectable and is
removed, oldest first and only once complete, a bounded number of entries per block; escrow
balances stay. Once a snapshot is removed, the NIGHT staking pallet's spent locks
and the registrations pallet's inactive registrations that no remaining snapshot reads are
removed too, a bounded number per block. Weights are placeholders until the pallet is benchmarked.
