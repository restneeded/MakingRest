"""Compares `restdecomp report` with the same query in Ghidra: time, memory and answers.

    python bench.py RESTDECOMP BINARY RVA [--ghidra DIR] [--jdk DIR] [--runs N] [--json OUT]

Ghidra runs in three ways:

  full    a new project with complete analysis, which is what MakingRest does first
  import  a new project without analysis: the script follows the one function itself
  warm    the project of `full`, opened again

Each run is one Windows job. "Peak commit" is that job's peak, so it counts all of its
processes. "Peak resident" is that of its largest process, and includes mapped files.
"""

import argparse
import ctypes
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time
from ctypes import wintypes
from pathlib import Path

PAYLOAD = Path(os.environ.get("LOCALAPPDATA", "")) / "MakingRest" / "payload" / "tools"
MB = 1024 * 1024

k32 = ctypes.WinDLL("kernel32", use_last_error=True)
ntdll = ctypes.WinDLL("ntdll")
k32.CreateJobObjectW.restype = wintypes.HANDLE
k32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
k32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
k32.QueryInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p]
k32.OpenProcess.restype = wintypes.HANDLE
k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
k32.CloseHandle.argtypes = [wintypes.HANDLE]
k32.K32GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
ntdll.NtResumeProcess.argtypes = [wintypes.HANDLE]

CREATE_SUSPENDED = 0x4
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000


class ExtendedLimits(ctypes.Structure):
    _fields_ = [
        ("basic", ctypes.c_byte * 64),
        ("io", ctypes.c_uint64 * 6),
        ("process_limit", ctypes.c_size_t),
        ("job_limit", ctypes.c_size_t),
        ("peak_process", ctypes.c_size_t),
        ("peak_job", ctypes.c_size_t),
    ]


class ProcessIds(ctypes.Structure):
    _fields_ = [("assigned", wintypes.DWORD), ("count", wintypes.DWORD), ("ids", ctypes.c_size_t * 256)]


class MemoryCounters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD), ("peak_resident", ctypes.c_size_t)] + [
        (f"other{n}", ctypes.c_size_t) for n in range(7)
    ]


def peak_resident(handle):
    counters = MemoryCounters(cb=ctypes.sizeof(MemoryCounters))
    if not k32.K32GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
        raise ctypes.WinError(ctypes.get_last_error())
    return counters.peak_resident


def measure(command, out, env=None, cwd=None):
    """Runs one command in a job of its own, with its output in the file `out`."""
    job = k32.CreateJobObjectW(None, None)
    seen = {}
    with open(out, "wb") as sink:
        start = time.perf_counter()
        process = subprocess.Popen(
            command, stdout=sink, stderr=subprocess.STDOUT, env=env, cwd=cwd, creationflags=CREATE_SUSPENDED
        )
        handle = int(process._handle)
        if not k32.AssignProcessToJobObject(job, handle):
            process.kill()
            raise ctypes.WinError(ctypes.get_last_error())
        ntdll.NtResumeProcess(handle)
        while True:
            try:
                # Children are opened while they live, so that their peak can be read later.
                process.wait(0.05)
                break
            except subprocess.TimeoutExpired:
                ids = ProcessIds()
                k32.QueryInformationJobObject(job, 3, ctypes.byref(ids), ctypes.sizeof(ids), None)
                for pid in ids.ids[: ids.count]:
                    if pid not in seen and pid != process.pid:
                        child = k32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
                        if child:
                            seen[pid] = child
        seconds = time.perf_counter() - start
    limits = ExtendedLimits()
    if not k32.QueryInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits), None):
        raise ctypes.WinError(ctypes.get_last_error())
    resident = max(peak_resident(h) for h in [handle, *seen.values()])
    for h in [job, *seen.values()]:
        k32.CloseHandle(h)
    if process.returncode:
        tail = Path(out).read_text("utf-8", "replace")[-2000:]
        raise SystemExit(f"{command[0]} failed with {process.returncode}:\n{tail}")
    return {"seconds": seconds, "commit": limits.peak_job, "resident": resident}


def answer(report):
    f = report["functions"][0]
    return {
        "exports": len(report["exports"]),
        "imports": sum(len(d.get("functions", [d])) for d in report["imports"]),
        "strings": len(report["strings"]),
        "function": f"{f['entry_rva']:#x}-{f['end_rva']:#x}",
        "instructions": len(f["disassembly"]),
        "callees": len(f["callee_names"]),
        "pseudocode_lines": f["pseudo_c"].count("\n"),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("restdecomp", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("rva")
    parser.add_argument("--ghidra", type=Path, default=PAYLOAD / "ghidra")
    parser.add_argument("--jdk", type=Path, default=PAYLOAD / "jdk")
    parser.add_argument("--runs", type=int, default=3, help="runs of `import` and `warm`; restdecomp gets ten times as many")
    parser.add_argument("--keep", type=Path, help="folder for the results and every report")
    args = parser.parse_args()
    binary, tool = args.binary.resolve(), args.restdecomp.resolve()

    work = Path(tempfile.mkdtemp(prefix="restdecomp-bench-"))
    results, answers = {}, {}

    def record(mode, runs, report):
        results[mode] = {"runs": len(runs)} | {k: statistics.median(r[k] for r in runs) for k in runs[0]}
        answers[mode] = answer(json.loads(report.read_text("utf-8")))
        if args.keep:
            args.keep.mkdir(parents=True, exist_ok=True)
            shutil.copy(report, args.keep / f"{mode}.json".replace(" ", "-"))
        print(f"{mode}: {results[mode]['seconds']:.3f} s", flush=True)

    try:
        out = work / "restdecomp.json"
        # The first run only brings the file into the system's cache, for all that follow.
        runs = [measure([str(tool), "report", str(binary), args.rva], out) for _ in range(args.runs * 10 + 1)]
        record("restdecomp", runs[1:], out)

        # As MakingRest starts it.
        env = dict(os.environ, JAVA_HOME=str(args.jdk), GHIDRA_HEADLESS_MAXMEM="8G")
        env["PATH"] = f"{args.jdk / 'bin'};{env['PATH']}"
        headless = args.ghidra / "support" / "analyzeHeadless.bat"
        report = work / "ghidra.json"

        def ghidra(project, options):
            project.mkdir(exist_ok=True)
            report.unlink(missing_ok=True)
            script = ["-scriptPath", str(Path(__file__).resolve().parent), "-postScript", "GhidraReport.java", str(report), args.rva]
            log = work / "ghidra.log"
            run = measure(["cmd.exe", "/C", str(headless), str(project), "bench", *options, *script], log, env, work)
            if not report.exists():
                raise SystemExit(f"Ghidra gave no report:\n{log.read_text('utf-8', 'replace')[-3000:]}")
            return run

        # A run that is not counted compiles the script and warms Ghidra's own caches.
        fresh = lambda n: ghidra(work / f"import{n}", ["-import", str(binary), "-noanalysis"])
        fresh("0")
        record("ghidra import", [fresh(n + 1) for n in range(args.runs)], report)
        record("ghidra full", [ghidra(work / "full", ["-import", str(binary)])], report)
        warm = ["-process", binary.name, "-noanalysis", "-readOnly"]
        record("ghidra warm", [ghidra(work / "full", warm) for _ in range(args.runs)], report)
    finally:
        shutil.rmtree(work, ignore_errors=True)

    base = results["restdecomp"]["seconds"]
    print(f"\n{binary.name}, {binary.stat().st_size / MB:.1f} MB, function {args.rva}\n")
    print("| | Runs | Median time | Against restdecomp | Peak commit | Peak resident |")
    print("|---|---|---|---|---|---|")
    for mode, r in results.items():
        print(
            f"| {mode} | {r['runs']} | {r['seconds']:.3f} s | {r['seconds'] / base:,.0f}x "
            f"| {r['commit'] / MB:,.0f} MB | {r['resident'] / MB:,.0f} MB |"
        )
    print("\n| | " + " | ".join(answers["restdecomp"]) + " |\n|---" + "|---" * len(answers["restdecomp"]) + "|")
    for mode, a in answers.items():
        print(f"| {mode} | " + " | ".join(str(v) for v in a.values()) + " |")
    if args.keep:
        (args.keep / "results.json").write_text(json.dumps({"results": results, "answers": answers}, indent=2))


if __name__ == "__main__":
    main()
