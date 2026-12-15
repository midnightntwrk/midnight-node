#runtime #governance
# Require the federated membership inherent and accept duplicated members

A block must include the membership inherent whenever its inherent data holds a valid Council and
Technical Committee observation, so an author can no longer skip a membership change. The author
now also builds the inherent when a body has duplicated members, which applying it already
accepted, so such an observation no longer leaves the membership unchanged.

PR: https://github.com/midnightntwrk/midnight-node/pull/2604
