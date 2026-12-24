// Runs the overlay host over a window of another process and checks which program has to be in
// front for keys to count. The windows, the processes, and the frame loop are real. The
// foreground window, the keys, and the pointer are set here, so nothing is typed into, or
// takes the focus from, the desktop the test runs on.
//
// Built as overlay_host.cpp, which stops the build from adding the bundled copy: that one is
// included below. The menu is fixtures/menu/keybinds.json. Exits 0, or prints the first check
// that failed and exits 1.
#include <windows.h>
#include <cstdio>
#include <iterator>
#include <string>

#include "overlay.hpp"

static SHORT g_test_keys[256];
static HWND g_front;
static POINT g_pointer; // On the screen.

// Like GetAsyncKeyState, reading a key clears its "pressed since the last call" bit.
static SHORT fake_key_state(int code) {
    const SHORT state = g_test_keys[code];
    g_test_keys[code] = static_cast<SHORT>(state & ~1);
    return state;
}
static HWND fake_foreground_window() { return g_front; }
static BOOL fake_cursor_pos(POINT* point) {
    *point = g_pointer;
    return TRUE;
}

#define GetAsyncKeyState fake_key_state
#define GetForegroundWindow fake_foreground_window
#define GetCursorPos fake_cursor_pos
#include <overlay_host.cpp>
#undef GetAsyncKeyState
#undef GetForegroundWindow
#undef GetCursorPos

static void press(int code) { g_test_keys[code] = static_cast<SHORT>(0x8001); }
static void release(int code) { g_test_keys[code] = 0; }
static void tap(int code) { g_test_keys[code] = 1; } // Began and ended between two frames.

constexpr wchar_t kTargetClass[] = L"MakingRestFocusTarget";

// The other process: a window that never takes the focus, until the probe is gone.
static int run_target(DWORD probe_pid) {
    const HANDLE probe = OpenProcess(SYNCHRONIZE, FALSE, probe_pid);
    if (!probe) return 1;
    WNDCLASSW window_class{};
    window_class.lpfnWndProc = DefWindowProcW;
    window_class.hInstance = GetModuleHandleW(nullptr);
    window_class.lpszClassName = kTargetClass;
    RegisterClassW(&window_class);
    const HWND window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, kTargetClass, L"target",
                                        WS_POPUP, 40, 40, 520, 600, nullptr, nullptr,
                                        window_class.hInstance, nullptr);
    if (!window) return 1;
    ShowWindow(window, SW_SHOWNOACTIVATE);
    while (MsgWaitForMultipleObjects(1, &probe, FALSE, INFINITE, QS_ALLINPUT) == WAIT_OBJECT_0 + 1) {
        MSG message;
        while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) DispatchMessageW(&message);
    }
    return 0;
}

static HWND find_target(DWORD pid) {
    for (int tries = 0; tries < 500; ++tries, Sleep(10)) {
        HWND window = nullptr;
        while ((window = FindWindowExW(nullptr, window, kTargetClass, nullptr)) != nullptr) {
            DWORD owner = 0;
            GetWindowThreadProcessId(window, &owner);
            if (owner == pid && IsWindowVisible(window)) return window;
        }
    }
    return nullptr;
}

struct Probe {
    HWND target;
    HWND unrelated;
    HWND overlay = nullptr;
    bool aim = false; // F1, hold
    bool esp = false; // F2, toggle
};

static void point_at(const Probe& probe, int x, int y) {
    g_pointer = {x, y};
    ClientToScreen(probe.overlay, &g_pointer);
}

// A step runs once and its check runs a few frames later.
struct Step {
    const char* name;
    void (*act)(Probe&);
    bool (*check)(const Probe&);
};

static const Step kSteps[] = {
    {"the menu knows that a game is attached", [](Probe&) {},
     [](const Probe&) { return makingrest_menu::attached(); }},
    {"the target in front: hold", [](Probe& p) { g_front = p.target; press(VK_F1); },
     [](const Probe& p) { return p.aim && !p.esp; }},
    {"the target in front: toggle", [](Probe&) { release(VK_F1); tap(VK_F2); },
     [](const Probe& p) { return !p.aim && p.esp; }},
    {"a hold ends when another program comes to the front", [](Probe&) { press(VK_F1); },
     [](const Probe& p) { return p.aim; }},
    {"unrelated in front: hold is off", [](Probe& p) { g_front = p.unrelated; },
     [](const Probe& p) { return !p.aim && makingrest_overlay::key_state(VK_F1) == 0; }},
    {"unrelated in front: a toggle does not switch", [](Probe&) { release(VK_F1); press(VK_F2); },
     [](const Probe& p) { return p.esp; }},
    {"a key still held from the unrelated program does not count",
     [](Probe& p) { press(VK_F1); g_front = p.target; },
     [](const Probe& p) { return !p.aim && p.esp; }},
    {"it counts again once released", [](Probe&) { release(VK_F1); release(VK_F2); },
     [](const Probe& p) { return !p.aim && p.esp; }},
    {"and pressed", [](Probe&) { press(VK_F1); press(VK_F2); },
     [](const Probe& p) { return p.aim && !p.esp; }},
    {"no window in front", [](Probe&) { release(VK_F1); release(VK_F2); g_front = nullptr; press(VK_F1); },
     [](const Probe& p) { return !p.aim; }},

    {"Insert and End do nothing in an unrelated program",
     [](Probe& p) { release(VK_F1); g_front = p.unrelated; tap(VK_INSERT); tap(VK_END); },
     [](const Probe&) { return makingrest_overlay_menu_visible(); }},
    {"nor once the target is in front again", [](Probe& p) { g_front = p.target; },
     [](const Probe&) { return makingrest_overlay_menu_visible(); }},
    {"Insert hides the menu", [](Probe&) { tap(VK_INSERT); },
     [](const Probe&) { return !makingrest_overlay_menu_visible(); }},
    {"binds work with the menu hidden", [](Probe&) { press(VK_F1); },
     [](const Probe& p) { return p.aim; }},
    {"Insert shows the menu", [](Probe&) { release(VK_F1); tap(VK_INSERT); },
     [](const Probe&) { return makingrest_overlay_menu_visible(); }},

    {"the pointer over the menu is not enough",
     [](Probe& p) { g_front = p.unrelated; point_at(p, 180, 75); press(VK_F1); },
     [](const Probe& p) {
         return !p.aim && !(GetWindowLongPtrW(p.overlay, GWL_EXSTYLE) & WS_EX_TRANSPARENT);
     }},
    {"a click on the menu",
     [](Probe& p) { release(VK_F1); SendMessageW(p.overlay, WM_LBUTTONDOWN, MK_LBUTTON, 0); },
     [](const Probe&) { return true; }},
    {"starts changing a keybind", [](Probe& p) { SendMessageW(p.overlay, WM_LBUTTONUP, 0, 0); },
     [](const Probe&) { return makingrest_menu::is_capturing(makingrest_overlay::state().esp_key); }},
    {"which takes the next key", [](Probe&) { press('K'); },
     [](const Probe& p) { return makingrest_overlay::state().esp_key.key() == 'K' && !p.esp; }},
    {"the menu in use: hold", [](Probe&) { release('K'); press(VK_F1); },
     [](const Probe& p) { return p.aim; }},
    {"another window comes to the front", [](Probe&) { g_front = GetDesktopWindow(); },
     [](const Probe& p) { return !p.aim; }},
    {"click again", [](Probe& p) {
         release(VK_F1);
         point_at(p, 300, 445); // Menu background.
         SendMessageW(p.overlay, WM_LBUTTONDOWN, MK_LBUTTON, 0);
         SendMessageW(p.overlay, WM_LBUTTONUP, 0, 0);
     },
     [](const Probe&) { return true; }},
    {"the menu in use again", [](Probe&) { press(VK_F1); }, [](const Probe& p) { return p.aim; }},
    {"the pointer leaves the menu", [](Probe& p) { point_at(p, 515, 595); },
     [](const Probe& p) { return !p.aim; }},
};

static int run_probe(const char* exe) {
    std::string command = "\"" + std::string(exe) + "\" target " + std::to_string(GetCurrentProcessId());
    STARTUPINFOA startup{sizeof(startup)};
    PROCESS_INFORMATION child{};
    if (!CreateProcessA(nullptr, command.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &startup,
                        &child)) {
        printf("could not start the target: %lu\n", GetLastError());
        return 1;
    }
    Probe probe{find_target(child.dwProcessId), GetShellWindow()};
    if (!probe.unrelated) probe.unrelated = GetDesktopWindow();
    if (!probe.target) {
        printf("the target window did not appear\n");
        return 1;
    }
    g_front = probe.target;

    makingrest_overlay::Options options;
    options.target_pid = child.dwProcessId;
    options.menu_x = 0.0f;
    options.menu_y = 0.0f;
    size_t step = 0;
    int frames_in_step = 0;
    const char* failed = nullptr;
    const int result = makingrest_overlay::run(options, [&](makingrest_overlay::State& state) {
        if (!probe.overlay) {
            probe.overlay = FindWindowExW(nullptr, nullptr, L"MakingRestOverlay", nullptr);
            point_at(probe, 515, 595); // Off the menu.
        }
        probe.aim = state.aim_key.is_active();
        probe.esp = state.esp_key.is_active();
        if (step == std::size(kSteps)) return; // End was pressed; the host stops by itself.
        if (frames_in_step++ == 0) {
            kSteps[step].act(probe);
            return;
        }
        if (frames_in_step < 5) return;
        if (!kSteps[step].check(probe)) {
            failed = kSteps[step].name;
            makingrest_overlay::request_stop();
            return;
        }
        frames_in_step = 0;
        if (++step == std::size(kSteps)) {
            g_front = probe.target;
            tap(VK_END);
        }
    });
    TerminateProcess(child.hProcess, 0);
    if (failed) printf("failed: %s\n", failed);
    if (result != 0) printf("the overlay stopped with code %d\n", result);
    if (step != std::size(kSteps)) printf("stopped at step %zu\n", step);
    // Without a host every key counts again.
    press(VK_F1);
    const bool open = makingrest_overlay::key_state(VK_F1) != 0;
    if (!open) printf("keys stayed off after the overlay stopped\n");
    const bool detached = !makingrest_menu::attached();
    if (!detached) printf("the game stayed attached after the overlay stopped\n");
    return !failed && result == 0 && step == std::size(kSteps) && open && detached ? 0 : 1;
}

int main(int argc, char** argv) {
    if (argc > 2) return run_target(strtoul(argv[2], nullptr, 10));
    return run_probe(argv[0]);
}
