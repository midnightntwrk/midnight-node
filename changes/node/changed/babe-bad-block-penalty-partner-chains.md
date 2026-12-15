#node #consensus #babe
# Report BABE blocks that fail the Partner Chains inherent check as bad

When a BABE block fails the Partner Chains inherent check because of its own data (a Cardano
reference that a healthy Cardano view rejects, or failing inherents), import now reports it as a
bad block, so sync drops the peer that sent it, as AURA's verifier already does. A block that
cannot be checked because local Cardano data is unavailable is still only retried, with no
penalty.

PR: https://github.com/midnightntwrk/midnight-node/pull/2616
