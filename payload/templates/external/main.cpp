// External cheat scaffold. The harness never injects, and this EXE reads no game memory: it
// draws the screen points that makingrest-wb prints for the session's process.
//
// Usage: cheat.exe [pid]. Without a pid the overlay covers the primary monitor.
#include <windows.h>
#include <cstdio>
#include <cstdlib>

#ifdef MAKINGREST_OVERLAY
#include "imgui.h"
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

int main(int argc, char** argv) {
    DWORD pid = argc > 1 ? (DWORD)strtoul(argv[1], nullptr, 0) : 0;
    if (pid) {
        HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if (!process) {
            fprintf(stderr, "could not open process %lu (error %lu)\n", pid, GetLastError());
            return 1;
        }
        CloseHandle(process);
    }
    int result = 0;
#ifdef MAKINGREST_OVERLAY
    makingrest_overlay::Options options;
    options.target_pid = pid;
    // Insert shows or hides the menu; End closes the overlay.
    result = makingrest_overlay::run(options, on_frame);
    if (result != 0) fprintf(stderr, "the overlay stopped with code %d\n", result);
#else
    fprintf(stderr, "set `overlay = true` in cheat.toml to draw the scene\n");
#endif
    return result;
}
