"""Makes source_methods.blood: the methods of Source interfaces, from the table Ghidra's scripts use.

    python tools/source_methods.py

Only names, only what 64-bit builds have, and only the first vtable of each class.
"""
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
JAVA = HERE.parents[2] / "payload/ghidra_scripts/makingrest/SourceInterfaces.java"
OUT = HERE.parent / "source_methods.blood"


def rows(java):
    """Version, class, branches and slots of each row, with references to other rows resolved."""
    out = []
    body = java[java.index("ROWS = {"):]
    for literal in re.findall(r'"[^"]*"(?:\s*\+\s*"[^"]*")*', body):
        version, name, branches, *words = "".join(re.findall(r'"([^"]*)"', literal)).split(" ")
        slots = []
        for word in words:
            if word.startswith("*"):
                row, start, count = map(int, re.split(r"[+x]", word[1:]))
                part = out[row][3][start:start + count]
                assert len(part) == count, (version, word)
                slots += part
            else:
                slots.append(word.split(":")[0])
        out.append((version, name, branches.split(","), slots))
    return out


def packed(slots, first):
    """`slots`, with runs of three or more that `first` has too as `*start+count`."""
    out, i = [], 0
    while i < len(slots):
        best = (0, 0)
        for start in range(len(first)):
            n = 0
            while i + n < len(slots) and start + n < len(first) and slots[i + n] == first[start + n]:
                n += 1
            best = max(best, (n, -start))
        if best[0] >= 3:
            out.append(f"*{-best[1]}+{best[0]}")
            i += best[0]
        else:
            out.append(slots[i])
            i += 1
    return out


def main():
    found, branches = {}, []
    for version, name, among, slots in rows(JAVA.read_text(encoding="utf-8")):
        if "|" in slots:
            slots = slots[:slots.index("|")]
        for branch in among:
            branch, _, bits = branch.partition(".")
            if bits == "32":
                continue
            if branch not in branches:
                branches.append(branch)
            names, tables = found.setdefault(version, (set(), {}))
            names.add(name)
            key = tuple(slots)
            tables[key] = tables.get(key, 0) | 1 << branches.index(branch)
    assert len(branches) <= 16
    lines = []
    for version, (names, tables) in sorted(found.items()):
        # The headers number the class of an older version themselves, as `IVEngineClient013`.
        line = [version, min(names, key=len)]
        first = None
        for slots, mask in tables.items():
            line += ["|", f"{mask:04x}", *(slots if first is None else packed(slots, first))]
            first = first or slots
        lines.append(" ".join(line))
    OUT.write_text(f'''/// The methods of the interfaces of Source, by slot. `tools/source_methods.py` makes this file from
/// `SourceInterfaces.java`, so change that instead.
namespace restdecomp

/// Every branch of the engine in the table, one bit each, from the lowest:
/// {", ".join(branches)}.
pub const SOURCE_BRANCHES: u64 = 0x{(1 << len(branches)) - 1:x}

/// In the order of their names: the interface, its class, and after each `|` the branches that share a
/// vtable, in hexadecimal, and its methods. `-` is a method that is not known, and `*2+5` stands for
/// five methods from slot 2 of the first vtable on the line.
pub const SOURCE_METHODS: str = r"
{chr(10).join(lines)}
"
''', encoding="ascii", newline="\n")


if __name__ == "__main__":
    main()
