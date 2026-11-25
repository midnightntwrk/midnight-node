#runtime #node #registrations #decentralization

# Read registrations at the registration point and pool terms at the snapshot point

Behind the `decentralization` feature, snapshot `S` now reads registrations at two points,
as revision 774a050 of the NIGHT Staking on Cardano MIP specifies (rule 16):

- which pools are registered candidates, with their cross-chain and session keys, at the
  registration point: the state after the last block of Cardano epoch `S - 2`, the start of
  `S - 1`;
- each candidate's reward address and fixed cost at the snapshot point: the state after the
  last block of `S - 4`, the start of `S - 3`. A pool that had no active node there takes
  those of its node's `Create` (rule 18).

A snapshot is complete once Cardano has been read through a block of `S - 1`, not `S - 3`,
so a new registration or a key change reaches committee selection after one to two Cardano
epochs instead of three to four. The registration record keeps each state's reward address
and fixed cost, and those of its node's `Create`; the node reads them even from a node whose
session keys are malformed. `CandidateRegistrationsApi::active_registrations` returns them
with each candidate.
