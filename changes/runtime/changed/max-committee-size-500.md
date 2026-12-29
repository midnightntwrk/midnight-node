#runtime

# Limit the D-Parameter to 500 committee seats

A D-Parameter between roughly 7,000 and 10,000 seats was accepted, but committee data of that
size exceeds 1 MiB.

- `MaxCommitteeSize` is now its own runtime constant, set to 500, instead of `MaxAuthorities`
  (still 10,000). `update_d_parameter` and genesis reject a larger total with
  `DParameterTooLarge`.
- The runtime upgrade caps a stored D-Parameter above 500 seats. Permissioned seats are kept, up
  to 500, and registered seats are cut first.

PR: https://github.com/midnightntwrk/midnight-node/pull/2610
Issue: BABE-942

