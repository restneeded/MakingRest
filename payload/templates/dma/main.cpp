// DMA cheat scaffold. Link DMALibrary (payload/lib/dmalibrary) and open the card through
// LeechCore/VMM; the harness itself reads the MemProcFS mount (`--root dma`).
#include <windows.h>
#include <cstdio>

#ifdef MAKINGREST_OVERLAY
#include "overlay.hpp"
#include "scene_provider.hpp"

static makingrest_scene::Provider g_scene;

// Runs once per frame after the generated menu is drawn. `state` holds its widget values.
static void on_frame(makingrest_overlay::State& state) {
    (void)state;
    const ImVec2 display = ImGui::GetIO().DisplaySize;
    const auto pixels = [](float size) { return size > 0.0f ? (unsigned)size : 0u; };
    ImDrawList* draw = ImGui::GetBackgroundDrawList();
    // A rectangle at each world position and a circle at each head position.
    for (const auto& point : g_scene.update(pixels(display.x), pixels(display.y))) {
        if (point.world) {
            const auto [x, y] = *point.world;
            draw->AddRect(ImVec2(x - 5.0f, y - 5.0f), ImVec2(x + 5.0f, y + 5.0f),
                          IM_COL32(80, 220, 120, 255));
        }
        if (point.head) {
            draw->AddCircle(ImVec2(point.head->x, point.head->y), 5.0f,
                            IM_COL32(240, 200, 80, 255));
        }
    }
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
