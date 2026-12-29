# Dev, test and local release builds keep line tables only

`[profile.dev]` and `[profile.release]` set `debug = "line-tables-only"`. Panics and backtraces still show file and line, but a debugger cannot inspect variables; set `CARGO_PROFILE_DEV_DEBUG=true` for a debugging session. Full debuginfo was about 90% of every object file, mostly long generic type names, so dev `target/` directories shrink several-fold and link faster. Release images still ship without debuginfo: line tables would make the node binary about 8x larger.

PR: https://github.com/midnightntwrk/midnight-node/pull/2562
PR: https://github.com/midnightntwrk/midnight-node/pull/2649
