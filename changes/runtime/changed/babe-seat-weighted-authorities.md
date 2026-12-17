#runtime #babe #consensus
# Weight BABE authorities by committee seat count

The committee lists a candidate once per seat, and BABE gave every entry weight 1. A
candidate's entries share one VRF key, so a candidate with several seats won a primary slot
no more often than one with a single seat. BABE checks a key's VRF output against the
threshold of the entry it claims, so a key's chance is set by its heaviest entry. Each key's
first entry now weighs its seat count times `u32::MAX` and its other entries weigh 1, which
makes primary-slot chances proportional to seats (within about 2.4e-10 for up to 300 seats).
The duplicate entries stay so that secondary slots keep following seats. GRANDPA and BEEFY
voting weights are unchanged.

Weights take effect from BABE epoch 0, provided a session rotation runs between the upgrade
and the AURA-to-BABE flip.

PR: https://github.com/midnightntwrk/midnight-node/pull/2577
Issue: https://github.com/midnightntwrk/midnight-node/issues/2574
