#node #ledger #security
# Bump storage-core to 1.2.4 and transient-crypto to 3.1.1 / 2.2.1

Three ledger crates move to release candidates that are not on crates.io yet, so each is
pinned to its per-crate tag. Both ledger stacks move: ledger 9 takes transient-crypto 3.1.1,
ledger 8 takes 2.2.1, and they share storage-core 1.2.4.

| Crate                       | From                              | To    | Source                                                |
| --------------------------- | --------------------------------- | ----- | ----------------------------------------------------- |
| `midnight-storage-core`     | 1.2.3 (crates.io)                 | 1.2.4 | ledger tag `storage-core-1.2.4-rc.0` (`8daa6e7e`)     |
| `midnight-transient-crypto` | 3.1.0 (ledger tag, `61f1a4be`)    | 3.1.1 | ledger tag `transient-crypto-3.1.1-rc.0` (`081c287e`) |
| `midnight-transient-crypto` | 2.2.0 (crates.io)                 | 2.2.1 | ledger tag `transient-crypto-2.2.1-rc.0` (`9b01705b`) |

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
  leaks a metadata reference.

Downgrade check: each new tag descends from the commit the previous source was published
from (`git merge-base --is-ancestor`; for the 3.1.0 tag, from the parent of its isolate
commit), and a `diff -r` of each crate's `src/` against the previous source shows no fix
removed. The trailing-bytes check on verifier keys moves into the new `parse_verifier_key`;
`Arena::get_from_cache` is replaced by the loader's own memo table.
