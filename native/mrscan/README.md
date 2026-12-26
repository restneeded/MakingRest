# mrscan

A prototype that reads Windows x64 game binaries without a project or an analysis pass. It is
written in [Blood](https://github.com/anomalyco/blood), a pre-alpha language, so the toolchain is
pinned to 0.0.23. MakingRest does not call it yet, and Ghidra stays the decompiler.

```text
mrscan modules DIR              .exe and .dll files under DIR
mrscan info FILE                headers and sections
mrscan exports FILE             exported functions
mrscan imports FILE             imported functions and their slots, with delay-loaded ones
mrscan strings FILE [TEXT]      strings in the data sections, or those with TEXT
mrscan function FILE RVA|NAME   one function: listing and pseudocode
mrscan report FILE RVA|NAME     all of the above for one file
```

Output is JSON. `functions` uses the field names that `parse_export` in
`crates/makingrest-static/src/ghidra.rs` reads.

## Build and test

Put `blood` 0.0.23 for Windows x64 and LLVM/Clang 23 on `PATH`. Then, in this folder:

```powershell
blood test
blood build mrscan.main -o ..\..\target\mrscan\mrscan.exe
```

`blood test` uses an image it builds itself. To compare a real binary with MakingRest's own PE
parser and with Capstone, run this in the repository's root:

```powershell
$env:MAKINGREST_MRSCAN = "$PWD\target\mrscan\mrscan.exe"
$env:MAKINGREST_MRSCAN_BINARY = "<x64 .dll or .exe>"
cargo test -p makingrest-static --test live_mrscan -- --ignored --nocapture
```

## Pseudocode

One statement per instruction, with registers and `goto`. There are no variables, types or
loops. Call arguments are a guess from the argument registers written since the last call. The
top of `pseudo.blood` explains the notation.

## Benchmark

`python bench\bench.py MRSCAN BINARY RVA` asks both tools for exports, imports, strings and one
function. This is `engine.dll` from Garry's Mod (5.4 MB), function `0x72db0`, with Ghidra 12.2
on a Core Ultra 7 270K Plus:

| | Runs | Median time | Peak commit | Peak resident |
|---|---|---|---|---|
| mrscan | 30 | 0.010 s | 5 MB | 8 MB |
| Ghidra, new project, full analysis | 1 | 81.8 s | 3,197 MB | 2,871 MB |
| Ghidra, new project, no analysis | 3 | 12.0 s | 1,333 MB | 1,281 MB |
| Ghidra, project already analyzed | 3 | 5.4 s | 1,249 MB | 455 MB |

Both give the same function bounds, the same 160 instruction addresses, 418 imports and 8
callees. The work is not equal: Ghidra also starts a JVM, and decompiles to structured, typed C.
mrscan only translates instructions, and finds nothing that needs whole-program analysis.

## Not done

- AVX, BMI and the `0F 38` and `0F 3A` opcodes have a length but no name: up to 1 in 130
  instructions in the binaries checked.
- References to a function or string from the rest of the program.
- Stack variables, types, and `if` and loop structure.
- RTTI, vtables and engine metadata, which the Ghidra scripts recover.
- Encrypted code. A Steam-wrapped `.text` section decodes as nonsense, without a warning.
- x86 binaries.
