#pragma once
// Minimal contract the overlay window follows so MakingRest's guard treats it as
// non-stealing: click-through, topmost, no-activate.
#include <windows.h>

inline DWORD makingrest_overlay_ex_style() {
    return WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
}
