#runtime #governance
# Require the federated membership inherent and ignore duplicated members

A block must include the membership inherent whenever its inherent data holds a valid Council and
Technical Committee observation, so an author can no longer skip a membership change. Duplicated
members are ignored when the inherent is applied, the same way the author already skips them.

PR: https://github.com/midnightntwrk/midnight-node/pull/2604
