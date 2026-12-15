#node #babe
# Check BABE slot and epoch-announcement rules before the Cardano-backed inherent check

A BABE block that BABE's import would reject from its header and its parent's (a slot that does not
increase, or a missing or misplaced next-epoch announcement) is now rejected before the Partner
Chains inherent check, which can wait for Cardano data. The rules, the cases they are skipped in and
the import error variant are the same as in BABE's own import.

PR: https://github.com/midnightntwrk/midnight-node/pull/2613
