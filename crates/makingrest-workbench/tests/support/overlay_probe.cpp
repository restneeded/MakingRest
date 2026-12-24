// Drives the overlay host through visibility, scale, and click-through changes and checks
// what reaches the real window. Built in place of the external scaffold's main.cpp, with
// fixtures/menu/valid.json (460x560) as the menu.
#include <windows.h>
#include <cmath>
#include <cstring>

#include "overlay.hpp"
#include <imgui_internal.h>

static ImGuiWindow* menu_window() {
    for (ImGuiWindow* window : ImGui::GetCurrentContext()->Windows) {
        if (window->Active && strstr(window->Name, "##makingrest_menu")) return window;
    }
    return nullptr;
}

static bool has_size(const ImGuiWindow* window, float width, float height) {
    return window && fabsf(window->Size.x - width) < 1.5f && fabsf(window->Size.y - height) < 1.5f;
}

static bool on_screen(const ImGuiWindow* window) {
    const ImVec2 display = ImGui::GetIO().DisplaySize;
    return window->Pos.x >= 0.0f && window->Pos.y >= 0.0f &&
           (window->Size.x > display.x || window->Pos.x + window->Size.x <= display.x + 1.0f) &&
           (window->Size.y > display.y || window->Pos.y + window->Size.y <= display.y + 1.0f);
}

int main() {
    makingrest_overlay::Options options;
    makingrest_overlay_menu_visible() = false;
    int step = 0;
    int frames_in_step = 0;
    bool done = false;

    const int result = makingrest_overlay::run(options, [&](makingrest_overlay::State&) {
        const HWND overlay = FindWindowW(L"MakingRestOverlay", nullptr);
        const LONG_PTR style = GetWindowLongPtrW(overlay, GWL_EXSTYLE);
        const bool click_through = (style & WS_EX_TRANSPARENT) != 0;
        const ImGuiWindow* menu = menu_window();
        POINT pointer{};
        const bool has_pointer = GetCursorPos(&pointer) && ScreenToClient(overlay, &pointer);
        const ImVec2 mouse((float)pointer.x, (float)pointer.y);

        bool passed = false;
        switch (step) {
        case 0: // Hidden: nothing drawn, every click passes through.
            passed = !menu && click_through && (style & WS_EX_NOACTIVATE) && IsWindowVisible(overlay);
            if (passed && has_pointer) {
                // Open the menu under the pointer so that it must start taking clicks.
                options.menu_x = mouse.x - 20.0f;
                options.menu_y = mouse.y - 20.0f;
            }
            break;
        case 1: // Shown: clicks land on the menu exactly while the pointer is over it.
            passed = has_size(menu, 460.0f, 560.0f) &&
                     (!has_pointer || click_through == !menu->Rect().Contains(mouse));
            break;
        case 2:
            passed = has_size(menu, 690.0f, 840.0f) && on_screen(menu);
            break;
        case 3:
            passed = has_size(menu, 230.0f, 280.0f) && on_screen(menu);
            break;
        case 4: // Hidden again.
            passed = !menu && click_through;
            break;
        }
        // Changes take a frame or two to reach the window, so let each step settle first.
        if (++frames_in_step < 5 || !passed) return;
        frames_in_step = 0;
        switch (step++) {
        case 0: makingrest_overlay_menu_visible() = true; break;
        case 1: makingrest_overlay_menu_scale() = 1.5f; break;
        case 2: makingrest_overlay_menu_scale() = 0.5f; break;
        case 3: makingrest_overlay_menu_visible() = false; break;
        case 4:
            done = true;
            makingrest_overlay::request_stop();
            break;
        }
    });
    if (result != 0) return 20 + result;
    return done ? 0 : 1 + step;
}
