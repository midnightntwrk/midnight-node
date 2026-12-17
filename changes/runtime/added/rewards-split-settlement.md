#runtime #decentralization #rewards

# Split each Cardano epoch's block rewards and settle them in bounded chunks

With the `decentralization` feature, the new `pallet-rewards` (index 26) implements the Native
NIGHT Block Production Rewards MIP's Epoch reward split and Bounded native settlement.

Each block's producer and treasury rewards are reported with `note_block_reward` under the Cardano
epoch the producing committee was selected for; the first report of a later Cardano epoch closes the
epoch before it. A closed epoch `E` is split pool by pool with snapshot `E`, which selected its
committees: the operator takes the fixed cost, then the margin of the
rest, and what remains is shared in proportion to stake among the pledge, the ADA delegators and the
locks, the floors' remainder going to the operator. Entries are then paid in the MIP's order (the
treasury, per pool its operator, delegators and locks, then escrow releases), a bounded number per
block, each only once the NIGHT released from the Cardano Reserve and not yet settled covers it
(`pallet-c2m-bridge`'s `unassigned_released`). A delegator without a single address-lock address for
the pool is paid into escrow, and a credential's escrow is released to the one address its address
locks name. An address lock, one without cNIGHT, is no payee: only staking locks are.

A block's payments form one settlement chunk, identified by the Cardano epoch and the chunk's index
in it, which the ledger applies whole: the address credits and the treasury amount together. If it
refuses the chunk, everything the block changed for settlement is rolled back and retried later.

Closed epochs wait in an unbounded queue, so no epoch is dropped however long settlement waits
for released NIGHT; the split also waits until its snapshot's rows are all in. Once an epoch is
settled, the snapshot pallet removes every snapshot up to it. Every block, an ineligible one
included, must report its rewards (zero for an ineligible author), or epochs do not close and
nothing is pruned.

Each block draws its reward when it is executed: its author is read from the consensus engine's
pre-runtime digest and matched by key to a seat of the current committee. A registered pool's block
draws `N_b = floor(B_s × R)` of the outstanding reward Reserve (`R = 7/438,000,000`, provisional),
95% to the pool and the rest to the treasury, with utilization taken as 0 until the MIP defines it;
a permissioned author's block draws nothing. Each block emits `BlockRewardRecorded`. The new
`RewardsApi` serves the reward Reserve (`B_o`, `D`), each epoch's pool totals and splits, and what
settlement has credited to each reward address. Rewards are runtime state and roll back with their
block; what settlement depends on from Cardano is read only from blocks final there.

Settlement moves NIGHT in the ledger: a chunk's credits are one `DistributeNight` of kind
`Reward`, which moves them from `block_reward_pool` into each reward address's unclaimed rewards,
and its treasury amount is `PayBlockRewardsToTreasury`, both through the new
`apply_rewards_system_transaction` host function, which allows those two and nothing else, and
`pallet-midnight-system`'s rewards executor. Both run in the chunk's storage transaction, so a
refusal of either undoes both. Holders claim with the existing `ClaimRewards` transaction. The node
must be released before a runtime that calls the new host function.

Locks are paid in storage key order, which for an output index above 255 is not the MIP's numeric
order. The snapshot pallet's escrow map is keyed by the credential as is, so escrow is released in
credential order.

PR:
Issue:
