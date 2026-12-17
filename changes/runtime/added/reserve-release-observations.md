#runtime #node #decentralization #bridge

# Record Cardano Reserve releases

With the `decentralization` feature, `pallet-c2m-bridge` records each Cardano Reserve release it
mirrors with `DistributeReserve` as a `ReserveReleaseObservationV1` (Reserve MIP): the Cardano
transaction and block, the released interval, the amount, the Reserve's state after it, the running
total `L` and the Midnight block. It also keeps `S`, the NIGHT native settlement has paid out. The
new `ReserveReleaseApi` serves the records and `unassigned_released`, `L - S`: the released NIGHT
available to settle (native NIGHT block rewards MIP).

The bridge mirrors a release only if it has the Reserve's state before and after it, releases are
not paused, it continues the last mirrored one, and its amount and next interval are what the
release schedule gives. A release that fails, and every release after it, is left unmirrored and
halts settlement; the bridge's other transfers go on. The transaction is not yet classified
positively by Reserve validator, NIGHT asset and destination.

The bridge inherent's `TransferRecipient::Reserve` carries a `ReserveRelease`: the Cardano block
hash and number, and the Reserve state UTXO the transaction spent with the `reserve_logic_v2`
`ReserveRewardState` datums before and after it, each `None` when the transaction has no such
state. The db-sync data source reads them for every transaction that takes NIGHT out of the
Reserve.

The inherent's encoding of a Reserve transfer changes, so the bridge pallet's `PALLET_VERSION` goes
from 1 to 2. The node picks the format by that version: for a runtime with pallet version 1 it
leaves out the `ReserveRelease`, as before, and for version 2 it includes it. Nodes must be upgraded
before the runtime: an older node refuses to build bridge inherent data for pallet version 2.

PR:
Issue:
