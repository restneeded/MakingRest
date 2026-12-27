// DMA cheat scaffold. Link DMALibrary (payload/lib/dmalibrary) and open the card through
// LeechCore/VMM; the harness itself reads the MemProcFS mount (`--root dma`).
#include <windows.h>
#include <cstdio>

#ifdef MAKINGREST_OVERLAY
#include "overlay.hpp"

// Runs once per frame after the generated menu is drawn. `state` holds its widget values.
static void on_frame(makingrest_overlay::State& state) {
    (void)state;
    // Read the bound field address (module+RVA resolved from the target's modules) through
    // the DMA device. Draw projected figures, links, and off-screen indicators with figure.hpp,
    // and pick visible/occluded callback colors with mesh_color.hpp. Use visibility.hpp for
    // explicit per-bone visibility, occlusion-first target selection, target release, and
    // visible/occluded callbacks.
}
#endif

int main() {
    // Example: open the DMA device through the bundled DMALibrary headers here.
#ifdef MAKINGREST_OVERLAY
    // The game runs on the other machine, so the overlay covers this one's primary monitor.
    // Insert shows or hides the menu; End closes the overlay.
    const int result = makingrest_overlay::run(makingrest_overlay::Options{}, on_frame);
    if (result != 0) fprintf(stderr, "the overlay stopped with code %d\n", result);
    return result;
#else
    return 0;
#endif
}
