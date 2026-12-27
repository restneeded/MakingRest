// Internal cheat scaffold: compiled as a DLL and injected by the loader this model writes.
#include <windows.h>

#ifdef MAKINGREST_OVERLAY
#include "overlay.hpp"

// Runs once per frame after the generated menu is drawn. `state` holds its widget values.
static void on_frame(makingrest_overlay::State& state) {
    (void)state;
    // Read the bound field here. Draw projected figures, links, and off-screen indicators with
    // figure.hpp, and pick visible/occluded callback colors with mesh_color.hpp. Use
    // visibility.hpp for explicit per-bone visibility, occlusion-first target selection,
    // target release, and visible/occluded callbacks.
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
