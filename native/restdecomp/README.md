# RestDecomp

Reads Windows x64 binaries without a project or an analysis pass: tables, strings, assembly,
references, call graphs and pseudocode with structured control flow. MakingRest's `re_*` tools use it first for x64
code, and for what it reads of x86. Of 32-bit x86 files it reads the tables and strings, lists instructions, and finds references, the functions that are exported or called directly, and the direct calls they make. It makes pseudocode of the simplest ones. It is written in [Blood](https://github.com/anomalyco/blood), a pre-alpha language, so the
toolchain is pinned to 0.0.23.

Ghidra still makes the pseudocode of other files, and finds names in C++ and game engines. [PLAN.md](PLAN.md) lists what has to land before Ghidra
and its JDK can leave the installer.

```text
restdecomp modules DIR                 .exe and .dll files under DIR
restdecomp info FILE                   headers and sections
restdecomp exports FILE                exported functions
restdecomp imports FILE                imported functions and their slots, with delay-loaded ones
restdecomp interfaces FILE             Source engine interfaces, their create functions and methods
restdecomp strings FILE [TEXT]         strings in the data sections, or those with TEXT
restdecomp functions FILE              known function starts, of 32-bit x86 files only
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

`python bench\roundtrip.py BINARY` checks that pseudocode means what the machine code does. It
compiles the C of 400 functions with Visual C++ and runs each beside the original on the same
made-up arguments and memory, with every import and unknown callee replaced by a stub. Imports known to return 32 bits do so. Results,
memory and calls have to agree. `--at RVA...` picks functions, `--count` and `--seed` change the
sample, and `--faults` lists those that only faulted, which say little. It runs code of the
binary, so use it only on files you trust.

## References

A query scans the code once for four-byte values that could reach a target, then decodes from the
start of the function to confirm each. Pointers in data come from the relocation table. Nothing is
kept between queries.

It does not find:

- Calls through a register or a vtable. The callees of a function do include the virtual calls that
  pseudocode has a target for.
- The places that pass an address on after `lea` loaded it. Ghidra lists those too.
- RVAs in data, such as exception tables and the export table.

## Pseudocode

Structured C, with one variable per value a register or stack slot holds:

```c
if (param_2 <= 0) {
    return 0;
}
v1 = 0;
while (*(i32*)(param_1 + 0x40) >= *(i32*)(param_1 + 0x38) || *(i32*)(param_1 + 0x18) > 0) {
```

`flow` orders the blocks and finds loops, `lift` turns instructions into values in static single
assignment form, `ir` simplifies them, `shape` finds arguments, results and stack variables, `tidy`
and `place` decide what becomes a variable, and `tree` writes `if`, loops, `switch`, and `goto`
where C has no statement for it.

| Name | Meaning |
|---|---|
| `param_1`, `v1` | parameters and variables |
| `local_48`, `home_10` | stack variables, by distance from the return address |
| `data_1234`, `sub_1234` | what is at that RVA |
| `C::vftable`, `C::vftable_18` | the vtable of class `C`, and the one for its base at offset 0x18 |
| `u8` to `u64`, `i8` to `i64`, `f32`, `f64`, `v128` | sizes, and signedness where an instruction shows it |
| `undefined` | an argument the caller never set |
| `input_3` | a register read before anything set it |

Calls of Windows and C runtime functions have the arguments and the result of their prototype, also
those on the stack and in vector registers. The prototypes of the ones a function calls stand
before it, and an import by number has its real name there:

```c
HANDLE CreateFileW(LPCWSTR lpFileName, DWORD dwDesiredAccess, DWORD dwShareMode, ...);
hostent* WS2_32_52(const char* name); // gethostbyname
```

They come from `prototypes.blood`, which has 11,751 functions. `python tools\prototypes.py` makes it
again from the headers and import libraries of the installed Windows SDK and Visual C++. A function
only has a prototype if its DLL belongs to Windows or the C runtime.

`memcpy`, `memmove`, `memset`, `memcmp`, `strlen`, `strcmp`, `strncmp`, `strcpy`, `strncpy`,
`strnlen`, `strcat`, `strncat`, `strchr`, `strrchr`, `strstr`, `strspn`, `strcspn`, `strpbrk`, `_stricmp`, `_strnicmp`, `atoi`, `atoll`, `atof`, `strtol`, `strtoul`, `strtoull`, `strtod`, `wcslen`, `wcscmp`, `wcsncmp`, `wcscpy`, `wcsncpy`, `wcsnlen`, `_wcsicmp`, `_wcsnicmp`, `_wtoi`, `_wtoll`, `_wtof`, `wcstol`, `wcstoul`, `wcstoull`, `wcstod`, `wcscat`, `wcsncat`, `wcschr`, `wcsrchr`, `wcsstr`, `wcsspn`, `wcscspn`, `wcspbrk`, `isalpha`, `isdigit`, `isalnum`, `isspace`, `islower`, `isupper`, `tolower`, `toupper`, `iswalpha`, `iswdigit`, `iswalnum`, `iswspace`, `iswlower`, `iswupper`, `towlower`, `towupper`, `abs`, `llabs`, `fabs`, `floor`, `ceil`, `round`, `trunc`, `sqrt`, `pow`, `fmod`, `hypot`, `sin`, `cos`, `tan`, `atan2`, `asin`, `acos`, `atan`, `sinh`, `cosh`, `tanh`, `exp`, `log`, `log10`, `log2`, `exp2`, `ldexp`, `frexp`, `modf`, `copysign`, `nextafter`, `fdim`, `fmax`, `fmin`, `fma`, `sqrtf`, `powf`, `fmodf`, `hypotf`, `sinf`, `cosf`, `tanf`, `atan2f`, `asinf`, `acosf`, `atanf`, `sinhf`, `coshf`, `tanhf`, `expf`, `logf`, `log10f`, `log2f`, `exp2f`, `ldexpf`, `frexpf`, `modff`, `copysignf`, `nextafterf`, `fdimf`, `fmaxf`, `fminf`, `fmaf`, `floorf`, `ceilf`, `roundf`, `truncf`, `remainder`, `remainderf`, `remquo`, `remquof`, `cbrt`, `cbrtf`, `erf`, `erff`, `erfc`, `erfcf`, `tgamma`, `tgammaf`, `lgamma`, `lgammaf`, `log1p`, `log1pf`, `expm1`, `expm1f`, `nearbyint`, `nearbyintf`, `rint`, `rintf`, `lrint`, `lrintf`, `lround`, `lroundf`, `llround`, `llroundf`, `llrint`, `llrintf`, `scalbn`, `scalbnf`, `printf`, `fprintf`, `sprintf`, `snprintf`, `scanf`, `fscanf`, `sscanf`, `fgets`, `fopen`, `fclose`, `fread`, `fwrite`, `fseek`, `ftell`, `rewind`, `fflush`, `remove`, `rename`, `tmpfile`, `tmpnam`, `getenv`, `system`, `exit`, `abort`, `time`, `clock`, `difftime`, `mktime`, `rand`, `srand`, `qsort`, `bsearch`, `malloc`, `calloc`, `realloc` and `free` also have their names and prototypes if they are linked into the file. They are known by their first bytes, and `strspn` and `strcspn` of 14.44 also by one later byte, in
Visual C++ 2010, 2013 and 14.44. These have one routine for `memcpy` and `memmove`, and a call of either is `memmove` here. `memcpy` is only a copy made with `__movsb`. `atol` is the same code as `atoi`, and a call of either is `atoi` here. `_atoi64` is `atoll`, `_strtoui64` is `strtoull`, and `strtold` of 14.44 is `strtod`. In the same way `_wtol` is `_wtoi` here, `_wtoi64` is `_wtoll`, `_wcstoui64` is `wcstoull`, and `wcstold` of 14.44 is `wcstod`. `_iswalpha_l` is `iswalpha`, and so with the other five `isw` routines. `labs` is the same code as `abs`, and a call of either is `abs` here. `_abs64` and `imaxabs` are `llabs`. `fabs` of 14.44 is also known by the mask it reads. `floor`, `ceil` and `trunc` of 14.44 are also known by the function they go to for SSE4.1, and `truncl` is `trunc` there. 2010 has no `round` or `trunc`. `sqrt` is also known by its `sqrtsd`, and `pow` of 14.44 by the function it goes to without FMA3. `_hypot` is `hypot` here, and in 14.44 `powl`, `fmodl` and `hypotl` only jump to `pow`, `fmod` and `hypot`. `atan2` of 14.44 is known in the same way as `pow`, and `sinl`, `cosl`, `tanl` and `atan2l` there only jump to `sin`, `cos`, `tan` and `atan2`. `asin`, `acos`, `atan` and `sinh` of 14.44 are also known in the same way as `pow`, and `sinhl` there only jumps to `sinh`. `cosh` and `tanh` of 14.44 are known in the same way too, and `expl` and `logl` there only jump to `exp` and `log`. `exp2` of 14.44 is known in the same way as `pow`, and `exp2l` and `ldexpl` there only jump to `exp2` and `ldexp`. 2010 has no `log2` or `exp2`. `_copysign` is `copysign` here and `_nextafter` is `nextafter`, and 2010 only has them by those names. `nextafter` of 2013 and 14.44 is known by the function it jumps to, `nexttoward`, which keeps its number if it is called itself. `fdiml`, `fmaxl`, `fminl` and `fmal` are the same code as `fdim`, `fmax`, `fmin` and `fma`, and have those names here. `fma` of 14.44 is also known by the function it goes to without FMA3. 2010 has none of these four. `sqrtf` is also known by its `sqrtss`, and `_hypotf` is `hypotf` here. `atan2f`, `asinf`, `acosf`, `atanf`, `sinhf`, `coshf`, `tanhf`, `log2f` and `exp2f` of 14.44 are known in the same way as `pow`. 2010 has no `log2f` or `exp2f`. `ldexpf` is only in the header, and is known as 14.44 compiles it, by its call of `ldexp`. `frexpf` is known in the same way, by its call of `frexp`. `_copysignf` is `copysignf` here and `_nextafterf` is `nextafterf`, and 2010 only has them by those names. `nextafterf` of 2013 and 14.44 is known by the function it jumps to, `nexttowardf`. `fmaf` of 14.44 is also known by the function it goes to without FMA3, and 2010 has no `fdimf`, `fmaxf`, `fminf` or `fmaf`. `floorf`, `ceilf` and `truncf` of 14.44 are also known by the function they go to for SSE4.1, and 2010 has no `roundf` or `truncf`. `remquol` is the same code as `remquo`, and a call of either is `remquo` here. 2010 has no `remainder`, `remainderf`, `remquo` or `remquof`. `erf` and `erff` of 14.44 are known in the same way as `pow`. `cbrtl` and `erfl` are the same code as `cbrt` and `erf`, and have those names here. 2010 has no `cbrt`, `cbrtf`, `erf` or `erff`. `erfc`, `erfcf`, `tgamma` and `tgammaf` of 14.44 are known in the same way as `pow`. `erfcl` and `tgammal` are the same code as `erfc` and `tgamma`, and have those names here. 2010 has no `erfc`, `erfcf`, `tgamma` or `tgammaf`. `lgamma` and `lgammaf` of 14.44 are known in the same way as `pow`. `lgammal` and `log1pl` are the same code as `lgamma` and `log1p`, and have those names here. 2010 has no `lgamma`, `lgammaf`, `log1p` or `log1pf`. `nearbyint` and `nearbyintf` of 14.44 are known by the function they go to for SSE4.1. `expm1l` and `nearbyintl` are the same code as `expm1` and `nearbyint`, and have those names here. 2010 has no `expm1`, `expm1f`, `nearbyint` or `nearbyintf`. `rint` and `rintf` of 14.44 are known in the same way as `nearbyint`, and `lrint` and `lrintf` there also by their call of `rint` and `rintf`, which is all that tells them from `lround` and `lroundf`. `rintl` and `lrintl` are the same code as `rint` and `lrint`, and have those names here. 2010 has no `rint`, `rintf`, `lrint` or `lrintf`. `lround`, `lroundf`, `llround` and `llroundf` of 14.44 are also known by their call of `round` and `roundf`. `lroundl` and `llroundl` of 2013 are the same code as `lround` and `llround`, and have those names here. 2010 has no `lround`, `lroundf`, `llround` or `llroundf`. `llrint` and `llrintf` of 14.44 are known in the same way as `lrint` and `lrintf`. `llrintl` is the same code as `llrint`, `scalbln` and `scalbnl` are the same code as `scalbn`, and `scalblnf` is the same code as `scalbnf`, and a call of any has those names here. 2010 has no `llrint`, `llrintf`, `scalbn` or `scalbnf`. `printf`, `fprintf`, `sprintf` and `snprintf` of 14.44 are only in the header, and are known as `/O2` and `/O1` compile them. `printf` and `fprintf` there are also known by the functions they go through, which is all that tells them from `printf_s` and `fprintf_s`, and `sprintf` by the function it calls. `printf` of 2010 and 2013 is also known by the function that writes the text, which tells it from `wprintf`. 2010 and 2013 have no `snprintf`, and `_snprintf` keeps its number. `scanf`, `fscanf` and `sscanf` of 14.44 are only in the header too, and are known in the same way as `printf`, by the functions they go through. Those of 2010 and 2013 are also known by the function that reads the format. That tells them from `scanf_s`, `wscanf` and the like, which keep their numbers. `fgets` of 14.44 only jumps to the routine it is known by. `fopen` and `fread` are also known by the function they go to, and so are `fclose` and `fwrite` of 14.44. That tells them from `_wfopen`, `_fclose_nolock` and `_fwrite_nolock`, which keep their numbers. `ftell` is also known by the function it calls, and so are `fseek` and `rewind` of 14.44. That tells `fseek` from `_fseek_nolock`, which keeps its number, as `_fseeki64` and `_ftelli64` do. `remove` and `rename` are also known by the name of what they import, which tells them from `_rmdir`, `_wremove` and `_wrename`, and `tmpfile` and `tmpnam` by the function they call, which tells `tmpnam` from `_wtmpnam`. All of those keep their numbers. `_unlink` only jumps to `remove`, and a call of either is `remove` here. `getenv` is also known by the `strnlen` it calls, `system` by the `COMSPEC` it reads, and `exit` by the function it jumps to. That tells them from `_wgetenv`, `_wsystem` and `_exit`, which keep their numbers. `time`, `difftime` and `mktime` are `_time64`, `_difftime64` and `_mktime64`, and `mktime` is also known by the function it jumps to. `_mkgmtime64`, `_time32` and the others for a 32-bit time keep their numbers. `srand` is also known by the function it calls. `rand_s`, `qsort_s` and `bsearch_s` keep their numbers.
In 14.44 `malloc` only jumps to `_malloc_base`, and both are `malloc` here, as with the other three. Any
function that only jumps to one of these routines has its name. No other function of the runtime is known this way.

A parameter that the function itself reads or writes through is a pointer: `i32*` if all it uses is an
`i32` right there, and `u8*` if it uses offsets, which are in bytes, or several types. As a number
it is cast, as in `(u64)param_1 >> 4`. If the address is a sum of two values, both stay `u64`.

Names of vtables come from the RTTI of Visual C++ and clang, and `find` and `locate` know them too. They
include template arguments and unnamed namespaces: `N::Pool<N::(anonymous namespace)::Item, 64>::vftable`.
Classes local to a function, and rare template arguments such as arrays and addresses, have none.

A virtual call has its target if the function itself gave the object such a vtable before, on every path:
`/* N::C::vftable[1] */ sub_1140(param_1, param_2)`. Between the two there can be no start of a loop, no
other call, and no store through another pointer, as each could change the vtable. They have to be in the
same block if the function has an exception handler, a direct jump out of it, or a switch without a known table.

A parameter that the function gives such a vtable, right at the address it holds, is a pointer to that class:
`N::C* param_1`. Vtables of two classes, or only the one for a base at an offset, give no class.

A number that the function reads or writes at a fixed offset from such a pointer is a field, named by its offset:
`param_1->field_8`. A line before the function has its type: `// i32 N::C::field_8;`. The vtable, vectors, and bytes
that are used as two different values are no fields. Offsets of those are in bytes, as in `(u64)param_1 + 8`.

Only parameters have pointer types. Only those to a class have fields, and variables do not get the types of prototypes. The
arguments of other calls come from what the callee reads; for unknown imports and calls through a
pointer they are the argument registers set since the last call, which can be too many. Names of C++ functions lose their parameter types, and
templates stay mangled. An object on the stack is one
variable as far as a callee that gets its address uses it at fixed offsets. Where no callee shows that, as with
unknown imports and calls through a pointer, it can still appear as several. After `ucomiss`, `==` and `!=` do not show what happens for NaN.

## Source interfaces

`interfaces` names a method, as in `IDataCache::SetSize`, if all branches of the engine that the module can
belong to have that name in its slot. A branch is out if it lacks an interface whose name is in the module. If that
leaves none, all of them count. Modules of Source 2 get no names, as its headers are not public. The slots
are in `source_methods.blood`, which `python tools\source_methods.py` makes from the table of the Ghidra scripts.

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

- AVX-512, x87 and MMX instructions have a length but no name here, besides `fld`, `fstp`, `fadd`, `fsub`, `fsubr`, `fmul`, `fdiv`, `fdivr`, `fcom` and `fcomp` of a `double` or a `float` in memory, `fld` and `fstp` of a `long double` there, the arithmetic ones of these, also as `faddp` and so on, and `fcom`, `fcomp`, `fcompp`, `fucom`, `fucomp`, `fucompp`, `fcomi`, `fcompi`, `fucomi` and `fucompi` between two x87 registers, `fxch` of two, `fld`, `fst`, `fstp`, `ffree` and `ffreep` of one, `fabs`, `fchs`, `fsqrt`, `fsin`, `fcos`, `fsincos`, `fptan`, `fpatan`, `f2xm1`, `fyl2x`, `fyl2xp1`, `frndint`, `fscale`, `fprem`, `fprem1`, `fxtract`, `ftst`, `fxam`, `fnop`, `fincstp`, `fdecstp`, `fld1`, `fldz`, `fldpi`, `fldl2e`, `fldl2t`, `fldlg2` and `fldln2`, and as `fiadd` and so on of an integer of 16 or 32 bits in memory, `ficom` and `ficomp` of one, `fild`, `fistp` and `fisttp`, `fnstcw`, `fldcw`, and `fnstsw ax`, in 32-bit code. MakingRest fills those in from
  Capstone. They were 18 of 288,000 instructions in the five binaries checked.
- Only `exports`, `imports`, `strings`, `functions`, `function`, `find`, `xrefs`, `locate`, `disasm` and `graph` with
  `callees` read 32-bit x86 binaries. Every other command refuses them. A graph there has only direct
  calls: none through a register, a vtable or an import's slot, and no tail calls. Functions there start at exports and at the
  targets of direct calls. One that is only reached through a pointer or a jump is not known, and
  `xrefs` and `locate` give no function for an address in it. If the function before it jumps
  past it, it can count as part of that one. `find` gives no vtables there. An
  x87 or MMX instruction without a name that uses an address has the kind `address`. In a file without a relocation
  table, a number equal to an address counts as a reference to it.
- `function` reads a 32-bit x86 function only when it is code on 32-bit numbers in registers and
  its own stack slots, and on cdecl integer parameters, which it can add, subtract, negate, multiply,
  shift and combine with `and`, `or`, `xor` and `not`. A shift by `cl` is by `& 31`, as the processor does it.
  `movsx` and `movzx` give a parameter its size and sign. Other ones are `int`, as nothing there tells
  `unsigned` apart, and one that is never read is only known when a later one is. The C has the result,
  not the steps. A direct call is a statement before it, when its arguments are such numbers and it returns
  an `int`: either of a known function that can be read the same way, or, through a jump to its slot, of a C
  runtime import whose prototype is known, which can also return 1 or 2 bytes. `call [slot]`, right through the slot of an import, reads the same as
  a call of such a jump, for the same imports. A call either way of a function of any other DLL of Windows, such as
  `kernel32` or `ws2_32`, whose prototype is known is `stdcall`: the function removes its arguments itself, and code
  that removes them again is refused. Its arguments and result are integers of up to 8 bytes, pointers and handles, which are
  cast to and from `int`, or a `double` or `float`, also as `DOUBLE`, `DATE`, `FLOAT` or the OpenGL names, which are as for the C runtime below. An argument of 1 or 2 bytes is cast to its type in the prototype of either kind of import, as in
  `htons((u_short)param_1)`. A result of 1 or 2 bytes only fills `al` or `ax`, and is an `unsigned short call_1` or the like. `movsx` or `movzx` makes
  a number of it, and a function that returns right then returns that type. Any other use of it, also as the next argument, is
  refused, and so is a type whose sign is not known here. An argument of 8 bytes, such as a `long long` or `ULONGLONG`, takes
  two stack slots for either kind of import, and is made from both, as in `(unsigned long long)param_3 << 32 | (unsigned int)param_2`.
  A result of 8 bytes is in `edx` and `eax`, and is an `unsigned long long call_1` or the like. A function that returns with both
  still there returns that type, also when its source returned only the low half, which is the same code. Code can also use `eax` or `edx` alone, as `(int)call_1` or
  `(int)(call_1 >> 32)`, but a return is refused when `edx` can be part of a 64-bit result that is not whole.
  `add` and then `adc`, or `sub` and then `sbb`, of the low and high halves of two such integers are one sum or difference, as in `call_1 - param_1`, in registers or the function's own
  stack slots. Two parameters in a row that are used like this are one `long long param_1`, and cannot also be numbers or go to an import. An operand can also be a constant, or an `int` with 0 as its
  high half, which is `(unsigned long long)(unsigned int)param_1`. The result is an `unsigned long long` when an operand is. Between the two instructions only ones that keep the flags can be, and any other
  two halves, or an `adc` or `sbb` after anything else, such as `cmp`, are refused.
  `shld` and then `shl` of the low half, or `shrd` and then `shr` or `sar` of the high one, are one shift of such an integer, as in `param_1 << 5`. `shr` makes it one of an `unsigned long long`, as in
  `(unsigned long long)param_1 >> 5`, and `sar` one of a `long long`. A shift by `cl` is by `param_2 & 31` or the like, since only 5 bits of it count. Any other two halves are refused, and so are a `shld` or `shrd`
  without the other half shifted by the same count before the next branch, call or return.
  `mul` of two numbers of 32 bits is one unsigned product of 64, as in `(unsigned long long)(unsigned int)param_1 * (unsigned int)param_2`, whose halves are in `edx` and `eax` as those of a result are. So a function that ends
  with both still there returns an `unsigned long long`, also when its source only returned the low half as an `int`. Two stores right after each other of both halves of one such product, or of any other
  number that is known to have 8 bytes, to 8 bytes in a row are one, as in `*param_3 = (long long)param_1 * param_2` of a `long long* param_3`, or an `unsigned long long*` for one without a sign. They stay two of 4 bytes when a call, a branch or another
  read or write through a pointer is between them, or when anything else in the function uses only a part of these bytes. So do two constants, and two parameters that nothing else says are one. `imul` with one operand is the
  signed product, as in `(long long)param_1 * param_2`, and such a function returns a `long long`. Either of 8 or 16 bits is refused, and so is a branch on the flags after it.
  `div` of 32 bits is an unsigned division when `edx` is known to be 0 before it, as after `xor edx, edx`. The quotient in `eax` is `(unsigned int)param_1 / (unsigned int)param_2` and the remainder in `edx` the same
  with `%`. A function that returns either returns an `unsigned int`, and so does a store of one through a pointer write one. With the high half of a 64-bit integer in `edx` and its low half in `eax`, it divides that, as in
  `(unsigned int)((unsigned long long)param_1 / (unsigned int)param_2)` of a `long long param_1`. The instruction faults when the quotient has more than 32 bits, where the cast in the C cuts it, and one of constants that does is refused. So is anything else in `edx`.
  `idiv` of 32 bits is the signed division, `param_1 / param_2` and `param_1 % param_2` as an `int`, when `edx` is known to be the sign of `eax`, as after `cdq`. Of a 64-bit integer it is `(int)(param_1 / param_2)`. With anything else in `edx` it is refused, and so is any other use of what
  `cdq` left there, such as a return of it as the high half of a `long long`. Either of 8 or 16 bits or by a constant 0 is refused, and so is a branch on the flags after it.
  `and`, `or` or `xor` of the low halves and the same one of the high halves of two such integers are one operation, as in `(call_1 & param_1) | (param_2 ^ call_1)`, in either order, with any other code between them, and also
  with a constant, whose halves can differ. Nothing but their use links the two, so they are only one where both results are used as one integer of 8 bytes: in another such operation, sum, shift, comparison or argument, or when a function
  returns with them in `edx` and `eax`. When only two parameters in a row say so, and the function also uses one of the halves as a number, they stay operations on an `int`. So do any other two halves of parameters, and a return with
  different operations on the halves of a 64-bit result is refused.
  A low half that `and` with a constant masked is one `unsigned long long` with a high half that `xor` of a register with itself cleared, as in `call_1 & 255`, or
  `(unsigned long long)(unsigned int)(param_1 & 255)` for an `int`. The 0 can be moved through registers and stack slots, and bitwise operations on such halves keep it. So a function that returns an `int` like that, and
  cleared `edx` for something else, also gets that type. It stays an `int` when another return does not agree, or when `edx` is 0 in any other way.
  When two paths leave integers of 8 bytes with other halves in the same two places, or a loop changes one, that is one variable, as in `long long var_1`, in registers or the function's own stack slots. It is made from
  parameters, results of calls and constants, and is an `unsigned long long` when one of those that it is set to is. One of them has to be known as one number. When both only are two parameters in a row, bitwise operations on
  such, or a masked low half under a cleared high one, they are taken for one too, so a function that returns an `int`, and has such halves of two others in `edx`, also gets that type. They stay two `int` when the function
  uses one of the halves alone, or another return does not agree. The same goes for two parameters in a row as they are on one path and constants for both halves on the other, as in `var_1 = param_2;` and `var_1 = 0;`. So a function that
  returns an `int`, and leaves the parameter after it and a constant in `edx`, also gets that type.
  Bitwise operations on both halves of such parameters, also with constants for both halves, go with constants in the same way, as in `var_1 = param_2 & param_3;` and `var_1 = 5;`, or `var_1 = var_1 ^ param_2;` in a loop that starts at 0.
  They stay `int` when the halves have different operations, or when an operand is not two parameters in a row.
  A masked low half under a high one that `xor` cleared also goes with constants for both halves, as in `var_1 = (unsigned long long)(unsigned int)(param_2 & 255);` and `var_1 = -5;`, and the variable is an
  `unsigned long long`. The high constant cannot be 0, since that half is then the same on both sides, as in a function that returns an `int`: with 5 or 0 on the other path they stay `int`. A path that has only 4 bytes, the halves the other way around or those of two numbers
  makes no such variable, and neither does a result of 4 bytes with 0 as its high half, or a masked low half of one of 8.
  Branches on `cmp` or `test` of the high halves and then of the low ones are one comparison of two such integers in an `if` or loop, as in `param_1 < param_2`, or
  `(unsigned long long)param_1 < (unsigned long long)param_2` for `ja` and `jb` on the high halves. The branches have to go the right way for every order of both halves, and the low ones are always
  compared unsigned. Anything else is refused. `==` and `!=` can compare either half first, but are the same code as two comparisons of an `int`. They are only one when a side is known to have 8 bytes, or each side is two parameters in a row, such a masked number, or made from such by bitwise operations. A masked one can also be compared with a constant.
  A C runtime import can also take and return a `double`, as `cos` and `pow` do. An argument of that type takes two stack slots, and has to be
  two parameters in a row that are passed on as they are, an earlier result, a constant, or computed from these. The parameters are then one `double param_1`, and the
  next one is `param_2`, although it is in the third slot. A constant is one that `fld` reads from
  read-only data of the file, as in `pow(param_1, 2.0)`. One in writable or executable data, or that the loader changes, is refused, and so is an infinity or a NaN,
  and one whose halves are numbers in the code. Anything else as such an argument is refused too, and so is a
  parameter that is also used as a number. The result is in `ST(0)`, and is a `double call_1` that the function can return from there. `fld` and `fstp` move
  a `double` between `ST(0)` and the function's own stack, also to pass it on, and `fld` reads a `double` parameter. A constant can also be returned as it is. `fstp` through a pointer
  parameter is `*param_1 = call_1` or `*param_1 = 2.0`, and `fld` through one is a `double var_1` that is set to `*param_1` there, so that it stays before later writes. `fadd`, `fsub`, `fmul` and `fdiv` of `ST(0)` by a `double` on the stack or a constant that `fld` could read are the C for that, as in `(param_1 + 2.0) * param_2`,
  in the order of the code and never simplified. x87 registers can be more precise than a `double`, so the last bits of the
  C can differ where the code stores no value in between. The forms between two x87 registers, also those that pop, are the same for values that `fld` loaded, as in
  `param_1 * param_2 + param_3 * param_4`. All but `ST(0)` have to be used up before the next call, branch or return, and `fild` is refused while there is a value, unless one of them is a `long double`. `fsubr` and `fdivr` are the same with the operands swapped, as in `param_2 - param_1`, for a `float` too. `fabs`, `fchs` and `fsqrt` of `ST(0)` are `fabs(param_1)`, `-param_1` and `sqrt(param_1)`, and `fabsf(param_1)` and `sqrtf(param_1)` for a `float`. `fsin` and `fcos` are `sin(param_1)` and `cos(param_1)`, or `sinf(param_1)` and `cosf(param_1)`, and `fsincos` is both, as in `sin(param_1) / cos(param_1)`. `fptan` is `tan(param_1)` or `tanf(param_1)` with `1.0` or `1.0f` on top of it, and `fpatan` is `atan2(param_1, param_2)` or `atan2f(param_1, param_2)` of `ST(1)` and `ST(0)`. The C does not show that the x87 ones leave an angle of 2 to the 63rd or more as it is, where `fptan` also puts no `1.0` on top. `f2xm1` is `exp2(param_1) - 1.0`, and `fyl2x` and `fyl2xp1` are `param_1 * log2(param_2)` and `param_1 * log2(param_2 + 1.0)` of `ST(1)` and `ST(0)`, or the same with `exp2f`, `log2f` and `1.0f` for a `float`. Near 0 the C of `f2xm1` and `fyl2xp1` is less exact than they are, as it rounds before it subtracts or after it adds the 1. `frndint` is `nearbyint(param_1)`, or `nearbyintf(param_1)` for a `float`, and `trunc(param_1)` or `truncf(param_1)` while the control word that the function set makes x87 truncate. A computed `float` is computed as a `double` for it, as the x87 stack does not round it first. `fscale` is `scalbn(param_1, param_2)`, or `scalbnf` for a `float`, of `ST(0)` and an `int` or `short` that `fild` loaded to `ST(1)`, and `scalbn(param_1, (int)param_2)` of any other `ST(1)`, which it truncates in every rounding mode and leaves on the stack. It is refused while x87 truncates. An `ST(1)` that does not fit an `int` is undefined in C. `fprem` and `fprem1` are `fmod(param_1, param_2)` and `remainder(param_1, param_2)`, or `fmodf` and `remainderf` for two `float`, of `ST(0)` and `ST(1)`, which stays on the stack. A computed `float` is computed as a `double` for them too. The C does not show that one of them alone only does a part of the division when the exponents are 64 or more apart. The loop that repeats them until it is done reads the status word, which is refused. `fxtract` is `logb(param_1)`, the exponent, with `scalbn(param_1, -1 - ilogb(param_1)) * 2.0`, the mantissa from 1 up to 2 with the sign, on top of it, or `logbf`, `scalbnf`, `ilogbf` and `2.0f` for a `float`. The mantissa is twice that of `frexp`, and the C needs no variable for its exponent. Both are exact, also for 0 and an infinity, and a computed `float` is computed as a `double` for them. These are the functions of `<math.h>`, not calls in the code, so they have no prototype in the C. `fld1` and `fldz` are `1.0` and `0.0`, or `1.0f` and `0.0f` next to a `float`. `fldpi`, `fldl2e`, `fldl2t`, `fldlg2` and `fldln2` are pi and the logarithms log2(e), log2(10), log10(2) and ln(2) as the nearest `double`, as in `3.141592653589793 * param_1`, so a `float` next to one is cast to a `double`. A `double` on the stack can also be copied as its two halves, but any other use of a half is refused. So is
  a `double` that is read by arithmetic right through a pointer, is stored in a parameter, or differs between two paths. The other x87 instructions have no name here, so code that computes or compares in any other way with a `double` is refused.
  A C runtime import can take and return a `float` too, as `cosf` does. An argument of that type takes one stack slot, and has to be a parameter that
  is passed on as it is, which is then a `float param_1`, an earlier result, a constant, or computed from these. A constant is read from read-only data under the same rules as a `double`, as in `powf(param_1, 2.0f)`. `fld` and `fstp` move a `float` between `ST(0)` and the function's own stack, and `fld` reads
  a `float` parameter. `fadd`, `fsub`, `fmul` and `fdiv` of `ST(0)` by a `float` that `fld` could read are the C for that, as in `(param_1 + param_2) * param_1`, with the
  same limits and the same difference in the last bits as for a `double`. `fld` and `fstp` through a pointer parameter are as for a `double`, with a `float var_1` and `*param_1 = 2.0f`. Arithmetic right through a pointer is refused.
  `fstp` of a `float` to a `double` is a cast, as in `cos((double)param_1)`, and so is one of a `double` to a `float`, as in `*param_2 = (float)param_1`. Arithmetic on one of each casts
  the `float`, as in `(double)param_1 + param_2`. The x87 stack does not round a computed `float` before it is stored as one, so as a `double` it is `(double)param_1 + (double)param_2`,
  and only `(double)(param_1 + param_2)` when it was. A comparison of one of each casts the `float` in the same way.
  `movss` and `movsd` move a `float` and a `double` between `xmm` registers, or from a parameter, the function's own stack or read-only data to one, and from one to that stack. Through a pointer parameter they are as `fld` and `fstp`, with a `float var_1` and `*param_1 = 2.0f`, and the other scalar SSE instructions below read a `float` or `double` through one in the same way. `addss`, `subss`, `mulss`, `divss` and their `sd` forms compute with
  one that they could read, as in `(param_1 - param_2) * param_1`, which is rounded to its type at once.
  `sqrtss` and `sqrtsd` are `sqrtf(param_1)` and `sqrt(param_1)`. `minss` and `maxss` and their `sd` forms are `param_1 < param_2 ? param_1 : param_2` and `param_1 > param_2 ? param_1 : param_2`, with the first operand on the left. Like them, that gives
  the second operand when either is a NaN or both are 0, also of other signs, where `fmin` and `fmax` do not. `cvtsi2ss` and `cvtsi2sd` of a 32-bit integer are `(float)param_1` and `(double)param_1`, `cvttss2si` and `cvttsd2si` are `(int)param_1`, and `cvtss2sd` and `cvtsd2ss` are `(double)param_1` and `(float)param_1`. `cvtss2si` and `cvtsd2si`, which round as the processor is set to, are `(int)nearbyintf(param_1)` and `(int)nearbyint(param_1)`. A number that does not fit an `int` is undefined in C, and the C can round after a call that the code rounds before, which only matters if the call changes the rounding mode. `xorps`, `xorpd` and `pxor` of an `xmm` register with itself make it `0.0f` or `0.0`, as the instruction that reads it needs, and are refused with any other operand. As a cdecl function returns in `ST(0)`, `fld` has to load the result from the stack. A value in an `xmm` register is known up to the next
  call, also through branches and loops. One that differs between two paths or changes in a loop is a `float var_1` or `double var_1`, where a cleared register has the type of the other value. When a path leaves none there, or one of the other type, it is not known after them, and so is one that only a loop puts there. A branch after `ucomiss`, `comiss`, `ucomisd` or `comisd`, with only instructions between that keep the flags, is the condition of an `if` or a loop as after `fcomi` below, also for a NaN,
  as in `param_1 > param_2`, `!(param_1 >= param_2)` for `jb` and `isunordered(param_1, param_2)` for `jp`. Two branches to the same place, as `jp` and `jne` for `!=`, are refused as they are elsewhere. A use of an `xmm` register that is not known, one as the other type, and a return of nothing with a value in `xmm0` are refused, as is every other SSE instruction.
  `fild` of an `int` parameter, stack slot or `*param_1` is a cast, as in `cos((double)param_1)`, or `(float)param_1` when it is stored as a `float`. `fisttp` is `(int)param_1`.
  `fiadd`, `fisub`, `fimul` and `fidiv` of `ST(0)` by such an `int` or a `short`, and `fisubr` and `fidivr`, which swap the operands, cast it to a `double` in the same way, as in `param_1 + (double)param_2`. A `float` in `ST(0)`
  is then cast too, as in `(float)((double)param_1 + (double)param_2)` when the sum is stored as one.
  So is `fistp`, but only after `fldcw` of the function's own control word with `or` of both rounding bits, since it rounds to the nearest otherwise. The control word has to be back
  before the next call, branch or return, and arithmetic or `fstp` before that is refused. A number that does not fit an `int` is `0x80000000` in the code and undefined in C.
  The forms of 16 and 64 bits are the same with a `short` and a `long long`, as in `(float)param_1` of a `short param_1` and `*param_2 = (long long)param_1`. One of 64 bits takes two stack slots, which are
  joined as for an argument of 8 bytes, as in `(double)((long long)((unsigned long long)param_2 << 32 | (unsigned int)param_1))`, and is returned in `edx` and `eax`. The x87 stack has all 64 bits of it and
  a `double` only 53, so arithmetic or a comparison right on it can differ in the C. `fild` of two slots with 0 in the high one converts an `unsigned int`, as in
  `(double)((unsigned int)param_1)`. An `unsigned long long` is known by the `fadd` after `fild` that adds 0 or 2 to the 64th from a table of two `float` in read-only data, by the sign bit of the high slot.
  The form with a branch around an `fadd` is refused where its sides meet with the value in `ST(0)`. The low 4 bytes of a truncation to 64 bits, returned or stored through a pointer on their own, are
  `(unsigned int)((long long)param_1)`. A truncation to an `unsigned long long` is not recognized.
  A call while a value is in `ST(0)`, a branch or loop that leaves it on one path only, and a number in `eax` at the return that is not a pointer the code reads or writes through are refused.
  `fcom` or `fcomp` of `ST(0)` with a `double` or `float` that `fld` could read, then `fnstsw ax`, `sahf` and a branch, is the condition of an `if` or a loop, as in
  `param_2 > param_1`. A NaN takes `jb`, `jbe` and `je` too, so these are `!(x >= y)`, `!(x > y)` and `!(x < y || x > y)`, and `jne` is `x < y || x > y`. `ficom` and `ficomp` with an `int` or a `short` in memory are the same with both sides
  as a `double`, as in `param_1 > (double)param_2`. `fcom` and `ficom` leave `ST(0)` there.
  `fcom`, `fcomp` and `fcompp` of `ST(0)` with another x87 register are the same for two values that are there, and pop none, one or both of them. At most one can be left at the branch.
  So are `fucom`, `fucomp` and `fucompp`, which only differ in that a quiet NaN is no invalid operation. The C does not show that.
  `fcomi` and `fucomi`, and `fcompi` and `fucompi`, which pop and which Intel calls `fcomip` and `fucomip`, are the same without `fnstsw ax` and `sahf`.
  `ftst` is `fcom` with 0, as in `param_1 > 0.0`. After `fxam`, `fnstsw ax` and `sahf`, `je` and `jne` are `param_1 == 0.0` and `param_1 != 0.0`. The branches on its other classes are refused.
  `fnop` does nothing, and `fincstp` and `fdecstp` change no value, only which register is `ST(0)`. `fincstp` makes `ST(1)` the new `ST(0)`, and `fdecstp` is only read where it takes that back. Between the two, a push, a pop, a call, a branch and a return are refused. None of the three is in the C, and they keep the flags, but `fnstsw ax` after them is refused.
  `ffree` empties an x87 register that has a value and moves no other, and `ffreep` also pops `ST(0)`. So `ffree st(0)` and `fincstp`, or `fincstp`
  and `ffree st(7)`, drop a value as `fstp st(0)` does. Neither is in the C, and they keep the flags, but `fnstsw ax` after them is refused. Any use of an emptied register before
  a push, or an `fst` or `fstp` to it, fills it is refused, and so are a `fdecstp` back to one that a `fincstp` left behind, and a call, a branch or a return with a value under an empty `ST(0)`.
  `fxch` swaps `ST(0)` with another x87 register that has a value, `fld` pushes a copy of one, `fst` and `fstp` write `ST(0)` over one, or into one that `ffree` or `ffreep` emptied, and `fstp st(0)` drops `ST(0)`. None of these is in the C, and a branch after them can still be on an earlier `fcompi` or `sahf`, but `fnstsw ax` after them is refused. A call whose result `fstp st(0)` drops, or `fst` or `fstp` overwrites, without a copy of it left, is only a statement, as in `cos(param_1);`, unless a comparison still reads it, and `eax` has no number after it. `jp` and `jnp`,
  which only ask for a NaN, are `isunordered(param_1, param_2)` and `!isunordered(param_1, param_2)` after any of these comparisons, but refused after `fxam`. A `test` of `ah` instead of `sahf` is refused. A `float` on the stack that differs between two paths or changes in a loop is a `float var_1`. A `double` there is not, and its later use is refused.
  `fld` and `fstp` of 80 bits copy a `long double`, which has the 12 bytes that GCC gives it: a parameter of three slots, one on the stack, or what a pointer parameter points to, as in `*param_1 = param_2` and `*(long double*)((char*)param_1 + 12)`. A function can return one. `fadd`, `fsub`, `fsubr`, `fmul`, `fdiv` and `fdivr` between two x87 registers, also as `faddp` and so on, compute with two of them, as in `(param_1 + param_2) * param_3`. A `double` or a `float` next to one, also in memory, or that `fstp` stores as one, is cast to it, as in `param_1 + (long double)param_2`. x87 does not round what it computes, so a product of two `double` that goes on to one is `(long double)param_1 * ((long double)param_2)`, and `(long double)((double)(param_1 * param_2))` only if the code stored it as a `double` before. `fstp` of a `long double` as a `double` or a `float` is a cast of all of it, as in `(double)(param_1 + param_2)`. An integer that `fild`, `fiadd` and so on read is cast to it too, as in `param_1 + (long double)param_2`, and never by way of a `double`, which can round one of 8 bytes. A `long double` has every one of them. It has a sign unless the code shows that it has none: with 0 in the high slot it is `(long double)((unsigned int)param_2)`, and after the `fadd` from the table above it is a cast of the `unsigned long long`. Any other correction by the sign bit, also one with a branch around an `fadd`, is refused. `fisttp`, or `fistp` that truncates, of one is `(int)param_1`, or the same with a `short` or a `long long`. `fld1` and `fldz` next to one are `1.0L` and `0.0L`, and the other constants have the 21 digits that give all 64 bits of the mantissa that x87 loads when it rounds to the nearest, as in `param_1 * 3.14159265358979323846L`. One that `fstp` stored as a `double` before is `(long double)((double)3.141592653589793)`. While x87 truncates, the last bit of these can be another one, so one that was loaded then is refused next to a `long double`. Such a literal needs a compiler whose `long double` has 80 bits, as that of GCC does. `fabs`, `fchs`, `fsqrt`, `fsin`, `fcos`, `fsincos`, `fptan`, `fpatan`, `f2xm1`, `fyl2x`, `fyl2xp1`, `frndint`, `fscale`, `fprem`, `fprem1` and `fxtract` of one are as for a `double`, with the functions of `<math.h>` for a `long double` and constants that end with `L`: `fabsl(param_1)`, `-param_1`, `sqrtl(param_1)`, `sinl(param_1)`, `cosl(param_1)`, `tanl(param_1)` with `1.0L` on top, `atan2l(param_1, param_2)`, `exp2l(param_1) - 1.0L`, `param_1 * log2l(param_2)`, `param_1 * log2l(param_2 + 1.0L)`, `nearbyintl(param_1)` or `truncl(param_1)`, `scalbnl(param_1, param_2)` or `scalbnl(param_1, (int)param_2)`, `fmodl(param_1, param_2)`, `remainderl(param_1, param_2)`, and `logbl(param_1)` with `scalbnl(param_1, -1 - ilogbl(param_1)) * 2.0L` on top. They differ from the instructions where those for a `double` do. When one of two operands is a `long double`, the other one is cast to it, except an `int` or `short` that `fild` loaded for `fscale`. The result of any of these for a `double` or `float` is computed again as a `long double` next to one, as in `sqrtl((long double)param_1) + param_2`, unless the code stored it before. Arithmetic of one with the `double` or `float` result of a call that was not stored first, or with what was computed from that, is refused, as is a store of these as a `long double`. All the comparisons above read one too, with the same conditions for a NaN, and cast a `double`, a `float` or an integer on the other side to it, as in `param_1 > (long double)param_2`. A computed one is cast as in arithmetic, the constants of x87 are the same as there, and the 0 of `ftst` is `0.0L`. Unstored results are refused there too, and so is `fxam`, which does not tell a denormal `long double` from 0. `fistp` of it that is not known to truncate, one at an index, through a loaded pointer or in a loop that moves the pointer, one that two paths leave different on the stack, and a `stdcall` function that uses one and also calls a parameter or a loaded pointer are refused.
  A direct call of a cdecl or `stdcall` function in the file that takes or returns a `long double` is read too, as in `long double call_1 = sub_1040(param_1, param_2, param_3)`, also with integers, pointers, `double` and `float` among its arguments. An argument of that type takes three stack slots. It is a parameter that is passed on as it is, or what `fstp` stored there, such as an earlier result or `(long double)param_1`. The caller has to remove its 12 bytes with the others, or the `ret` of a `stdcall` function does, which then is a `long double __stdcall sub_1040(long double param_1)` or the like. That `ret` has to remove exactly the parameters that the function reads, as below, and code that removes them again is refused. The result in `ST(0)` has all of its bits, so arithmetic with it, a cast of it and an `fstp` as one need no store first. A constant whose parts are pushed as three integers is refused. The function can also call a parameter, as in `sub_1040(param_1, (long double (*)(void))param_2)`, but not when it is a `stdcall` one.
  A cdecl call through a parameter can have a `long double` as an argument or result too, as in `long double call_1 = param_1(param_2, param_3)` of a `long double (*param_1)(int, long double)`, also with integers, pointers, `double` and `float` among the arguments, and with the same tests for 0 around it as below. The three slots of an argument have to be what `fstp` stored there through `esp` in the same block, and the `add` to `esp` right after the call has to remove its 12 bytes with the others. x87 does not show whether the function returned a `long double`, a `double` or a `float`. It is a `long double` when the code after the call in the same block stores all 10 bytes of the result, or of what it computed with it and did not store before, or computes or compares either with a `long double` that it loaded. So one that is a `double` in the source and only meets a `long double` is one too, which has all that `ST(0)` can have. Any other use says a `double` or a `float`, as below, also when the function only returns it, and one that is dropped has the type of another call of the same parameter, or is a `double`. Two calls of a parameter that do not agree on this are refused, and so are three parts that are pushed as integers when they are a `long double` elsewhere, and any `long double` in a call that is `stdcall`, `thiscall` or `fastcall`, or that goes through a loaded pointer.
  A direct call of a cdecl function in the file that takes or returns a `double` or a `float` is the same as one of such an import, as in `double call_1 = sub_1040(param_1, param_2)`, when that function can be read itself. Its parameters and result have the types that its own pseudocode gives them. It can also take pointers, which are cast as in `sub_1040((double*)param_1, param_2, param_3)`, and return nothing, or an integer of 8 bytes in `edx` and `eax`, which is a `long long call_1` or an `unsigned long long call_1` as for an import. The caller has to remove exactly the arguments that it pushed. A direct call of a `stdcall` function in the file is read too, when that function returns nothing, an `int`, such an integer of 8 bytes, or a `double`, a `float` or a `long double` in `ST(0)`, and its `ret` removes exactly the parameters that it reads, with none left out. These are integers of up to 4 bytes, a `long long`, `double`, `float`, `long double` and pointers, which are cast as in `sub_1040(param_1, param_2, (double*)param_3)`. Its own pseudocode is then a `double __stdcall sub_1040(double param_1)` or the like, and code that removes the arguments again is refused. So is any other function whose `ret` removes parameters. A call that returns nothing, such as one of `Sleep`, is only a statement, and `eax` has no number after
  it: code that uses it is refused, and a function that returns right then returns nothing either. An address of a
  string is a number there, as anywhere else. The few `cdecl` functions of these DLLs, as those of
  the C runtime in `ntdll`, are refused. So are imports of unknown DLLs or by number, with more arguments after a `...`,
  with a `long double`, a struct, or a type of 8 bytes on x64 that is not known to have the size of a pointer or 8 bytes here too, such as `size_t` or `time_t`.
  A branch right
  on a `cmp`, or on a `test` of a register with itself, is an `if`, with a `var_1` for what its sides leave
  different. So is a `je`, `jne`, `js` or `jns` right on the result of `add`, `sub`, `inc`, `dec`,
  `and`, `or`, `xor`, a `test` of two numbers, or a shift by a constant. Other branches there also need the
  carry, overflow or parity flag, and are refused. So is one right on a shift by a `cl` that is not constant:
  when that is 0, the flags are older. Conditions that share a side, as `&&` and `||` do, are refused. A loop is a `while`
  or a `do`, with a variable for each number it changes, when such a branch at its start or its end is the
  only way out and one place goes back. One with a `break`, a `continue` or a `return` is refused. A parameter
  that is read or written through, right at its address, is a pointer such as `int*` or `short*`, and each read
  is a `var_1`. A pointer that is only written has a signed type. One that is also used as a number or
  passed on is refused, and so is a call of a function that does this. One that is returned as it is, also when it is just left in `eax`, gives the function its type.
  A read or write at a fixed positive offset is `*(int*)((char*)param_1 + 4)`, or `*(double*)((char*)param_1 + 8)` or the same with `float*` for `fld`, `fstp` and the scalar SSE instructions, or with `long long*` for two stores that are one of 8 bytes, and a pointer that is only used
  with offsets is a `void*`. Accesses that overlap with another size or sign are refused. A `float` at an index times 4 from such a pointer, or a `double` at one times 8, that `fld`, `fstp`, x87 arithmetic, `fcom`, `fcomp` or a scalar SSE instruction reads or writes
  is an element, as in `param_1[param_2 + 1]`, or `((double*)((char*)param_1 + 4))[param_2]` where the constant offset is not a multiple of the size. The index is a constant, a parameter, a variable or a result of a call, or one that the code computes from these by only adding, subtracting, multiplying, dividing, shifting and with `and`, `or`, `xor` and `not`, as in `param_1[(param_2 * param_3 & 255) - 1]` or `param_1[~(param_2 % param_3)]`. The pointer can also have bytes added to it or subtracted from it, as in `((int*)((char*)param_1 + param_3))[param_2]`; where either side of a sum can be the pointer, the left one is, unless only the other is already used as one. It can also be loaded through a pointer parameter, at its address, a fixed offset or an index, also with bytes added or subtracted after that. That load is an `int` variable, and each element has a cast to its own type, as in `var_1 = param_1[param_3]` and `((float*)var_1)[param_2]`, or `((float*)((char*)var_1 + 4))[param_2]`. More pointers can be loaded through that one in the same ways, each through the one before, as in `var_2 = *(int*)((char*)var_1 + 8)` or `var_2 = ((int*)var_1)[param_3]` and `((float*)var_2)[param_2]`. An integer, `float` or `double` right at the address in any of these pointers, or at a fixed positive offset from it, is read and written with a cast too, as in `*(double*)var_1` and `*(short*)((char*)var_2 + 4)`. A loop can load the next pointer through the one before, as one that follows a linked list does. The variable for it is a pointer with its own type, as in `var_2 = (int*)var_4`, `*var_2` and `var_2[param_2]`, under the same rules as a pointer parameter, so one that points to two types is refused. A loop can also add a constant number of bytes to a pointer parameter, a loaded pointer or what a direct call gave, or subtract it, as one that goes forward or backward through an array does. That variable is such a pointer too, as in `var_2 = (int*)((char*)var_2 + 4)`, and `*(int*)((char*)var_2 - 4)` reads before it. What the rounds read and write has to agree where they overlap. The number of bytes can also be one that the code computes from parameters, as in `var_2 = (int*)((char*)var_2 + param_3)`. Any round can then reach any place, so all that is read and written through that variable has to have one type. One that moves by a variable that the loop changes is refused, since that could be the pointer. A cdecl or `stdcall` function in the file that returns such a pointer, a pointer parameter as it is, one that was loaded outside a loop and is read or written through, as in `return (int*)var_1`, or the result of a direct call that is one, and nothing but these and 0, returns its type, as in `int* sub_1040(int param_1)`. What a direct call of it gives is then an `int* call_1`, and `*call_1`, `*(int*)((char*)call_1 + 8)` and `call_1[param_2]` read and write through it, where the types have to agree with those in the function. One whose returns do not agree on a type, or also give a number, returns an `int`, and code that uses that as a pointer is refused. It is refused itself when one of these is a pointer parameter. What a call gave can have bytes added or subtracted before the code reads or writes through it, as in `*(int*)((char*)call_1 - 4)` and `((int*)((char*)call_1 + 4))[param_2]`. A pointer parameter, a pointer that was loaded outside a loop or one that a call gave can also be returned with bytes added, or a constant subtracted, as in `return (int*)((char*)param_1 + 4)`. The type is that of what the function reads or writes there, that of the elements for an array, and otherwise `void*`. An address in the middle of a number that the function reads or writes is no such pointer. An index with a quotient or remainder of a 64-bit integer, one made from a pointer,
  another scale, any other instruction at an index, and a pointer that is also used for another type are refused. An integer of 1, 2, 4 or 8 bytes at an index times its size is
  such an element too, and `movsx` or `movzx` tells whether one of 1 or 2 bytes has a sign. One of 8 bytes is read or written by both of its halves, or by x87, and is refused when only one half is used.
  Any other negative offset, any other index, any other use of a pointer read through a pointer, such as one that the paths of an `if` leave different, an
  indirect call other than one right through an import's slot or one through a register or a stack slot of the function itself that holds the constant address of a function of the file, which is as a direct call of that, also when only such pointers reach it, if it starts right after the end of other code or filler and no jump goes there, or one of a parameter without arguments, which is then an `int (*param_1)(void)` when the code computes with the result, or a `void (*param_1)(void)` when it drops it, or a `float (*param_1)(void)` when the code after it in the same block only stores `ST(0)` as a `float`, or a `double (*param_1)(void)` when that computes with `ST(0)`, stores it as a `double` or only drops it, or a `long double (*param_1)(void)` as above, or a `long long (*param_1)(void)` when that also reads `edx` and uses both halves as one number, which is an `unsigned long long` when the first shift or division of the high half, or a comparison at the end of the block, has no sign, or with integers of 4 bytes, pointer parameters, and each `float`, `double` or `long double` that `fstp`, `movss` or `movsd` stored through `esp`, that an `add` to `esp` right after the call removes, exactly those, which is then such as an `int (*param_1)(int, int)`, an `int (*param_1)(double, int)` or a `void (*param_1)(int*, float)`, where a parameter is a pointer when the function also reads or writes through it, before or after the call, or with such arguments, all pushed or stored in the same block, that nothing removes after the call, which is then such as an `int (__stdcall *param_1)(int*, int)`, a `double (__stdcall *param_1)(double, int)` or a `long long (__stdcall *param_1)(float)`, with the same results, or with a first argument that the same block sets in `ecx` and that nothing reads before the call, and any others on the stack that nothing removes, which is then such as an `int (__thiscall *param_1)(int*, int)`, a `double (__thiscall *param_1)(int*, double, float)` or a `long long (__thiscall *param_1)(int, int)`, where the first is an integer of 4 bytes or a pointer parameter, with the same results, or with the first two set so in `ecx` and `edx`, and any others on the stack that nothing removes, which is then such as an `int (__fastcall *param_1)(int*, int, int)`, a `double (__fastcall *param_1)(int*, int, double, float)` or a `long long (__fastcall *param_1)(int, int, int)`, where the first two are integers of 4 bytes or pointer parameters, with the same results, or one of a pointer that the code loads right at the address in a pointer parameter, or in a pointer that was loaded so, or at a fixed positive offset from it, with the same arguments, results and conventions, which is then such as `var_1 = *(int*)((char*)param_1 + 8)` and `(*(int (__stdcall *)(double, int))var_1)(param_2, 1)`, a switch, other memory or any other instruction makes it
  fail with the reason and the address. A call of a parameter is also refused when something else that can be an argument is on top of the stack, in `ecx`, `edx` or an `xmm` register, when its result in `ST(0)` or the high half of one in `edx` is only used in a later block, when both halves of a result are only used as separate numbers, or only the high one is,
  when its result is only returned or copied, which does not tell its type, when an argument is a `float` or `double` that the code pushed as integers or loaded again from the stack, a pointer that a loop changes or a call gave, or a pointer parameter with bytes added or subtracted, when two are the halves of one number of 8 bytes, when there is more than one, or a `float` or `double`, and not all are pushed or stored in the same block as the call, when another call of it has another number of arguments or other types, such as an `int*` and a `short*` or a number, or a result of another type, such as a `float` and a `double`, one in `ST(0)` and none there, a `long long` and an `int` or none, or a `long long` and an `unsigned long long`, when two calls of it have different calling conventions, and when the parameter is also used as anything else. One whose arguments nothing removes is also refused when the function has a `leave` or another instruction that sets `esp` anew, which hides who removes them, and when a call of another parameter follows whose arguments nothing removes or that has none, since what was pushed can be for either. Only a `test` or `cmp` with 0 that skips the call is not that, and is an `if (param_1 != 0)` around it, or an `if (param_1 == 0)` that returns before it. Any other condition on the parameter is refused. A call of a loaded pointer is refused for the same reasons, where all calls of what was loaded from one place have to agree, but the code can also use that pointer as a number. It is refused too when the code reads or writes through that pointer, when it was loaded at an index, and when the call itself loads it through `ecx`, or through `edx` with an argument in `ecx`, unless the caller removes arguments, since that can be an argument. One that the call, or a `mov` before it in the same block, loads right through a pointer parameter in `ecx` is a thiscall one with that as its first argument, such as `(*(int (__thiscall *)(void*, int))var_1)(param_1, param_2)`, when there are no arguments on the stack, as in `(*(int (__thiscall *)(void*))var_1)(param_1)`, or ones that nothing removes, that pointer is not also one of these, and nothing is set in `edx` for the call. So is one through `[eax + 8]`, or another register, that a `mov` before it in the same block loaded right at the address in `ecx`, as for a virtual method, such as `(*(int (__thiscall *)(int*, double, int))var_2)(param_1, param_3, param_2)`. This register can be `edx`. Returns that do not agree are refused too that do not agree, such as one without a value before the call and one with a value after it. `re_decompile` does not use
  it yet, and leaves pseudocode of 32-bit code to Ghidra.
- Encrypted code, such as a Steam-wrapped `.text` section, decodes as nonsense without a warning.
