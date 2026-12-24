// Drives a generated menu without a window: keys come from a table and clicks go straight to
// ImGui. Built in place of the external scaffold's main.cpp, with fixtures/menu/keybinds.json
// as the menu. Exits 0, or prints the first check that failed and exits 1.
#include <windows.h>
#include <cstdio>

static SHORT g_keys[256];

// Like GetAsyncKeyState, reading a key clears its "pressed since the last call" bit.
static SHORT fake_key_state(int code) {
    const SHORT state = g_keys[code];
    g_keys[code] = static_cast<SHORT>(state & ~1);
    return state;
}

// The header is included before overlay.hpp on purpose: either order has to compile.
#define GetAsyncKeyState fake_key_state
#include "generated-menu.hpp"
#undef GetAsyncKeyState

#define CHECK(condition)                                               \
    do {                                                               \
        if (!(condition)) {                                            \
            printf("line %d failed: %s\n", __LINE__, #condition);      \
            return 1;                                                  \
        }                                                              \
    } while (0)

static void press(int code) { g_keys[code] = static_cast<SHORT>(0x8001); }
static void release(int code) { g_keys[code] = 0; }

static void frame() {
    ImGui::GetIO().DeltaTime = 1.0f / 60.0f;
    ImGui::NewFrame();
    if (makingrest_menu::visible()) makingrest_menu::draw();
    ImGui::Render();
}

static void click(float x, float y) {
    ImGuiIO& io = ImGui::GetIO();
    io.AddMousePosEvent(x, y);
    frame();
    frame();
    io.AddMouseButtonEvent(0, true);
    frame();
    io.AddMouseButtonEvent(0, false);
    frame();
}

static bool write_file(const std::filesystem::path& path, const char* text) {
    std::ofstream file(path, std::ios::binary);
    file << text;
    return file.good();
}

static int check_modes(makingrest_menu::State& state) {
    CHECK(!state.aim_key.is_active());
    press(VK_F1);
    CHECK(state.aim_key.is_active() && state.aim_key.is_active());
    release(VK_F1);
    CHECK(!state.aim_key.is_active());

    CHECK(state.esp_key.key() == VK_F2); // not the F9 of the older `default`
    g_keys[VK_F2] = 1;                   // pressed before the first call
    CHECK(!state.esp_key.is_active());
    press(VK_F2);
    CHECK(state.esp_key.is_active() && state.esp_key.is_active());
    CHECK(state.esp_key.is_active());
    release(VK_F2);
    CHECK(state.esp_key.is_active());
    g_keys[VK_F2] = 1; // a tap between two frames
    CHECK(!state.esp_key.is_active() && !state.esp_key.is_active());

    CHECK(state.radar.is_active());
    return 0;
}

static int check_capture(makingrest_menu::State& state) {
    click(180, 75);
    press('K');
    CHECK(!state.esp_key.is_active());
    frame();
    CHECK(state.esp_key.key() == 'K');
    CHECK(!state.esp_key.is_active()); // the press that chose the key does not switch it on
    release('K');
    CHECK(!state.esp_key.is_active());
    press('K');
    CHECK(state.esp_key.is_active());
    release('K');

    click(180, 75);
    press(VK_ESCAPE);
    frame();
    release(VK_ESCAPE);
    press('J');
    frame();
    release('J');
    CHECK(state.esp_key.key() == 'K');

    click(180, 75);
    click(180, 75); // a second click cancels as well
    press('J');
    frame();
    release('J');
    CHECK(state.esp_key.key() == 'K');

    // Hiding the menu ends it, so the key that shows the menu again is not taken.
    click(180, 75);
    makingrest_menu::close();
    frame();
    frame();
    makingrest_menu::visible() = true;
    press(VK_INSERT);
    frame();
    release(VK_INSERT);
    CHECK(state.esp_key.key() == 'K');

    click(180, 115); // an `always` bind has no key to choose
    press('J');
    frame();
    release('J');
    CHECK(state.radar.key() == VK_F3);
    return 0;
}

static int check_buttons(makingrest_menu::State& state) {
    CHECK(!state.consume_fire());
    click(40, 275);
    CHECK(state.consume_fire());
    CHECK(!state.consume_fire());

    std::error_code error;
    const std::filesystem::path path = makingrest_menu::settings_path();
    CHECK(path.filename() == L"fixture-keybinds-settings.ini");
    CHECK(!std::filesystem::exists(path));
    click(40, 355); // nothing saved yet
    CHECK(state.consume_load() && state.smoothing == 4.5f);

    state.aim_enabled = false;
    state.smoothing = 7.123456f;
    state.esp_style = 1;
    state.aim_key.set_key(VK_XBUTTON1);
    click(40, 315);
    CHECK(state.consume_save() && !state.consume_save());
    CHECK(std::filesystem::exists(path));

    click(40, 275); // still waiting to be consumed after a reset
    click(40, 395);
    CHECK(state.consume_reset() && state.consume_fire());
    CHECK(state.aim_enabled && state.smoothing == 4.5f && state.esp_style == 0);
    CHECK(state.aim_key.key() == VK_F1 && state.esp_key.key() == VK_F2);

    click(40, 355);
    CHECK(state.consume_load());
    CHECK(!state.aim_enabled && state.smoothing == 7.123456f && state.esp_style == 1);
    CHECK(state.aim_key.key() == VK_XBUTTON1 && state.esp_key.key() == 'K');
    std::filesystem::remove(path, error);

    click(40, 435);
    CHECK(!makingrest_overlay_menu_visible());
    CHECK(state.w_close_2d_menu_pressed && state.consume_w_close_2d_menu());
    return 0;
}

static int check_files(makingrest_menu::State& state) {
    using namespace makingrest_menu;
    const std::filesystem::path path = settings_path().parent_path() / L"r\u00e9glages.ini";
    reset();
    state.smoothing = 2.5f;
    CHECK(save(path) && save(path)); // the second replaces the first
    CHECK(!std::filesystem::exists(path.native() + L".tmp"));
    reset();
    CHECK(load(path) && state.smoothing == 2.5f);

    // Damaged and unknown lines leave the settings alone; numbers are kept in range.
    reset();
    CHECK(write_file(path, "makingrest-menu-settings 1\r\naim-on=maybe\r\nsmoothing=99\r\n"
                           "esp-style=Gone\r\naim-key=F99\r\nother=1\r\nno value\r\nesp-key=G"));
    CHECK(load(path) && state.aim_enabled && state.smoothing == 10.0f && state.esp_style == 0);
    CHECK(state.aim_key.key() == VK_F1 && state.esp_key.key() == 'G');
    CHECK(write_file(path, "makingrest-menu-settings 1\nsmoothing=nan\nsmoothing=3x\nsmoothing=\n"));
    CHECK(load(path) && state.smoothing == 10.0f);

    CHECK(write_file(path, "something else\nsmoothing=5\n"));
    CHECK(!load(path) && state.smoothing == 10.0f);
    std::error_code error;
    std::filesystem::remove(path, error);
    CHECK(!load(path));
    CHECK(!save(path / L"no-such-folder" / L"file.ini"));
    return 0;
}

int main() {
    ImGui::CreateContext();
    ImGuiIO& io = ImGui::GetIO();
    io.IniFilename = nullptr;
    io.DisplaySize = ImVec2(800.0f, 700.0f);
    unsigned char* pixels = nullptr;
    int width = 0;
    int height = 0;
    io.Fonts->GetTexDataAsRGBA32(&pixels, &width, &height);

    makingrest_overlay::State& state = makingrest_overlay::state();
    if (check_modes(state) || check_capture(state) || check_buttons(state) || check_files(state)) return 1;
    ImGui::DestroyContext();
    // Keys still work once ImGui is gone.
    press(VK_F1);
    CHECK(state.aim_key.is_active());
    return 0;
}
