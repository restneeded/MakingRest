"""Asks RestDecomp and Ghidra for every reference to the same addresses, and compares the answers.

    python xrefs.py RESTDECOMP BINARY [--count N] [--ghidra DIR] [--jdk DIR] [--runs N] [--keep DIR]

The addresses are functions, strings and import slots, spread evenly over the file. Ghidra answers
from a project with complete analysis, through the script MakingRest uses.
"""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import tempfile
from collections import Counter
from pathlib import Path

from bench import MB, PAYLOAD, measure

SCRIPTS = Path(__file__).resolve().parents[3] / "payload" / "ghidra_scripts" / "makingrest"


def spread(items, count):
    step = max(len(items) // count, 1)
    return items[::step][:count]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("restdecomp", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--count", type=int, default=120, help="addresses of each kind; a batch file cannot take many more")
    parser.add_argument("--ghidra", type=Path, default=PAYLOAD / "ghidra")
    parser.add_argument("--jdk", type=Path, default=PAYLOAD / "jdk")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--keep", type=Path, help="folder for the differences")
    args = parser.parse_args()
    tool, binary = str(args.restdecomp.resolve()), args.binary.resolve()

    def ask(command, *words):
        done = subprocess.run([tool, command, str(binary), *map(str, words)], capture_output=True, check=True)
        return json.loads(done.stdout)

    info = ask("info")
    code = [s for s in info["sections"] if s["executable"]]
    size = sum(s["raw_size"] for s in code)
    points = [s["rva"] + at for s in code for at in range(0, s["raw_size"], max(size // (args.count * 2), 1))]
    functions = sorted({p["function_rva"] for p in ask("locate", *points)["places"] if p["function_rva"]})
    slots = [f["slot_rva"] for d in ask("imports")["imports"] for f in d["functions"]]
    kinds = {rva: "string" for rva in spread([s["rva"] for s in ask("strings", "--min", 6)["strings"]], args.count)}
    kinds |= {rva: "import" for rva in spread(slots, args.count)}
    kinds |= {rva: "function" for rva in spread(functions, args.count)}
    targets = sorted(kinds)
    # The exception table refers to every function. Neither answer should count that.
    tables = [(s["rva"], s["rva"] + s["raw_size"]) for s in info["sections"] if s["name"] == ".pdata"]
    listed = lambda rva: any(start <= rva < end for start, end in tables)

    work = Path(tempfile.mkdtemp(prefix="restdecomp-xrefs-"))
    rows = []

    def record(name, runs):
        middle = {k: statistics.median(r[k] for r in runs) for k in runs[0]}
        rows.append((name, len(runs), middle))
        print(f"{name}: {middle['seconds']:.3f} s", flush=True)

    try:
        out = work / "restdecomp.json"
        xrefs = [tool, "xrefs", str(binary), "--limit", "10000000"]
        measure([*xrefs, str(targets[0])], out)
        record("restdecomp, one address", [measure([*xrefs, str(t)], out) for t in spread(targets, 30)])
        record(f"restdecomp, all {len(targets)}", [measure([*xrefs, *map(str, targets)], out) for _ in range(args.runs)])
        ours = {(r["to_rva"], r["from_rva"]): r for r in json.loads(out.read_text("utf-8"))["refs"]}

        env = dict(os.environ, JAVA_HOME=str(args.jdk), GHIDRA_HEADLESS_MAXMEM="8G")
        env["PATH"] = f"{args.jdk / 'bin'};{env['PATH']}"
        headless, project, report = args.ghidra / "support" / "analyzeHeadless.bat", work / "project", work / "ghidra.json"
        project.mkdir()

        def ghidra(options, wanted):
            script = []
            if wanted:
                script = ["-scriptPath", str(SCRIPTS), "-postScript", "ExportXrefs.java", ":".join(map(str, wanted)), str(report)]
            log = work / "ghidra.log"
            run = measure(["cmd.exe", "/C", str(headless), str(project), "bench", *options, *script], log, env, work)
            if wanted and not report.exists():
                raise SystemExit(f"Ghidra gave no answer:\n{log.read_text('utf-8', 'replace')[-3000:]}")
            return run

        record("ghidra, analysis of the file", [ghidra(["-import", str(binary)], [])])
        again = ["-process", binary.name, "-noanalysis", "-readOnly"]
        ghidra(again, targets[:1])
        record("ghidra, one address", [ghidra(again, [t]) for t in spread(targets, args.runs)])
        record(f"ghidra, all {len(targets)}", [ghidra(again, targets) for _ in range(args.runs)])
        theirs = {(r["to_rva"], r["from_rva"]): r for r in json.loads(report.read_text("utf-8"))["xrefs"]}
    finally:
        shutil.rmtree(work, ignore_errors=True)

    theirs = {k: r for k, r in theirs.items() if not listed(k[1])}
    print(f"\n{binary.name}, {binary.stat().st_size / MB:.1f} MB\n")
    print("| | Runs | Median time | Peak commit | Peak resident |\n|---|---|---|---|---|")
    for name, runs, r in rows:
        print(f"| {name} | {runs} | {r['seconds']:.3f} s | {r['commit'] / MB:,.0f} MB | {r['resident'] / MB:,.0f} MB |")
    print("\n| References to | Addresses | Both | Only RestDecomp | Only Ghidra, from code | Only Ghidra, from data |\n|---|---|---|---|---|---|")
    in_code = lambda rva: any(s["rva"] <= rva < s["rva"] + s["raw_size"] for s in code)
    for kind in ("function", "import", "string"):
        mine, other = ({k for k in found if kinds[k[0]] == kind} for found in (ours, theirs))
        count = sum(k == kind for k in kinds.values())
        missed = other - mine
        by_code = sum(in_code(k[1]) for k in missed)
        print(f"| {kind}s | {count} | {len(mine & other):,} | {len(mine - other):,} | {by_code:,} | {len(missed) - by_code:,} |")
    print("\nonly RestDecomp:", dict(Counter(ours[k]["kind"] for k in ours.keys() - theirs.keys())))
    print("only Ghidra:", dict(Counter(theirs[k]["kind"] for k in theirs.keys() - ours.keys())))
    if args.keep:
        args.keep.mkdir(parents=True, exist_ok=True)
        for name, one, two in (("restdecomp", ours, theirs), ("ghidra", theirs, ours)):
            only = [one[k] | {"to_kind": kinds[k[0]]} for k in sorted(one.keys() - two.keys())]
            (args.keep / f"only-{name}.json").write_text(json.dumps(only, indent=1))


if __name__ == "__main__":
    main()
