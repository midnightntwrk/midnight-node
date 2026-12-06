# Dev and test builds keep line tables only

`[profile.dev]` now sets `debug = "line-tables-only"`. Panics and backtraces still show file and line, but a debugger cannot inspect variables; set `CARGO_PROFILE_DEV_DEBUG=true` for a debugging session. Full debuginfo was about 90% of every object file, mostly long generic type names, so dev `target/` directories shrink several-fold and link faster.

PR: https://github.com/midnightntwrk/midnight-node/pull/2562
