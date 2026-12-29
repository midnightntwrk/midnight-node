#node #consensus #babe
# Drop a locally authored BABE block at once when its Cardano data is not available

The BABE authoring worker re-checks its own block against the local Cardano observation before
import. That check waited like a peer import (every 5 s, up to 60 times), stalling the slot worker
for up to 5 minutes. It now rejects the block at once and logs why; peer imports keep waiting.

PR: https://github.com/midnightntwrk/midnight-node/pull/2611
