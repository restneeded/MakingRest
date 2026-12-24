# Bundled payload

How the tools that ship with MakingRest are laid out, resolved, built, and signed. [`payload/pins.toml`](../payload/pins.toml) is the source of truth for versions, download URLs, sizes, and hashes.

## Rules

- Everything ships in the installer. Every row in `pins.toml` has `source = "bundle"`. A `fetch` source exists in the code for a future tool that cannot be bundled, and only tests use it.
- A payload tool is never looked up on PATH. Its path comes from `payload/manifest.json` under the install root. PATH is still used for host programs that are not in the payload, such as `pwsh` and `git`, and as a development fallback when the app looks for the `makingrest` CLI, which `MAKINGREST_PAYLOAD_ONLY=1` turns off.
- A tool is hashed on its first use in a process, not at startup. The app overview and `makingrest --version` never hash a tool tree.
- The harness's own memory access never injects into a game. Injection is left to a produced cheat, or to an explicit Frida inspection.
- No title specific assets live in the payload. What is known about a game is stored by binary SHA-256 in the knowledge database.

The install root is `MAKINGREST_ROOT` when set, otherwise the running executable's folder or the nearest folder above it that holds `payload\manifest.json`. An installed copy lives in `%LOCALAPPDATA%\MakingRest`, which is also the default state folder. Before a run the CLI sets `MAKINGREST_ROOT` and `MAKINGREST_WB`, so commands use `$env:MAKINGREST_WB`.

## Layout

```text
payload/
  manifest.json
  bin/                    makingrest-wb.exe, makingrest-agent.exe
  toolchains/llvm/        clang++, lld-link, clang resource directory
  sysroot/win-x64/        Windows SDK and MSVC headers and import libs
  tools/                  cheat-engine, cheat-engine-driver, ghidra, jdk, frida, il2cppdumper,
                          dnspyex, ue4ss, dumper7, zircon, die, memprocfs, leechcore, dokany
  lib/                    imgui, dmalibrary
  ghidra_scripts/         export scripts for headless Ghidra
  templates/              external, internal, dma, overlay-d3d11, menu
  data/                   anti-cheat and engine signatures, protocol notes, git-revision.json
  licenses/               notices for the bundled tools
```

## Tools

| Manifest id | What it is for | Needs |
| --- | --- | --- |
| `makingrest-wb` | The workbench helper every run calls | Nothing |
| `makingrest-agent` | The DMA agent, copied to the game PC | Nothing; static CRT |
| `cheat-engine` | Hidden Cheat Engine fork, driven by `makingrest-wb ce` | Nothing |
| `cheat-engine-driver` | Renamed DBK kernel driver | Elevation to install and start the service |
| `ghidra` | Headless decompilation, function index, and xrefs | `jdk` |
| `jdk` | Eclipse Temurin JDK for Ghidra | Nothing |
| `dnspyex` | C# and IL for .NET and Mono, through `dnSpy.Console.exe` | Nothing |
| `detect-it-easy` | Packer and compiler summary, through `diec.exe <file> -j` | Nothing |
| `zircon` | External Unreal, IL2CPP, and Mono dumps for `makingrest-wb dump run` | Nothing |
| `il2cppdumper` | IL2CPP `dump.cs` text, read by `makingrest-wb dump import` | Nothing |
| `ue4ss`, `dumper7` | Unreal SDK dumps, injected by the produced cheat | The game process |
| `frida` | `frida-inject.exe`, for a produced cheat or an explicit inspection | Nothing |
| `llvm`, `win-sysroot` | Build cheats with no Visual Studio or Windows SDK; x64 only | Nothing |
| `imgui`, `dmalibrary`, `dma-templates` | Source compiled into cheats | `llvm`, `win-sysroot` |
| `memprocfs`, `leechcore` | DMA memory access, as a mount or through `vmm.dll` | The card's driver |
| `dokany` | Drive mount for MemProcFS | Elevation; `vmm.dll` works without it |
| `ocr` | A note only: text recognition is the one built into Windows | A Windows OCR language |

## Manifest

`payload\manifest.json` is schema 1 and is written by `makingrest-wb payload manifest`:

```json
{
  "schema": 1,
  "payload_version": "2.0.0+payload.1",
  "target": "x86_64-pc-windows-msvc",
  "generated_at": "2026-12-24T00:00:00Z",
  "entries": {
    "ghidra": {
      "version": "12.2",
      "kind": "tree",
      "path": "tools/ghidra",
      "entry": "tools/ghidra/support/analyzeHeadless.bat",
      "bytes": 308739458,
      "sha256_tree": "<64 hex digits>",
      "digest_alg": "sha256-tree-v1",
      "source": "bundle",
      "runtime": ["jdk"],
      "run": ["tools/jdk/bin/java.exe"]
    }
  }
}
```

A `file` entry has `sha256` in place of `sha256_tree`. Optional fields are `protocol`, `url`, `substitute`, `runtime`, and `run`. The types are in `crates/makingrest-payload/src/manifest.rs`.

**`sha256-tree-v1`.** Sort the files by relative path with forward slashes, ignoring case, with ties broken by exact order. For each file feed `relpath + "\0" + decimal_byte_len + "\0" + lowercase_file_sha256 + "\n"` into SHA-256. `cache` and `logs` folders, `.log` files, `.makingrest-*` stamps, and Ghidra's `.sla.lock` files are left out, since running the tools creates them.

**Resolving.** `Payload::resolve(id)` turns an id into a path. The first call for an id in a process hashes the file or tree and compares it with the manifest; later calls reuse the result. A mismatch is `PayloadHashMismatch` with a fix, and the tool is not run. `makingrest-wb payload verify <id>` runs the same check by hand.

## Building

`scripts/build-installer.ps1` does the whole build. [usage.md](usage.md#building-the-installer) lists what it needs.

1. Build the CLI, helper, workbench, and agent in release, the agent with the static CRT.
2. Run `scripts/build-payload.ps1`, which stages the payload in `target\installer-stage\payload`:
   1. Copy data, templates, licenses, and Ghidra scripts from `payload/`, and the built binaries.
   2. Build Cheat Engine with `scripts/build-cheat-engine.ps1`.
   3. Download every pinned archive to `target\payload-cache`, check its exact size and SHA-256, unpack it, and drop what the harness does not use: most of LLVM, Ghidra docs and optional data, translations, debug symbols, and GUI-only programs.
   4. Collect license files. A downloaded tool that ships none needs a pinned notice in `payload/licenses/upstream`, or staging fails.
   5. Fill the sysroot with `scripts/build-sysroot.ps1`, from the installed Windows SDK and MSVC tools.
   6. Sign, when signing is on, and write the manifest last, so its hashes describe the final bytes.
3. Let Tauri build the app and wrap everything in the NSIS installer. `tauri.installer.conf.json` maps the stage into it.

Both installers land in `target\installer-output`. During an upgrade the NSIS hooks move programs in use aside, so a run keeps going, and delete files that older releases left behind.

**Agent version.** The agent carries the workspace version and a protocol number. The harness refuses one that does not match with `AgentStale` or `AgentProtocolMismatch`, and the fix names the file to copy to the game PC. Upgrading the harness does not replace the paired agent. Its own uninstaller removes it and its firewall rule.

## Signing and SmartScreen

Builds are unsigned unless `MAKINGREST_SIGN_COMMAND` is set to a signing command with `%1` for the file. Tauri then signs the app, the bundled CLI, and the installer, and `build-payload.ps1` signs the programs in `payload\bin` and `makingrest-ce.exe` before they are hashed. The standalone DMA helper installer is copied from `target\release`, not from the signed stage, so sign it separately.

An unsigned installer from the web shows "Windows protected your PC". Choose More info, then Run anyway. The unsigned agent can show the same when it was downloaded rather than copied. Policies that block unsigned programs also apply to the bundled tools.

## Sizes

Measured from the 2.0.0 build:

| | Size |
| --- | ---: |
| Main installer | 487 MB |
| Payload on disk | 1.35 GB |
| DMA helper installer | 3.3 MB |

The largest entries on disk are Ghidra (309 MB), the JDK (241 MB), dnSpyEx (217 MB), LLVM (186 MB), the sysroot (134 MB), and Frida (104 MB).

## Cheat Engine fork

A stock Cheat Engine is easy to recognize by its process, window, pipe, and driver names, so the payload has a patched build of 7.5. `scripts/build-cheat-engine.ps1` downloads the source at a pinned commit and:

- names the program `makingrest-ce.exe` and changes the application title and product strings to MakingRest;
- hides the window and skips upstream autorun scripts when started with `--bridge`;
- loads `makingrest_bridge.lua`, which answers JSON requests on the `makingrest-ce-bridge` pipe (or the name in `MAKINGREST_CE_PIPE`). The operations are in `payload/data/cheat-engine/bridge-readme.txt`;
- renames the DBK driver, its INF, and its service to `MakingRestDbk`.

The Lua language and the scanner are unchanged. `makingrest-wb ce start`, `status`, `script`, and `stop` control it.

What an anti-cheat can still see, and what to test a release against:

1. The process: name, path, PE metadata, and loaded modules.
2. Windows it owns, even hidden ones.
3. Named objects such as the pipe.
4. The loaded driver, its service, device, and hash.
5. A debugger attach while tracing writers. Scan without tracing when a title rejects debuggers.
6. Open handles to the game process and their access rights.

If a hidden Cheat Engine still keeps a title from starting, set `lifecycle = "short-lived"` under `[cheat_engine]`, which closes it before launch.

## Known limits

- The rebuilt DBK driver is not signed by a certificate Windows trusts, so Windows loads it only where test signing or an equivalent setup allows it.
- The DBK driver and Dokany need an elevated step. Without them, use process handle reads or the `vmm.dll` root.
- The sysroot has x64 import libraries only.
