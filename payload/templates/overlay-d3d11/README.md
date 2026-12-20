# D3D11 + ImGui overlay base

The overlay is a separate window owned by the produced cheat (or the loader). It must be
click-through and must not take focus so the guard's input checks let clicks and keys
reach the game:

- `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`
- `WS_EX_TOPMOST` when you want it above a borderless game.

Use `ImGui_ImplWin32_Init` and `ImGui_ImplDX11_Init` against the bundled ImGui sources at
`payload/lib/imgui`. Fullscreen-exclusive games can hide external overlays; use borderless
windowed or the capture-card fallback.
