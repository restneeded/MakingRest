// DMA cheat scaffold. Link DMALibrary (payload/lib/dmalibrary) and open the card through
// LeechCore/VMM; the harness itself reads the MemProcFS mount (`--root dma`).
#include <windows.h>
#include <cstdio>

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
