# Replacing Ghidra

The goal is to take Ghidra, its JDK and the Java scripts out of the payload. RestDecomp must never
need them, and no new feature may depend on them.

## What it saves

Measured on the staged payload of 2026-12-25, as one solid LZMA archive like the installer's:

| Payload | On disk | Compressed |
|---|---|---|
| Now | 1,468 MB | 488 MB |
| Without `tools\ghidra`, `tools\jdk` and `ghidra_scripts` | 768 MB | 186 MB |

That is about 300 MB less to download, or 62%. The 2.0.2 installer is 503 MB, 54 MB more than its
payload alone compresses to, so expect an installer of about 240 MB. RestDecomp adds 0.7 MB.

| Part | On disk | Can go when |
|---|---|---|
| `tools\jdk` | 230 MB | Nothing starts Ghidra |
| `Features\FunctionID` | 177 MB | Stage 4 |
| The rest of `tools\ghidra` | 294 MB | Stages 1 to 6 |
| `ghidra_scripts` | under 1 MB | With the stage that replaces each |
| `scripts\ghidra`, and the MinGW and MSVC database steps of `build-payload.ps1` | not shipped | Stage 4 |

Ghidra and the JDK leave together: as long as one feature starts Ghidra, both ship.

## What still uses Ghidra

| Feature | For x64 PE files | For other files |
|---|---|---|
| Assembly, callers, callees, call graphs, text search with references | RestDecomp | Ghidra or the local fallback |
| Imports, exports, strings | RestDecomp | The Rust parser |
| `re_decompile` pseudocode, also in `re_crash_correlate` | Ghidra; RestDecomp's untyped form without it | Ghidra |
| Names from RTTI, runtime libraries, Source, Unreal and IL2CPP | Ghidra's index | Ghidra's index |
| `makingrest-wb` decompile command | Ghidra | Ghidra |

## Stages

Each stage is useful by itself and is done when the tests named here pass on RestDecomp. The
fixtures in `crates/makingrest-re/tests/live_ghidra.rs` already state what
names, types and calls must be found, so they become the parity suite.

1. **Structured code.** Basic blocks, dominators and static single assignment for one function.
   Registers and stack slots become variables, flags become conditions, and `goto` becomes `if`,
   loops and `switch`. Call arguments and results come from the x64 calling convention, not from
   recent writes. Done when every sampled function of the benchmark binaries gives C with no
   register names, within 50 ms and 50 MB for a function of 1,000 instructions.
2. **Types.** Sizes and signedness from the instructions, pointers and fields from the addresses
   used, and prototypes of Windows and C runtime functions from a compact table made from the
   SDK headers. Types spread through copies and calls. Done when pseudocode has a signature,
   and arguments of known imports have their real types.
3. **C++ classes.** RTTI and vtables, typed `this`, resolved virtual calls, and prototypes shared
   by overrides. Replaces `CppClasses`, `CppObjects`, `CppPrototypes` and `NameFunctions`
   (4,662 lines of Java). This needs one pass over the file, so its result is a small file in the
   cache, made on the first request that needs names. Queries that do not need it stay direct.
   It also gives the virtual calls that `xrefs` cannot see.
4. **Runtime functions.** A signature table of our own, made from the same Visual C++ and MinGW
   libraries, for `RuntimeFunctions` and `SelectSignatures`. It replaces 177 MB of databases.
5. **Engine metadata.** `SourceEngine`, `UnrealEngine`, and the Source 2 and IL2CPP scripts still
   being written. They read tables in the file and need stage 3 for classes. IL2CPP is the smallest:
   `makingrest-dump` already decides every name, and only applying them is left.
6. **x86, and files that are not PE.** A 32-bit decoder mode, its calling conventions, and function
   discovery without an exception table. ELF needs its headers and symbols read. Dropping these
   would be the only way to remove Ghidra earlier.
7. **Removal.** `re_decompile` uses RestDecomp alone. Delete `ghidra.rs`, the scripts, the two rows
   in `pins.toml`, the function ID steps, and the `[re] ghidra` setting.

Stages 1 and 2 decide whether the plan works: they are where Ghidra is far ahead. Stages 3 to 6
are ports of logic that exists and has tests. Until stage 2 is done, Ghidra's C stays the default,
since the untyped form would be a step back for whoever reads it.

## Before then

These parts of Ghidra are not used by MakingRest: `Features\BSim`, `Features\GhidraServer`,
`Features\PyGhidra`, `Features\VersionTracking`, `Ghidra\Debug` and `server`. Without them the
payload is 90 MB smaller on disk and 407 MB compressed instead of 488 MB. `live_ghidra.rs` gives the
same results on a copy trimmed this way. `build-payload.ps1` does not remove them yet.
