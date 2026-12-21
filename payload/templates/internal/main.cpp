// Internal cheat scaffold: compiled as a DLL and injected by the loader this model writes.
#include <windows.h>

#ifdef MAKINGREST_MENU
#include "generated-menu.hpp"
#endif

extern "C" __declspec(dllexport) DWORD WINAPI CheatThread(LPVOID) {
    // Read the bound field and draw an overlay owned by the cheat.
#ifdef MAKINGREST_MENU
    makingrest_menu::draw();
#endif
    return 0;
}

BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(module);
        CreateThread(nullptr, 0, CheatThread, nullptr, 0, nullptr);
    }
    return TRUE;
}
