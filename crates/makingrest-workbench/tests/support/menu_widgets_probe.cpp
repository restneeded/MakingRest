// Drives the generated menu of fixtures/menu/widgets.json, which has every kind of widget, tabs
// inside tabs, and conditions. It opens no window: keys come from a table and clicks go straight
// to ImGui. Built in place of the external scaffold's main.cpp. Every frame also checks that the
// menu leaves ImGui's stacks as it found them. Exits 0, or prints the first check that failed
// and exits 1.
#include <windows.h>
#include <cstdio>
#include <type_traits>

static SHORT g_keys[256];

// Like GetAsyncKeyState, reading a key clears its "pressed since the last call" bit.
static SHORT fake_key_state(int code) {
    const SHORT state = g_keys[code];
    g_keys[code] = static_cast<SHORT>(state & ~1);
    return state;
}

#define GetAsyncKeyState fake_key_state
#include "generated-menu.hpp"
#undef GetAsyncKeyState

#include <imgui_internal.h>

#define CHECK(condition)                                               \
    do {                                                               \
        if (!(condition)) {                                            \
            printf("line %d failed: %s\n", __LINE__, #condition);      \
            return 1;                                                  \
        }                                                              \
    } while (0)

using makingrest_menu::attached;
using makingrest_menu::State;

static_assert(std::is_same_v<decltype(State::max_bones), int>);
static_assert(std::is_same_v<decltype(State::smoothing), float>);
static_assert(std::is_same_v<decltype(State::players), std::string>);

static bool g_unbalanced = false;

struct Stacks {
    int sizes[8];
    Stacks() {
        const ImGuiContext& g = *ImGui::GetCurrentContext();
        const int now[] = {g.ColorStack.Size, g.StyleVarStack.Size, g.FontStack.Size, g.ItemFlagsStack.Size,
                           g.BeginPopupStack.Size, g.CurrentWindowStack.Size, g.DisabledStackSize,
                           g.CurrentWindow->IDStack.Size};
        for (int i = 0; i < 8; ++i) sizes[i] = now[i];
    }
};

static void frame(float scale = 1.0f) {
    ImGui::GetIO().DeltaTime = 1.0f / 60.0f;
    ImGui::NewFrame();
    const Stacks before;
    if (makingrest_menu::visible()) makingrest_menu::draw(0.0f, 0.0f, scale);
    const Stacks after;
    for (int i = 0; i < 8; ++i) {
        if (before.sizes[i] == after.sizes[i]) continue;
        printf("stack %d went from %d to %d\n", i, before.sizes[i], after.sizes[i]);
        g_unbalanced = true;
    }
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
    frame(); // A condition that the click changed applies from the next frame.
}

static bool popup_open() { return ImGui::IsPopupOpen("", ImGuiPopupFlags_AnyPopup); }

static void close_popup() {
    click(420.0f, 480.0f);
}

// The highest alpha with which a colour is drawn in an area, or -1.
static int drawn_alpha(float x, float y, float w, float h, ImU32 color) {
    int found = -1;
    for (const ImDrawList* list : ImGui::GetDrawData()->CmdLists) {
        for (const ImDrawVert& vertex : list->VtxBuffer) {
            if ((vertex.col ^ color) & ~IM_COL32_A_MASK) continue;
            if (vertex.pos.x < x || vertex.pos.x > x + w || vertex.pos.y < y || vertex.pos.y > y + h) continue;
            const int alpha = static_cast<int>(vertex.col >> IM_COL32_A_SHIFT);
            found = alpha > found ? alpha : found;
        }
    }
    return found;
}

static void open_page(int page) { click(90.0f + 140.0f * static_cast<float>(page), 35.0f); }

static int check_defaults(const State& state) {
    CHECK(state.page == 0 && state.max_bones == 3 && state.w_ammo_2d_range == 0 && state.w_inner == 1);
    CHECK(static_cast<ImU32>(state.box_color) == IM_COL32(0xFF, 0x40, 0x40, 0x80));
    CHECK(static_cast<ImU32>(state.w_loot_2d_color) == IM_COL32_WHITE);
    CHECK(state.loot_filter.count() == 1 && state.loot_filter.any());
    CHECK(state.loot_filter.has("Ammo") && !state.loot_filter.has("Weapons") && !state.loot_filter.has("Gone"));
    CHECK(state.players == "none yet" && state.w_game.empty());
    return 0;
}

static int check_enabled(State& state) {
    // Off: the slider is dimmed and dead, the whole-number slider is not there at all.
    frame();
    const float grab = 40.0f + 184.0f * 0.75f;
    CHECK(drawn_alpha(32, 142, 200, 18, makingrest_menu::kAccent) == 153);
    click(grab, 151.0f);
    CHECK(state.smoothing == 4.5f);
    CHECK(drawn_alpha(32, 170, 200, 34, makingrest_menu::kAccent) == -1);
    click(grab, 195.0f);
    CHECK(state.max_bones == 3);
    click(380.0f, 105.0f);
    CHECK(!makingrest_menu::is_capturing(state.aim_key));

    click(41.0f, 104.0f);
    CHECK(state.aim_enabled);
    CHECK(drawn_alpha(32, 142, 200, 18, makingrest_menu::kAccent) == 255);
    click(grab, 151.0f);
    CHECK(state.smoothing == 8.0f); // 7.75 is as near to 7.5, and halves go up
    click(grab, 195.0f);
    CHECK(state.max_bones == 7);
    click(grab + 10.0f, 195.0f);
    CHECK(state.max_bones == 7); // not a step
    click(228.0f, 195.0f);
    CHECK(state.max_bones == 9);

    // Being disabled ends a wait for a new key for good.
    click(380.0f, 105.0f);
    CHECK(makingrest_menu::is_capturing(state.aim_key));
    state.aim_enabled = false;
    frame();
    CHECK(!makingrest_menu::is_capturing(state.aim_key));
    state.aim_enabled = true;
    g_keys['K'] = static_cast<SHORT>(0x8001);
    frame();
    g_keys['K'] = 0;
    CHECK(state.aim_key.key() == VK_F1);
    return 0;
}

static int check_lists_and_colors(State& state) {
    open_page(1);
    CHECK(state.page == 1);
    // The controls of the first page are gone, and keep their values.
    click(41.0f, 104.0f);
    CHECK(state.aim_enabled && state.max_bones == 9);

    click(180.0f, 145.0f);
    CHECK(!popup_open()); // the picker is only there for boxes
    state.esp_style = 1;
    click(180.0f, 145.0f);
    CHECK(popup_open());
    const ImVec2 picker = ImGui::GetCurrentContext()->OpenPopupStack[0].Window->Pos;
    click(picker.x + 9.0f, picker.y + 8.0f + 152.0f); // the dark corner
    CHECK(state.box_color.r < 0.05f && state.box_color.g < 0.05f && state.box_color.b < 0.05f);
    CHECK(state.box_color.a > 0.49f && state.box_color.a < 0.51f);
    CHECK(popup_open());
    click(picker.x + 8.0f + 154.0f + 4.0f + 19.0f + 4.0f + 9.0f, picker.y + 9.0f); // the top of the alpha bar
    CHECK(state.box_color.a > 0.95f);
    frame(2.0f); // an open picker at another scale
    frame();
    close_popup();
    CHECK(!popup_open());

    // The list stays open while options are switched.
    const auto option = [](int index) { click(140.0f, 214.5f + 23.0f * static_cast<float>(index)); };
    click(180.0f, 185.0f);
    CHECK(popup_open());
    option(0);
    option(1);
    CHECK(popup_open() && state.loot_filter.has("Weapons") && state.loot_filter.has("Armor = \"Heavy\""));
    CHECK(state.loot_filter.count() == 3);
    option(0);
    option(1);
    close_popup();
    CHECK(!popup_open() && state.loot_filter.count() == 1);

    // One option shows a slider; no option at all disables a picker.
    click(40.0f + 184.0f * 0.5f, 235.0f);
    CHECK(state.w_ammo_2d_range == 250);
    click(380.0f, 185.0f);
    CHECK(popup_open());
    close_popup();
    state.loot_filter.on[2] = false;
    click(40.0f, 235.0f);
    CHECK(state.w_ammo_2d_range == 250);
    click(380.0f, 185.0f);
    CHECK(!popup_open());
    state.loot_filter.on[0] = true;
    click(40.0f, 235.0f);
    CHECK(state.w_ammo_2d_range == 250); // the wrong option
    return 0;
}

static int check_status(State& state) {
    using makingrest_menu::status_text;
    open_page(2);
    CHECK(state.page == 2 && !attached());
    CHECK(strcmp(status_text(state.w_game), "not attached") == 0);
    CHECK(drawn_alpha(171, 90, 161, 24, makingrest_menu::kAccent) == 255);
    CHECK(drawn_alpha(171, 120, 161, 24, makingrest_menu::kAccent) == -1);
    CHECK(drawn_alpha(32, 200, 200, 20, makingrest_menu::kText) == 255);
    click(90.0f, 175.0f);
    CHECK(!state.consume_refresh());

    attached() = true;
    frame();
    CHECK(strcmp(status_text(state.w_game), "attached") == 0);
    CHECK(drawn_alpha(171, 120, 161, 24, makingrest_menu::kAccent) == 255);
    CHECK(drawn_alpha(32, 200, 200, 20, makingrest_menu::kText) == -1);
    click(90.0f, 175.0f);
    CHECK(state.consume_refresh() && !state.consume_refresh());
    state.w_game = "round 3";
    state.players = "12";
    frame();
    CHECK(strcmp(status_text(state.w_game), "round 3") == 0);
    return 0;
}

static int check_nested_tabs(State& state) {
    click(90.0f, 295.0f);
    CHECK(state.consume_deep());
    click(100.0f, 254.0f);
    CHECK(state.w_inner == 0);
    click(90.0f, 295.0f);
    CHECK(!state.consume_deep());
    click(260.0f, 254.0f);
    CHECK(state.w_inner == 1);
    // The inner page is still open, but its tabs are on a page that is not.
    open_page(0);
    click(90.0f, 295.0f);
    CHECK(!state.consume_deep());
    return 0;
}

static bool write_file(const std::filesystem::path& path, const char* text) {
    std::ofstream file(path, std::ios::binary);
    file << text;
    return file.good();
}

static int check_settings(State& state) {
    using namespace makingrest_menu;
    const std::filesystem::path path = settings_path();
    std::error_code error;
    state.box_color = color_from(0x12AB34CD);
    click(70.0f, 529.0f);
    CHECK(std::filesystem::exists(path));

    open_page(2);
    click(290.0f, 529.0f);
    CHECK(state.max_bones == 3 && state.w_ammo_2d_range == 0 && state.loot_filter.count() == 1);
    CHECK(static_cast<ImU32>(state.box_color) == IM_COL32(0xFF, 0x40, 0x40, 0x80));
    CHECK(state.page == 2 && state.players == "12"); // neither is a setting

    click(180.0f, 529.0f);
    CHECK(state.max_bones == 9 && state.w_ammo_2d_range == 250);
    CHECK(state.loot_filter.has("Weapons") && !state.loot_filter.has("Ammo"));
    CHECK(static_cast<ImU32>(state.box_color) == IM_COL32(0x12, 0xAB, 0x34, 0xCD));

    // Lines that make no sense change nothing; an option the file does not have is left alone.
    reset();
    CHECK(write_file(path, "makingrest-menu-settings 1\nbones=4.5\nammo-range=9999\nloot=on Gone\nloot=Ammo\n"
                           "loot=on Armor = \"Heavy\"\nbox-color=#12\nbox-color=#GG0000\nloot-color=#102030\n"));
    CHECK(load(path) && state.max_bones == 3 && state.w_ammo_2d_range == 500);
    CHECK(state.loot_filter.count() == 2 && state.loot_filter.has("Armor = \"Heavy\"") && state.loot_filter.has("Ammo"));
    CHECK(static_cast<ImU32>(state.box_color) == IM_COL32(0xFF, 0x40, 0x40, 0x80));
    CHECK(static_cast<ImU32>(state.w_loot_2d_color) == IM_COL32(0x10, 0x20, 0x30, 0xFF));
    std::filesystem::remove(path, error);
    return 0;
}

int main() {
    ImGui::CreateContext();
    ImGuiIO& io = ImGui::GetIO();
    io.IniFilename = nullptr;
    io.DisplaySize = ImVec2(1000.0f, 1200.0f);
    unsigned char* pixels = nullptr;
    int width = 0;
    int height = 0;
    io.Fonts->GetTexDataAsRGBA32(&pixels, &width, &height);

    State& state = makingrest_menu::state();
    if (check_defaults(state) || check_enabled(state) || check_lists_and_colors(state) ||
        check_status(state) || check_nested_tabs(state) || check_settings(state)) {
        return 1;
    }
    CHECK(!g_unbalanced);
    ImGui::DestroyContext();
    return 0;
}
