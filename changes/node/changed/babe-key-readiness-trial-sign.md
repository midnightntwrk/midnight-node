#node #consensus #babe
# BABE key readiness metric checks that the key can sign

`midnight_babe_key_registered` now counts a registered BABE key only if the keystore can sign with it. A key file holding another phrase, or a phrase stored without the keystore password, reports 0 and logs a warning.

PR: https://github.com/midnightntwrk/midnight-node/pull/2606
