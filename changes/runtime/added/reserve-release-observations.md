#runtime #node #decentralization #bridge

# Record Cardano Reserve releases

With the `decentralization` feature, `pallet-c2m-bridge` records each Cardano Reserve release it
mirrors with `DistributeReserve`: the Cardano transaction, the amount, the running total `L` and the
Midnight block. It also keeps `S`, the NIGHT native settlement has paid out, which nothing writes
yet. The new `ReserveReleaseApi` serves the records and `unassigned_released`, `L - S`: the released
NIGHT available to settle (native NIGHT block rewards MIP).

The bridge inherent's `TransferRecipient::Reserve` now carries a `ReserveRelease`: the Cardano block
hash and number, and the Reserve state UTXO the transaction spent with the `reserve_logic_v2`
`ReserveRewardState` datums before and after it, each `None` when the transaction has no such
state. The db-sync data source reads them for every transaction that takes NIGHT out of the
Reserve, so the record now has every field of the Reserve MIP's `ReserveReleaseObservationV1`. They
are recorded as the transaction states them: the release is not classified, nor its amount
recomputed, yet.

The inherent's encoding of a Reserve transfer changes, which is safe only because no Reserve release
has happened: the current Cardano Reserve logic allows none. Every block producer must run a node
and runtime with this change before `reserve_logic_v2` can release.

PR:
Issue:
