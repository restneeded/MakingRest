# Using MakingRest

## The desktop app

**1. New run:** describe the goal and press Start. MakingRest uses your saved defaults and asks only for any required choice that is still unclear, then starts automatically.

<img src="assets/app-new-run.png" alt="New run: conversational goal and Start" width="640">

**2. Run:** follow the steps, see the checks on the right, and send messages below.

<img src="assets/app-run.png" alt="Run: planner steps, executors, checks, and the message box" width="640">

**3. Memory:** see and correct what later runs are told. Clean deletes every note and game profile.

<img src="assets/app-memory.png" alt="Memory: a game profile and the preview of what a run is given" width="640">

**4. Menus:** drag bricks onto the canvas, Check build, Save.

<img src="assets/app-menu.png" alt="Menus: bricks, canvas, and inspector" width="640">

**5. Settings:** add a key under Keys and choose a default model under Model.

<img src="assets/app-settings.png" alt="Settings: display and model choices" width="640">

**App update**, under System, checks the latest release when you press Check for updates. It downloads the installer, compares it with the release's checksum, and installs it when you press Install and restart. MakingRest then closes, the installer works without showing a window, and MakingRest opens again by itself and says how it went. If the update did not finish, the card says why and names the log, `install.log` or `last-install.log` in `%LOCALAPPDATA%\MakingRest\cache\updates`. The DMA helper on the game PC is updated with its own installer.

## Command line

```
makingrest run --goal "Make the tests pass" --verify "cargo test" --model <provider>:<model> --workdir <project>
```

| To | Use |
| --- | --- |
| List runs | `makingrest runs` |
| See progress and cost | `makingrest status --run <id>` |
| Message or continue a run | `makingrest say <id> "<message>"` |
| Stop, then resume | `makingrest stop --run <id>`, `makingrest resume --run <id>` |
| Give a run more steps | `makingrest resume --run <id> --max-steps <new total>` |
| Continue a run in another folder | `makingrest resume --run <id> --workdir <full path>` (moves no files) |
| Read the log | `makingrest log --run <id>` |
| See every option | `makingrest <command> --help` |

Models and keys: [providers.md](providers.md). Settings, environment variables, and exit codes: [config.md](config.md). Defaults, runs, and memory live in `%LOCALAPPDATA%\MakingRest`, or `~/.local/state/makingrest` on Linux.

## Goals and checks

| Option | Check |
| --- | --- |
| `--verify "<command>"` | Must exit 0 |
| `--visual "<description>"` | An approved window must match |
| `--image <file>` | The screen must match the picture |

- **Verified:** the checks passed and the goal was shown to be met.
- **Needs review:** something is unproven. Look at it, then `makingrest accept --run <id>`.

## A planner and an executor

A run uses one model. Add `--executor <provider>:<model>` to let a cheaper model do the work while `--model` plans. In the app, ask the New run interview to use Multi-model for that run. An executor saved in Settings or `config.toml` is only the suggested choice, and a resumed run keeps the models it was started with.

## Tools

- **The shell is not sandboxed.** It runs with your permissions.
- `--game-dir` is read only, but a write hidden inside a script is not caught.
- GitHub is read only unless `github_writes = true` is set under `[run]` in `config.toml`.

### Seeing and driving the desktop

Windows only. **Ctrl+Alt+Backspace stops the run.**

| Option | Allows |
| --- | --- |
| `--window "<title>"` | Seeing matching windows |
| `--process <exe>` | Seeing one app |
| `--full-screen` | Seeing everything |
| `--allow-control` | Mouse and keyboard in what it can see |

#### The paired game PC

A `--mode dma` run through the paired helper (the default `[dma] transport = "agent"` and `launch = "paired"`) sees and drives the game PC's screen when it asks for one. Window approval works as usual and goes through the paired connection.

| Option | Does |
| --- | --- |
| `--remote-target "<C:\path\game.exe>"` | Lets `open_app` start the installed game on the game PC |
| `--remote-game-dir "<C:\path>"` | Lets `open_app` start programs in that folder on the game PC |
| `--local-desktop` | Uses this PC's screen instead |

Paths must be full paths with a drive letter, on the game PC. A resume keeps them. In the app, tell the New run interview to use DMA. It asks only for the paired-screen paths or local-screen choice needed to complete that request.

### Binary analysis

Name the file in the goal. dnSpyEx, Zword, and Detect It Easy are bundled. Native code gets pseudocode, function discovery, and callers and callees through Zword; local assembly and direct references remain available as fallbacks. Name two builds of a native program to compare them: which functions changed, moved, were added, or were removed.

## Memory

| To | Use |
| --- | --- |
| Find a note | `makingrest memory search "<text>"` |
| Add one | `makingrest memory --add "<note>" --project <name>` |
| Fix one | `makingrest memory edit <id> --action "<text>"` |
| Remove one | `makingrest memory delete <id>` |

For games, see [cheat memory](cheat-memory.md).

## Game-cheat workbench and overlay menus

| Option | Value |
| --- | --- |
| `--mode` | `external`, `internal`, or `dma` (pair the game PC in Settings, System) |
| `--game` | A saved game; detected if left out |
| `makingrest-wb target start` | Prepare the selected runtime driver, close/relaunch its game through Steam or the protected launcher, and preserve sign-in context |
| `--menu-template` | A menu from the Menus page, or a [file you wrote](menu-template.md) |
| `--runtime-driver` | Required for External: `ironshield` or a driver uploaded in Settings, Drivers |
| `--overlay-provider` | For External: `nvidia`, `steelseries`, or `discord` |

External memory drivers belong to the generated cheat, not MakingRest's analysis provider. Every External run requires an explicit driver. Settings, Drivers uploads a whole driver folder under a display name; the AI integrates that package into the single-EXE cheat and its source files join the build automatically. A selected or uploaded driver never silently falls back to ordinary process access. Ironshield ships with signed `tvk.sys` 1.0.0.167 under `payload/templates/external/ironshield`; follow the packaged [Ironshield usage instructions](../payload/templates/external/ironshield/USAGE.md) to install and start it before running the cheat. MakingRest does not install or start uploaded drivers during analysis or building. External cheats render through the selected trusted overlay provider, not MakingRest's standalone overlay.

For a game with a READY visual adapter, the default External `cheat.toml` builds the standard streamed ESP with `sources = []`; no `main.cpp`, acquisition code, or renderer code is needed. Ironshield automatically selects the configured memory bridge for this workbench acquisition, or the packaged signed-driver bridge when no custom bridge is configured.

### After a game update

`makingrest-wb db reconcile` compares two exact builds and brings what is known of the old one to the new one. It only shows a plan unless `--apply` is given, which stores all of it or nothing.

```powershell
makingrest-wb db reconcile --from old\client.dll --from-sha256 <sha256> --to new\client.dll --to-sha256 <sha256> `
  --from-artifacts old\dumps --to-artifacts new\dumps --from-models old\models --to-models new\models
```

| Option | Does |
| --- | --- |
| `--from-artifacts`, `--to-artifacts` | Directories with only dumps of that build, such as schemas and mappings |
| `--from-models`, `--to-models` | Directories with Unity files, to find the joints of the old model in the new one |
| `--from-offsets`, `--to-offsets`, `--offset-mode` | Lists of named offsets |
| `--skip-native-diff` | Does not compare the code; addresses then follow only signatures and names |
| `--apply` | Stores the plan |

- Only one sure match carries an address, and only the same field of the same type carries an offset. Anything else is listed under `quarantined`, `removed`, or `conflicts`, and is not guessed.
- `worklist` names each visual role that needs repair, with the command to start with.
- Facts the new build already has are never replaced.
- If Zword reports partial executable discovery, native-dependent roles stay quarantined (`native_diff: partial_native_roles_quarantined`) while schema and signature evidence still reconciles.
- `bone_links`, `bone_visibility`, and `hitbox_bone` follow their joints when a model has them in another order. A joint is the same one only if one new joint has its path, or its unique name below the same parent, and its rest pose, length, and bind pose agree. The order alone proves nothing.
- A joint that is gone, changed, ambiguous, or without that evidence stops only the roles that use it (`joints_changed`, `joints_ambiguous`, `joints_unproven`, `joints_incomplete`). `joints.moved` has the old and new indexes of the others.
- Only Unity models have a skeleton that is compared. For other engines these roles stop with `joints_not_checked`. Repair them by hand.
