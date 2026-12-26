# RestDecomp

Reads Windows x64 binaries without a project or an analysis pass: tables, strings, assembly,
references, call graphs and untyped pseudocode. MakingRest's `re_*` tools use it first for x64
code. It is written in [Blood](https://github.com/anomalyco/blood), a pre-alpha language, so the
toolchain is pinned to 0.0.23.

Ghidra still makes the typed pseudocode. [PLAN.md](PLAN.md) lists what has to land before Ghidra
and its JDK can leave the installer.

```text
restdecomp modules DIR                 .exe and .dll files under DIR
restdecomp info FILE                   headers and sections
restdecomp exports FILE                exported functions
restdecomp imports FILE                imported functions and their slots, with delay-loaded ones
restdecomp strings FILE [TEXT]         strings in the data sections, or those with TEXT
restdecomp function FILE AT            one function: listing, calls and pseudocode
restdecomp disasm FILE AT LENGTH       instructions, without regard to functions
restdecomp locate FILE AT...           the function or data each address is in
restdecomp xrefs FILE AT...            what refers to these addresses
restdecomp find FILE TEXT              names and strings with TEXT, and what refers to them
restdecomp graph FILE AT callers|callees [GOAL]
restdecomp report FILE AT              info, exports, imports, strings and function in one
```

`AT` is an RVA or the name of an export or import, and can be anywhere in a function. Output is
JSON. Run it without arguments for the options.

## Build and test

From the repository's root:

```powershell
pwsh scripts/build-restdecomp.ps1 -Test
```

It downloads the pinned Blood, uses the LLVM of an installed or staged MakingRest, and writes
`target\restdecomp\restdecomp.exe`. `build-payload.ps1` calls the same script. To have a
development build of MakingRest use the result, set `MAKINGREST_RESTDECOMP` to its path.

The Blood tests use an image they build themselves. These compare it with Capstone and the Rust PE
parser on a real binary, and run the `re_*` engine on it without Ghidra:

```powershell
$env:MAKINGREST_RESTDECOMP = "$PWD\target\restdecomp\restdecomp.exe"
$env:MAKINGREST_RESTDECOMP_BINARY = "<x64 .dll or .exe>"
cargo test -p makingrest-static --test live_restdecomp -- --ignored --nocapture
cargo test -p makingrest-re --test live_restdecomp -- --ignored
```

## References

A query scans the code once for four-byte values that could reach a target, then decodes from the
start of the function to confirm each. Pointers in data come from the relocation table. Nothing is
kept between queries.

It does not find:

- Calls through a register or a vtable.
- The places that pass an address on after `lea` loaded it. Ghidra lists those too.
- RVAs in data, such as exception tables and the export table.

## Pseudocode

One statement per instruction, with registers and `goto`. There are no variables, types or
loops. Call arguments are a guess from the argument registers written since the last call. The
top of `pseudo.blood` explains the notation.

## Benchmark

With Ghidra 12.2 on a Core Ultra 7 270K Plus. `python bench\xrefs.py RESTDECOMP BINARY` asks both
for all references to 120 functions, 120 imports and 120 strings of `engine.dll` from Garry's Mod
(5.4 MB):

| | Median time | Peak commit |
|---|---|---|
| RestDecomp, one address | 0.008 s | 3 MB |
| RestDecomp, all 360 | 0.017 s | 5 MB |
| Ghidra, one address, file already analyzed | 3.2 s | 1,250 MB |
| Ghidra, analysis of the file | 69.8 s | 3,329 MB |

| References to | Both | Only RestDecomp | Only Ghidra |
|---|---|---|---|
| functions | 743 | 0 | 143: 135 RVAs in tables, 5 virtual calls, 3 passed-on addresses |
| imports | 576 | 0 | 0 |
| strings | 264 | 7 pointers | 9 passed-on addresses |

`tier0.dll` from Counter-Strike 2 (4.9 MB) gives the same picture: 1,495 references in both, 10
only from RestDecomp, and 172 only from Ghidra, all passed-on addresses or RVAs in tables.

`python bench\bench.py RESTDECOMP BINARY RVA` asks for exports, imports, strings and one function.
For `engine.dll` and `0x72db0`, RestDecomp takes 0.009 s and 5 MB. Ghidra takes 72.8 s with a new
project and 4.1 s with an analyzed one. The work is not equal: Ghidra decompiles to structured,
typed C.

On the 151 MB `Palworld-Win64-Shipping.exe`, a function takes 11 ms, a reference query 224 ms, a
text search with references 290 ms, and a call graph four callers deep 310 ms.

## Known limits

- AVX-512, x87 and MMX instructions have a length but no name here. MakingRest fills those in from
  Capstone. They were 18 of 288,000 instructions in the five binaries checked.
- x86 binaries are refused.
- Encrypted code, such as a Steam-wrapped `.text` section, decodes as nonsense without a warning.
