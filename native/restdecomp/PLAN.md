# Replacing Ghidra

The goal is to take Ghidra, its JDK and the Java scripts out of the payload. RestDecomp must never
need them, and no new feature may depend on them. Until it is complete, RestDecomp stays out of the
installers.

## What it saves

Measured on the staged payload of 2026-12-26, in millions of bytes. Compressed is one solid LZMA
archive with a 64 MB dictionary, close to what the installer does:

| Payload | On disk | Compressed |
|---|---|---|
| With all of Ghidra | 1,540.9 MB | 491.4 MB |
| Now, without the parts MakingRest never used | 1,446.4 MB | 409.1 MB |
| Without `tools\ghidra`, `tools\jdk` and `ghidra_scripts` | 806.2 MB | 192.0 MB |

The first step is done and saves 82.3 MB of download. The rest saves another 217.1 MB. The 2.0.2
installer is 503 MB, so expect about 420 MB now and 200 to 250 MB at the end. RestDecomp will
add 2.3 MB, half of it prototypes.

| Part | On disk | Can go when |
|---|---|---|
| `tools\jdk` | 241 MB | Nothing starts Ghidra |
| `Features\FunctionID` | 185 MB | Stage 4 |
| The rest of `tools\ghidra` | 214 MB | Stages 1 to 6 |
| `ghidra_scripts` | under 1 MB | With the stage that replaces each |
| `scripts\ghidra`, and the MinGW and MSVC database steps of `build-payload.ps1` | not shipped | Stage 4 |

Ghidra and the JDK leave together: as long as one feature starts Ghidra, both ship.

## What still uses Ghidra

By default, everything. This is what is left once `MAKINGREST_RESTDECOMP` turns RestDecomp on:

| Feature | For x64 PE files | For other files |
|---|---|---|
| Assembly, callers, callees, call graphs, text search with references | RestDecomp | Ghidra or the local fallback |
| Imports, exports, strings | RestDecomp | The Rust parser |
| `re_decompile` pseudocode, also in `re_crash_correlate` | RestDecomp; Ghidra if it fails | Ghidra |
| Names from RTTI, runtime libraries, Source, Unreal and IL2CPP | Ghidra's index | Ghidra's index |
| `makingrest-wb` decompile command | Ghidra | Ghidra |

## Stages

Each stage is useful by itself and is done when the tests named here pass on RestDecomp. The
fixtures in `crates/makingrest-re/tests/live_ghidra.rs` already state what
names, types and calls must be found, so they become the parity suite.

1. **Structured code.** Done. Basic blocks, dominators and static single assignment for one function.
   Registers and stack slots become variables, flags become conditions, and `goto` becomes `if`,
   loops and `switch`. Call arguments and results come from the x64 calling convention, not from
   recent writes. Done when every sampled function of the benchmark binaries gives C with no
   register names, within 50 ms and 50 MB for a function of 1,000 instructions.
2. **Types.** Done. Sizes and signedness from the instructions, pointers and fields from the addresses
   used, and prototypes of Windows and C runtime functions from a compact table made from the
   SDK headers. Types spread through copies and calls. The prototypes
   are done: known imports are called with the right number and sizes of arguments. Done when pseudocode has a signature,
   and arguments of known imports have their real types.
3. **C++ classes.** Started: vtables have the class names of their RTTI, and a virtual call has its target
   if the object got its vtable in the same function, on every path to the call.
   A parameter that the function gives a vtable is a pointer to its class, and numbers at fixed offsets from it are fields.
   In 32-bit x86 code this works for the `ecx` of `thiscall` functions, and `find` and `locate` know the vtables there too.
   A virtual call there has its target in the same way, when the object is a pointer parameter. It also has one when the
   object is that of a method of one class, or a parameter or loaded field that such a method got. For a method of a base
   at an offset in the object, the target is in the vtable for that base.
   There, an adjustor thunk of a method with its object on the stack leads to the real method, with the moved object pointer, also when only the machine code of that method tells how it is called.
   A method in x86 and x64 code that overrides one of a base class, also of one at an offset in the object, has its types where its own code tells none.
   To do: typed `this` elsewhere, such as an object on the stack in x86, adjustor thunks that move `ecx`, other virtual calls, the fields of bases at an offset, and overrides with virtual bases. Replaces `CppClasses`, `CppObjects`, `CppPrototypes` and `NameFunctions`
   (4,662 lines of Java). This needs one pass over the file, so its result is a small file in the
   cache, made on the first request that needs names. Queries that do not need it stay direct.
   It also gives the virtual calls that `xrefs` cannot see.
4. **Runtime functions.** Started: `memcpy`, `memmove`, `memset`, `memcmp`, `strlen`, `strcmp`,
   `strncmp`, `strcpy`, `strncpy`, `strnlen`, `strcat`, `strncat`, `strchr`, `strrchr`, `strstr`,
   `strspn`, `strcspn`, `strpbrk`, `_stricmp`,
   `_strnicmp`, `atoi` (also `atol`), `atoll`, `atof`, `strtol`, `strtoul`, `strtoull`, `strtod`, `wcslen`, `wcscmp`, `wcsncmp`, `wcscpy`,
   `wcsncpy`, `wcsnlen`, `_wcsicmp`, `_wcsnicmp`, `_wtoi` (also `_wtol`), `_wtoll`, `_wtof`, `wcstol`, `wcstoul`, `wcstoull`, `wcstod`,
   `wcscat`, `wcsncat`, `wcschr`, `wcsrchr`, `wcsstr`, `wcsspn`, `wcscspn`, `wcspbrk`, `isalpha`, `isdigit`, `isalnum`, `isspace`, `islower`, `isupper`, `tolower`, `toupper`, `iswalpha`, `iswdigit`, `iswalnum`, `iswspace`, `iswlower`, `iswupper`, `towlower`, `towupper`, `abs` (also `labs`), `llabs`, `fabs`, `floor`, `ceil`, `round`, `trunc`, `sqrt`, `pow`, `fmod`, `hypot`, `sin`, `cos`, `tan`, `atan2`, `asin`, `acos`, `atan`, `sinh`, `cosh`, `tanh`, `exp`, `log`, `log10`, `log2`, `exp2`, `ldexp`, `frexp`, `modf`, `copysign`, `nextafter`, `fdim`, `fmax`, `fmin`, `fma`, `sqrtf`, `powf`, `fmodf`, `hypotf`, `sinf`, `cosf`, `tanf`, `atan2f`, `asinf`, `acosf`, `atanf`, `sinhf`, `coshf`, `tanhf`, `expf`, `logf`, `log10f`, `log2f`, `exp2f`, `ldexpf`, `frexpf`, `modff`, `copysignf`, `nextafterf`, `fdimf`, `fmaxf`, `fminf`, `fmaf`, `floorf`, `ceilf`, `roundf`, `truncf`, `remainder`, `remainderf`, `remquo`, `remquof`, `cbrt`, `cbrtf`, `erf`, `erff`, `erfc`, `erfcf`, `tgamma`, `tgammaf`, `lgamma`, `lgammaf`, `log1p`, `log1pf`, `expm1`, `expm1f`, `nearbyint`, `nearbyintf`, `rint`, `rintf`, `lrint`, `lrintf`, `lround`, `lroundf`, `llround`, `llroundf`, `llrint`, `llrintf`, `scalbn`, `scalbnf`, `printf`, `fprintf`, `sprintf`, `snprintf`, `scanf`, `fscanf`, `sscanf`, `fgets`, `fopen`, `fclose`, `fread`, `fwrite`, `fseek`, `ftell`, `rewind`, `fflush`, `remove`, `rename`, `tmpfile`, `tmpnam`, `getenv`, `system`, `exit`, `abort`, `time`, `clock`, `difftime`, `mktime`, `rand`, `srand`, `qsort`, `bsearch`, `malloc`, `calloc`, `realloc` and `free` of three Visual C++ versions.
   Also the `printf` and `scanf` families of the UCRT headers and the `__stdio_common_` routines behind them, imported or linked in
   from SDK 10.0.26100, and routines of MinGW-w64. That is 434 names for x64, all with a prototype. 32-bit x86 has its own table of
   475 names, which are called by name with their prototype too, except the compiler's number helpers such as `_CIsin`, which have none.
   To do: a signature table of our own, made from the same Visual C++ and MinGW
   libraries, for `RuntimeFunctions` and `SelectSignatures`. It replaces 185 MB of databases.
5. **Engine metadata.** Started, for x64 PE files: IL2CPP names that `makingrest-dump` decided are applied to
   pseudocode, and Source console variables and commands have the names that their constructors get, with the members
   that the constructors show. A global that only ever holds one Source interface is named after it, from all stores in the
   module, and calls through its first vtable have the names of the methods.
   In modules of Source 2, fields that a function uses through a parameter of a known class have the names in the
   module's own schema, also those of base classes. The layout of the schema's records is proven for each module.
   Script functions of Unreal games and the fields of the objects they are called on have the names of an imported dump
   that has addresses, which `makingrest-dump` writes as metadata like that of IL2CPP. Metadata of another file is refused.
   To do: in `SourceEngine`, interfaces that are kept in objects or passed on, their other vtables, the fields behind
   `m_pParent`, and objects whose constructor was inlined; x86; in `UnrealEngine`, the C++ methods that script functions call, the fields of objects behind a pointer in another, bitfields, names without a dump, and Ghidra's form of the names (`AActor::execSetOwner`); and for Source 2, the globals that its list of interfaces fills, console variables and commands, and fields of objects that are not parameters. They read tables in the file and need stage 3 for classes.
6. **x86, and files that are not PE.** Tables, strings, `disasm`, direct references, functions that are exported, called directly or in just one vtable with RTTI, or behind an adjustor thunk there, graphs of their direct calls, and pseudocode of code on cdecl integer parameters, with `if`, simple loops, direct cdecl, `stdcall`, `thiscall` and `fastcall` calls, and calls of Windows and C runtime imports, also right through their slots, already work for 32-bit files. A function without pseudocode is called as its machine code says, where that is certain, also when only its own calls show that it takes nothing in `ecx` or `edx`. Left are the rest of its pseudocode, pseudocode of functions with a handler for exceptions (the frames that `_EH_prolog3` and `_SEH_prolog4` make are already followed to call such functions), functions that take something in other registers, and
   the functions that only other pointers and jumps reach, with the methods that several vtables have. ELF needs its headers and symbols read. Dropping these
   would be the only way to remove Ghidra earlier.
7. **Removal.** `re_decompile` uses RestDecomp alone. Delete `ghidra.rs`, the scripts, the two rows
   in `pins.toml`, the function ID steps, and the `[re] ghidra` setting.

Stages 1 and 2 decide whether the plan works: they are where Ghidra is far ahead. Stages 3 to 6
are ports of logic that exists and has tests. With both done, RestDecomp's C is used first for x64
PE files when it is turned on. Until stages 3 to 5 are done it lacks the class, field and engine names of Ghidra's.

## Before then

`build-payload.ps1` leaves out the parts of Ghidra that MakingRest does not use: the debugger, the
server, BSim, PyGhidra, version tracking, the Go type data, the documentation and the bundled
extensions. `live_ghidra.rs` gives the same results without them. Most of the source archives that
come with each module are still there, 26 MB in all.
