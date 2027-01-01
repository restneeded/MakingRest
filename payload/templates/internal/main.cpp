// Internal cheat scaffold: compiled as a DLL and injected by the loader this model writes.
#include <windows.h>

#ifdef MAKINGREST_OVERLAY
#include "overlay.hpp"
#include "scene_provider.hpp"
#include "finishing_provider.hpp"

static makingrest_scene::Provider g_scene;
static makingrest_finishing::Provider g_finishing;

// Runs once per frame after the generated menu is drawn. `state` holds its widget values.
static void on_frame(makingrest_overlay::State& state) {
    (void)state;
    const ImVec2 display = ImGui::GetIO().DisplaySize;
    const auto pixels = [](float size) { return size > 0.0f ? (unsigned)size : 0u; };
    // The world and head markers and the skeleton of each entity, colored by its visibility.
    makingrest_scene::draw(*ImGui::GetBackgroundDrawList(),
                           g_scene.update(pixels(display.x), pixels(display.y)));
    if (ImGui::IsKeyPressed(ImGuiKey_F6)) g_finishing.toggle();
    g_finishing.update(pixels(display.x), pixels(display.y), g_scene);
    if (g_finishing.active()) {
        makingrest_overlay_menu_visible() = true;
        g_finishing.draw();
    }
}
#endif

extern "C" __declspec(dllexport) DWORD WINAPI CheatThread(LPVOID module) {
    DWORD result = 0;
#ifdef MAKINGREST_OVERLAY
    // The overlay is a separate window over the game's own window, on this thread.
    makingrest_overlay::Options options;
    options.target_pid = GetCurrentProcessId();
    // Insert shows or hides the menu; End closes the overlay and unloads the DLL.
    result = (DWORD)makingrest_overlay::run(options, on_frame);
#endif
    if (module) FreeLibraryAndExitThread((HMODULE)module, result);
    return result;
}

BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(module);
        HANDLE thread = CreateThread(nullptr, 0, CheatThread, module, 0, nullptr);
        if (thread) CloseHandle(thread);
    }
    return TRUE;
}
