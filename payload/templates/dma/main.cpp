// DMA cheat scaffold. Link DMALibrary (payload/lib/dmalibrary) and open the card through
// LeechCore/VMM; the harness itself reads the MemProcFS mount (`--root dma`).
#include <windows.h>
#include <cstdio>

#ifdef MAKINGREST_MENU
#include "generated-menu.hpp"
#endif

int main() {
    // Example: open the DMA device through the bundled DMALibrary headers and read the
    // bound field address (module+RVA resolved from the target's modules).
#ifdef MAKINGREST_MENU
    makingrest_menu::draw();
#endif
    return 0;
}
