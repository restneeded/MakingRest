// Internal cheat scaffold: compiled as a DLL and injected by the loader this model writes.
#include <windows.h>

extern "C" __declspec(dllexport) DWORD WINAPI CheatThread(LPVOID) {
    // Read the bound field and draw an overlay owned by the cheat.
    return 0;
}

BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(module);
        CreateThread(nullptr, 0, CheatThread, nullptr, 0, nullptr);
    }
    return TRUE;
}
