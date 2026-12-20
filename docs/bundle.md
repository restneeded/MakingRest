# Payload, Vendoring, and Signing Plan

Status: research and plan only. No file outside `docs/` was changed.

**Claim markers.** `VERIFIED` means read in this repository or in upstream metadata fetched on 2026-12-20. `INFERRED` means a design choice, an estimate, or upstream behavior not exercised here. Sizes marked `(V)` are release-asset or repo bytes; sizes marked `(I)` are estimates.

## 1. Rules

- Everything ships in the installer payload. **All listed tools are `bundle`; there are zero `fetch` rows at v1.** Licenses are treated as non-blocking per the user's direction. The fetch-and-cache path still exists for a future tool that cannot be bundled, and for repairing a missing payload file.
- No runtime PATH lookup and no presence check. A tool path is resolved from the install root through `payload/manifest.json`. The callers that do use PATH today are listed in `docs/plan.md` §3 and get a payload seam.
- Payload content is versioned and hash-manifested. Verification is **lazy per tool**: the manifest may be read cheaply, but a tool tree is hashed only on its first use in a process. Startup, the app overview, and `makingrest --version` never hash a tool tree.
- Detection at run time is about the target only: process, architecture, anti-cheat class, admin state, capture device, card, and agent. It never asks "is Ghidra installed?", "is Node on PATH?", or "does x64dbg exist?".
- The initial install root is the NSIS `currentUser` directory (`$INSTDIR`), which is also the default state dir on Windows (`%LOCALAPPDATA%\MakingRest`). `VERIFIED` (`crates/makingrest-core/src/paths.rs:14-44`, `crates/makingrest-app/tauri.conf.json:60-69`; the NSIS default `$INSTDIR` is `INFERRED` from Tauri's `currentUser` mode and the existing `bin\` layout).
- `MAKINGREST_ROOT` overrides the install root for development and tests. In an installed layout the root is found from the running executable's folder: if `payload\manifest.json` is in that folder, that is the root; if the executable is in `bin\`, its parent is the root. There is no PATH fallback.

## 2. Payload Tree

Installed under `$INSTDIR\payload\`:

```text
payload/
  manifest.json
  bin/
    makingrest-wb.exe                 # model-facing helper, invoked through shell
    makingrest-agent.exe              # DMA agent, copied to the paired game machine
  toolchains/
    llvm/                             # clang++, lld-link, llvm-* used by the build helper
  sysroot/
    win-x64/                          # headers + import libs so clang needs no system SDK
  tools/
    cheat-engine/                     # stealth fork: makingrest-ce.exe, Lua, bridge, driver files
    x64dbg/
    ghidra/
    jdk/
    node/
    rea/
    frida/
    il2cppdumper/
    dnspyex/
    ue4ss/
    dumper7/
    zircon/
    die/
    memprocfs/
    leechcore/
    dokany/
    cheat-engine-driver/              # renamed CE DBK service/driver payload
  lib/
    lief/                             # headers/static lib if not linked into makingrest-wb
    capstone/
    dmalibrary/
  templates/
    external/                         # external cheat scaffold + cheat.toml
    internal/                         # DLL + loader scaffold
    dma/                              # DMA cheat scaffold using DMALibrary
    overlay-d3d11/                    # D3D11 + ImGui overlay base
  data/
    anti-cheat-signatures.toml        # data-driven anti-cheat labels; no titles in Rust
    engine-signatures.toml            # data-driven engine family hints
    git-revision.json                 # source repo commit of the workbench code
  licenses/                           # notices for bundled tools; not a redistribution gate
```

`cache/` is **not** in the payload tree. Fetched items, if any are added later, live at `%LOCALAPPDATA%\MakingRest\cache\payload\<payload_version>\<tool>\` and are verified with the same entry hash. `payload_version` is the workspace version plus a payload revision, for example `0.0.8+payload.1` (`VERIFIED` workspace version `0.0.8` at `Cargo.toml:5`).

**Placement decisions**

- `makingrest-wb.exe` and `makingrest-agent.exe` sit in `payload\bin\`. The CLI/app sets `MAKINGREST_ROOT` and `MAKINGREST_WB` to their absolute paths before a run starts, so shell commands use `$env:MAKINGREST_WB` and never rely on PATH.
- `makingrest-agent.exe` is under `payload\bin\` because the DMA UI copies it from the manifest entry; it is **not** in `$INSTDIR\bin\` beside `makingrest.exe` (`VERIFIED` current installer resources at `crates/makingrest-app/tauri.installer.conf.json:1-7`).
- The agent version is pinned by the workspace package version (`Cargo.toml:5`) and a protocol constant. Its manifest entry records `version` and `protocol`; the build script asserts both before writing the manifest. The paired agent must match the manifest version and protocol, or the harness returns a typed stale/mismatch failure naming the fix.
- No title-specific assets live in the payload. Engine and anti-cheat observations are DB records keyed by binary SHA-256, not filenames under `payload/`.

## 3. Manifest Format and Verification Point

`payload\manifest.json`, schema 1:

```json
{
  "schema": 1,
  "payload_version": "0.0.8+payload.1",
  "target": "x86_64-pc-windows-msvc",
  "generated_at": "2026-12-20T00:00:00Z",
  "entries": {
    "makingrest-wb": {
      "version": "0.0.8",
      "kind": "file",
      "path": "bin/makingrest-wb.exe",
      "bytes": 12345678,
      "sha256": "…",
      "entry": "bin/makingrest-wb.exe",
      "source": "bundle",
      "runtime": []
    },
    "makingrest-agent": {
      "version": "0.0.8",
      "protocol": 1,
      "kind": "file",
      "path": "bin/makingrest-agent.exe",
      "bytes": 9345678,
      "sha256": "…",
      "entry": "bin/makingrest-agent.exe",
      "source": "bundle",
      "runtime": []
    },
    "ghidra": {
      "version": "12.2",
      "kind": "tree",
      "path": "tools/ghidra",
      "entry": "tools/ghidra/support/analyzeHeadless.bat",
      "bytes": 1234567890,
      "sha256_tree": "…",
      "digest_alg": "sha256-tree-v1",
      "source": "bundle",
      "runtime": ["jdk"],
      "run": ["tools/jdk/bin/java.exe"]
    }
  }
}
```

Fields are deliberately small: `id`, `version`, `kind` (`file` or `tree`), `path`, `entry`, `bytes`, `sha256` or `sha256_tree`, `source` (`bundle` or `fetch`), optional `url`, optional `substitute`, optional `protocol`, and `runtime` ids. `run` is an optional explicit entry command for tools that need a runtime (for example Ghidra's Java).

**Tree digest `sha256-tree-v1`.** Sort all regular files by relative path, case-insensitively with ordinal tie-break, forward-slash separators. For each file feed `relpath + "\0" + decimal_byte_len + "\0" + lowercase_file_sha256 + "\n"` into SHA-256. The file list excludes runtime logs, caches, and `.makingrest-*` stamps. A file entry hashes the file directly.

**Lazy verification point.** `makingrest_payload::Payload::resolve(id)` is the only function that turns an id into an executable path.

1. Read and parse the manifest once (small JSON, no tool hashing).
2. On the first `resolve(id)` in the process, check an in-memory `verified` set.
3. If absent, stream the file or tree and compare against the manifest digest.
4. On mismatch, return `PayloadError::HashMismatch { tool, expected, actual, fix }`; do not execute the tool.
5. On success, mark verified for the process. Optionally write `%LOCALAPPDATA%\MakingRest\cache\verified\<payload_version>\<id>.ok` containing the manifest entry digest, so the next process can skip a tree rehash if the stamp matches. The stamp is an optimization; a missing or stale stamp causes verification, never a failure.

No other crate calls `exists()`, scans folders, or asks the OS for a tool. The manifest is the authority. `makingrest-wb payload verify <id>` exposes the same verification path for tests and repair.

**Fetch point.** `Payload::resolve(id)` for a `fetch` entry verifies the local cache copy; on miss it downloads to `<cache>\<id>.part`, checks SHA-256 against the manifest, and atomically renames it. Failure is `PayloadError::FetchFailed { tool, url, reason, substitute }`. `substitute` names an already bundled alternative, if one exists. At v1 every row is bundled, so this path is exercised only by tests.

## 4. Vendoring Manifest

Every requested row is below. `Verdict` is one word. Download and installed sizes are per row; `(V)` and `(I)` follow the legend. The "Invocation" column names the shape only; all paths resolve through the manifest.

| Tool | Pin | Verdict | Download | Installed | Invocation shape | Required runtimes |
| --- | --- | --- | ---: | ---: | --- | --- |
| Cheat Engine + Lua | CE 7.5 fork `mr.1`, embedded Lua | bundle | ~50 MB (I) | ~150 MB (I) | `tools\cheat-engine\makingrest-ce.exe --bridge`; harness sends Lua over the CE bridge named pipe; window hidden | None; static runtime. Optional renamed DBK driver (see §8). |
| x64dbg | snapshot `2026.05.27` | bundle | 30.1 MB (V) | ~110 MB (I) | `x64dbg.exe` / script file for debugger and hardware-watchpoint work | None; portable. |
| Ghidra headless | `12.2` | bundle | 569,712,708 B (V) | ~1.2 GB (I) | `tools\ghidra\support\analyzeHeadless.bat <project> <name> -import <binary> -postScript <script>` | JDK 25, bundled (`runtime: ["jdk"]`). |
| Frida | `17.32.1` (`frida-inject`) | bundle | 27.1 MB xz (V) | ~60 MB (I) | `frida-inject.exe -p <pid> -s <script.js> --runtime=qjs` for the produced cheat or explicit inspection | None; embedded JS runtime. |
| Il2CppDumper | `6.7.46` | bundle | 10.7 MB win zip (V) | ~25 MB (I) | `Il2CppDumper.exe <GameAssembly.dll> <global-metadata.dat> <out>` | Self-contained .NET 6 inside the win zip; no system .NET. |
| dnSpyEx | `6.6.0` | bundle | 94.9 MB win64 zip (V) | ~230 MB (I) | `dnSpy.Console.exe` / `dnSpy.exe` for .NET/Mono assembly inspection | Self-contained .NET build in the win64 zip. |
| UE4SS | `v4.0.0` | bundle | 8.4 MB zip (V) | ~25 MB (I) | Injected by the produced cheat; Lua mods; outputs `UE4SS.log` and SDK files | Game runtime; keep VC runtime files beside it if the release is not static. |
| Dumper-7 | `v7.1.0` | bundle | 1.5 MB DLL (V) | ~2 MB (I) | Injected by the produced cheat; writes SDK headers and log | Game runtime. |
| Zircon | `v0.10.0` | bundle | 4.2 MB zip (V) | ~8 MB (I) | `zircon.exe fingerprint --pid <pid>`; `zircon dump --pid <pid> --script --defaults -o <json>`; external mode needs no injection | None; releases ship `zircon.exe`, `zircon-gui.exe`, `zircon.dll`, `plugins\`. |
| LIEF | `1.0.0` | bundle | 18.5 MB Rust static zip (V) | ~25 MB (I) | Link into `makingrest-wb`/`makingrest-static`; optionally ship `lief-tools` (0.8 MB) | None when statically linked. |
| capstone | `6.0.0-Alpha11` | bundle | 5.7 MB Windows x64 package (V) | ~10 MB (I) | Link static library into `makingrest-static`; `cstool` optional | None. |
| Detect It Easy | `3.10` portable x64 | bundle | 20.1 MB zip (V) | ~70 MB (I) | `diec.exe <file> -j` (console); GUI optional | None for console build. |
| clang/LLVM with lld | `21.1.0` win64 | bundle | 357.0 MB installer (V) | ~1.4 GB full / ~350 MB pruned (I) | `clang++.exe`, `lld-link.exe` invoked with absolute payload paths and manifest sysroot | Windows SDK headers/import libs; supplied by bundled `sysroot/win-x64` (see supporting rows). |
| ImGui + D3D11 overlay base | ImGui `v1.93.1` + repo template commit | bundle | ~5 MB source (I) | ~10 MB (I) | Compiled into the produced cheat from `payload\templates\overlay-d3d11` | D3D11/DXGI from Windows; static C++ runtime. |
| MemProcFS | `v5.19.7` | bundle | 6.5 MB zip (V) | ~20 MB (I) | `memprocfs.exe -mount M -device fpga -memmap auto` as read root, or `vmm.dll` API against the same device | Dokany 2 for a mounted drive (supporting row), or API mode; DMA card driver. |
| LeechCore | `v2.23.5` | bundle | 0.5 MB zip (V) | ~2 MB (I) | `leechcore.dll` loaded by MemProcFS, DMALibrary, and card probe | Card vendor driver (`FTD3XX`/WinUSB as required by the card). |
| DMALibrary | repo commit pin (`Metick/DMALibrary`) | bundle | 1.4 MB source repo (V) | ~2 MB (I) | C++ source/lib linked into the DMA cheat scaffold | LeechCore/VMM and C++ static runtime. |
| DMA scaffolds | repo commit pin | bundle | ~50 KB (I) | ~100 KB (I) | `payload\templates\dma\` built by `makingrest-wb build`; external and DMA templates | clang/LLVM, DMALibrary, ImGui/D3D11, LeechCore/MemProcFS. |
| OCR | Windows.Media.Ocr (`Windows 10+`) | bundle | 0 B | 0 B | `Desktop::read_text` in `makingrest-control\src\windows\ocr.rs` and the harness's local OCR path for remote frames | Windows OCR language pack (OS feature). Typed `ControlError::Unsupported` if absent (`ocr.rs:63-69`). |

**Supporting rows (not on the requested list, but required by a bundled row).**

| Tool | Pin | Verdict | Download | Installed | Invocation shape | Required runtimes |
| --- | --- | --- | ---: | ---: | --- | --- |
| Node.js | `26.15.0` | bundle | 41,178,511 B (V) | ~110 MB (I) | `tools\node\node.exe`; runs bundled REA script | None. `VERIFIED` (`makingrest-re/src/components.rs:31-41`). |
| Eclipse Temurin JDK | `25.0.5.1+2` | bundle | 141,295,462 B (V) | ~350 MB (I) | `tools\jdk\bin\java.exe` for Ghidra | None. `VERIFIED` (`components.rs:43-51`). |
| REA (`rea-agents`) | `7.1.0` | bundle | ~100 MB (I) | ~300 MB (I) | `node.exe tools\rea\node_modules\rea-agents\scripts\rea.mjs`; existing RE mode | Node.js. Package unpacked size 208,246,571 B `VERIFIED` from npm metadata. |
| Dokany | `2.3.1.1000` | bundle | 8.8 MB x64 MSI (V) | ~20 MB (I) | Installed only when MemProcFS mount mode is chosen; requires elevation | Windows kernel driver. Without it use MemProcFS `vmm.dll` API. |
| Windows x64 sysroot | mingw-w64/UCRT subset, pinned commit | bundle | ~100 MB (I) | ~350 MB (I) | `-isystem payload\sysroot\win-x64\include`; import libs via manifest `LIB` | None. Needed for the "no tool installed" build promise. |
| `makingrest-wb` | `0.0.8` workspace | bundle | ~10–20 MB (I) | same | `payload\bin\makingrest-wb.exe <subcommand>` | None; static CRT. |
| `makingrest-agent` | `0.0.8`, protocol `1` | bundle | ~8–12 MB (I) | same | `payload\bin\makingrest-agent.exe`; copied to paired machine | None; static CRT. |

**Size and invocation notes**

- `VERIFIED` size sources: Ghidra/JDK/Node/REA from `crates/makingrest-re/src/components.rs:31-66` and npm metadata; x64dbg 30.1 MB, Frida `frida-inject` 27.1 MB xz, Il2CppDumper 10.7 MB, dnSpyEx 94.9 MB, UE4SS 8.4 MB, Dumper-7 1.5 MB, Zircon 4.2 MB, LIEF-rs 18.5 MB, capstone 5.7 MB, DIE 20.1 MB, LLVM 21.1.0 installer 357.0 MB, MemProcFS 6.5 MB, LeechCore 0.5 MB, DMALibrary 1.4 MB repo, Dokany 8.8 MB from GitHub release metadata fetched 2026-12-20.
- LLVM's 357 MB installer is not the shipping shape. The payload stage should contain only `clang++.exe`, `lld-link.exe`, the clang resource directory, required DLLs, and `llvm-pdbutil`/`llvm-readobj` if used, not all LLVM tools and docs. Trim before measuring the ceiling.
- `frida-inject` is the standalone release asset; `frida-tools` and Python are not bundled. `frida-inject` can attach for the produced cheat or an explicit inspection; the harness's default memory path never injects.
- Zircon's external CLI is the default engine-dump route because it can dump Unreal, IL2CPP, and Mono from outside the process (`VERIFIED` upstream README, `zircon dump --pid` examples). `zircon.dll` and `zircon inject` are shipped for the produced cheat.
- All rows say `bundle`. Nothing is `fetch`; the license terms are not used to exclude a tool.
- Upstream metadata sources checked on 2026-12-20: `cheat-engine/cheat-engine` (tag `7.5`, tree and `DBKKernel` source paths), `x64dbg/x64dbg`, `NationalSecurityAgency/ghidra`, `frida/frida`, `Perfare/Il2CppDumper`, `dnSpyEx/dnSpy`, `UE4SS-RE/RE-UE4SS`, `Encryqed/Dumper-7`, `TheHolyOneZ/Zircon-Dumper`, `lief-project/LIEF`, `capstone-engine/capstone`, `horsicq/Detect-It-Easy`, `llvm/llvm-project` (tag `llvmorg-21.1.0`), `ocornut/imgui`, `ufrisk/MemProcFS`, `ufrisk/LeechCore`, `Metick/DMALibrary`, and `dokan-dev/dokany`. Zircon CLI examples and MemProcFS mount flags were read from each project's upstream README.

## 5. Installer and Build Pipeline

Current state `VERIFIED`: `scripts/build-installer.ps1:29-40` builds only `makingrest-cli` and `makingrest-helper`, copies them to `target\installer-stage`, then Tauri bundles them through `crates/makingrest-app/tauri.installer.conf.json:1-7`. `scripts/build-installer.ps1:47-55` optionally builds a temporary Tauri config with `MAKINGREST_SIGN_COMMAND` as `bundle.windows.signCommand`; `:57-69` builds the NSIS installer and prints its hash and size. NSIS hooks at `crates/makingrest-app/installer/hooks.nsh:15-35` move in-use `bin\*.exe` aside and `:37-53` add/remove PATH.

Changes to `scripts/build-installer.ps1`:

1. Build the new binaries in release: `makingrest-workbench` (`makingrest-wb.exe`) and `makingrest-remote` (`makingrest-agent.exe`, with static CRT), alongside the existing CLI and helper. For the agent use `cargo rustc -p makingrest-remote --bin makingrest-agent --release --locked -- -C target-feature=+crt-static` or an equivalent pinned build invocation (`INFERRED` cargo behavior; verify no `VCRUNTIME140.dll` import in CI).
2. Invoke a new `scripts/build-payload.ps1` before Tauri builds the app. It stages every `payload/` entry from `payload/pins.toml`, uses `target\payload-cache` for archives, verifies every downloaded SHA-256, unpacks trees into `target\installer-stage\payload`, copies built binaries into `payload\bin`, and copies templates/data.
3. Sign every executable/DLL the payload owns that is launched from the payload (at minimum `makingrest-wb.exe`, `makingrest-agent.exe`, and the stealth CE executable) with the same expanded `MAKINGREST_SIGN_COMMAND` **before** hashing. Then run the manifest step. Signing after hashing would invalidate the manifest.
4. Generate `target\installer-stage\payload\manifest.json` with `sha256-tree-v1` and file hashes. Assert that the manifest `makingrest-agent` version equals the workspace version and its protocol equals the agent protocol constant.
5. Continue with the existing Tauri build and installer step. The stage must still contain `makingrest.exe` and `makingrest-helper.exe` at the paths the existing resource map expects.

`crates/makingrest-app/tauri.installer.conf.json` adds:

```json
"../../target/installer-stage/payload": "payload"
```

The directory-to-folder mapping is `INFERRED` Tauri 2 behavior; add a build check that `payload\manifest.json` exists in the unpacked installer output. If directory resource mapping behaves differently, emit every top-level payload directory explicitly rather than changing the layout.

NSIS changes (`crates/makingrest-app/installer/hooks.nsh`):

- Generalize `MAKINGREST_SET_ASIDE` (`hooks.nsh:15-35`) to take a directory, or add a second macro for `payload\bin\makingrest-wb.exe` and `payload\tools\cheat-engine\makingrest-ce.exe`. Both are long-lived enough to be running during an upgrade. The agent runs from `%LOCALAPPDATA%\MakingRest\Agent`, so its copy is not locked by an installer upgrade.
- `NSIS_HOOK_PREUNINSTALL` removes payload files through the normal `$INSTDIR` removal; no PATH change is needed beyond the existing `bin` entry (`hooks.nsh:48-53`). The agent has its own uninstaller and its own firewall rule; the harness installer must not remove the rule on a remote machine.
- Keep `NSIS_HOOK_POSTINSTALL` unchanged unless a shortcut is desired; the app/CLI still live in `$INSTDIR\bin` (`hooks.nsh:42-46`).

**Where the agent lives and how its version is pinned**

- Source: `crates/makingrest-remote`, binary `makingrest-agent.exe`.
- Payload path: `payload\bin\makingrest-agent.exe`.
- Manifest id: `makingrest-agent`, with `version = env!("CARGO_PKG_VERSION")` and `protocol = 1`.
- Harness-side required version: `makingrest-payload::Payload::resolve("makingrest-agent").version`.
- Agent-side advertised version: `Hello { protocol, agent_version, device_id, capabilities }` in `crates/makingrest-remote/src/protocol.rs`.
- A mismatch produces `AgentStale { found, required, fix }` or `AgentProtocolMismatch { found, supported, fix }`. The fix string names the exact source file: `Copy payload\bin\makingrest-agent.exe from MakingRest <required> on the harness PC to the game PC and run it; if the protocol changed, pair again.`
- An upgrade of the harness does not silently replace the paired agent. The DMA panel shows "stale" after the first handshake and offers the copy step again.

## 6. Signing and SmartScreen

`VERIFIED`: the installer and all current binaries are unsigned by default (`README.md:50-52`); signing is enabled only when `MAKINGREST_SIGN_COMMAND` is set (`scripts/build-installer.ps1:47-55`). The script comment says Tauri's `signCommand` signs the app, the bundled CLI, and the installer (`scripts/build-installer.ps1:5-11`). Whether Tauri signs **resource** files is not verified; therefore payload executables are signed explicitly in the new payload step as well.

- `MAKINGREST_SIGN_COMMAND` keeps its `%1` placeholder. A helper in `scripts/build-payload.ps1` replaces `%1` with each staged file path and invokes the command, failing the build on a non-zero exit. It is applied to `makingrest-wb.exe`, `makingrest-agent.exe`, the stealth Cheat Engine executable, and any DLL that carries our build metadata.
- Tauri's existing `signCommand` remains responsible for `makingrest-app.exe`, `bin\makingrest.exe`, `bin\makingrest-helper.exe`, and the NSIS setup executable (`scripts/build-installer.ps1:57-60`).
- **The agent is signed separately in the same build step.** It must be signed even if it is not launched from the installer because it is copied out and run on another machine. The same `MAKINGREST_SIGN_COMMAND` can sign it; the hash in the manifest is computed after signing. If no command is set, the manifest records the unsigned hash and the UI shows "unsigned build".
- SmartScreen exposure:
  - The unsigned **installer** is the highest exposure: a downloaded `*-setup.exe` carries Mark-of-the-Web and can show "Windows protected your PC". Current README already states the installer is unsigned; the SmartScreen story is "More info → Run anyway" until a certificate is configured.
  - Files extracted by NSIS from a downloaded installer generally inherit no per-file MOTW (`INFERRED`), so bundled tools launched by the harness usually do not trigger SmartScreen individually. Tools launched from `payload\bin` are still unsigned, so reputation and policies that block unsigned binaries can affect them.
  - The **agent** can carry MOTW if downloaded directly or copied from a browser-downloaded zip. If the harness writes the exe bytes from its installed payload to a folder, the copy has no MOTW (`INFERRED` Windows behavior). The DMA panel should show the SHA-256 and version so the user can verify the copy. If published as a separate zip, tell the user to use "More info → Run anyway" while unsigned.
  - Signing the agent with the same Authenticode command removes the unknown-publisher prompt on machines with a trusted chain; timestamping is essential (`/tr ... /td sha256` as in the existing comment). Reputation still has to accumulate.
  - The agent's own installer/uninstaller shortcuts point to the signed exe, so shortcut target integrity follows the exe.

## 7. Size Estimates

These are payload estimates after staging the release assets. `(I)` because they are not measured from a built installer here.

| Configuration | Installer payload (compressed) | On-disk payload | Notes |
| --- | ---: | ---: | --- |
| Without decompiler (no Ghidra, JDK, Node, REA) | ~0.65–0.80 GB | ~2.1–2.7 GB | LLVM at full upstream size is ~1.4 GB on disk and dominates. |
| With decompiler (Ghidra + JDK + Node + REA) | ~1.4–1.6 GB | ~4.0–4.7 GB | Ghidra is 569.7 MB compressed; JDK 141.3 MB; Node 41.2 MB; REA adds ~300 MB on disk. |
| With `makingrest-agent` | +~8–12 MB | +~8–12 MB in payload, +~8–12 MB on the game PC | The agent is one static exe plus a few KB of config/log on the paired machine. |
| Pruned LLVM (clang++, lld-link, resource headers, minimal LLVM tools only) | subtract ~0.15–0.25 GB | subtract ~0.9–1.1 GB | Recommended; still need the bundled x64 sysroot. |

The installer currently uses NSIS compression and the app itself was not size-measured in this research. A **payload size ceiling blocker** remains: a 1.4–1.6 GB installer with a ~4 GB unpack is heavy for a per-user install and makes CI artifact upload/install slow. The first mitigation is trimming LLVM; the second is splitting optional decompiler content, but "everything ships" keeps it in the main payload unless a ceiling is set.

## 8. Stealth Cheat Engine Payload

Cheat Engine is mandatory, and the harness drives it through `makingrest-wb ce` (phase 2 in `docs/plan.md`). A stock Cheat Engine install is not acceptable as the payload because its process, window, pipe, and driver names are widely recognized. The payload therefore contains a pinned fork, not an unmodified release.

**Upstream patch surface** (`VERIFIED` upstream paths exist in `cheat-engine/cheat-engine` at tag `7.5`: `Cheat Engine/cheatengine.lpr`, `Cheat Engine/cheatengine.lpi`, `Cheat Engine/MainUnit.pas`, `Cheat Engine/MainUnit.lfm`, `Cheat Engine/luaclient/luaclient.lpr`, `DBKKernel/DBK64.inf`, `DBKKernel/DBKDrvr.h`, `DBKKernel/DBKDrvr.c`, `DBKKernel/DBKFunc.c`):

- Rename the executable to `makingrest-ce.exe`; replace PE version strings, product name, icon, and window class/title with neutral `MakingRest` values. Start hidden with no splash, ad panel, update check, or file associations.
- Add one small Pascal unit (for example `MakingRestBridge.pas`) in the fork that opens a named pipe with a per-install or configurable name and executes Lua requests against CE's existing Lua engine. The harness's `makingrest-wb ce` sends script text and reads JSON results. No "Cheat Engine" pipe, mutex, or window name stays hardcoded.
- Keep the bridge's stdout/UI silent in normal use. The only visible surface is the hidden process; `makingrest-wb ce status` and `makingrest-wb ce stop` control it.
- Rename the DBK driver file, INF service name, and device name through the fork's `DBKKernel` sources (`DBK64.inf`, `DBKDrvr.h`, `DBKDrvr.c`). Load the driver only while a scan or trace needs it and unload it when idle. Rebuilding a changed driver invalidates its signature; see the blocker below.
- Remove or relocate Cheat Engine's own registry/AppData state (`%LOCALAPPDATA%\MakingRest\ce`) so no `Cheat Engine` folder appears in the user profile.
- Keep CE's Lua semantics and scanning engine unchanged. The model writes ordinary CE Lua; only the process identity, transport, and lifecycle are patched.

**Detection vectors the release test must cover** (`INFERRED` threat model; test against the fixture anti-cheat probe first, then a real title):

1. Process list: executable name/path, PE metadata, loaded module names of the CE process.
2. Window list: title, class name, visibility, top-level windows owned by the CE process.
3. Named objects: pipe, mutex, event, shared-memory names.
4. Driver list: loaded `dbk*` service/file/device, driver hash, device handle. Renaming alone does not change the signed driver hash.
5. Debugger attach: `DebugActiveProcess`/hardware breakpoints when tracing writers; use scan-only mode when a title rejects debuggers.
6. Open handles and access rights on the target process; CE's driver can partly mask this, plain `OpenProcess` cannot.

The fork is built in CI on Windows with pinned Lazarus/FPC (not shipped to users) or checked in as a reproducible signed artifact plus patch set. The source tag, patch set, and built exe hash are recorded in `payload/data/git-revision.json` and the manifest. If CE's hidden process still prevents a protected title from launching, `[cheat_engine] lifecycle = "short-lived"` is a fallback that starts CE before a scan and closes it before launch; that is a workaround, not the primary design.

## 9. Bundle Blockers

- **Payload ceiling:** ~1.4–1.6 GB installer with the decompiler; LLVM full install is ~1.4 GB on disk. Trim LLVM and prune Ghidra modules, or accept the size.
- **Stealth CE build and driver signing:** editing CE means rebuilding Delphi/Lazarus sources; editing the DBK driver means re-signing it or test-signing, because renaming a signed `.sys` leaves its hash intact. A kernel anti-cheat that hashes `dbk64.sys` will still see stock CE unless the driver is rebuilt and signed or not loaded.
- **Windows SDK headers for clang:** clang alone is not a complete build environment. The bundled `sysroot\win-x64` must be created and tested on a clean Windows image with no Visual Studio.
- **Dokany/CE driver need elevation:** the harness itself installs per user, but a MemProcFS mount and a kernel read driver need an admin step. Offer it at DMA/driver setup; typed fallback is `vmm.dll` API or process-handle reads.
- **No license gate:** none of the above is blocked by redistribution terms. Notices are still collected under `payload\licenses` for good hygiene.
