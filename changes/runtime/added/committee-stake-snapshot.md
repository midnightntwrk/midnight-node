#runtime #node #decentralization #committee-selection

# Record on each committee the stake snapshot its registered members came from

Next to the Cardano epoch `E` it is selected for, each committee now records the stake snapshot its
registered candidates were read from: `E`'s, or the newest ready one before it while `E`'s is not, or
none. Block rewards split a committee's rewards with the snapshot that actually selected it, which
selection's fallback makes differ from `E`'s.

The node's registered candidates source returns the snapshot with the candidates, the selection
inherent data (`SelectionInherentData`) carries it as `snapshot`, and the `set` call stores it in
`CommitteeInfo::snapshot`. Every importing node checks it against the one it reads itself
(`InherentError::InvalidSnapshot`). It travels with the committee through rotations, and a kept
committee keeps its own, like `mc_epoch`. The storage version 3 migration stores `None` for both.

PR:
Issue:
