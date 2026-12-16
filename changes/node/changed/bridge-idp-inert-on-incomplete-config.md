#node #bridge

# Bridge observation stays inactive on incomplete or invalid configuration

With runtimes of `TokenBridgeIDPRuntimeApi` version 2, the bridge inherent data provider is
inert, instead of observing, when:

- either the illiquid circulation supply or the reserve validator address is empty. With an
  empty reserve address, reserve releases were booked as user transfers.
- the data checkpoint is not on Cardano at or before the referenced main chain block: an
  unknown or not yet stable transaction, or a block number above the reference. This is logged
  as an error and the chain keeps producing blocks. Before, an unknown transaction made
  inherent data creation fail, stopping block production, and a later transaction or block
  moved the checkpoint back to the referenced block.

Runtimes of API version 1 keep the old behaviour, so the node still syncs a chain whose
checkpoint was moved back that way. `TokenBridgeDataSource::get_transfers` now returns a
`TransfersQueryResult`, which tells an unknown checkpoint apart from one after the reference.

PR: https://github.com/midnightntwrk/midnight-node/pull/2640
