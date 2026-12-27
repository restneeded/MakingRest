#pragma once
// Overlay host for generated menus. `makingrest-wb build` compiles overlay_host.cpp and the
// ImGui Win32/DX11 backends, and defines MAKINGREST_OVERLAY, whenever a spec sets
// `overlay = true` or has a menu. A cheat only supplies a per-frame callback:
//
//     makingrest_overlay::Options options;
//     return makingrest_overlay::run(options, [](makingrest_overlay::State& state) { ... });
//
// The host owns the window, the D3D11 device, the ImGui context, and the frame loop. The
// window is topmost and no-activate, and click-through except while the pointer is over an
// open menu, so MakingRest's guard treats it as non-stealing.
#include <windows.h>

#include "projection.hpp"
#include "figure.hpp"
#include "scene.hpp"
#include "mesh_color.hpp"
#include "visibility.hpp"

namespace makingrest_overlay {

// GetAsyncKeyState for game hotkeys, on the frame loop's thread: 0 while an unrelated program
// is in front, and for a key pressed there until it is released. A menu keybind being changed
// also gets keys while its menu is in use. Every key counts when Options::target_pid is 0.
SHORT key_state(int key);

} // namespace makingrest_overlay

#ifdef MAKINGREST_MENU
// The generated keybinds read keys through key_state. That needs this file to be included
// before generated-menu.hpp, as the scaffolds do.
#pragma push_macro("GetAsyncKeyState")
#undef GetAsyncKeyState
#define GetAsyncKeyState makingrest_overlay::key_state
#include "generated-menu.hpp"
#pragma pop_macro("GetAsyncKeyState")
#endif

// The extended style of the overlay while input passes through to the game.
inline DWORD makingrest_overlay_ex_style() {
    return WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
}

// Set from on_frame to show or hide the generated menu. Options::menu_key toggles it.
inline bool& makingrest_overlay_menu_visible() {
    static bool visible = true;
    return visible;
}

// Set from on_frame to scale the generated menu. The menu window resizes on the next frame.
inline float& makingrest_overlay_menu_scale() {
    static float scale = 1.0f;
    return scale;
}

namespace makingrest_overlay {

struct Options {
    // Cover this process's main window and stop when it exits. 0 covers the primary monitor.
    DWORD target_pid = 0;
    // Virtual keys, read only while the target (or the overlay) is in front. 0 disables one.
    int menu_key = VK_INSERT;
    int exit_key = VK_END;
    // Where the menu first appears, in pixels from the top left of the overlay.
    float menu_x = 40.0f;
    float menu_y = 40.0f;
    // Stop after this many frames. 0 reads MAKINGREST_OVERLAY_MAX_FRAMES, else runs on.
    unsigned max_frames = 0;
};

enum ExitCode : int {
    kStopped = 0,
    kWindowFailed = 10,
    kDeviceFailed = 11,
    kDeviceLost = 12,
};

#ifdef MAKINGREST_MENU
using State = makingrest_menu::State;
inline State& state() { return makingrest_menu::state(); }
#else
struct State {};
inline State& state() {
    static State value;
    return value;
}
#endif

// The requested menu scale, kept to a range ImGui can lay out.
inline float menu_scale() {
    const float scale = makingrest_overlay_menu_scale();
    if (!(scale > 0.0f)) return 1.0f;
    return scale < 0.25f ? 0.25f : (scale > 4.0f ? 4.0f : scale);
}

using FrameFn = void (*)(void* context);

// Runs the frame loop on the calling thread. Prefer run() below.
int run_host(const Options& options, FrameFn frame, void* context);

// Ends the loop after the current frame. Safe from any thread and from on_frame.
void request_stop();

// Draws the generated menu when it is visible, then calls on_frame(State&), every frame
// until the exit key, request_stop(), or the target's exit. ImGui calls are valid inside
// on_frame; ImGui::GetBackgroundDrawList() draws under the menu. Returns an ExitCode.
template <class OnFrame>
int run(const Options& options, OnFrame on_frame) {
    struct Frame {
        const Options& options;
        OnFrame& on_frame;
    } frame{options, on_frame};
#ifdef MAKINGREST_MENU
    // The loop ends when the target exits. Without a target_pid the cheat sets this itself.
    if (options.target_pid) makingrest_menu::attached() = true;
#endif
    const int result = run_host(
        options,
        [](void* context) {
            Frame& current = *static_cast<Frame*>(context);
#ifdef MAKINGREST_MENU
            if (makingrest_overlay_menu_visible()) {
                makingrest_menu::draw(current.options.menu_x, current.options.menu_y, menu_scale());
            }
#endif
            current.on_frame(state());
        },
        &frame);
#ifdef MAKINGREST_MENU
    if (options.target_pid) makingrest_menu::attached() = false;
#endif
    return result;
}

} // namespace makingrest_overlay
