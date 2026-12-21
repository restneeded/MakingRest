// External cheat scaffold. The harness never injects: this EXE opens the game with a
// process handle (or reads through the CE/driver root via makingrest-wb) itself.
#include <windows.h>
#include <cstdio>
#include <cstdlib>

#ifdef MAKINGREST_MENU
#include "generated-menu.hpp"
#endif

int main(int argc, char** argv) {
    DWORD pid = 0;
    if (argc > 1) {
        pid = (DWORD)strtoul(argv[1], nullptr, 0);
    }
    HANDLE process = pid ? OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, FALSE, pid) : nullptr;
    if (process) {
        // Read the bound field here, for example through the address saved with
        // `makingrest-wb goal bind`, then draw an overlay or print the value.
        CloseHandle(process);
    }
#ifdef MAKINGREST_MENU
    // The generated menu uses the bundled ImGui headers. Supply an ImGui context and
    // backend in the overlay loop, then call:
    makingrest_menu::draw();
#endif
#ifdef MAKINGREST_OVERLAY
    // Include the ImGui + D3D11 overlay base from templates/overlay-d3d11.
#endif
    return 0;
}
