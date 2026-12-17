#node #ledger #security
# Bump storage-core to 1.2.5 and transient-crypto to 3.1.1 / 2.2.1

Both ledger stacks move, all from crates.io: ledger 9 takes transient-crypto 3.1.1,
ledger 8 takes 2.2.1, and they share storage-core 1.2.5. The `[patch.crates-io]` entries
for these crates are gone.

| Crate                       | From                           | To    | Source    |
| --------------------------- | ------------------------------ | ----- | --------- |
| `midnight-storage-core`     | 1.2.3 (crates.io)              | 1.2.5 | crates.io |
| `midnight-transient-crypto` | 3.1.0 (ledger tag, `61f1a4be`) | 3.1.1 | crates.io |
| `midnight-transient-crypto` | 2.2.0 (crates.io)              | 2.2.1 | crates.io |

No other crate in the lock moves.

What the ledger change contains:

- `midnight-transient-crypto` (both majors): a verifier key from untrusted bytes is parsed
  outside the key's lock, a panic while reading it is caught and returned as an error, and a
  key whose fixed-commitment count disagrees with its circuit's fixed columns is rejected. A
  poisoned lock is recovered instead of propagated to every clone of the key. Catching the
  panic needs `panic = "unwind"`, which the node's release profile sets.
- `midnight-storage-core`: the deserializing loader memoizes each decoded node itself rather
  than through the arena's cache, and rejects a node that is not in normal form as soon as it
  is decoded, so decoding work is bounded by the input size. A failed `Sp::downcast` no longer
  leaks a metadata reference. 1.2.5 also reads back nodes this storage wrote itself with an
  iterative decoder that applies no recursion limit (paritydb and sql backends), so a
  legitimately deep in-lined node stays readable.

Downgrade check: these releases were checked against the release-candidate tags the
2.1.300 build was tested on. A `diff -r` of each crate's `src/` against its `.crate` shows
transient-crypto 3.1.1 and 2.2.1 byte-identical to their rc tags, and storage-core 1.2.5 a
strict addition over 1.2.4-rc.0 (the stored-node decoder above); no fix removed.
