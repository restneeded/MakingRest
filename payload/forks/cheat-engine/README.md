# Stealth Cheat Engine fork

`scripts/build-cheat-engine.ps1` downloads Cheat Engine 7.5 at immutable commit
`59930b596dabbd83e37191e4a58e72f09a9beb75` (exact byte size and SHA-256 checked),
applies the deterministic MakingRest patch, and builds only the x64 executable and
`MakingRestDbk` driver into `target/payload-build/cheat-engine/`.

Required build tools are Lazarus/FPC 2.2.6 (`lazbuild.exe`) and the Visual Studio 2022
x64 Windows kernel-mode driver SDK. CI installs the pinned Lazarus toolchain on
`windows-2022`, the hosted image that has both VS 2022 and the WDK kernel headers. Both
outputs are required before payload staging can continue. No pre-existing fork source or
binaries under `payload/forks` or `target/payload-build` are needed.

The patch renames the executable and PE metadata, hides the UI for `--bridge`, uses
MakingRest registry state, disables unrelated autorun scripts, and loads
`bin/makingrest_bridge.lua`. That Lua bridge serves the newline-delimited JSON operations
documented in `payload/data/cheat-engine/bridge-readme.txt` on the
`makingrest-ce-bridge` pipe. `bin/lua/json.lua` retains its embedded MIT notice.

What the patch changes and what can still be detected are listed in `docs/bundle.md`,
"Cheat Engine fork".
