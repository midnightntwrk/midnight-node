#runtime #decentralization #bridge

# Record Cardano Reserve releases

With the `decentralization` feature, `pallet-c2m-bridge` records each Cardano Reserve release it
mirrors with `DistributeReserve`: the Cardano transaction, the amount, the running total `L` and the
Midnight block. It also keeps `S`, the NIGHT native settlement has paid out, which nothing writes
yet. The new `ReserveReleaseApi` serves the records and `unassigned_released`, `L - S`: the released
NIGHT available to settle (native NIGHT block rewards MIP).

The record holds only the fields of the Reserve MIP's `ReserveReleaseObservationV1` that the
bridge's data source supplies today; the Reserve input, the release interval, the curve's remaining
amount and the Cardano block are not read yet.

PR:
Issue:
