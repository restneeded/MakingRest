"""Writes `prototypes.blood`, the prototypes of the functions that Windows and the C runtime export.

    python tools/prototypes.py [--clang CLANG] [--out FILE]

The Windows SDK's import libraries say what its DLLs export, and by which number. Its headers and
those of Visual C++ give the prototypes. Clang reads them: its syntax tree has the names and types
as they are written, and its output shows how each argument is passed.
"""
import argparse
import os
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]

HEADERS = """
winsock2.h ws2tcpip.h mswsock.h windows.h objbase.h ole2.h oleauto.h olectl.h shellapi.h shlobj.h shlwapi.h
commctrl.h commdlg.h uxtheme.h dwmapi.h winuser.h imm.h mmsystem.h mmeapi.h timeapi.h digitalv.h mmreg.h msacm.h vfw.h
psapi.h tlhelp32.h dbghelp.h processthreadsapi.h synchapi.h fibersapi.h avrt.h userenv.h wtsapi32.h
winhttp.h iphlpapi.h icmpapi.h netioapi.h windns.h lm.h ws2spi.h fwpmu.h
wincrypt.h bcrypt.h ncrypt.h wintrust.h softpub.h mscat.h dpapi.h sddl.h aclapi.h ntsecapi.h security.h schannel.h wincred.h
setupapi.h cfgmgr32.h newdev.h hidsdi.h hidpi.h xinput.h dinput.h dsound.h winusb.h dbt.h
d3d9.h d3d10_1.h d3d11.h d3d11_4.h d3d12.h dxgi1_6.h dxgidebug.h d3dcompiler.h d3d11on12.h dxva2api.h
mfapi.h mfidl.h mfreadwrite.h mfplay.h evr.h mmdeviceapi.h audioclient.h propsys.h propvarutil.h xaudio2.h
gl/gl.h gl/glu.h winspool.h wingdi.h usp10.h powrprof.h powersetting.h pdh.h winperf.h evntrace.h evntprov.h evntcons.h tdh.h
rpc.h rpcndr.h rpcdce.h winver.h werapi.h restartmanager.h taskschd.h wbemidl.h wincodec.h htmlhelp.h
physicalmonitorenumerationapi.h highlevelmonitorconfigurationapi.h lowlevelmonitorconfigurationapi.h
oleacc.h roapi.h winstring.h roerrorapi.h appmodel.h bluetoothapis.h ws2bth.h wlanapi.h compressapi.h
shellscalingapi.h interlockedapi.h ktmw32.h virtdisk.h msi.h msiquery.h cryptuiapi.h winevt.h winsvc.h dbgeng.h
assert.h complex.h conio.h corecrt_io.h ctype.h direct.h dos.h errno.h fcntl.h fenv.h float.h fpieee.h inttypes.h io.h
limits.h locale.h malloc.h math.h mbctype.h mbstring.h memory.h minmax.h new.h process.h search.h setjmp.h share.h signal.h
stdio.h stdlib.h string.h tchar.h time.h uchar.h wchar.h wctype.h corecrt_startup.h corecrt_math.h corecrt_memory.h
sys/stat.h sys/timeb.h sys/types.h sys/utime.h sys/locking.h vcruntime.h vcruntime_startup.h
vcruntime_string.h eh.h rtcapi.h crtdbg.h
""".split()

# These do not go with the others.
APART = "windows.h winternl.h".split()

# What Visual C++ calls by itself. No header has all of these. `strcat`, `strncat`,
# `strcpy`, `strncpy`, `tmpnam`, `wcscat`, `wcsncat`, `wcscpy` and `wcsncpy` are only declared through a macro.
EXTRA = """
void _CxxThrowException(void* pExceptionObject, void* pThrowInfo);
int __CxxFrameHandler3(void* record, void* frame, void* context, void* dispatch);
int __CxxFrameHandler4(void* record, void* frame, void* context, void* dispatch);
struct __std_exception_data; struct __std_type_info_data; struct __SLIST;
void __std_exception_copy(const struct __std_exception_data* from, struct __std_exception_data* to);
void __std_exception_destroy(struct __std_exception_data* data);
int __std_type_info_compare(const struct __std_type_info_data* lhs, const struct __std_type_info_data* rhs);
size_t __std_type_info_hash(const struct __std_type_info_data* data);
const char* __std_type_info_name(struct __std_type_info_data* data, struct __SLIST* root_node);
void __std_type_info_destroy_list(struct __SLIST* root_node);
void __std_terminate(void);
void* __RTDynamicCast(void* inptr, long VfDelta, void* SrcType, void* TargetType, int isReference);
void* __RTtypeid(void* inptr);
void* __RTCastToVoid(void* inptr);
void* __current_exception(void);
void* __current_exception_context(void);
int _is_c_termination_complete(void);
void __ExceptionPtrCreate(void* ptr);
void __ExceptionPtrDestroy(void* ptr);
void __ExceptionPtrCopy(void* to, const void* from);
void __ExceptionPtrAssign(void* to, const void* from);
void __ExceptionPtrCurrentException(void* ptr);
void __ExceptionPtrRethrow(const void* ptr);
void _purecall(void);
char* strcat(char* _Destination, const char* _Source);
char* strncat(char* _Destination, const char* _Source, size_t _Count);
char* strcpy(char* _Destination, const char* _Source);
char* tmpnam(char* _Buffer);
char* strncpy(char* _Destination, const char* _Source, size_t _Count);
wchar_t* wcscat(wchar_t* _Destination, const wchar_t* _Source);
wchar_t* wcsncat(wchar_t* _Destination, const wchar_t* _Source, size_t _Count);
wchar_t* wcscpy(wchar_t* _Destination, const wchar_t* _Source);
wchar_t* wcsncpy(wchar_t* _Destination, const wchar_t* _Source, size_t _Count);
"""

START = """
#define WIN32_LEAN_AND_MEAN
#define SECURITY_WIN32
#define COBJMACROS
#define INITGUID
#define UNICODE
#define _UNICODE
#define _WIN32_WINNT 0x0A00
#define NTDDI_VERSION 0x0A000010
"""


def installed():
    """The include and library folders of the newest SDK and Visual C++."""
    kits = Path(os.environ["ProgramFiles(x86)"]) / "Windows Kits/10"
    sdk = max((p for p in (kits / "Include").iterdir() if (p / "um/windows.h").exists()), key=lambda p: [int(x) for x in p.name.split(".")]).name
    tools = [p for base in ("ProgramFiles", "ProgramFiles(x86)") for p in Path(os.environ[base]).glob("Microsoft Visual Studio/*/*/VC/Tools/MSVC/*")]
    msvc = max(tools, key=lambda p: [int(x) for x in p.name.split(".")])
    include = [msvc / "include"] + [kits / "Include" / sdk / x for x in ("ucrt", "shared", "um", "winrt")]
    return include, kits / "Lib" / sdk / "um/x64", [msvc / "lib/x64/vcruntime.lib", kits / "Lib" / sdk / "ucrt/x64/ucrt.lib"]


def exported(lib):
    """(DLL, name, number or None) of each import in a library."""
    data = lib.read_bytes()
    if not data.startswith(b"!<arch>\n"):
        return
    at = 8
    while at + 60 <= len(data):
        size = int(data[at + 48:at + 58])
        body = data[at + 60:at + 60 + size]
        at += 60 + size + (size & 1)
        if len(body) < 20 or body[:4] != b"\0\0\xff\xff":
            continue
        version, machine, _, _, number, kind = struct.unpack_from("<HHIIHH", body, 4)
        if version != 0 or machine != 0x8664 or kind & 3 != 0:
            continue
        name, dll = body[20:].split(b"\0")[:2]
        yield dll.decode().lower(), name.decode(), number if kind >> 2 & 7 == 0 else None


def command(clang, include, *args):
    flags = ["-x", "c", "-std=c17", "--target=x86_64-pc-windows-msvc", "-fms-extensions", "-fms-compatibility", "-fms-compatibility-version=19.40", "-w", "-ferror-limit=0", "-nostdinc", "-fno-builtin"]
    resource = max((clang.parent.parent / "lib/clang").iterdir()) / "include"
    return [str(clang), *flags, "-isystem", str(resource), *[x for p in include for x in ("-isystem", str(p))], *args]


FUNCTION = re.compile(r"^[|` ]*-FunctionDecl 0x\w+ (?:parent 0x\w+ )?(?:prev 0x\w+ )?<.*?> (?:\S+ )?(?:(?:implicit|used|referenced|invalid) )*(\w+) '(.*?)'(?::'.*?')?(?= |$)")
PARAMETER = re.compile(r"^[| ]*[|`]-ParmVarDecl 0x\w+ <.*?> (?:\S+ )?(?:(?:implicit|used|referenced|invalid) )*(?:(\w+) )?'(.*?)'(?::'.*?')?(?= |$)")
PLACE = re.compile(r"[<, ]([A-Za-z]:[^<>:]*|\w[^<>: ]*\.[ch]):\d+:\d+")


def declarations(tree):
    """name -> (result, [(type, parameter)], whether more can follow, file)"""
    out, now, file, depth = {}, None, "", 0
    for line in tree:
        for m in PLACE.finditer(line):
            file = m.group(1)
        if m := FUNCTION.match(line):
            kind = re.sub(r" __attribute__\(\(.*?\)\)", "", m.group(2))
            depth = line.index("-")
            # `HANDLE (LPCWSTR, DWORD)`: what is before the last parentheses.
            open_at, level = len(kind) - 1, 0
            while open_at > 0:
                level += (kind[open_at] == ")") - (kind[open_at] == "(")
                if level == 0:
                    break
                open_at -= 1
            result = kind[:open_at].strip()
            if "(" in result:
                result = "void *"
            now = (result, [], kind.endswith("...)"), file)
            old = out.get(m.group(1))
            if old is None or (len(old[1]) == 0 or not any(p[1] for p in old[1])):
                out[m.group(1)] = now
        elif now and line.find("-") == depth + 2 and (m := PARAMETER.match(line)):
            now[1].append((m.group(2), m.group(1) or ""))
        elif line.find("-") <= depth:
            now = None
    return out


def of_crt(file):
    file = file.replace("/", "\\").lower()
    return "\\ucrt\\" in file or "\\vcruntime" in file or file.endswith(("\\eh.h", "headers.c"))


def passed(text):
    """The letter for how LLVM passes a type."""
    kind = text.split()[0] if text else "void"
    word = {"void": "v", "i1": "b", "i8": "b", "i16": "h", "i32": "w", "i64": "q", "ptr": "q", "float": "f", "double": "d"}.get(kind)
    if word is None and ("x " in text or text.startswith("<")):
        return "x"
    return word


def split(text):
    out, depth, start = [], 0, 0
    for k, c in enumerate(text):
        depth += (c in "([{<") - (c in ")]}>")
        if c == "," and depth == 0:
            out.append(text[start:k].strip())
            start = k + 1
    return out + ([text[start:].strip()] if text[start:].strip() else [])


def written(kind, name):
    """A parameter in C."""
    kind = re.sub(r" ?__attribute__\(\(\w+\)\)", "", kind)
    kind = re.sub(r"\b(struct|union|enum) (?=\w)", "", kind).replace(" *", "*")
    kind = re.sub(r"\*const$", "*", re.sub(r"\*const(?=\w|$)", "* const", kind)) if not kind.endswith("*const") else kind[:-5]
    if "(*" in kind:
        kind = kind.replace("(*", f"(*{name}", 1)
        return kind
    if m := re.match(r"(.*?) ?(\[.*\])$", kind):
        return f"{m.group(1)} {name}{m.group(2)}"
    return f"{kind} {name}".strip()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--clang", default=str(ROOT / "target/installer-stage/payload/toolchains/llvm/bin/clang++.exe"))
    p.add_argument("--out", default=str(HERE.parent / "prototypes.blood"))
    p.add_argument("--keep")
    a = p.parse_args()
    clang = Path(a.clang)
    include, libs, crt = installed()
    found, by_number, dlls = {}, {}, {}
    for lib in sorted(libs.glob("*.lib")) + crt:
        for dll, name, number in exported(lib):
            found.setdefault(name, set()).add(dll)
            if number is not None:
                by_number[f"{dll.split('.')[0]}_{number}".replace("-", "_")] = name

    with tempfile.TemporaryDirectory() as temp:
        work = Path(a.keep or temp)
        work.mkdir(parents=True, exist_ok=True)
        known, lowered = {}, {}
        for headers in (HEADERS, APART):
            text = START + "".join(f"#include <{h}>\n" for h in headers) + EXTRA
            source = work / "headers.c"
            source.write_text(text)
            r = subprocess.run(command(clang, include, "-fsyntax-only", "-fno-caret-diagnostics", str(source)), capture_output=True, text=True, errors="replace")
            if r.returncode:
                raise SystemExit(r.stderr[:3000])
            tree = subprocess.Popen(command(clang, include, "-fsyntax-only", "-Xclang", "-ast-dump", "-fno-color-diagnostics", str(source)), stdout=subprocess.PIPE, text=True, errors="replace")
            here = {n: d for n, d in declarations(tree.stdout).items() if n not in known and (n in found or of_crt(d[3])) and not n.startswith("__builtin")}
            for _ in range(2):
                uses = "\n".join(f"(void*){n}," for n in here)
                source.write_text(text + "void* uses[] = {\n" + uses + "\n};\n")
                r = subprocess.run(command(clang, include, "-S", "-emit-llvm", "-O0", "-o", str(work / "uses.ll"), str(source)), capture_output=True, text=True, errors="replace")
                # Intrinsics have no address.
                lines = source.read_text().split("\n")
                for m in re.finditer(r"headers\.c:(\d+):\d+: error: builtin", r.stderr):
                    here.pop(lines[int(m.group(1)) - 1][7:-1], None)
            if r.returncode:
                raise SystemExit(r.stderr[:3000])
            known.update(here)
            for line in (work / "uses.ll").read_text(errors="replace").splitlines():
                if m := re.match(r'(?:declare|define) (.*?)@"?([\w$?@]+)"?\((.*)\)', line):
                    lowered.setdefault(m.group(2), (m.group(1), m.group(3)))
        names = sorted(known)
        print(f"{len(found)} exports, {len(known)} declarations", file=sys.stderr)
    lines, dll_set, odd = [], set(), []
    for name in names:
        if name not in lowered:
            odd.append(name)
            continue
        back, args = lowered[name]
        back = re.sub(r"\b(dllimport|dso_local|noundef|zeroext|signext|noalias|nonnull|internal|linkonce_odr|inreg|range\(.*?\))\b *", "", back).strip()
        args = split(args.split(") #")[0].split(") unnamed_addr")[0])
        more = bool(args) and args[-1] == "..."
        if more:
            args.pop()
        code = passed(back)
        if args and "sret(" in args[0]:
            code = "q"
        letters = [passed(x) for x in args]
        if code is None or None in letters:
            odd.append(name)
            continue
        result, params, _, _ = known[name]
        if args and "sret(" in args[0]:
            result += " *"
            params = [(result, "result"), *params]
        if len(params) != len(letters):
            odd.append(name)
            continue
        text = ", ".join([written(*p) for p in params] + ["..."] * more) or "void"
        lines.append(f"{name} {code}{''.join(letters)}{'.' * more} {written(result, '')}({text})")
        dll_set |= {d.split(".")[0] for d in found.get(name, ()) if not d.startswith(("api-ms-", "ext-ms-"))}
    print("not lowered:", *odd[:40], len(odd), file=sys.stderr)
    lines.sort()
    numbers = sorted(f"{k} {v}" for k, v in by_number.items() if v in lowered)
    print(f"{len(lines)} prototypes, {len(numbers)} by number, {len(dll_set)} DLLs", file=sys.stderr)
    Path(a.out).write_text(f'''/// The prototypes of what Windows and the C runtime export. `tools/prototypes.py` makes this file from
/// the Windows SDK and Visual C++, so change that instead.
namespace restdecomp

/// The DLLs these prototypes are for, without `.dll`.
pub const SYSTEM_DLLS: str = r" {" ".join(sorted(dll_set))} "

/// What some DLLs export under a number, in order.
pub const BY_NUMBER: str = r"
{chr(10).join(numbers)}
"

/// In the order of their names. The first letter after the name says what comes back and the others
/// how each argument is passed: `b`, `h`, `w` and `q` are integers of 1 to 8 bytes, `f` and `d` are
/// floats, and `v` is nothing. After a dot there can be more arguments.
pub const PROTOTYPES: str = r"
{chr(10).join(lines)}
"
''', encoding="ascii", newline="\n")


if __name__ == "__main__":
    main()
