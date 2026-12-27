# Bundled tools

Everything a run needs ships in the installer. [`payload/pins.toml`](../payload/pins.toml) is the source of truth for versions, URLs, sizes, and hashes.

| Tool | Use |
| --- | --- |
| `makingrest-wb`, `makingrest-agent` | The workbench helper, and the DMA agent for the game PC |
| `cheat-engine`, `cheat-engine-driver` | Cheat Engine fork and its kernel driver |
| `ghidra`, `jdk` | Decompilation |
| `dnspyex` | C# and IL for .NET and Mono |
| `detect-it-easy` | Packer and compiler detection |
| `zircon`, `il2cppdumper`, `ue4ss`, `dumper7` | Unreal, IL2CPP, and Mono dumps |
| `frida` | Injection for a produced cheat or an explicit inspection |
| `llvm`, `win-sysroot`, `imgui` | Building x64 cheats without Visual Studio |
| `memprocfs`, `leechcore`, `dmalibrary`, `dokany` | DMA memory access |

## How tools are found

`payload/manifest.json` maps each id to a path and hash. Payload tools are never looked up on PATH. A tool is hashed on first use in a process, and is not run if the hash differs. Check one by hand with `makingrest-wb payload verify <id>`.

The install root is `MAKINGREST_ROOT`, or the nearest folder at or above the executable that holds `payload\manifest.json`.

## Building

`pwsh scripts/build-installer.ps1` builds the programs, stages the payload in `target\installer-stage`, and writes both installers to `target\installer-output`. Downloads are cached in `target\payload-cache` and checked against their pinned size and SHA-256. The [README](../README.md#build-from-source) lists what you need.

- A downloaded tool without a license file needs a notice in `payload/licenses/upstream`, or staging fails.
- To sign, set `MAKINGREST_SIGN_COMMAND` to a command with `%1` for the file. Sign the standalone DMA helper installer separately.
- `scripts/test-packaging.ps1` runs at the end and fails the build if a Ghidra or JDK file is missing from the main installer, or if either installer holds RestDecomp. It needs 7-Zip.
- [RestDecomp](../native/restdecomp/README.md) is unfinished and does not ship. `scripts/build-restdecomp.ps1` builds it into `target\restdecomp`, apart from the payload.
- `scripts/build-function-ids.ps1` makes the databases with which Ghidra names the C++ runtime. Each takes minutes, so they are made at the same time and cached. The key covers Ghidra, the build script and the libraries, and `-Plan` shows it.
- `scripts/expand-installer.ps1 -Out <dir>` unpacks the main installer and verifies its payload. Set `MAKINGREST_ROOT` to that folder to run the live tests against it. CI does this in jobs of their own, so a failed one can run again without another build.
- `scripts/test-build-scripts.ps1` tests all this in seconds, without Ghidra.
- `scripts/test-update-install.ps1` installs a small newer version over an older one in a temporary folder, with the real installer hook, started as the app starts it. It checks that the whole payload is replaced, settings and runs are kept, no window is shown, the app is opened again, and the log says why an install stopped. It also compiles the hook into the installer script of the last build. Run it after changing `installer/hooks.nsh`. It needs an earlier installer build.
- The DMA agent must match the harness version. After an upgrade, copy the new one to the game PC.

The main installer is about 445 MB, and the payload 1.45 GB on disk.

## Cheat Engine fork

`scripts/build-cheat-engine.ps1` patches a pinned Cheat Engine 7.5. It renames the program to `makingrest-ce.exe` and the driver to `MakingRestDbk`, hides the window, and serves the [bridge](../payload/data/cheat-engine/bridge-readme.txt) on a named pipe. Control it with `makingrest-wb ce start`, `status`, `script`, and `stop`.

An anti-cheat can still see the process and its modules, hidden windows, the pipe, the loaded driver, an attached debugger, and open handles to the game. If it keeps a game from starting, set `lifecycle = "short-lived"` under `[cheat_engine]` to close it before launch.

## Known limits

- The driver is not signed by a certificate Windows trusts, so it loads only with test signing or similar.
- The driver and Dokany need admin rights. Without them, use process handle reads or `vmm.dll`.
