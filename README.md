# MakingRest

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.svg">
  <img src="docs/assets/banner-light.svg" alt="MakingRest. Works toward a goal on its own, sees the screen, and drives the desktop." width="1280">
</picture>

MakingRest is an open source agent runtime with a built-in game-cheat workbench. You give it a goal and a check, and it works until the check passes. It runs commands, edits files, analyzes binaries, and on Windows can see and control the windows you approve. It remembers what worked, logs every step, and can resume a run that was killed.

![A finished run in the app: the plan and steps on the left, the passed check on the right](docs/assets/app-run.png)

## Quick start

1. **Install.** Pick one:
   - **Download:** get `MakingRest_2.0.0_x64-setup.exe` from [GitHub Releases](../../releases) and run it. It needs no admin rights and adds the app and the `makingrest` command. If 2.0.0 is not listed yet, build it instead.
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

For DMA mode, also run `MakingRest_DMA_Helper_2.0.0_x64-setup.exe` on the game PC.

## Use

| Command | What it does |
|---|---|
| `makingrest runs` | List runs |
| `makingrest status --run <id>` | Show progress, tokens, and cost |
| `makingrest say <id> "<message>"` | Send a message to a run |
| `makingrest stop --run <id>` | Stop a run |
| `makingrest resume --run <id>` | Continue a run |

Stop desktop control at any time with Ctrl+Alt+Backspace.

- [Goals and checks](docs/usage.md#goals-and-checks)
- [Desktop control](docs/usage.md#seeing-and-driving-the-desktop)
- [The desktop app](docs/usage.md#the-desktop-app)
- [Game-cheat workbench and menus](docs/usage.md#game-cheat-workbench-and-overlay-menus)
- [Binary analysis](docs/usage.md#binary-analysis)
- [Planner and executor models](docs/usage.md#a-planner-and-an-executor)
- [Memory](docs/usage.md#memory) and [game memory](docs/cheat-memory.md)

## Models

MakingRest works with OpenRouter, OrcaRouter, Silk Compute, Venice, UncensuredAI, Azure OpenAI, xAI, Groq, Together, DeepSeek, Mistral, local servers such as Ollama and LM Studio, and any OpenAI compatible API. The model must support tool calls, and desktop control works best with one that takes images.

[Choosing a provider and model](docs/providers.md#choosing-a-provider-and-model) compares models with refusals removed, current prices, and what each is good for.

## Build from source

**Windows installers.** You need:

- Rust stable
- Node 20 or newer
- WebView2 (already on Windows 11)
- Lazarus/FPC 2.2.6 (`lazbuild.exe`)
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

On Linux everything runs except seeing and driving the desktop. [The CI workflow](.github/workflows/ci.yml) lists the packages it needs.

See [CONTRIBUTING.md](CONTRIBUTING.md) to contribute and [docs/bundle.md](docs/bundle.md) for the bundled tools.

## License

Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Made by [Rest](https://rest.ac)
