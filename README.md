# MakingRest

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.svg">
  <img src="docs/assets/banner-light.svg" alt="MakingRest. Works toward a goal on its own, sees the screen, and drives the desktop." width="1280">
</picture>

MakingRest is an open source agent runtime with a built-in game-cheat workbench. You give it a goal and a check, and it works until both are shown to be met, or stops and says why. It runs commands, edits files, analyzes binaries, and on Windows can see and control the windows you approve. It remembers what worked, logs every step, and can resume a run that was killed.

![A finished run in the app: the planner and two background executors on the left, the passed check on the right](docs/assets/app-run.png)

## Quick start

1. **Install.** Pick one:
   - **Download:** get `MakingRest_2.0.1_x64-setup.exe` from the [2.0.1 release](../../releases/tag/v2.0.1) and run it. It needs no admin rights and adds the app and the `makingrest` command.
   - **Build:** follow [Build from source](#build-from-source), then run the same installer from `target\installer-output`.

   MakingRest's own programs are not packed, obfuscated, or protected, so you can inspect, reverse engineer, or even crack them to check what they do; they are not meant to look like a virus. This does not cover the bundled third-party tools. The exe is unsigned, so Windows SmartScreen may ask first: choose More info, then Run anyway.
2. **Add a model key.** In the app, open Settings, Keys. Or, in a new terminal:

   ```
   makingrest keys set openrouter
   ```

3. **Run a goal.** Open MakingRest from the Start menu, type a goal on New run, and press Start. Or:

   ```
   makingrest run --goal "Make the tests pass" --verify "cargo test" --model openrouter:minimax/minimax-m4 --workdir <project>
   ```

To try it without a key, use `--model fake`, a scripted model that writes `hello.txt`.

For DMA mode, also run `MakingRest_DMA_Helper_2.0.1_x64-setup.exe` on the game PC.

## Use

| Command | What it does |
|---|---|
| `makingrest runs` | List runs |
| `makingrest status --run <id>` | Show progress, tokens, and cost |
| `makingrest say <id> "<message>"` | Send a message to a run |
| `makingrest stop --run <id>` | Stop a run |
| `makingrest resume --run <id>` | Continue a run |

Stop desktop control at any time with Ctrl+Alt+Backspace.

**[All guides, with pictures](docs/README.md).** Jump to [goals and checks](docs/usage.md#goals-and-checks), [planner and executors](docs/usage.md#a-planner-and-an-executor), [desktop control](docs/usage.md#seeing-and-driving-the-desktop), [binary analysis](docs/usage.md#binary-analysis), and [the workbench](docs/usage.md#game-cheat-workbench-and-overlay-menus).

## The app

| New run | Memory |
|---|---|
| ![New run: the goal, cheat setup, and folders](docs/assets/app-new-run.png) | ![Memory: a game's profile and run preview](docs/assets/app-memory.png) |
| **Menus** | **Settings** |
| ![Menu builder: bricks, a two-tab menu, and the inspector](docs/assets/app-menu.png) | ![Settings: display and models](docs/assets/app-settings.png) |

[The app](docs/usage.md#the-desktop-app) shows the same runs as the command line. [Memory](docs/usage.md#memory) has Games, Notes, and Runs tabs; see [game memory](docs/cheat-memory.md). Menus builds [overlay menus](docs/menu-template.md) with tabs, keybinds, and conditions. Settings edits the [config file](docs/config.md).

## Models

MakingRest works with OpenRouter, OrcaRouter, Silk Compute, Venice, UncensuredAI, Azure OpenAI, xAI, Groq, Together, DeepSeek, Mistral, local servers such as Ollama and LM Studio, and any OpenAI compatible API. The model must support tool calls, and desktop control works best with one that takes images.

[Choosing a provider and model](docs/providers.md#choosing-a-provider-and-model) compares models with refusals removed, current prices, and what each is good for.

## Build from source

**Windows installers.** You need:

- Rust stable and Node 20 or newer
- WebView2 (already on Windows 11) and Lazarus/FPC 2.2.6 (`lazbuild.exe`)
- Visual Studio 2022 with the x64 C++ and Windows kernel-mode driver toolsets

```powershell
pwsh scripts/build-installer.ps1
```

Both installers land in `target\installer-output`.

**Development build.** This needs only Rust, Node, and the Visual Studio 2022 C++ build tools. The front end has to be built before the workspace:

```powershell
npm --prefix crates/makingrest-app/ui ci
npm --prefix crates/makingrest-app/ui run build
cargo build --workspace
cargo test --workspace
```

The app and command line also build on Linux, but desktop control, live game access, and the bundled tools are Windows only. [The CI workflow](.github/workflows/ci.yml) lists the packages it needs.

See [CONTRIBUTING.md](CONTRIBUTING.md) to contribute and [docs/bundle.md](docs/bundle.md) for the bundled tools.

## License

Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Made by [Rest](https://rest.ac)
