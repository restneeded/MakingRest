"""Checks that the C of `restdecomp function` does what the machine code does.

    python bench/roundtrip.py IMAGE [--count N] [--seed S] [--at RVA ...] [--trials N] [--keep DIR]

Sampled functions are compiled again with MSVC and run beside the original ones, on the same
arguments and memory. Results, calls and all memory they wrote must be the same. The image is mapped
without starting it, and its imports are stubs, so no code of it reaches the system. Those that
`prototypes.blood` knows to return 32 bits leave the upper half of `rax` empty.
"""
import argparse
import collections
import json
import mmap
import os
import random
import re
import struct
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SKIP = re.compile(r"\b(input_\d+|v256|asm_unknown|cpuid|alloca|stmxcsr|ldmxcsr|fxsave\w*|xgetbv|unknown_\w+|jump|rdtsc)\b")
IMMEDIATE = "psrldq pslldq pshufd pshuflw pshufhw shufps shufpd dpps dppd blendps blendpd palignr insertps pblendw".split()


class Image:
    def __init__(self, path):
        self.file = open(path, "rb")
        self.m = m = mmap.mmap(self.file.fileno(), 0, access=mmap.ACCESS_READ)
        pe = struct.unpack_from("<I", m, 0x3C)[0]
        assert struct.unpack_from("<H", m, pe + 4)[0] == 0x8664, "not an x64 image"
        count, optional = struct.unpack_from("<H", m, pe + 6)[0], struct.unpack_from("<H", m, pe + 20)[0]
        self.sections = [struct.unpack_from("<IIII", m, pe + 24 + optional + k * 40 + 8) for k in range(count)]
        self.dirs = [struct.unpack_from("<II", m, pe + 24 + 112 + k * 8) for k in range(16)]
        self.imports, self.exports = {}, {}
        self.read_imports(1, 20)
        self.read_imports(13, 32)
        self.read_exports()

    def offset(self, rva):
        for size, at, raw, start in self.sections:
            if at <= rva < at + raw:
                return rva - at + start
        return None

    def rva(self, offset):
        for size, at, raw, start in self.sections:
            if start <= offset < start + raw:
                return offset - start + at
        return None

    def text(self, rva):
        at = self.offset(rva)
        return self.m[at:self.m.find(b"\0", at)].decode("latin1")

    def functions(self):
        rva, size = self.dirs[3]
        at = self.offset(rva)
        out = set()
        for k in range(0, size - 11, 12):
            start, _, unwind = struct.unpack_from("<III", self.m, at + k)
            info = self.offset(unwind & ~1)
            # The others are parts of a function that starts elsewhere.
            if not unwind & 1 and info and not self.m[info] >> 3 & 4:
                out.add(start)
        return sorted(out)

    def read_imports(self, which, step):
        rva, size = self.dirs[which]
        at = self.offset(rva) if size else None
        while at:
            names, _, _, dll, slots = struct.unpack_from("<IIIII", self.m, at)
            if which == 13:
                _, dll, _, slots, names = struct.unpack_from("<IIIII", self.m, at)
            if not slots:
                break
            look, n = self.offset(names or slots), 0
            while look and (entry := struct.unpack_from("<Q", self.m, look + n * 8)[0]):
                if entry >> 63:
                    stem = self.text(dll).split(".")[0].replace("-", "_")
                    self.imports.setdefault(f"{stem}_{entry & 0xFFFF}", slots + n * 8)
                else:
                    self.imports.setdefault(self.text(entry + 2), slots + n * 8)
                n += 1
            at += step

    def read_exports(self):
        rva, size = self.dirs[0]
        if not size:
            return
        at = self.offset(rva)
        count, functions, names, ordinals = struct.unpack_from("<IIII", self.m, at + 24)
        for k in range(count):
            name = self.text(struct.unpack_from("<I", self.m, self.offset(names) + k * 4)[0])
            n = struct.unpack_from("<H", self.m, self.offset(ordinals) + k * 2)[0]
            self.exports[name] = struct.unpack_from("<I", self.m, self.offset(functions) + n * 4)[0]

    def find(self, text, wide, used):
        """The copy of a string that the code uses."""
        if wide:
            text = text.decode().encode("utf-16-le") + b"\0"
        at, other = -1, None
        while (at := self.m.find(text + b"\0", at + 1)) >= 0:
            if self.rva(at):
                if self.rva(at) in used:
                    return self.rva(at)
                other = other or self.rva(at)
        # Only the end of a longer one.
        return other


def matching(c, at):
    """The end of the parenthesis that opens at `at`."""
    depth = 0
    for k in range(at, len(c)):
        depth += (c[k] == "(") - (c[k] == ")")
        if depth == 0:
            return k + 1
    raise ValueError("parentheses")


ESCAPES = {"n": 10, "r": 13, "t": 9, "0": 0, "\\": 92, '"': 34, "'": 39}


def string_bytes(s):
    out, k = bytearray(), 0
    while k < len(s):
        if s[k] == "\\":
            if s[k + 1] == "x":
                out.append(int(s[k + 2:k + 4], 16))
                k += 4
            elif s[k + 1] == "u":
                end = s.index("}", k)
                out += chr(int(s[k + 3:end], 16)).encode()
                k = end + 1
            else:
                out.append(ESCAPES[s[k + 1]])
                k += 2
        else:
            out += s[k].encode()
            k += 1
    return bytes(out)


def addresses(code):
    """What the instructions name relative to themselves."""
    used = set()
    for i in code:
        if m := re.search(r"\[rip ([+-]) (\w+)\]", i["text"]):
            used.add(i["rva"] + len(i["bytes"].replace(" ", "")) // 2 + int(m.group(1) + m.group(2), 0))
    return used


OPERATORS = dict(zip("23456789ACDEFGHIKLMNOPRSTUXYZ", "new,delete,=,>>,<<,!,==,!=,[],->,*,++,--,-,+,&,/,%,<,<=,>,>=,(),~,^,|,*=,+=,-=".split(",")))
OPERATORS.update(_U="new[]", _V="delete[]", _0="/=")


def decoded(name):
    """A Visual C++ name as `restdecomp` prints it."""
    m = re.match(r"\?(\?(_.|.))?((?:\w[\w$]*@|\$[\w$]*@|\d)*)@", name)
    if not m:
        return name
    parts, known = [], []
    for part in re.findall(r"\d|[^@]+@", m.group(3)):
        if part.isdigit():
            if int(part) >= len(known):
                return name
            parts.append(known[int(part)])
        else:
            known.append(part[:-1])
            parts.append(part[:-1])
    code = m.group(2)
    if code in ("0", "1") and parts:
        parts.insert(0, "~" * int(code) + parts[0])
    elif code:
        if code not in OPERATORS:
            return name
        word = OPERATORS[code]
        parts.insert(0, "operator" + " " * word[0].isalpha() + word)
    return "::".join(reversed(parts)) if parts else name


def spelled(image, code, used):
    """The text for each C++ name that the instructions lead to."""
    targets = {int(m.group(1), 16) for i in code if (m := re.match(r"(?:call|jmp) (0x\w+)", i["text"]))} | used
    out = {}
    for names, call, value in (image.exports, "FN({:#x})", "(image_base + {:#x})"), (image.imports, "IMP({:#x})", "(*(u64*)(image_base + {:#x}))"):
        for name, at in names.items():
            if name.startswith("?") and at in targets:
                found = out.setdefault(decoded(name), {})
                found[at] = (call.format(at), value.format(at))
    return out


def translate(image, c, rva, code):
    """The C++ of one function: names of the image become addresses, the frame is one block."""
    used = addresses(code)
    own = {"sqrt", "sqrtf"} if any(re.match("v?sqrts", i["text"]) for i in code) else ()

    def quoted(m):
        at = image.find(string_bytes(m.group(2)), m.group(1), used)
        if at is None:
            raise ValueError("string")
        return f"(image_base + {at:#x})"
    c = re.sub(r'(L?)"((?:\\.|[^"\\])*)"', quoted, c)
    head, body = c.split("{\n", 1)
    # Prototypes of imports are before it.
    head = head.split("\n\n")[-1]
    for text, found in sorted(spelled(image, code, used).items(), key=lambda x: -len(x[0])):
        if not re.search(rf"(?<![\w:~?]){re.escape(text)}(?![\w:@])", body):
            continue
        if len(found) > 1:
            raise ValueError("name for several")
        call, value = next(iter(found.values()))
        body = re.sub(rf"(?<![\w:~?]){re.escape(text)}(?=\()", lambda m: call, body)
        body = re.sub(rf"&?(?<![\w:~?]){re.escape(text)}(?![\w:@(])", lambda m: value, body)
    result, params = re.match(r"(\w+) .*?(?<!operator)\((.*)\) $", head).groups()
    params = [p.split(" ") for p in params.split(", ")] if params else []
    # The harness passes addresses as numbers.
    params = [["u64" if t.endswith("*") else t, n] for t, n in params]
    if len(params) > 16 or any(p[0] == "v256" for p in params):
        raise ValueError("parameters")

    def name(m):
        n = m.group(0)
        call = c_now[m.end():m.end() + 1] == "("
        amp = c_now[m.start() - 1] == "&"
        if re.fullmatch(r"sub_[0-9a-f]+", n):
            return f"FN(0x{n[4:]})"
        if re.fullmatch(r"data_[0-9a-f]+", n):
            return f"(image_base + 0x{n[5:]})"
        if n in own:
            return n
        if n in image.exports and (call or amp):
            return f"FN({image.exports[n]:#x})" if call else f"(image_base + {image.exports[n]:#x})"
        if n in image.imports and not call:
            return f"(*(u64*)(image_base + {image.imports[n]:#x}))"
        if n in image.imports:
            return f"IMP({image.imports[n]:#x})"
        if n.startswith("?") or c_now[m.end():m.end() + 2] == "::":
            raise ValueError("name " + n)
        return n
    c_now = body
    body = re.sub(r"(?:[A-Za-z_@$]|\?(?=[?\w]))[\w@?$]*", name, body)
    body = re.sub(r"&(?=FN\(|\(image_base)", "", body)
    # Calls through a value.
    at = 0
    while (at := body.find("(*", at)) >= 0:
        end = matching(body, at)
        if body[end:end + 1] == "(" and not re.match(r"\(\*\w+\*?\)", body[at:end]) or re.match(r"\(\*(?:[a-z]+_?\d+|(?:local|home)_[0-9a-f]+)\)\(", body[at:]):
            body = body[:at] + "Fn{(u64)(" + body[at + 2:end - 1] + ")}" + body[end:]
        at += 2
    # What comes back in a vector register: the cast or the target says so.
    def in_vector(text):
        return re.sub(r"^(Fn\{|FN\(|IMP\()", lambda m: {"Fn{": "FloatFn{", "FN(": "FLOAT_FN(", "IMP(": "FLOAT_IMP("}[m.group(1)], text)
    while (at := body.find("float_result(")) >= 0:
        end = matching(body, at + 12)
        body = body[:at] + in_vector(body[at + 13:end - 1]) + body[end:]
    body = re.sub(r"(?<=\((?:f32|f64)\))(Fn\{|FN\(|IMP\()|(?<=\(v128\))(Fn\{|FN\(|IMP\()", lambda m: in_vector(m.group(0)), body)
    kinds = {n: t for t, n in params}
    for m in re.finditer(r"^    (?!return )(\w+) ((?:\w+(?:\[\w+\])?(?:, )?)+);$", body, re.M):
        kinds.update((n, m.group(1)) for n in m.group(2).split(", "))

    def assigned(m):
        to = m.group(2)
        kind = result if to == "return" else re.match(r"\*\((\w+)\*\)", to).group(1) if to.startswith("*") else kinds.get(to[:-2])
        return m.group(1) + to + m.group(3) + (in_vector(m.group(4)) if kind in ("f32", "f64", "v128") else m.group(4))
    body = re.sub(r"^( *)(return|\w+ =|\*\(\w+\*\).*? =)( )(Fn\{|FN\(|IMP\()", assigned, body, flags=re.M)
    body = body.replace("// does not return", "*(volatile int*)0 = 0;").replace("__fastfail(", "fast_fail(")
    for n in IMMEDIATE:
        while m := re.search(rf"\b{n}\(", body):
            end = matching(body, m.end() - 1)
            inner = body[m.end():end - 1]
            cut = inner.rindex(", ")
            body = f"{body[:m.start()]}{n}_<{inner[cut + 2:]}>({inner[:cut]}){body[end:]}"
    # Every part of the frame is where its name says.
    lines, frame, top = [], 0x40, 0x100
    for line in body.split("\n"):
        d = re.match(r"    (?!return )(\w+) ((?:local|home)_.*|.*[ ,](?:local|home)_.*);$", line)
        if not d or "=" in line:
            lines.append(line)
            continue
        kept = []
        for n in d.group(2).split(", "):
            m = re.fullmatch(r"(local|home)_([0-9a-f]+)(?:\[(\w+)\])?", n)
            if not m:
                kept.append(n)
                continue
            at = int(m.group(2), 16) * (-1 if m.group(1) == "local" else 1)
            frame, top = max(frame, -at), max(top, at + int(m.group(3) or "8", 0))
            word = f"{m.group(1)}_{m.group(2)}"
            place = f"(frame + ({at}))"
            lines.append(f"#undef {word}\n#undef AT_{word}\n#define AT_{word} {place}\n#define {word} " + (place if m.group(3) else f"(*({d.group(1)}*){place})"))
        if kept:
            lines.append(f"    {d.group(1)} {', '.join(kept)};")
    body = "\n".join(lines)
    body = re.sub(r"&((?:local|home)_[0-9a-f]+)\b", r"AT_\1", body)
    body = re.sub(r"\bundefined\b", "0", body)
    size = (frame + top + 0x4F) & ~15
    vector = any(p[0] == "v128" for p in params)
    sign = ", ".join(f"{'__m128' if t == 'v128' else t} {n}{'_' if t == 'v128' else ''}" for t, n in params)
    start = "".join(f"    v128 {n} = {n}_;\n" for t, n in params if t == "v128")
    start += f"    __declspec(align(16)) u8 frame_[{size}]; const u64 frame = (u64)frame_ + {(frame + 15) & ~15} + 8;\n"
    for k, (t, n) in enumerate(params[4:]):
        start += f"    *(u64*)(frame + {0x28 + k * 8}) = zext64({n});\n" if t != "v128" else ""
    made = f"{'__m128' if result == 'v128' else result} {'__vectorcall ' if vector else ''}made_{rva:x}({sign}) {{\n{start}{body}"
    kinds = "".join({"u64": "p", "i64": "p", "f32": "f", "f64": "d", "v128": "d"}.get(t, "i") for t, _ in params)
    back = {"void": "v", "f32": "f", "f64": "d", "v128": "x"}.get(result) or str(int(result[1:]) // 8)
    return made, f'{{0x{rva:x}, (void*)made_{rva:x}, \'{back}\', "{kinds}"}}'


def compiler():
    where = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    root = subprocess.run([where, "-latest", "-products", "*", "-property", "installationPath"], capture_output=True, text=True).stdout.strip()
    out = subprocess.run(f'"{root}\\VC\\Auxiliary\\Build\\vcvars64.bat" >nul && set', shell=True, capture_output=True, text=True).stdout
    return dict(line.split("=", 1) for line in out.splitlines() if "=" in line)


def narrow(image):
    """Slots of the imports that return 32 bits."""
    table = (HERE.parent / "prototypes.blood").read_text(encoding="utf-8")
    known = set(re.findall(r"^(\w+) w[a-z]*\.? ", table, re.M))
    return sorted(at for name, at in image.imports.items() if name in known)


def build(work, env, made, slots):
    """Leaves out what does not compile, and says why."""
    refused = {}
    subprocess.run(["cl", "/nologo", "/c", "/O2", "/std:c++17", "/EHsc", "/MT", "/GS-", f"/I{HERE}", str(HERE / "roundtrip.cpp"), "/Foharness.obj"], cwd=work, env=env, shell=True, check=True, stdout=subprocess.DEVNULL)
    parts = [made[k::8] for k in range(8)]

    def part(n):
        left = parts[n]
        for _ in range(12):
            lines, owner = ['#include "roundtrip.h"', "#pragma warning(disable: 4700 4146 4102 4553 4552 4716)"], []
            for rva, text, _ in left:
                start = len(lines) + 1
                lines += text.split("\n")
                owner.append((start, len(lines), rva))
            (work / f"part{n}.cpp").write_text("\n".join(lines) + "\n", encoding="utf-8")
            r = subprocess.run(["cl", "/nologo", "/c", "/Od", "/std:c++17", "/MT", "/GS-", "/w", "/bigobj", f"/I{HERE}", f"part{n}.cpp"], cwd=work, env=env, shell=True, capture_output=True, text=True, errors="replace")
            if r.returncode == 0:
                return left
            errors = {}
            for m in re.finditer(rf"part{n}\.cpp\((\d+)\)\s*: (?:fatal )?(error \w+: .*)", r.stdout):
                at = int(m.group(1))
                rva = next((o[2] for o in owner if o[0] <= at <= o[1]), None)
                if rva is not None:
                    errors.setdefault(rva, f"{m.group(2)[:110]} | {lines[at - 1].strip()[:200]}")
            if not errors:
                raise SystemExit(r.stdout[:3000])
            refused.update(errors)
            left = [x for x in left if x[0] not in errors]
        raise SystemExit("does not compile")
    with ThreadPoolExecutor(8) as pool:
        kept = [x for p in pool.map(part, range(8)) for x in p]
    kept.sort()
    rows = [f"extern {re.match(r'(.*?) *{', t).group(1)};" for _, t, _ in kept]
    (work / "table.cpp").write_text('#include "roundtrip.h"\n#include <set>\nstruct Test { u64 rva; void* made; char result; const char* args; };\n' + "extern const std::set<u64> narrow = {" + ", ".join(map(hex, slots)) + "};\n" + "\n".join(rows) + "\nextern const Test tests[] = {" + ",\n".join(r for _, _, r in kept) + f"}};\nextern const int test_count = {len(kept)};\n", encoding="utf-8")
    r = subprocess.run("cl /nologo /w /std:c++17 /MT /I\"" + str(HERE) + "\" table.cpp harness.obj " + " ".join(f"part{n}.obj" for n in range(8)) + " /Fe:roundtrip.exe /link /STACK:8388608,4194304", cwd=work, env=env, shell=True, capture_output=True, text=True, errors="replace")
    if r.returncode:
        raise SystemExit(r.stdout[:3000])
    return kept, refused


def main():
    p = argparse.ArgumentParser()
    p.add_argument("image")
    p.add_argument("--count", type=int, default=400)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--trials", type=int, default=24)
    p.add_argument("--at", nargs="*", default=[])
    p.add_argument("--keep")
    p.add_argument("--show", type=int, default=12)
    p.add_argument("--faults", action="store_true", help="also list the functions that stopped or only faulted")
    p.add_argument("--restdecomp", default=str(ROOT / "target/restdecomp/restdecomp.exe"))
    a = p.parse_args()
    image = Image(a.image)
    every = image.functions()
    picked = [int(x, 16) for x in a.at] or sorted(random.Random(a.seed).sample(every, min(a.count, len(every))))

    def one(rva):
        r = subprocess.run([a.restdecomp, "function", a.image, hex(rva)], capture_output=True)
        f = json.loads(r.stdout)["functions"][0]
        c = f["pseudo_c"]
        if f["entry_rva"] != rva and int(str(f["entry_rva"]), 0) != rva:
            return rva, None, "part of another function"
        if m := SKIP.search(re.sub(r'"(?:\\.|[^"\\])*"', '""', c)):
            return rva, None, "has " + re.sub(r"\d+", "", m.group(0))
        try:
            return (rva, *translate(image, c, rva, f["disassembly"]))
        except ValueError as e:
            return rva, None, "no " + str(e).split(" ")[0]
    with ThreadPoolExecutor(16) as pool:
        all_of = list(pool.map(one, picked))
    left_out = collections.Counter(x[2] for x in all_of if x[1] is None)
    made = [x for x in all_of if x[1] is not None]
    with tempfile.TemporaryDirectory() as temp:
        work = Path(a.keep or temp).resolve()
        work.mkdir(parents=True, exist_ok=True)
        kept, refused = build(work, compiler(), made, narrow(image))
        results, first = {}, 0
        while first < len(kept):
            r = subprocess.run([work / "roundtrip.exe", a.image, str(first), str(a.trials)], capture_output=True, text=True, errors="replace")
            last, side = None, ""
            for line in r.stdout.splitlines():
                at, _, rest = line.partition(" ")
                if rest == "start":
                    last, side = int(at, 16), ""
                elif rest.startswith("pass"):
                    side = "original" if rest[5] in "01" else "ours"
                elif rest:
                    results[int(at, 16)] = rest
            if r.stdout.rstrip().endswith("done"):
                break
            if last is None:
                raise SystemExit(f"the harness failed: {r.stdout[-500:]} {r.returncode:#x}")
            results.setdefault(last, f"stopped the process in or after the run of {side}, {r.returncode & 0xFFFFFFFF:#x}")
            first = next(k for k, x in enumerate(kept) if x[0] == last) + 1
    bad = {k: v for k, v in results.items() if v.startswith("bad")}
    good = {k: v for k, v in results.items() if v.startswith("ok") and not v.startswith("ok 0")}
    print(f"{Path(a.image).name}: {len(picked)} functions, {len(good)} same, {len(bad)} different, "
          f"{sum(v.startswith('ok 0') for v in results.values())} only faulted, {sum(v.startswith('stopped') for v in results.values())} stopped, {len(refused)} did not compile, left out {dict(left_out)}")
    for rva, why in list(refused.items())[:a.show]:
        print(f"  {rva:#x} {why}")
    for rva, why in list(bad.items())[:a.show]:
        print(f"  {rva:#x} {why}")
    if a.faults:
        for rva, why in results.items():
            if why.startswith(("ok 0", "stopped")):
                print(f"  {rva:#x} {why}")


if __name__ == "__main__":
    main()
