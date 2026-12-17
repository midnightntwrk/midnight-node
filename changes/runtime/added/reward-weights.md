#runtime #system-parameters #decentralization #staking #rewards

# Reward weights for the reward split

With the `decentralization` feature, `pallet-system-parameters` holds `ada_reward_weight` and
`cnight_reward_weight` (NIGHT Staking on Cardano MIP, rule 25): the weight of one lovelace of ADA
stake and of one STAR of staked cNIGHT in a pool's reward split. They add nothing to virtual
stake, so governance can keep cNIGHT's weight in committee selection low while paying locked
cNIGHT more.

- `update_ada_reward_weight` and `update_cnight_reward_weight` set them from `SystemOrigin`, as
  the stake weights are set; a denominator of 0 is refused, and each change emits
  `AdaRewardWeightUpdated` or `CnightRewardWeightUpdated`.
- Genesis and the `InitializeAdaRewardWeight` and `InitializeCnightRewardWeight` migrations set
  them to the stake weights' initial values, 1 and 1/1000, so the split weighs stake as committee
  selection does until governance sets them apart.

Each snapshot fixes them with its stake weights, at the same block, and takes 0 for an asset's
reward weight when that asset's stake weight is 0, so no stake is paid that adds nothing to
selection. `SnapshotApi::ada_reward_weight` and `cnight_reward_weight` return a snapshot's values.

Phase 2 and the lock pass sum each pool's rows and locks under the reward weights too, each term
floored on its own, and the split shares `shared` by those terms over their sum, `s` (NIGHT block
rewards MIP, Epoch reward split), which is not the pool's virtual stake. When it is 0, the
operator takes all of `shared`.

PR:
Issue:
