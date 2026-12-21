# D3D11 + ImGui overlay base

The overlay is a separate window owned by the produced cheat (or the loader). It must be
click-through and must not take focus so the guard's input checks let clicks and keys
reach the game:

- `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`
- `WS_EX_TOPMOST` when you want it above a borderless game.

Use `ImGui_ImplWin32_Init` and `ImGui_ImplDX11_Init` against the bundled ImGui sources at
`payload/lib/imgui`. Fullscreen-exclusive games can hide external overlays; use borderless
windowed or the capture-card fallback.

## Menu templates

When a run pins a menu template, `makingrest-wb build` writes `generated-menu.hpp` into the
build output and defines `MAKINGREST_MENU`. The scaffolds include that header and call
`makingrest_menu::draw(origin_x, origin_y, scale)`. The header only supplies the draw
calls and state; the cheat owns the ImGui/D3D11 backend and the normal overlay loop.
`overlay.hpp` exposes `makingrest_overlay_menu_visible()` and
`makingrest_overlay_menu_scale()` so the cheat can hide or scale the menu at runtime.
Changing the menu to accept clicks means briefly clearing `WS_EX_TRANSPARENT` while the
menu is open and restoring it afterwards.
