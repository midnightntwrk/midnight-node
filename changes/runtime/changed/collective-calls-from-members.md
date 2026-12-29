#runtime #governance
# Accept Council and Technical Committee calls only from their current members

Signed Council and Technical Committee calls, `close` included, are now rejected at transaction
validation unless the signer is a current member of that collective. `FederatedAuthority::motion_close`
and `System::apply_authorized_upgrade` stay open to any signer.

PR: https://github.com/midnightntwrk/midnight-node/pull/2612
