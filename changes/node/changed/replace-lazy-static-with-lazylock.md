#node #toolkit
# Replace lazy_static with std::sync::LazyLock

The transaction validation caches in the ledger crate and the resolver statics in
the ledger helper crates now use `std::sync::LazyLock` instead of the `lazy_static!`
macro, for ledger versions 8, 9 and 10. `lazy_static` is no longer a direct dependency
of any workspace crate; it remains in `Cargo.lock` as a transitive dependency. Every
changed static is std-only, so the `no_std` runtime build is unaffected. No behaviour
change.

PR: https://github.com/midnightntwrk/midnight-node/pull/2670
Issue: https://github.com/midnightntwrk/midnight-node/issues/2426
