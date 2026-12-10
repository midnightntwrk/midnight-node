#node #runtime #babe #consensus
# Take polkadot-sdk from the shieldedtech fork with the BABE duplicated-authorities fix

polkadot-sdk now comes from the `midnight-polkadot-stable2611` branch of
`shieldedtech/polkadot-sdk`: the `polkadot-stable2611` tag plus paritytech/polkadot-sdk#14001,
cherry-picked unchanged. A committee lists a candidate once per seat, so BABE sees its key several
times:

- The node sums the weights of a key's entries in the primary slot threshold and asks the keystore
  for one VRF signature per key.
- `pallet-babe` refuses a block if any entry of its author's key is disabled.
- `sp_consensus_babe::check_equivocation_proof` accepts headers naming different entries of one key.

The threshold change is consensus-breaking for a chain whose BABE authority set has duplicated keys:
all nodes must run it before BABE authors blocks. No network runs BABE yet.

PR: https://github.com/midnightntwrk/midnight-node/pull/2595
Issue: https://github.com/midnightntwrk/midnight-node/issues/2574
