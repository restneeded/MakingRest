# Bundled tools

Everything a run needs ships in the installer. [`payload/pins.toml`](../payload/pins.toml) is the source of truth for versions, URLs, sizes, and hashes.

| Tool | Use |
| --- | --- |
| `makingrest-wb`, `makingrest-agent` | The workbench helper, and the DMA agent for the game PC |
| `makingrest-xhunter2-bridge` | Signed-driver local memory reads for protected processes |
| `dnspyex` | C# and IL for .NET and Mono |
| `zword` | Native decompilation and cross-references: the `zword-mcp` server and the `zword` command line |
| `detect-it-easy` | Packer and compiler detection |
| `zircon`, `il2cppdumper`, `ue4ss`, `dumper7` | Unreal, IL2CPP, and Mono dumps |
| `cpp2il` | Recovered IL for the method bodies of an IL2CPP dump |
| `unitypy` | GameObject/Transform ancestry, skinned-mesh rig variants, and AnimationClip transform paths of Unity bundles and serialized files, for `makingrest-wb artifact import --format unity-assets` |
| `renderdoc` | Draws, instances, and markers of a saved RenderDoc capture (`.rdc`), for `makingrest-wb render capture`, and the transformed vertices, vertex shader inputs, constants, and viewports of one draw, for `render draw`. For `render pixel`, whether one draw of a D3D11 capture is visible at one pixel, or what rejected it there. `render camera` finds the camera constant in saved answers of it, without the tool |
| `frida` | Injection for a produced cheat or an explicit inspection, and the function-entry hook of `makingrest-wb mem native probe` |
| `llvm`, `win-sysroot`, `imgui` | Building x64 cheats without Visual Studio |
| `memprocfs`, `leechcore`, `dmalibrary`, `dokany` | DMA memory access |

## How tools are found

`payload/manifest.json` maps each id to a path and hash. Payload tools are never looked up on PATH. A tool is hashed on first use in a process, and is not run if the hash differs. Check one by hand with `makingrest-wb payload verify <id>`.

The install root is `MAKINGREST_ROOT`, or the nearest folder at or above the executable that holds `payload\manifest.json`.

## Building

`pwsh scripts/build-installer.ps1` builds the programs, stages the payload in `target\installer-stage`, and writes both installers to `target\installer-output`. Downloads are cached in `target\payload-cache` and checked against their pinned size and SHA-256. `cpp2il` has no suitable release, so `scripts/build-cpp2il.ps1` builds it from pinned source with a pinned .NET SDK and locked packages, and keeps the result in the same cache. `scripts/build-unitypy.ps1` does the same for `unitypy`: pinned UnityPy source, an embedded Python, and pinned packages, which have to decode `fixtures/unity` before they are used. `scripts/build-renderdoc.ps1` takes the replay DLLs of a pinned RenderDoc release and compiles `scripts/renderdoc/render_capture.cpp` against its headers, which needs the Visual Studio 2022 C++ tools and a Windows SDK. The result has to list `fixtures/renderdoc/markers.rdc` as `markers.json` has it, and describe a draw of `transforms.rdc` as `transforms.json` has it, and two of `camera.rdc`, with their vertex shader inputs, as `camera-1.json` and `camera-2.json` have them. The [README](../README.md#build-from-source) lists what you need.

- A downloaded tool without a license file needs a notice in `payload/licenses/upstream`, or staging fails.
- To sign, set `MAKINGREST_SIGN_COMMAND` to a command with `%1` for the file. Sign the standalone DMA helper installer separately.
- `scripts/test-packaging.ps1` runs at the end and fails the build if a bundled analysis tool file is missing from the main installer. It needs 7-Zip.
- `scripts/expand-installer.ps1 -Out <dir>` unpacks the main installer and verifies its payload. Set `MAKINGREST_ROOT` to that folder to run the live tests against it. CI does this in jobs of their own, so a failed one can run again without another build.
- `scripts/test-build-scripts.ps1` tests all this in seconds.
- `scripts/test-update-install.ps1` installs a small newer version over an older one in a temporary folder, with the real installer hook, started as the app starts it. It checks that the whole payload is replaced, settings and runs are kept, no window is shown, the app is opened again, and the log says why an install stopped. It also compiles the hook into the installer script of the last build. Run it after changing `installer/hooks.nsh`. It needs an earlier installer build.
- The DMA agent must match the harness version. After an upgrade, copy the new one to the game PC.

## Known limits

- Dokany needs admin rights. Without them, use process handle reads or `vmm.dll`.
