# D3D11 + ImGui overlay host

`makingrest-wb build` compiles `overlay_host.cpp`, the bundled ImGui sources, and ImGui's
Win32 and DX11 backends (`payload/lib/imgui`) into the cheat whenever the spec sets
`overlay = true` or has a menu. It also defines `MAKINGREST_OVERLAY` and puts this folder on
the include path. The host owns the window, the D3D11 device, the ImGui context, and the frame
loop, so a cheat only supplies a per-frame callback:

```cpp
#include "overlay.hpp"

static void on_frame(makingrest_overlay::State& state) {
    // Read game values, use the menu's widget values in `state`, and draw with ImGui.
}

makingrest_overlay::Options options;
options.target_pid = pid; // 0 covers the primary monitor
int result = makingrest_overlay::run(options, on_frame);
```

`run` blocks until the exit key, `makingrest_overlay::request_stop()`, or the target's exit,
then releases everything and returns 0. A nonzero `ExitCode` means the window or the device
failed. All three scaffolds use it.

## Window

- The overlay covers the client area of the target's largest window, follows it, and hides
  while it is minimized.
- It is topmost and never takes focus (`WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST`), so
  the guard's input checks let clicks and keys reach the game.
- `WS_EX_TRANSPARENT` is set, making it click-through, except while the pointer is over an open
  menu. Because it never takes focus, text fields in a menu do not receive typing.

Fullscreen-exclusive games can hide external overlays; use borderless
windowed or the capture-card fallback.

## Menu

When a run pins a menu template, `makingrest-wb build` writes `generated-menu.hpp` into the
build output and defines `MAKINGREST_MENU`. The host draws that menu before each `on_frame`,
and `State` is the template's widget values. Without a menu, `State` is empty and only
`on_frame` draws.

- A widget with a `bind` name is a member of that name: `state.aim_enabled`. Others are named
  after their id, as in `state.w_fire`.
- A keybind has `is_active()`, which follows its mode: `hold`, `toggle`, or `always`. Call it
  every frame. Clicking the field in the menu and pressing a key changes it; Escape keeps the
  old key.
- An `int_slider` is an `int`, and so are a combo's choice and the open page of `tabs`, both
  counted from 0.
- A `multi_select` is asked with `state.loot.has("Ammo")`, `any()`, or `count()`.
- A `color_picker` is a `Color` with `r`, `g`, `b`, and `a` from 0 to 1. It can be passed where an
  `ImDrawList` takes a colour.
- A `status` is a `std::string` that `on_frame` can change: `state.players = "3 in range";`. While
  it is empty the menu shows whether a game is attached.
- The menu follows the template's pages and its `visible_when` and `enabled_when` conditions. A
  hidden or disabled widget keeps its value in `State`, so check what it depends on as well.
- `makingrest_menu::attached()` is true while `run` has a `target_pid`. Without one, as over DMA,
  set it: `makingrest_menu::attached() = true;`.
- A button has `consume_<name>()`, true once for each click: `if (state.consume_refresh())`.
- Buttons with a `close`, `reset`, `save`, or `load` action need no code. The same is available as
  `makingrest_menu::close()`, `reset()`, `save(path)`, and `load(path)`. The path defaults to
  `<template id>-settings.ini` beside the EXE or DLL. Call `makingrest_menu::load()` before `run`
  to start with the saved settings.
- Insert shows or hides the menu and End stops the overlay. Change them with
  `Options::menu_key` and `Options::exit_key`; they work only while the target is in front.
- Menu keybinds also work only while the target is in front, or while the menu is being used.
  Include `overlay.hpp`, not `generated-menu.hpp`, and read other hotkeys with
  `makingrest_overlay::key_state(VK_F1)` to get the same. With no `target_pid` they always work.
- `makingrest_overlay_menu_visible()` and `makingrest_overlay_menu_scale()` can be set from
  `on_frame`. The menu window resizes with the scale and is moved back inside the overlay when
  it no longer fits where it was.

Set `Options::max_frames`, or `MAKINGREST_OVERLAY_MAX_FRAMES` in the environment, to stop after
a number of frames. A smoke test can use that to run a cheat without a game.
