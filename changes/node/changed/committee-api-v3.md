#node #runtime #committee #rpc
# Committee RPC works across the 3.0 session keys change

`SessionValidatorManagementApi` is now version 3. Version 2 runtimes return committee members with two session keys, version 3 runtimes with four, so the node decodes replies from version 2 blocks with the old layout. `sidechain_getEpochCommittee` therefore keeps working for blocks executed before the 3.0 runtime upgrade, including while nodes run the 3.0 binary ahead of the upgrade. Nodes and RPC clients must run the new binary before the runtime upgrade, because binaries built before this change cannot decode committees from blocks executed by the v3 runtime.

Version 3 adds `get_queued_committee`, the committee that becomes active at the next session rotation. From version 3 the next-epoch committee query uses it, since the session pallet queues committees one rotation ahead.

The current and next-epoch committee queries are answered from the best block's state, so they also work on nodes that prune state. Earlier epochs still need an archive node.

PR: https://github.com/midnightntwrk/midnight-node/pull/2633
