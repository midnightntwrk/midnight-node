#node #ledger #security
# Check registered intra-tx spends after `well_formed`

The check that refuses a guaranteed input spending a NIGHT output registered for DUST
in the same transaction walked every DUST registration and copied every guaranteed
input and output before `well_formed` ran. Identical elements share storage nodes, so a
transaction of a few KB could hold millions of them and keep validation busy for tens of
seconds, or hold hundreds of MB, before it was refused.

The check now runs after `well_formed` and the guaranteed-execution dry run, on both the
mempool path and the v3 `pre_dispatch` path. A transaction must pass both, so the order
changes which error a bad transaction gets, not whether it is accepted: block validity is
unchanged and the runtime is not touched.

A transaction the check refuses is dropped from the validation caches it now passes
through, so refused transactions cannot evict valid ones.
