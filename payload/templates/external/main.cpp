// External cheat scaffold. The harness never injects: this EXE opens the game with a
// process handle (or reads through the CE/driver root via makingrest-wb) itself.
//
// Usage: cheat.exe [pid]. Without a pid the overlay covers the primary monitor.
#include <windows.h>
#include <cstdio>
#include <cstdlib>

#ifdef MAKINGREST_OVERLAY
#include "entity_snapshot.hpp"
#include "overlay.hpp"

static HANDLE g_process = nullptr;

// Runs once per frame after the generated menu is drawn. `state` holds its widget values.
static void on_frame(makingrest_overlay::State& state) {
    (void)state;
    if (!g_process) return;
    // Read the bound field here, for example through the address saved with
    // `makingrest-wb goal bind`. For many fields per frame, entity_snapshot.hpp reads and
    // checks them together into one immutable snapshot. Draw projected figures, links, and
    // off-screen indicators with figure.hpp, and pick visible/occluded callback colors with
    // mesh_color.hpp. Use visibility.hpp for explicit per-bone visibility, occlusion-first
    // target selection, target release, and visible/occluded callbacks.
}
#endif

int main(int argc, char** argv) {
    DWORD pid = argc > 1 ? (DWORD)strtoul(argv[1], nullptr, 0) : 0;
    HANDLE process = pid ? OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, FALSE, pid) : nullptr;
    if (pid && !process) {
        fprintf(stderr, "could not open process %lu (error %lu)\n", pid, GetLastError());
        return 1;
    }
    int result = 0;
#ifdef MAKINGREST_OVERLAY
    g_process = process;
    makingrest_overlay::Options options;
    options.target_pid = pid;
    // Insert shows or hides the menu; End closes the overlay.
    result = makingrest_overlay::run(options, on_frame);
    if (result != 0) fprintf(stderr, "the overlay stopped with code %d\n", result);
#else
    // Read the bound field here and print the value.
#endif
    if (process) CloseHandle(process);
    return result;
}
