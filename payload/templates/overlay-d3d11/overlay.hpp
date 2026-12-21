#pragma once
// Minimal contract the overlay window follows so MakingRest's guard treats it as
// non-stealing: click-through, topmost, no-activate.
//
// A template compiled with `makingrest-wb build` provides `makingrest_menu::draw()` in
// `generated-menu.hpp`. The values below let the cheat show or hide that generated menu
// and scale it with the game window without rebuilding.
#include <windows.h>

inline DWORD makingrest_overlay_ex_style() {
    return WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
}

inline bool& makingrest_overlay_menu_visible() {
    static bool visible = true;
    return visible;
}

inline float& makingrest_overlay_menu_scale() {
    static float scale = 1.0f;
    return scale;
}
