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

## Streamed ESP and trusted providers

An External build with `overlay = true` and an empty `sources` list needs no custom C++: the
staged scaffold streams the validated scene and draws entity boxes, head markers, and skeletons.
`--overlay-provider` selects the renderer automatically for the run's builds:

- **NVIDIA** renders into the existing `NVIDIA GeForce Overlay` window.
- **SteelSeries** renders into its existing `GameOverlay` window.
- **Discord** publishes BGRA frames to `DiscordOverlay_Framebuffer_Memory_<pid>` for Discord's
  in-game module. Discord's game overlay must already be enabled for the target.

A selected provider never falls back to MakingRest's standalone window. The NVIDIA and
SteelSeries windows must exist, and Discord must expose its target mapping, before live drawing
can appear. Provider self-test compilation checks the build only; live game-plus-overlay capture
is still required for tracking acceptance.

## Window

- The overlay covers the client area of the target's largest window, follows it, and hides
  while it is minimized.
- It is topmost and never takes focus (`WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST`), so
  the guard's input checks let clicks and keys reach the game.
- `WS_EX_TRANSPARENT` is set, making it click-through, except while the pointer is over an open
  menu. Because it never takes focus, text fields in a menu do not receive typing.

Fullscreen-exclusive games can hide external overlays; use borderless
windowed.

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

## Self-test

The self-test shows that the overlay renders on this PC. It uses no game, memory, or menu:

```text
makingrest-wb build --self-test
makingrest-wb launch --self-test
```

`self_test.cpp` draws a fixed scene over the primary monitor for 10 seconds, then exits with 0. Add
`--args --seconds 30` to `launch` to change that, from 1 to 600 seconds. End stops it early. Take
the screenshot while it is running, and at the display's real resolution.

Positions are in pixels from the display's center, with x to the right and y down. They are the
same on every display except for the arrow, which stays near the right edge:

| What | Color | Where |
| --- | --- | --- |
| Near figure's box | cyan | (-275, -150) to (-125, 150) |
| Its primary meter, 75% full | green | x -282 to -278, filled from y 150 up to -75 |
| Its secondary meter, 40% full | blue | x -288 to -284, filled from y 150 up to 30 |
| Its text | cyan | `SELF-TEST NEAR` above the box and `75 / 40` below it |
| Its skeleton | cyan | head (-200, -120), neck (-200, -80), hips (-200, 20), hands (-250, -20) and (-150, -20), feet (-240, 140) and (-160, 140) |
| Far figure's box | green | (150, -100) to (250, 100) |
| Its primary meter, 25% full | green | x 143 to 147, filled from y 100 up to 50 |
| Its text | green | `SELF-TEST FAR` above the box and `25` below it |
| Arrow to a third figure off screen | red | level with the center, with its tip 13 pixels from the right edge |
| Visible mesh | orange (255, 128, 0) | diamond from (-180, 200) to (-140, 290), under `SELF-TEST VISIBLE` |
| Occluded mesh | purple (128, 0, 255) | diamond from (-20, 200) to (20, 290), under `SELF-TEST OCCLUDED` |
| Unknown mesh | not drawn | empty box under `SELF-TEST UNKNOWN` |
| The three meshes' boxes and text | yellow | (-185, 195) to (-135, 295), (-25, 195) to (25, 295), and (135, 195) to (185, 295) |

The three meshes are copies of one mesh with one `MeshAppearance`, so only their visibility differs.
`visibility.hpp` picks each one's color. It runs no callback for the unknown one, because neither
color would be right, so that box must stay empty.

At 1920x1080 the center is (960, 540), so the near box runs from (685, 390) to (835, 690). The whole
scene fits on any display of 800x600 or more. It is defined in `self_test_scene.hpp`, which only the
self-test uses.

## Drawing helpers

`overlay.hpp` includes five header-only helpers from this folder:

- `projection.hpp` (`makingrest_projection`)
  - `project_point(world, row_major_matrix, width, height, out)` projects a world position to
    pixels, with the origin at the top left and y pointing down.
  - `indicator_direction(world, row_major_matrix, width, height, out)` gives the unit direction
    from the display's center towards a point that is off screen.
- `figure.hpp` (`makingrest_figure`) draws on ImGui's background draw list, so call it from
  `on_frame`:
  - `draw_figure(figure, style)` draws a box around and/or a line between two world points. It
    can add meters and a label or scalar text.
  - `draw_links(points, point_count, links, link_count, matrix, width, height, style)` draws a
    line for each `PointLink` whose two points are both on screen.
  - `draw_indicator(direction, width, height, style)` draws an arrow near the display's edge,
    pointing along a direction from `indicator_direction`.
  - `make_style(role, outline)` and `apply_style(base, role)` give a `FigureStyle` with a role's
    color: `Neutral` yellow, `Friendly` green, `Visible` cyan, or `Active` red.
- `scene.hpp` (`makingrest_figure`)
  - `draw_scene(scene)` draws a whole frame's figures in one call: each one's box, meters, text
    and skeleton in its role's color, and an arrow for each figure whose middle is off screen.
- `mesh_color.hpp` (`makingrest_mesh_color`)
  - `appearance_for(appearance, is_visible, opacity)` picks a `MeshAppearance`'s visible or
    occluded color and scales its alpha by `opacity`.
  - `apply_appearance(context, set_color, appearance, is_visible, opacity)` passes that color to
    your callback.
- `visibility.hpp` (`makingrest::visibility`); see [below](#visibility-and-targets)
  - `select_target(candidates, count, params, lock)` picks a visible bone to target and keeps or
    releases the one held before.
  - `apply_appearance(candidate, freshness, on_visible, on_occluded)` runs the callback for a
    candidate's visibility.

A `Scene` takes a pointer and a count, so any contiguous array of `SceneFigure` works:

```cpp
std::vector<makingrest_figure::SceneFigure> figures; // One per entity, refilled every frame
makingrest_figure::SceneFigure figure{feet, head, makingrest_figure::Visible};
figure.primary_meter = &health;   // 0 to 1
figure.label = name;
figure.points = bones;            // 3 floats per point
figure.point_count = bone_count;
figure.links = kBoneLinks;        // makingrest_figure::PointLink
figure.link_count = kBoneLinkCount;
figures.push_back(figure);

const ImVec2 display = ImGui::GetIO().DisplaySize;
makingrest_figure::Scene scene{matrix, display.x, display.y, figures.data(), figures.size()};
scene.style.thickness = 2.0f;
makingrest_figure::draw_scene(scene);
```

The scene stores pointers only, so what they point to must stay alive until `draw_scene` returns.
Boxes, meters, text, links, and arrows are on by default and connectors are off; `Scene` has a
switch for each.

Matrices are 16 floats stored row by row, multiplying a column vector:
`clip = M * (x, y, z, 1)`. Translation is in elements 3, 7, and 11. A matrix stored for row
vectors (`v * M`) must be transposed first.

Every input is checked first, and a failed check leaves no partial output:

- `project_point` and `indicator_direction` return false and leave `out` untouched when given
  null or non-finite input, an empty display, or a point at or behind the camera. Each also
  fails for its own case: an off-screen point for `project_point`, an on-screen point for
  `indicator_direction`.
- The figure functions don't call ImGui at all when the style or the geometry is invalid.
  `draw_links` skips only the links it can't draw. An invalid meter, label, or scalar text is
  skipped on its own.
- `draw_scene` skips an invalid figure, or an invalid part of one, and still draws the others. A
  figure's skeleton is drawn even if its box can't be. A figure behind the camera gets no arrow.
- `mesh_color.hpp`'s `apply_appearance` returns false without calling the callback when it is null
  or either color or the opacity is non-finite.

`mesh_color.hpp` and `visibility.hpp` don't use ImGui or `overlay.hpp`, so a cheat can include
either alone, for example to color meshes from a hook in the game's own renderer.

## Visibility and targets

`visibility.hpp` never works out visibility itself. Each `TargetCandidate` is one bone of one entity
and carries a `VisibilitySample` that your code fills in from what the game reports:

- `state` is `Visible`, `Occluded`, or `Unknown`. It starts as `Unknown`; leave it so when the read
  failed. Don't derive it from health, team, distance, or whether the bone is on screen.
- `generation` is the frame or pass in which the state was read.
- `timestamp_us` is when it was read.

`Freshness` says which samples count this frame. A sample is fresh only if its `generation` equals
`current_generation`. If `max_age_us` isn't 0, its timestamp must also be no more than that much
older than `now_us`, and not later than it, so take both from the same clock. Anything else is
stale. Both generations start at 0 and would match, so set them every frame.

| Sample | Can be targeted | Callback from `apply_appearance` |
| --- | --- | --- |
| Fresh `Visible` | yes, within the FOV and distance limits | `on_visible` |
| Fresh `Occluded` | no | `on_occluded` |
| Fresh `Unknown` | no | none |
| Stale, whatever its state | no | none |

`select_target` drops everything that isn't fresh and `Visible` before it looks at FOV or distance.
From the rest it picks the bone closest to `center_x`, `center_y` on screen, then the nearest in the
world. An `fov_radius_px` of 0 rejects everything, and a `max_distance` of 0 means no limit. If one
bone is listed twice and either sample isn't fresh and `Visible`, that bone can't be picked.

Keep one `TargetLock` between frames. The held bone stays the target, even when another is closer,
for as long as it is listed, fresh, `Visible`, and within the limits. Otherwise the lock is released
in that same call: `released` is true and `release_reason` says why, with `Stale` for a bone that is
no longer listed. The call may pick another bone at once, so use `target`, which is null when there
is none. The lock changes only inside `select_target`, so call it every frame, even with no
candidates, or call `lock.release()`.

```cpp
namespace vis = makingrest::visibility;
static vis::TargetLock lock;

vis::SelectionParams params;
params.center_x = display.x * 0.5f;
params.center_y = display.y * 0.5f;
params.fov_radius_px = 120.0f;
params.freshness = {frame, now_us, 50000}; // This frame's samples, at most 50 ms old
const auto picked = vis::select_target(bones.data(), bones.size(), params, lock);
if (picked.target) {
    // Points into `bones`, so use it before they change.
}
```
