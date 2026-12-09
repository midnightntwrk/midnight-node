#node #ledger #security
# Bump storage-core to 1.2.5

`midnight-storage-core` moves to a release candidate that is not on crates.io yet, so it
stays pinned to its per-crate tag. Both ledger stacks share the one copy.

| Crate                   | From                                                     | To    | Source                                            |
| ----------------------- | -------------------------------------------------------- | ----- | ------------------------------------------------- |
| `midnight-storage-core` | 1.2.4 (ledger tag `storage-core-1.2.4-rc.0`, `8daa6e7e`) | 1.2.5 | ledger tag `storage-core-1.2.5-rc.0` (`40964450`) |

No other crate in the lock moves.

What the ledger change contains:

- A node read back from the storage's own database is decoded with an explicit stack instead
  of recursion, and without the serializer's recursion limit. In-lining of small children is
  bounded by size, not depth, so a node the storage had legitimately written could nest
  deeper than the limit and then fail to decode, panicking the reader. Both the parity-db and
  SQL backends use the new decoder.
- Untrusted bytes keep going through the bounded `Deserializable` implementations; that path
  is unchanged.
- A failed decode of a stored node in parity-db now names the node's key in the panic message.

Downgrade check: the new tag descends from the parent of the 1.2.4 tag's isolate commit
(`git merge-base`; the two isolate commits rewrite the same manifest lines), and a diff of
`storage-core/src` against the 1.2.4 source removes nothing but the three call sites that
switch to the new decoder.
