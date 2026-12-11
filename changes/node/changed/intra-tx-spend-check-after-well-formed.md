#node #ledger
# Check registered intra-tx spends after `well_formed`

The check that refuses a guaranteed input spending a NIGHT output registered for DUST
in the same transaction ran before `well_formed`, on input the ledger had not yet
validated. It now runs after `well_formed` and the guaranteed-execution dry run, on both
the mempool path and the v3 `pre_dispatch` path.

A transaction must pass every check, so the order changes which error a bad transaction
gets, not whether it is accepted: block validity is unchanged and the runtime is not
touched. A transaction the check refuses is removed again from the validation caches it
passed through.
