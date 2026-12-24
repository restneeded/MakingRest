//! Deterministic menu-template to ImGui C++ generation.
//!
//! The generator emits a standalone header (`generated-menu.hpp`) with one stable state
//! member per stateful widget and a `draw()` entry point. Blueprint coordinates are
//! logical pixels; `draw()` takes an origin and a scale so the overlay can place the menu
//! over a game at any resolution.
//!
//! [`layout`] decides where every part of a widget goes, as the menu builder does. The header
//! draws the parts itself and gives ImGui only an item with a hidden `##id` label to react to
//! the pointer, because ImGui's own widgets put their label outside the widget's box.
//!
//! A widget with a `bind` name gets a member of that name; the others are named after their
//! id. Keybinds are `Keybind` members with `is_active()`, buttons get a `consume_<member>()`,
//! and `reset()`, `save()`, `load()`, and `close()` do what the built-in button actions do.
//! A `Color` can be passed to an `ImDrawList`, a `MultiSelect` is asked with `has("Option")`,
//! and a status is a `std::string` for the cheat to change.
//!
//! What `page`, `visible_when`, and `enabled_when` say is worked out once at the start of
//! `draw()`. `attached()` is set by the overlay host.

mod layout;

use layout::{Rect, Rgba, layout_widget, rgba, slider_default, slider_range};
use makingrest_wbcore::WbResult;
use makingrest_wbcore::menu::{
    MENU_KEYS, MenuAction, MenuAlign, MenuCondition, MenuKeyMode, MenuStyle, MenuTemplate,
    MenuWidget, MenuWidgetKind, parse_hex_color,
};

pub const GENERATED_MENU_FILE: &str = "generated-menu.hpp";

const INCLUDES: &str = r#"#pragma once

#include <windows.h>

#include <charconv>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <string>
#include <string_view>

#include <imgui.h>

#ifdef MAKINGREST_OVERLAY
inline bool& makingrest_overlay_menu_visible(); // in overlay.hpp, included at the end
#endif

"#;

/// The part of the header that is the same for every template, after the key table.
const RUNTIME: &str = r##"template <size_t N>
const char* option_text(const char* const (&options)[N], int index) {
    return options[index >= 0 && index < static_cast<int>(N) ? index : 0];
}

// The options of a multi-select, any number of which can be on.
template <size_t N>
struct MultiSelect {
    const char* const* options;
    bool on[N];

    // Whether the option of this name is on.
    bool has(std::string_view name) const {
        for (size_t i = 0; i < N; ++i) {
            if (name == options[i]) return on[i];
        }
        return false;
    }
    int count() const {
        int found = 0;
        for (const bool value : on) found += value ? 1 : 0;
        return found;
    }
    bool any() const { return count() > 0; }
};

// Each part is from 0 to 1. It can be passed to ImDrawList where that takes a colour.
struct Color {
    float r, g, b, a;
    operator ImU32() const { return ImGui::ColorConvertFloat4ToU32(ImVec4(r, g, b, a)); }
};

// Takes 0xRRGGBBAA.
constexpr Color color_from(unsigned hex) {
    return {((hex >> 24) & 0xFF) / 255.0f, ((hex >> 16) & 0xFF) / 255.0f, ((hex >> 8) & 0xFF) / 255.0f,
            (hex & 0xFF) / 255.0f};
}

// A rectangle on the screen.
struct Area {
    ImVec2 p0;
    ImVec2 p1;
    float width() const { return p1.x - p0.x; }
    float height() const { return p1.y - p0.y; }
};

// Puts the template's logical pixels on the screen.
struct Canvas {
    ImVec2 origin;
    float scale;
    Area at(float x, float y, float w, float h) const {
        const ImVec2 p0(origin.x + x * scale, origin.y + y * scale);
        return {p0, ImVec2(p0.x + w * scale, p0.y + h * scale)};
    }
};

// Colours go through ImGui::GetColorU32, which dims what is disabled.
inline void draw_fill(const Area& area, ImU32 color, float rounding) {
    ImGui::GetWindowDrawList()->AddRectFilled(area.p0, area.p1, ImGui::GetColorU32(color), rounding);
}

// One line of text, cut at the edges of its area. `align` is 0 for left, 0.5 for center, and
// 1 for right; a text too wide for its area starts at the left.
inline void draw_text(const Area& area, float align, ImU32 color, const char* text) {
    const float spare = area.width() - ImGui::CalcTextSize(text).x;
    const ImVec2 pos(area.p0.x + (spare > 0.0f ? spare * align : 0.0f),
                     area.p0.y + (area.height() - ImGui::GetTextLineHeight()) * 0.5f);
    const ImVec4 clip(area.p0.x, area.p0.y, area.p1.x, area.p1.y);
    ImGui::GetWindowDrawList()->AddText(ImGui::GetFont(), ImGui::GetFontSize(), pos,
                                        ImGui::GetColorU32(color), text, nullptr, 0.0f, &clip);
}

// Fills `control` and reacts to the pointer in `hit`. True when it was clicked.
inline bool draw_button(const char* id, const Area& hit, const Area& control, ImU32 fill, float scale) {
    draw_fill(control, fill, 3.0f * scale);
    ImGui::SetCursorScreenPos(hit.p0);
    const bool clicked = ImGui::InvisibleButton(id, ImVec2(hit.width(), hit.height()),
                                                ImGuiButtonFlags_EnableNav);
    if (ImGui::IsItemActive()) {
        draw_fill(hit, kPressed, 3.0f * scale);
    } else if (ImGui::IsItemHovered()) {
        draw_fill(hit, kHovered, 3.0f * scale);
    }
    return clicked;
}

inline void draw_checkbox(const char* id, const Area& hit, const Area& control, bool& value,
                          ImU32 fill, ImU32 mark, float scale) {
    if (draw_button(id, hit, control, fill, scale)) value = !value;
    if (!value) return;
    draw_fill(control, mark, 3.0f * scale);
    const auto point = [&](float x, float y) {
        return ImVec2(control.p0.x + control.width() * x, control.p0.y + control.height() * y);
    };
    ImDrawList* draw_list = ImGui::GetWindowDrawList();
    const float thickness = control.height() * 0.11f;
    const ImU32 check = ImGui::GetColorU32(kCheck);
    draw_list->AddLine(point(0.27f, 0.52f), point(0.44f, 0.69f), check, thickness);
    draw_list->AddLine(point(0.44f, 0.69f), point(0.74f, 0.32f), check, thickness);
}

struct SliderRange {
    double low;
    double high;
    double step;
    int places; // decimals shown
};

// The nearest value the slider can stop at. Steps count from `low`, and `high` can always be
// reached even when it is not on a step.
inline double snap_slider(double raw, const SliderRange& range) {
    if (!(range.high > range.low)) return range.low;
    const double wanted = raw < range.low ? range.low : (raw > range.high ? range.high : raw);
    if (!(range.step > 0.0)) return wanted;
    const double on = range.low + std::floor((wanted - range.low) / range.step + 0.5) * range.step;
    if (on > range.high || range.high - wanted < std::fabs(wanted - on)) return range.high;
    const double unit = std::pow(10.0, range.places);
    return std::round(on * unit) / unit + 0.0; // never -0
}

// `T` is float, or int for a slider over whole numbers.
template <class T>
void draw_slider(const char* id, const Area& control, const Area& number, T& value,
                 const SliderRange& range, ImU32 fill, ImU32 mark, float scale) {
    draw_button(id, control, control, fill, scale);
    const float pad = 2.0f * scale;
    const float room = control.width() > pad * 2.0f ? control.width() - pad * 2.0f : 0.0f;
    const float grab = room < 12.0f * scale ? room : 12.0f * scale;
    const float travel = room - grab;
    if (ImGui::IsItemActive() && ImGui::IsMouseDown(ImGuiMouseButton_Left)) {
        // The middle of the grab goes to the pointer.
        const float moved = ImGui::GetMousePos().x - control.p0.x - pad - grab * 0.5f;
        const double part = !(travel > 0.0f) || moved < 0.0f ? 0.0 : (moved > travel ? 1.0 : moved / travel);
        value = static_cast<T>(snap_slider(range.low + part * (range.high - range.low), range));
    }
    const double part = range.high > range.low ? (value - range.low) / (range.high - range.low) : 0.0;
    const float x = control.p0.x + pad + travel * static_cast<float>(!(part > 0.0) ? 0.0 : (part > 1.0 ? 1.0 : part));
    if (control.height() > pad * 2.0f) {
        draw_fill({ImVec2(x, control.p0.y + pad), ImVec2(x + grab, control.p1.y - pad)}, mark, 2.0f * scale);
    }
    char text[64];
    std::snprintf(text, sizeof(text), "%.*f", range.places, static_cast<double>(value));
    draw_text(number, 1.0f, kText, text);
}

// A field that opens a list. When it returns true, the list is open and needs EndCombo().
inline bool begin_list(const char* id, const Area& control, const Area& choice, const Area& arrow,
                       const char* text, ImU32 fill, ImU32 mark, float scale) {
    draw_fill(control, fill, 3.0f * scale);
    draw_text(choice, 0.0f, kText, text);
    const ImVec2 mid((arrow.p0.x + arrow.p1.x) * 0.5f, (arrow.p0.y + arrow.p1.y) * 0.5f);
    const float wide = arrow.width() < 14.0f * scale ? arrow.width() * 0.25f : 3.5f * scale;
    ImGui::GetWindowDrawList()->AddTriangleFilled(ImVec2(mid.x - wide, mid.y - wide * 0.5f),
                                                  ImVec2(mid.x + wide, mid.y - wide * 0.5f),
                                                  ImVec2(mid.x, mid.y + wide * 0.5f), ImGui::GetColorU32(mark));
    // ImGui opens and places the list. The padding makes its box as high as the control.
    ImGui::PushStyleColor(ImGuiCol_FrameBg, IM_COL32(0, 0, 0, 0));
    ImGui::PushStyleColor(ImGuiCol_FrameBgHovered, kHovered);
    ImGui::PushStyleVar(ImGuiStyleVar_FramePadding,
                        ImVec2(8.0f * scale, (control.height() - ImGui::GetFontSize()) * 0.5f));
    ImGui::PushStyleVar(ImGuiStyleVar_WindowPadding, ImVec2(8.0f * scale, 5.0f * scale));
    ImGui::SetCursorScreenPos(control.p0);
    ImGui::SetNextItemWidth(control.width());
    const bool open = ImGui::BeginCombo(id, "", ImGuiComboFlags_NoArrowButton);
    ImGui::PopStyleVar(2);
    ImGui::PopStyleColor(2);
    return open;
}

template <size_t N>
void draw_combo(const char* id, const Area& control, const Area& choice, const Area& arrow,
                const char* const (&options)[N], int& index, ImU32 fill, ImU32 mark, float scale) {
    if (!begin_list(id, control, choice, arrow, option_text(options, index), fill, mark, scale)) return;
    for (int i = 0; i < static_cast<int>(N); ++i) {
        ImGui::PushID(i);
        if (ImGui::Selectable(options[i], i == index)) index = i;
        if (i == index) ImGui::SetItemDefaultFocus();
        ImGui::PopID();
    }
    ImGui::EndCombo();
}

// The list stays open while its options are switched on and off.
template <size_t N>
void draw_multi_select(const char* id, const Area& control, const Area& choice, const Area& arrow,
                       MultiSelect<N>& value, ImU32 fill, ImU32 mark, float scale) {
    const int count = value.count();
    char several[32];
    std::snprintf(several, sizeof(several), "%d of %d", count, static_cast<int>(N));
    const char* text = count == 0 ? "None" : (count == static_cast<int>(N) ? "All" : several);
    for (size_t i = 0; count == 1 && i < N; ++i) {
        if (value.on[i]) text = value.options[i];
    }
    if (!begin_list(id, control, choice, arrow, text, fill, mark, scale)) return;
    ImGui::PushStyleColor(ImGuiCol_FrameBg, fill);
    ImGui::PushStyleColor(ImGuiCol_FrameBgHovered, kPressed);
    ImGui::PushStyleColor(ImGuiCol_FrameBgActive, kPressed);
    ImGui::PushStyleColor(ImGuiCol_CheckMark, mark);
    for (size_t i = 0; i < N; ++i) {
        ImGui::PushID(static_cast<int>(i));
        ImGui::Checkbox(value.options[i], &value.on[i]);
        ImGui::PopID();
    }
    ImGui::PopStyleColor(4);
    ImGui::EndCombo();
}

// The pages share the control in equal widths.
template <size_t N>
void draw_tabs(const char* id, const Area& control, const char* const (&pages)[N], int& index,
               ImU32 text, ImU32 fill, ImU32 mark, float scale) {
    draw_fill(control, fill, 3.0f * scale);
    const float wide = control.width() / static_cast<float>(N);
    const int open = index;
    ImGui::PushID(id);
    for (int i = 0; i < static_cast<int>(N); ++i) {
        const float x = control.p0.x + wide * static_cast<float>(i);
        const Area tab{ImVec2(x, control.p0.y), ImVec2(x + wide, control.p1.y)};
        ImGui::PushID(i);
        if (draw_button("tab", tab, tab, 0, scale)) index = i;
        ImGui::PopID();
        if (i == open) draw_fill({ImVec2(tab.p0.x, tab.p1.y - 2.0f * scale), tab.p1}, mark, 0.0f);
        draw_text(tab, 0.5f, text, pages[i]);
    }
    ImGui::PopID();
}

// Shows the colour, and opens a picker when it is clicked. The picker has no text fields,
// because the overlay never takes the keyboard from the game.
inline void draw_color(const char* id, const Area& control, Color& value, ImU32 fill, float scale) {
    const bool clicked = draw_button(id, control, control, fill, scale);
    const float edge = 2.0f * scale;
    if (control.width() > edge * 2.0f && control.height() > edge * 2.0f) {
        draw_fill({ImVec2(control.p0.x + edge, control.p0.y + edge),
                   ImVec2(control.p1.x - edge, control.p1.y - edge)}, value, 2.0f * scale);
    }
    ImGui::PushID(id);
    if (clicked) ImGui::OpenPopup("picker");
    ImGui::PushStyleVar(ImGuiStyleVar_WindowPadding, ImVec2(8.0f * scale, 8.0f * scale));
    if (ImGui::BeginPopup("picker")) {
        float parts[4] = {value.r, value.g, value.b, value.a};
        ImGui::SetNextItemWidth(200.0f * scale);
        if (ImGui::ColorPicker4("color", parts,
                                ImGuiColorEditFlags_AlphaBar | ImGuiColorEditFlags_NoInputs | ImGuiColorEditFlags_NoLabel |
                                    ImGuiColorEditFlags_NoOptions | ImGuiColorEditFlags_NoSidePreview)) {
            value = {parts[0], parts[1], parts[2], parts[3]};
        }
        ImGui::EndPopup();
    }
    ImGui::PopStyleVar();
    ImGui::PopID();
}

inline const char* key_name(int code) {
    for (const Key& key : kKeys) {
        if (key.code == code) return key.name;
    }
    return "";
}

// 0 for a name that is not a key.
inline int key_code(std::string_view name) {
    for (const Key& key : kKeys) {
        if (name == key.name) return key.code;
    }
    return 0;
}

inline bool key_is_down(int code) { return (GetAsyncKeyState(code) & 0x8000) != 0; }

enum class KeyMode { Hold, Toggle, Always };

class Keybind;

// The keybind waiting for a new key, and the keys that were already down.
struct KeyCapture {
    const Keybind* target = nullptr;
    int frame = 0;
    bool down[std::size(kKeys)] = {};
};

inline KeyCapture& key_capture() {
    static KeyCapture value;
    return value;
}

// Capturing ends by itself once the menu is no longer drawn.
inline bool is_capturing(const Keybind& bind) {
    const KeyCapture& capture = key_capture();
    return capture.target == &bind && ImGui::GetCurrentContext() &&
           ImGui::GetFrameCount() <= capture.frame + 1;
}

// For a keybind that is disabled while it waits for a key.
inline void stop_capture(const Keybind& bind) {
    if (key_capture().target == &bind) key_capture().target = nullptr;
}

// A key and how it switches something on. Keys are read from Windows instead of ImGui, so
// a bind works while the game has the focus and while the menu is hidden.
class Keybind {
public:
    Keybind(int key, KeyMode mode) : key_(key), mode_(mode) {}

    int key() const { return key_; }
    KeyMode mode() const { return mode_; }

    // Takes a virtual-key code. A toggle starts off again.
    void set_key(int key) {
        key_ = key;
        on_ = false;
        primed_ = false;
    }

    // Whether the bind is on. Call it every frame; more than once a frame is fine.
    bool is_active() {
        if (mode_ == KeyMode::Always) return true;
        if (is_capturing(*this)) {
            primed_ = false;
            return false;
        }
        const SHORT now = GetAsyncKeyState(key_);
        const bool down = (now & 0x8000) != 0;
        if (mode_ == KeyMode::Hold) return down;
        // The low bit reports a tap that began and ended since the last call. The first
        // call only learns where the key is, so an older press does not count.
        if (primed_ && !down_ && (now & 0x8001) != 0) on_ = !on_;
        primed_ = true;
        down_ = down;
        return on_;
    }

private:
    int key_;
    KeyMode mode_;
    bool on_ = false;
    bool down_ = false;
    bool primed_ = false;
};

// Click the field, then press the new key. Escape, or another click on it, keeps the old one.
inline void draw_keybind(const char* id, const Area& control, const Area& name, Keybind& bind,
                         ImU32 fill, float scale) {
    KeyCapture& capture = key_capture();
    const bool clicked = draw_button(id, control, control, fill, scale) && bind.mode() != KeyMode::Always;
    if (clicked && !is_capturing(bind)) {
        capture.target = &bind;
        capture.frame = ImGui::GetFrameCount();
        for (size_t i = 0; i < std::size(kKeys); ++i) capture.down[i] = key_is_down(kKeys[i].code);
    } else if (clicked) {
        capture.target = nullptr;
    } else if (is_capturing(bind)) {
        capture.frame = ImGui::GetFrameCount();
        for (size_t i = 0; i < std::size(kKeys); ++i) {
            const int code = kKeys[i].code;
            const bool down = key_is_down(code);
            const bool pressed = down && !capture.down[i];
            capture.down[i] = down;
            // A left click on the menu is for its widgets; anywhere else it is the new key.
            if (!pressed || (code == VK_LBUTTON && ImGui::GetIO().WantCaptureMouse)) continue;
            if (code != VK_ESCAPE) bind.set_key(code);
            capture.target = nullptr;
            break;
        }
    }
    const char* value = is_capturing(bind)                 ? "press a key"
                        : bind.mode() == KeyMode::Always ? "always"
                                                           : key_name(bind.key());
    draw_text(name, 0.5f, kText, value);
}

// Whether the menu is shown. The overlay host shares this with its menu key.
inline bool& visible() {
#ifdef MAKINGREST_OVERLAY
    return makingrest_overlay_menu_visible();
#else
    static bool value = true;
    return value;
#endif
}

inline void close() { visible() = false; }

// Whether a game is attached, for the conditions of the template and for a status without a
// text. The overlay host sets it while it runs with a target_pid. A cheat that reaches its game
// another way, such as over DMA, sets it: attached() = true;
inline bool& attached() {
    static bool value = false;
    return value;
}

inline const char* status_text(const std::string& text) {
    if (!text.empty()) return text.c_str();
    return attached() ? "attached" : "not attached";
}

// Settings files hold one `widget-id=value` per line after this first line.
inline constexpr std::string_view kSettingsHeader = "makingrest-menu-settings 1";

inline void add_setting(std::string& text, const char* id, std::string_view value) {
    text.append(id).append("=").append(value).append("\n");
}

inline std::string number_text(float value) {
    char text[32];
    return std::string(text, std::to_chars(text, text + sizeof(text), value).ptr);
}

inline std::string color_text(ImU32 color) {
    const auto part = [&](int shift) { return static_cast<unsigned>((color >> shift) & 0xFF); };
    char text[16];
    std::snprintf(text, sizeof(text), "#%02X%02X%02X%02X", part(IM_COL32_R_SHIFT),
                  part(IM_COL32_G_SHIFT), part(IM_COL32_B_SHIFT), part(IM_COL32_A_SHIFT));
    return text;
}

// One line for each option, so that one added to the template later keeps its default.
template <size_t N>
void add_choices(std::string& text, const char* id, const MultiSelect<N>& value) {
    for (size_t i = 0; i < N; ++i) {
        add_setting(text, id, std::string(value.on[i] ? "on " : "off ") + value.options[i]);
    }
}

inline bool next_line(std::istream& file, std::string& line) {
    if (!std::getline(file, line)) return false;
    if (!line.empty() && line.back() == '\r') line.pop_back();
    return true;
}

// The read_ functions leave the setting as it is when the text makes no sense for it.
inline void read_bool(std::string_view text, bool& value) {
    if (text == "true" || text == "false") value = text == "true";
}

template <class T>
void read_number(std::string_view text, T& value, T low, T high) {
    T number{};
    const auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), number);
    if (error != std::errc() || end != text.data() + text.size() || number != number) return;
    value = number < low ? low : (number > high ? high : number);
}

template <size_t N>
void read_option(std::string_view text, const char* const (&options)[N], int& value) {
    for (size_t i = 0; i < N; ++i) {
        if (text == options[i]) {
            value = static_cast<int>(i);
            return;
        }
    }
}

template <size_t N>
void read_choice(std::string_view text, MultiSelect<N>& value) {
    const bool on = text.starts_with("on ");
    if (!on && !text.starts_with("off ")) return;
    text.remove_prefix(on ? 3 : 4);
    for (size_t i = 0; i < N; ++i) {
        if (text == value.options[i]) value.on[i] = on;
    }
}

// Takes #RRGGBB or #RRGGBBAA.
inline void read_color(std::string_view text, Color& value) {
    if ((text.size() != 7 && text.size() != 9) || text.front() != '#') return;
    const char* const end = text.data() + text.size();
    unsigned hex = 0;
    const auto [stop, error] = std::from_chars(text.data() + 1, end, hex, 16);
    if (error != std::errc() || stop != end) return;
    value = color_from(text.size() == 7 ? hex << 8 | 0xFF : hex);
}

inline void read_key(std::string_view text, Keybind& value) {
    if (const int code = key_code(text)) value.set_key(code);
}

"##;

/// Where settings go by default, and how a file is replaced without ever being half written.
const SETTINGS_FILE: &str = r#"
// Beside the EXE, or the DLL of an internal cheat, that this header is built into.
inline std::filesystem::path settings_path() {
    HMODULE module = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                           GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                       reinterpret_cast<LPCWSTR>(&key_capture), &module);
    std::wstring file(32768, L'\0');
    file.resize(GetModuleFileNameW(module, file.data(), static_cast<DWORD>(file.size())));
    return std::filesystem::path(file).parent_path() / kSettingsFile;
}

inline bool write_settings(const std::filesystem::path& path, const std::string& text) {
    std::filesystem::path partial = path;
    partial += L".tmp";
    std::ofstream file(partial, std::ios::binary | std::ios::trunc);
    file << text;
    file.close();
    std::error_code error;
    if (file) std::filesystem::rename(partial, path, error);
    if (file && !error) return true;
    std::filesystem::remove(partial, error);
    return false;
}

"#;

/// Generates the complete header text. The output depends only on the template.
pub fn generate(template: &MenuTemplate) -> WbResult<String> {
    template.validate()?;
    let mut out = String::new();
    out.push_str("// Generated by makingrest-wb build from a saved menu template. Do not edit.\n");
    out.push_str(&format!(
        "// Template: {} ({})\n",
        comment_text(&template.name),
        template.id
    ));
    out.push_str(INCLUDES);
    out.push_str("namespace makingrest_menu {\n\n");

    let style = &template.style;
    let bg = rgba(&style.background, style.opacity);
    let panel = rgba(&style.panel, style.opacity);
    let text = rgba(&style.text, 1.0);
    let accent = rgba(&style.accent, 1.0);
    let muted = rgba(&style.text, 0.18);

    out.push_str("inline constexpr ImU32 kWindowBg = ");
    out.push_str(&im_u32(bg));
    out.push_str(";\n");
    out.push_str("inline constexpr ImU32 kPanel = ");
    out.push_str(&im_u32(panel));
    out.push_str(";\n");
    out.push_str("inline constexpr ImU32 kText = ");
    out.push_str(&im_u32(text));
    out.push_str(";\n");
    out.push_str("inline constexpr ImU32 kAccent = ");
    out.push_str(&im_u32(accent));
    out.push_str(";\n");
    out.push_str("inline constexpr ImU32 kSeparator = ");
    out.push_str(&im_u32(muted));
    out.push_str(";\n");
    out.push_str("inline constexpr ImU32 kHovered = IM_COL32(255, 255, 255, 13);\n");
    out.push_str("inline constexpr ImU32 kPressed = IM_COL32(255, 255, 255, 36);\n");
    out.push_str("inline constexpr ImU32 kCheck = IM_COL32(11, 11, 12, 255);\n\n");

    out.push_str("struct Key {\n    const char* name;\n    int code; // Windows virtual key\n};\n");
    out.push_str("inline constexpr Key kKeys[] = {\n");
    for row in MENU_KEYS.chunks(5) {
        let row: Vec<String> = row
            .iter()
            .map(|key| format!("{{{}, 0x{:02X}}}", cpp_string(key.name), key.code))
            .collect();
        out.push_str(&format!("    {},\n", row.join(", ")));
    }
    out.push_str("};\n\n");
    out.push_str(RUNTIME);

    emit_options(&mut out, template);
    out.push_str("struct State {\n");
    let mut has_state = false;
    for widget in &template.widgets {
        let name = member(widget);
        match widget.kind {
            MenuWidgetKind::Checkbox => {
                has_state = true;
                let value = widget
                    .default
                    .as_ref()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                out.push_str(&format!("    bool {name} = {};\n", bool_lit(value)));
            }
            MenuWidgetKind::Slider => {
                has_state = true;
                let value = slider_default(widget);
                out.push_str(&format!("    float {name} = {};\n", float_lit(value)));
            }
            MenuWidgetKind::Keybind => {
                has_state = true;
                let (key, code) = widget.keybind_key().map_or(("", 0), |k| (k.name, k.code));
                let mode = match widget.mode.unwrap_or_default() {
                    MenuKeyMode::Hold => "Hold",
                    MenuKeyMode::Toggle => "Toggle",
                    MenuKeyMode::Always => "Always",
                };
                out.push_str(&format!(
                    "    Keybind {name}{{0x{code:02X}, KeyMode::{mode}}}; // {key}\n"
                ));
            }
            MenuWidgetKind::Combo | MenuWidgetKind::Tabs => {
                has_state = true;
                let index = default_index(widget);
                let what = match widget.kind {
                    MenuWidgetKind::Tabs => " // the open page",
                    _ => "",
                };
                out.push_str(&format!("    int {name} = {index};{what}\n"));
            }
            MenuWidgetKind::IntSlider => {
                has_state = true;
                let value = slider_default(widget);
                out.push_str(&format!("    int {name} = {value};\n"));
            }
            MenuWidgetKind::MultiSelect => {
                has_state = true;
                let options = widget.options.as_deref().unwrap_or(&[]);
                let chosen = widget.default.as_ref().and_then(|v| v.as_array());
                let on = options.iter().map(|option| {
                    let mut chosen = chosen.into_iter().flatten();
                    bool_lit(chosen.any(|value| value == option.as_str()))
                });
                out.push_str(&format!(
                    "    MultiSelect<{}> {name}{{kOptions_{name}, {{{}}}}};\n",
                    options.len(),
                    on.collect::<Vec<_>>().join(", ")
                ));
            }
            MenuWidgetKind::ColorPicker => {
                has_state = true;
                let own = widget.default.as_ref().and_then(|v| v.as_str());
                let color = own.and_then(parse_hex_color).unwrap_or([255; 4]);
                out.push_str(&format!(
                    "    Color {name} = color_from(0x{:08X});\n",
                    u32::from_be_bytes(color)
                ));
            }
            MenuWidgetKind::Status => {
                has_state = true;
                let text = widget.default.as_ref().and_then(|v| v.as_str());
                out.push_str(&format!(
                    "    std::string {name} = {}; // shown in the menu; while empty, whether a game is attached\n",
                    cpp_string(&one_line(text.unwrap_or_default()))
                ));
            }
            MenuWidgetKind::Button => {
                has_state = true;
                out.push_str(&format!("    bool {name}_pressed = false;\n"));
                out.push_str(&format!(
                    "    // True once for each click.\n    bool consume_{name}() {{\n        const bool pressed = {name}_pressed;\n        {name}_pressed = false;\n        return pressed;\n    }}\n"
                ));
            }
            _ => {}
        }
    }
    if !has_state {
        out.push_str("    int reserved = 0;\n");
    }
    out.push_str("};\n\n");
    out.push_str("inline State& state() {\n    static State value;\n    return value;\n}\n\n");

    emit_settings(&mut out, template);

    out.push_str(
        "inline void draw(float origin_x = 0.0f, float origin_y = 0.0f, float scale = 1.0f) {\n",
    );
    out.push_str(
        "    ImGui::SetNextWindowPos(ImVec2(origin_x, origin_y), ImGuiCond_FirstUseEver);\n",
    );
    // The window cannot be resized by hand, so its size always follows the scale.
    out.push_str(&format!(
        "    ImGui::SetNextWindowSize(ImVec2({} * scale, {} * scale), ImGuiCond_Always);\n",
        float_lit(template.canvas.width),
        float_lit(template.canvas.height)
    ));
    // Style pushes, in the same order for every template. The widgets bring their own colours;
    // these are for the window and the list of a combo.
    let style_colors = [
        ("WindowBg", bg),
        ("Text", text),
        ("PopupBg", rgba(&style.panel, 1.0)),
        ("Border", rgba(&style.accent, 0.45)),
        ("Header", rgba(&style.accent, 0.22)),
        ("HeaderHovered", rgba(&style.accent, 0.34)),
        ("HeaderActive", rgba(&style.accent, 0.45)),
    ];
    for (name, color) in style_colors {
        out.push_str(&format!(
            "    ImGui::PushStyleColor(ImGuiCol_{name}, {});\n",
            im_vec4(color)
        ));
    }
    out.push_str(&format!(
        "    ImGui::PushStyleVar(ImGuiStyleVar_WindowRounding, {} * scale);\n",
        float_lit(template.style.radius)
    ));
    out.push_str("    ImGui::PushStyleVar(ImGuiStyleVar_WindowPadding, ImVec2(0.0f, 0.0f));\n");
    out.push_str("    ImGui::PushStyleVar(ImGuiStyleVar_FrameRounding, 3.0f * scale);\n");
    out.push_str("    ImGui::PushStyleVar(ImGuiStyleVar_PopupRounding, 3.0f * scale);\n");
    out.push_str("    ImGui::PushStyleVar(ImGuiStyleVar_WindowBorderSize, 0.0f);\n");
    // Text follows the scale in the menu and in the lists it opens.
    out.push_str("    ImGui::PushFont(nullptr, ImGui::GetStyle().FontSizeBase * scale);\n");
    out.push_str(&format!(
        "    if (ImGui::Begin({}, nullptr, ImGuiWindowFlags_NoTitleBar | ImGuiWindowFlags_NoResize | ImGuiWindowFlags_NoCollapse | ImGuiWindowFlags_NoScrollbar | ImGuiWindowFlags_NoSavedSettings)) {{\n",
        cpp_string(&format!("{}##makingrest_menu", template.name.trim()))
    ));
    out.push_str("        const Canvas canvas{ImGui::GetWindowPos(), scale};\n");

    let mut ordered: Vec<&MenuWidget> = template.widgets.iter().collect();
    // Widgets on the same level overlap in template order, as on the builder's canvas.
    ordered.sort_by_key(|widget| z_order(widget));
    emit_conditions(&mut out, &ordered, template);
    for widget in ordered {
        emit_when(&mut out, widget, style);
    }

    out.push_str("    }\n");
    out.push_str("    ImGui::End();\n");
    out.push_str("    ImGui::PopFont();\n");
    out.push_str("    ImGui::PopStyleVar(5);\n");
    out.push_str(&format!(
        "    ImGui::PopStyleColor({});\n",
        style_colors.len()
    ));
    out.push_str("}\n\n");
    out.push_str("} // namespace makingrest_menu\n\n");
    out.push_str("#ifdef MAKINGREST_OVERLAY\n#include \"overlay.hpp\"\n#endif\n");
    Ok(out)
}

/// The options of every list and the pages of every tabs, at namespace scope so that pointers
/// to them stay good.
fn emit_options(out: &mut String, template: &MenuTemplate) {
    use MenuWidgetKind::*;
    let lists = template.widgets.iter();
    for widget in lists.filter(|w| matches!(w.kind, Combo | Tabs | MultiSelect)) {
        // One line each, as the list draws them and the settings file stores them.
        let options = widget.options.iter().flatten();
        let options: Vec<String> = options.map(|o| cpp_string(&comment_text(o))).collect();
        out.push_str(&format!(
            "inline const char* const kOptions_{}[] = {{{}}};\n",
            member(widget),
            options.join(", ")
        ));
    }
    out.push('\n');
}

/// `reset`, `save`, and `load` over every widget that holds a setting. Clicks that have not
/// been consumed, the open pages, and the text of a status are left alone, and a toggle's on
/// or off is not saved.
fn emit_settings(out: &mut String, template: &MenuTemplate) {
    let (mut reset, mut save, mut load) = (String::new(), String::new(), String::new());
    for widget in &template.widgets {
        let name = member(widget);
        let id = cpp_string(&widget.id);
        let (text, read) = match widget.kind {
            MenuWidgetKind::MultiSelect => (String::new(), format!("read_choice(value, s.{name})")),
            MenuWidgetKind::ColorPicker => (
                format!("color_text(s.{name})"),
                format!("read_color(value, s.{name})"),
            ),
            MenuWidgetKind::IntSlider => {
                let range = slider_range(widget);
                (
                    format!("std::to_string(s.{name})"),
                    format!(
                        "read_number<int>(value, s.{name}, {}, {})",
                        range.min, range.max
                    ),
                )
            }
            MenuWidgetKind::Checkbox => (
                format!("s.{name} ? \"true\" : \"false\""),
                format!("read_bool(value, s.{name})"),
            ),
            MenuWidgetKind::Slider => {
                let range = slider_range(widget);
                let (min, max) = (float_lit(range.min), float_lit(range.max));
                (
                    format!("number_text(s.{name})"),
                    format!("read_number(value, s.{name}, {min}, {max})"),
                )
            }
            MenuWidgetKind::Keybind => (
                format!("key_name(s.{name}.key())"),
                format!("read_key(value, s.{name})"),
            ),
            MenuWidgetKind::Combo => (
                format!("option_text(kOptions_{name}, s.{name})"),
                format!("read_option(value, kOptions_{name}, s.{name})"),
            ),
            _ => continue,
        };
        reset.push_str(&format!("    s.{name} = defaults.{name};\n"));
        save.push_str(&match widget.kind {
            MenuWidgetKind::MultiSelect => format!("    add_choices(text, {id}, s.{name});\n"),
            _ => format!("    add_setting(text, {id}, {text});\n"),
        });
        load.push_str(&format!("        if (name == {id}) {read};\n"));
    }
    out.push_str(&format!(
        "inline constexpr const char* kSettingsFile = {};\n",
        cpp_string(&format!("{}-settings.ini", template.id))
    ));
    out.push_str(SETTINGS_FILE);
    out.push_str(&format!(
        "// Puts every setting back to the template's default.\ninline void reset() {{\n    key_capture().target = nullptr;\n    [[maybe_unused]] const State defaults{{}};\n    [[maybe_unused]] State& s = state();\n{reset}}}\n\n"
    ));
    out.push_str(&format!(
        "// False when the file could not be written; an older one is then still whole.\ninline bool save(const std::filesystem::path& path = settings_path()) {{\n    [[maybe_unused]] State& s = state();\n    std::string text(kSettingsHeader);\n    text += '\\n';\n{save}    return write_settings(path, text);\n}}\n\n"
    ));
    out.push_str(&format!(
        "// False, changing nothing, when there is no settings file. Settings it does not have, or\n// has with a value that makes no sense, stay as they are.\ninline bool load(const std::filesystem::path& path = settings_path()) {{\n    std::ifstream file(path, std::ios::binary);\n    std::string line;\n    if (!next_line(file, line) || line != kSettingsHeader) return false;\n    key_capture().target = nullptr;\n    [[maybe_unused]] State& s = state();\n    while (next_line(file, line)) {{\n        const size_t split = line.find('=');\n        if (split == std::string::npos) continue;\n        const std::string_view name(line.data(), split);\n        const std::string_view value = std::string_view(line).substr(split + 1);\n{load}    }}\n    return true;\n}}\n\n"
    ));
}

/// Whether each widget with a page or a condition is shown and enabled, as constants. They are
/// settled before anything is drawn, so that a click never leaves a frame with half of two
/// pages.
fn emit_conditions(out: &mut String, widgets: &[&MenuWidget], template: &MenuTemplate) {
    for widget in widgets {
        let name = member(widget);
        let shown = shown_when(widget, template);
        if !shown.is_empty() {
            out.push_str(&format!(
                "        const bool shown_{name} = {};\n",
                shown.join(" && ")
            ));
        }
        if let Some(when) = &widget.enabled_when {
            out.push_str(&format!(
                "        const bool enabled_{name} = {};\n",
                condition(when, template)
            ));
        }
    }
}

/// Everything that has to be true for a widget to be shown. One on a page needs its tabs to be
/// shown as well; validation has made sure that this comes to an end.
fn shown_when(widget: &MenuWidget, template: &MenuTemplate) -> Vec<String> {
    let mut all = Vec::new();
    if let Some(page) = &widget.page {
        let open = MenuCondition {
            control: Some(page.tabs.clone()),
            is: Some(page.name.as_str().into()),
            attached: None,
        };
        if let Some(tabs) = template.widget(&page.tabs) {
            all.extend(shown_when(tabs, template));
        }
        all.push(condition(&open, template));
    }
    all.extend(
        widget
            .visible_when
            .iter()
            .map(|when| condition(when, template)),
    );
    all
}

/// A validated condition as C++.
fn condition(when: &MenuCondition, template: &MenuTemplate) -> String {
    let not = |wanted: bool| if wanted { "" } else { "!" };
    let Some(control) = when.control.as_deref().and_then(|id| template.widget(id)) else {
        return format!("{}attached()", not(when.attached != Some(false)));
    };
    let name = member(control);
    let on = not(when.is != Some(false.into()));
    let option = when.is.as_ref().and_then(|is| is.as_str());
    let index = option.and_then(|text| option_index(control, text));
    match (control.kind, index) {
        (MenuWidgetKind::Keybind, _) => format!("{on}state().{name}.is_active()"),
        (MenuWidgetKind::MultiSelect, Some(index)) => format!("state().{name}.on[{index}]"),
        (MenuWidgetKind::MultiSelect, None) => format!("state().{name}.any()"),
        (_, Some(index)) => format!("state().{name} == {index}"),
        (_, None) => format!("{on}state().{name}"),
    }
}

/// Draws a widget, inside its conditions when it has any.
fn emit_when(out: &mut String, widget: &MenuWidget, style: &MenuStyle) {
    let name = member(widget);
    let mut body = String::new();
    let enabled = widget.enabled_when.is_some();
    if enabled {
        if widget.kind == MenuWidgetKind::Keybind {
            body.push_str(&format!(
                "        if (!enabled_{name}) stop_capture(state().{name});\n"
            ));
        }
        body.push_str(&format!("        ImGui::BeginDisabled(!enabled_{name});\n"));
    }
    emit_widget(&mut body, widget, style);
    if enabled {
        body.push_str("        ImGui::EndDisabled();\n");
    }
    if widget.page.is_none() && widget.visible_when.is_none() {
        out.push_str(&body);
    } else if !body.is_empty() {
        out.push_str(&format!("        if (shown_{name}) {{\n"));
        for line in body.lines() {
            out.push_str(&format!("    {line}\n"));
        }
        out.push_str("        }\n");
    }
}

fn emit_widget(out: &mut String, widget: &MenuWidget, style: &MenuStyle) {
    let name = member(widget);
    let id = cpp_string(&format!("##{}", widget.id));
    let parts = layout_widget(widget, style);
    let control = parts.control.map(area).unwrap_or_default();
    let value = parts.value.map(area).unwrap_or_default();
    let fill = parts.fill.map(im_u32).unwrap_or_default();
    let mark = parts.mark.map(im_u32).unwrap_or_default();
    match widget.kind {
        MenuWidgetKind::Panel | MenuWidgetKind::Group => {
            let radius = float_lit(style.radius.max(2.0));
            out.push_str("        {\n");
            out.push_str(&format!("            const Area area = {control};\n"));
            out.push_str(&format!(
                "            draw_fill(area, {fill}, {radius} * scale);\n"
            ));
            if let Some(border) = parts.border {
                out.push_str(&format!(
                    "            ImGui::GetWindowDrawList()->AddRect(area.p0, area.p1, {}, {radius} * scale);\n",
                    im_u32(border)
                ));
            }
            out.push_str("        }\n");
        }
        MenuWidgetKind::Separator => {
            out.push_str("        {\n");
            out.push_str(&format!("            Area area = {control};\n"));
            out.push_str(
                "            if (area.height() < 1.0f) area.p1.y = area.p0.y + 1.0f; // still seen when scaled down\n",
            );
            out.push_str(&format!("            draw_fill(area, {fill}, 0.0f);\n"));
            out.push_str("        }\n");
        }
        MenuWidgetKind::Label => {}
        MenuWidgetKind::Checkbox => {
            // A click on the label counts as well.
            let hit = area(Rect {
                x: widget.x,
                y: widget.y,
                w: widget.w,
                h: widget.h,
            });
            out.push_str(&format!(
                "        draw_checkbox({id}, {hit}, {control}, state().{name}, {fill}, {mark}, scale);\n"
            ));
        }
        MenuWidgetKind::Slider | MenuWidgetKind::IntSlider => {
            let range = slider_range(widget);
            out.push_str(&format!(
                "        draw_slider({id}, {control}, {value}, state().{name}, {{{:?}, {:?}, {:?}, {}}}, {fill}, {mark}, scale);\n",
                range.min, range.max, range.step, range.places
            ));
        }
        MenuWidgetKind::Keybind => {
            out.push_str(&format!(
                "        draw_keybind({id}, {control}, {value}, state().{name}, {fill}, scale);\n"
            ));
        }
        MenuWidgetKind::Combo => {
            let arrow = parts.arrow.map(area).unwrap_or_default();
            out.push_str(&format!(
                "        draw_combo({id}, {control}, {value}, {arrow}, kOptions_{name}, state().{name}, {fill}, {mark}, scale);\n"
            ));
        }
        MenuWidgetKind::MultiSelect => {
            let arrow = parts.arrow.map(area).unwrap_or_default();
            out.push_str(&format!(
                "        draw_multi_select({id}, {control}, {value}, {arrow}, state().{name}, {fill}, {mark}, scale);\n"
            ));
        }
        MenuWidgetKind::Tabs => {
            let ink = parts.text.map(im_u32).unwrap_or_default();
            out.push_str(&format!(
                "        draw_tabs({id}, {control}, kOptions_{name}, state().{name}, {ink}, {fill}, {mark}, scale);\n"
            ));
        }
        MenuWidgetKind::ColorPicker => {
            out.push_str(&format!(
                "        draw_color({id}, {control}, state().{name}, {fill}, scale);\n"
            ));
        }
        MenuWidgetKind::Status => {
            let align = align_lit(parts.value_align.unwrap_or(MenuAlign::Left));
            out.push_str(&format!(
                "        draw_text({value}, {align}, {mark}, status_text(state().{name}));\n"
            ));
        }
        MenuWidgetKind::Button => {
            out.push_str(&format!(
                "        if (draw_button({id}, {control}, {control}, {fill}, scale)) {{\n"
            ));
            let action = match widget.action {
                None => "",
                Some(MenuAction::Close) => "            close();\n",
                Some(MenuAction::Reset) => "            reset();\n",
                Some(MenuAction::Save) => {
                    "            if (!save()) std::fprintf(stderr, \"could not save the menu settings\\n\");\n"
                }
                Some(MenuAction::Load) => {
                    "            if (!load()) std::fprintf(stderr, \"there are no saved menu settings to load\\n\");\n"
                }
            };
            out.push_str(action);
            out.push_str(&format!(
                "            state().{name}_pressed = true;\n        }}\n"
            ));
        }
    }
    if let (Some(label), Some(color)) = (parts.label, parts.text) {
        let align = align_lit(parts.align);
        out.push_str(&format!(
            "        draw_text({}, {align}, {}, {});\n",
            area(label),
            im_u32(color),
            cpp_string(&one_line(&widget.label))
        ));
    }
}

/// A rectangle of the layout as C++, inside `draw()`.
fn area(rect: Rect) -> String {
    let [x, y, w, h] = [rect.x, rect.y, rect.w, rect.h].map(float_lit);
    format!("canvas.at({x}, {y}, {w}, {h})")
}

fn z_order(widget: &MenuWidget) -> i32 {
    widget.z.unwrap_or(match widget.kind {
        MenuWidgetKind::Panel => 0,
        MenuWidgetKind::Group => 1,
        MenuWidgetKind::Separator => 2,
        _ => 3,
    })
}

fn align_lit(align: MenuAlign) -> &'static str {
    match align {
        MenuAlign::Left => "0.0f",
        MenuAlign::Center => "0.5f",
        MenuAlign::Right => "1.0f",
    }
}

fn default_index(widget: &MenuWidget) -> usize {
    let text = widget.default.as_ref().and_then(|v| v.as_str());
    text.and_then(|text| option_index(widget, text))
        .unwrap_or(0)
}

fn option_index(widget: &MenuWidget, text: &str) -> Option<usize> {
    let options = widget.options.as_deref()?;
    options.iter().position(|option| option == text)
}

/// The widget's name in `State`. A bind cannot start with `w_`, so the two never clash.
fn member(widget: &MenuWidget) -> String {
    widget.bind.clone().unwrap_or_else(|| ident(&widget.id))
}

fn ident(id: &str) -> String {
    let mut out = String::from("w_");
    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push_str(&format!("_{:x}_", ch as u32));
        }
    }
    out
}

fn comment_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A label as the builder's canvas shows it: on one line, with runs of spaces as one.
fn one_line(text: &str) -> String {
    let words = text.split([' ', '\t', '\n', '\r']);
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    comment_text(&words.join(" "))
}

fn bool_lit(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn float_lit(value: f64) -> String {
    format!("{value:?}f")
}

/// A C++ string literal with every non-ASCII character escaped for a UTF-8 source file.
fn cpp_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02X}", c as u32)),
            c if c.is_ascii() => out.push(c),
            c => {
                let code = c as u32;
                if code <= 0xFFFF {
                    out.push_str(&format!("\\u{code:04X}"));
                } else {
                    out.push_str(&format!("\\U{code:08X}"));
                }
            }
        }
    }
    out.push('"');
    out
}

fn im_u32(c: Rgba) -> String {
    format!("IM_COL32({}, {}, {}, {})", c[0], c[1], c[2], c[3])
}

fn im_vec4(c: Rgba) -> String {
    format!(
        "ImVec4({:.4}f, {:.4}f, {:.4}f, {:.4}f)",
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        f32::from(c[3]) / 255.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> MenuTemplate {
        serde_json::from_value(serde_json::json!({
            "id": "sample", "name": "Sample \"menu\"", "widgets": [
                {"id": "title", "kind": "label", "label": "Hello", "x": 20, "y": 20, "w": 200, "h": 28, "align": "center"},
                {"id": "toggle", "kind": "checkbox", "label": "On", "x": 20, "y": 60, "w": 160, "h": 28, "default": true},
                {"id": "style", "kind": "combo", "label": "Style", "x": 20, "y": 100, "w": 180, "h": 32,
                 "options": ["Boxes", "Skeleton", "Both"], "default": "Both"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn generation_is_deterministic_and_escapes_text() {
        let template = sample();
        let first = generate(&template).unwrap();
        let second = generate(&template).unwrap();
        assert_eq!(first, second);
        assert!(first.contains("namespace makingrest_menu"));
        assert!(first.contains("bool w_toggle = true;"));
        assert!(first.contains("int w_style = 2;"));
        assert!(first.contains("draw_checkbox(\"##toggle\", "));
        assert!(first.contains("Sample \\\"menu\\\"##makingrest_menu"));
        assert!(!first.contains("Sample \"menu\"##"));
    }

    #[test]
    fn every_widget_kind_has_a_draw_call() {
        let template = from_widgets(serde_json::json!([
            {"id": "panel", "kind": "panel", "x": 0, "y": 0, "w": 460, "h": 560, "z": -5},
            {"id": "slider", "kind": "slider", "label": "Volume", "x": 20, "y": 40, "w": 200, "h": 32, "min": 0, "max": 1, "step": 0.1, "default": 0.5},
            {"id": "key", "kind": "keybind", "label": "Key", "x": 20, "y": 80, "w": 180, "h": 32, "key": "INSERT"},
            {"id": "btn", "kind": "button", "label": "Save", "x": 20, "y": 120, "w": 120, "h": 32},
            {"id": "rule", "kind": "separator", "x": 20, "y": 170, "w": 300, "h": 2},
            {"id": "heading", "kind": "label", "label": "Heading", "x": 20, "y": 190, "w": 200, "h": 26}
        ]));
        let text = generate(&template).unwrap();
        assert!(text.contains("Keybind w_key{0x2D, KeyMode::Hold}; // INSERT"));
        // Neither exists once ImGui is built without its obsolete functions.
        assert!(!text.contains("SetWindowFontScale"));
        assert!(!text.contains(", 0, 1.0f)"));
        let draw = draw_body(&text);
        for call in [
            "draw_slider(\"##slider\", ",
            "draw_keybind(\"##key\", ",
            "if (draw_button(\"##btn\", ",
            "AddRect(area.p0, area.p1, ",
            "Area area = canvas.at(20.0f, 170.5f, 300.0f, 1.0f);",
            "\"Heading\");",
        ] {
            assert!(draw.contains(call), "{call}");
        }
    }

    /// The generated `draw()`, without the helpers that are the same for every template.
    fn draw_body(text: &str) -> &str {
        &text[text.find("inline void draw(float origin_x").unwrap()..]
    }

    #[test]
    fn visible_labels_stay_inside_the_widget_and_out_of_the_imgui_id() {
        let text = generate(&from_widgets(serde_json::json!([
            {"id": "on", "kind": "checkbox", "label": "Enable", "x": 0, "y": 0, "w": 200, "h": 28},
            {"id": "speed", "kind": "slider", "label": "Speed", "x": 0, "y": 40, "w": 200, "h": 34},
            {"id": "key", "kind": "keybind", "label": "Key", "x": 0, "y": 80, "w": 200, "h": 30, "key": "F1"},
            {"id": "mode", "kind": "combo", "label": "Mode", "x": 0, "y": 120, "w": 200, "h": 30, "options": ["A"]},
            {"id": "go", "kind": "button", "label": " Two\n  lines ##x ", "x": 0, "y": 160, "w": 200, "h": 30},
            {"id": "bare", "kind": "button", "label": "  ", "x": 0, "y": 200, "w": 200, "h": 30}
        ])))
        .unwrap();
        let draw = draw_body(&text);
        for line in [
            "draw_checkbox(\"##on\", canvas.at(0.0f, 0.0f, 200.0f, 28.0f), canvas.at(0.0f, 5.0f, 18.0f, 18.0f), ",
            "draw_text(canvas.at(26.0f, 0.0f, 174.0f, 28.0f), 0.0f, IM_COL32(242, 242, 240, 255), \"Enable\");",
            "draw_slider(\"##speed\", canvas.at(0.0f, 56.0f, 200.0f, 18.0f), canvas.at(136.0f, 40.0f, 64.0f, 16.0f), ",
            "draw_text(canvas.at(0.0f, 40.0f, 128.0f, 16.0f), 0.0f, IM_COL32(242, 242, 240, 255), \"Speed\");",
            "draw_keybind(\"##key\", canvas.at(94.0f, 80.0f, 106.0f, 30.0f), ",
            "draw_text(canvas.at(0.0f, 80.0f, 86.0f, 30.0f), 0.0f, IM_COL32(242, 242, 240, 255), \"Key\");",
            "draw_combo(\"##mode\", canvas.at(94.0f, 120.0f, 106.0f, 30.0f), ",
            "draw_text(canvas.at(0.0f, 120.0f, 86.0f, 30.0f), 0.0f, IM_COL32(242, 242, 240, 255), \"Mode\");",
            "draw_button(\"##go\", ",
            "\"Two lines ##x\");",
        ] {
            assert!(draw.contains(line), "{line}");
        }
        assert_eq!(draw.matches("draw_text(").count(), 5);
    }

    #[test]
    fn step_colour_alignment_and_height_reach_the_drawing() {
        let text = generate(&from_widgets(serde_json::json!([
            {"id": "fine", "kind": "slider", "label": "Fine", "x": 0, "y": 0, "w": 200, "h": 60, "min": -1, "max": 1, "step": 0.05, "default": 0.125, "color": "#FF000080"},
            {"id": "plain", "kind": "slider", "x": 0, "y": 80, "w": 200, "h": 34},
            {"id": "tall", "kind": "combo", "label": "Tall", "x": 0, "y": 120, "w": 200, "h": 50, "options": ["A"], "color": "#00FF00"},
            {"id": "left", "kind": "button", "label": "Left", "x": 0, "y": 180, "w": 100, "h": 48, "align": "left", "color": "#0000FF"},
            {"id": "right", "kind": "button", "label": "Right", "x": 0, "y": 240, "w": 100, "h": 20, "align": "right"},
            {"id": "middle", "kind": "button", "label": "Middle", "x": 0, "y": 280, "w": 100, "h": 20},
            {"id": "rule", "kind": "separator", "x": 0, "y": 320, "w": 100, "h": 9, "color": "#123456"}
        ])))
        .unwrap();
        for line in [
            "state().w_fine, {-1.0, 1.0, 0.05, 3}, ",
            "draw_slider(\"##fine\", canvas.at(0.0f, 16.0f, 200.0f, 44.0f), ",
            "0.0f, IM_COL32(255, 0, 0, 128), \"Fine\");",
            "state().w_plain, {0.0, 100.0, 1.0, 0}, ",
            "draw_combo(\"##tall\", canvas.at(94.0f, 120.0f, 106.0f, 50.0f), ",
            "0.0f, IM_COL32(0, 255, 0, 255), \"Tall\");",
            "draw_text(canvas.at(8.0f, 180.0f, 84.0f, 48.0f), 0.0f, IM_COL32(0, 0, 255, 255), \"Left\");",
            "draw_text(canvas.at(8.0f, 240.0f, 84.0f, 20.0f), 1.0f, IM_COL32(242, 242, 240, 255), \"Right\");",
            "draw_text(canvas.at(8.0f, 280.0f, 84.0f, 20.0f), 0.5f, IM_COL32(242, 242, 240, 255), \"Middle\");",
            "draw_fill(area, IM_COL32(18, 52, 86, 255), 0.0f);",
        ] {
            assert!(draw_body(&text).contains(line), "{line}");
        }
    }

    #[test]
    fn widgets_are_drawn_by_level_then_in_template_order() {
        let text = generate(&from_widgets(serde_json::json!([
            {"id": "low", "kind": "button", "x": 0, "y": 90, "w": 90, "h": 30},
            {"id": "high", "kind": "button", "x": 0, "y": 0, "w": 90, "h": 30},
            {"id": "back", "kind": "panel", "x": 0, "y": 200, "w": 90, "h": 30}
        ])))
        .unwrap();
        let at = |part: &str| draw_body(&text).find(part).unwrap();
        assert!(at("AddRect(") < at("\"##low\""));
        assert!(at("\"##low\"") < at("\"##high\""));
    }

    fn from_widgets(widgets: serde_json::Value) -> MenuTemplate {
        serde_json::from_value(serde_json::json!({
            "id": "test", "name": "Test", "widgets": widgets
        }))
        .unwrap()
    }

    #[test]
    fn every_key_mode_and_bind_name_reaches_the_state() {
        let text = generate(&from_widgets(serde_json::json!([
            {"id": "aim-key", "kind": "keybind", "x": 0, "y": 0, "w": 90, "h": 30, "key": "left shift", "mode": "hold", "bind": "aim_key"},
            {"id": "esp-key", "kind": "keybind", "x": 0, "y": 40, "w": 90, "h": 30, "key": "F2", "default": "F9", "mode": "toggle"},
            {"id": "radar", "kind": "keybind", "x": 0, "y": 80, "w": 90, "h": 30, "key": "F3", "mode": "always", "bind": "radar"},
            {"id": "style", "kind": "combo", "x": 0, "y": 120, "w": 90, "h": 30, "options": ["A", "B"], "bind": "esp_style"}
        ])))
        .unwrap();
        for member in [
            "Keybind aim_key{0xA0, KeyMode::Hold}; // LSHIFT",
            // The inspector's key wins over the older default.
            "Keybind w_esp_2d_key{0x71, KeyMode::Toggle}; // F2",
            "Keybind radar{0x72, KeyMode::Always}; // F3",
            "int esp_style = 0;",
            "kOptions_esp_style, state().esp_style, ",
        ] {
            assert!(text.contains(member), "{member}");
        }
    }

    #[test]
    fn buttons_are_consumed_once_and_run_their_action_first() {
        let button = |id: &str, action: Option<&str>, y: u32| {
            serde_json::json!({
                "id": id, "kind": "button", "x": 0, "y": y, "w": 90, "h": 30, "action": action, "bind": id
            })
        };
        let text = generate(&from_widgets(serde_json::json!([
            button("fire", None, 0),
            button("hide", Some("close"), 40),
            button("defaults", Some("reset"), 80),
            button("store", Some("save"), 120),
            button("restore", Some("load"), 160)
        ])))
        .unwrap();
        assert!(text.contains(
            "    bool consume_fire() {\n        const bool pressed = fire_pressed;\n        fire_pressed = false;\n        return pressed;\n    }\n"
        ));
        assert!(text.contains(
            "IM_COL32(215, 199, 163, 56), scale)) {\n            state().fire_pressed = true;\n"
        ));
        for (name, call) in [
            ("hide", "            close();\n"),
            ("defaults", "            reset();\n"),
            ("store", "            if (!save()) "),
            ("restore", "            if (!load()) "),
        ] {
            let end = text
                .find(&format!("            state().{name}_pressed = true;"))
                .unwrap();
            let start = text[..end].rfind("if (draw_button(").unwrap();
            assert!(text[start..end].contains(call), "{name}");
        }
    }

    #[test]
    fn only_settings_are_reset_saved_and_loaded() {
        let text = generate(&from_widgets(serde_json::json!([
            {"id": "on", "kind": "checkbox", "x": 0, "y": 0, "w": 90, "h": 30, "bind": "enabled"},
            {"id": "speed", "kind": "slider", "x": 0, "y": 40, "w": 90, "h": 30, "min": 1, "max": 9},
            {"id": "key", "kind": "keybind", "x": 0, "y": 80, "w": 90, "h": 30, "key": "F1"},
            {"id": "mode", "kind": "combo", "x": 0, "y": 120, "w": 90, "h": 30, "options": ["A\nB"]},
            {"id": "go", "kind": "button", "x": 0, "y": 160, "w": 90, "h": 30}
        ])))
        .unwrap();
        for line in [
            "kSettingsFile = \"test-settings.ini\";",
            "    s.enabled = defaults.enabled;",
            "    add_setting(text, \"on\", s.enabled ? \"true\" : \"false\");",
            "        if (name == \"on\") read_bool(value, s.enabled);",
            "    add_setting(text, \"speed\", number_text(s.w_speed));",
            "        if (name == \"speed\") read_number(value, s.w_speed, 1.0f, 9.0f);",
            "    add_setting(text, \"key\", key_name(s.w_key.key()));",
            "        if (name == \"key\") read_key(value, s.w_key);",
            "    add_setting(text, \"mode\", option_text(kOptions_w_mode, s.w_mode));",
            "        if (name == \"mode\") read_option(value, kOptions_w_mode, s.w_mode);",
            "kOptions_w_mode[] = {\"A B\"};",
        ] {
            assert!(text.contains(line), "{line}");
        }
        assert!(!text.contains("defaults.w_go"));
        assert!(!text.contains("name == \"go\""));
    }

    fn every_kind() -> MenuTemplate {
        let text = include_str!("../../../../fixtures/menu/widgets.json");
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn schema_2_kinds_have_readable_members_and_draw_calls() {
        let text = generate(&every_kind()).unwrap();
        for line in [
            "    int page = 0; // the open page\n",
            "    int max_bones = 3;\n",
            "    int w_ammo_2d_range = 0;\n",
            "    MultiSelect<3> loot_filter{kOptions_loot_filter, {false, false, true}};\n",
            "    Color box_color = color_from(0xFF404080);\n",
            "    Color w_loot_2d_color = color_from(0xFFFFFFFF);\n",
            "    std::string players = \"none yet\"; ",
            "    std::string w_game = \"\"; ",
        ] {
            assert!(text.contains(line), "{line}");
        }
        // The tables come before the members that point at them.
        assert!(
            text.find("kOptions_loot_filter[] = {").unwrap() < text.find("struct State").unwrap()
        );
        for call in [
            "draw_tabs(\"##pages\", canvas.at(20.0f, 20.0f, 420.0f, 30.0f), kOptions_page, state().page, ",
            "state().max_bones, {1.0, 9.0, 2.0, 0}, ",
            "draw_multi_select(\"##loot\", ",
            "draw_color(\"##box-color\", ",
            "status_text(state().players));",
        ] {
            assert!(draw_body(&text).contains(call), "{call}");
        }
        for line in [
            "    s.max_bones = defaults.max_bones;",
            "    add_setting(text, \"bones\", std::to_string(s.max_bones));",
            "        if (name == \"bones\") read_number<int>(value, s.max_bones, 1, 9);",
            "    add_choices(text, \"loot\", s.loot_filter);",
            "        if (name == \"loot\") read_choice(value, s.loot_filter);",
            "    add_setting(text, \"box-color\", color_text(s.box_color));",
            "        if (name == \"box-color\") read_color(value, s.box_color);",
        ] {
            assert!(text.contains(line), "{line}");
        }
        // The open page and live text are not settings.
        for name in ["page", "players", "w_game", "w_inner"] {
            assert!(!text.contains(&format!("defaults.{name};")), "{name}");
        }
    }

    #[test]
    fn pages_and_conditions_are_settled_before_anything_is_drawn() {
        let text = generate(&every_kind()).unwrap();
        let draw = draw_body(&text);
        for line in [
            "const bool shown_aim_enabled = state().page == 0;",
            "const bool shown_max_bones = state().page == 0 && state().aim_enabled;",
            "const bool enabled_smoothing = state().aim_enabled;",
            "const bool shown_box_color = state().page == 1 && state().esp_style == 1;",
            "const bool shown_w_ammo_2d_range = state().page == 1 && state().loot_filter.on[2];",
            "const bool enabled_w_loot_2d_color = state().loot_filter.any();",
            "const bool shown_players = state().page == 2 && attached();",
            "const bool shown_w_wait = state().page == 2 && !attached();",
            // A page is only open while its own tabs are shown.
            "const bool shown_deep = state().page == 2 && state().w_inner == 1;",
        ] {
            assert!(draw.contains(line), "{line}");
        }
        let last = draw.rfind("        const bool ").unwrap();
        assert!(last < draw.find("draw_fill(").unwrap());
        assert!(draw.contains(
            "        if (shown_aim_key) {\n            if (!enabled_aim_key) stop_capture(state().aim_key);\n            ImGui::BeginDisabled(!enabled_aim_key);\n            draw_keybind("
        ));

        let text = generate(&from_widgets(serde_json::json!([
            {"id": "on", "kind": "checkbox", "x": 0, "y": 0, "w": 90, "h": 30},
            {"id": "key", "kind": "keybind", "x": 0, "y": 40, "w": 90, "h": 30, "key": "F1"},
            {"id": "a", "kind": "label", "label": "A", "x": 0, "y": 80, "w": 90, "h": 30, "visible_when": {"control": "on", "is": false}},
            {"id": "b", "kind": "label", "label": "B", "x": 0, "y": 120, "w": 90, "h": 30, "visible_when": {"control": "key", "is": false}},
            {"id": "silent", "kind": "label", "x": 0, "y": 160, "w": 90, "h": 30, "visible_when": {"control": "key"}}
        ])))
        .unwrap();
        assert!(text.contains("shown_w_a = !state().w_on;"));
        assert!(text.contains("shown_w_b = !state().w_key.is_active();"));
        assert!(!text.contains("if (shown_w_silent)"));
    }

    /// Every ImGui call that opens something, against the ones that close it.
    #[test]
    fn begins_and_ends_are_balanced() {
        let templates = [sample(), every_kind(), from_widgets(serde_json::json!([]))];
        for text in templates.map(|template| generate(&template).unwrap()) {
            let count = |call: &str| text.matches(&format!("ImGui::{call}(")).count();
            for (begin, end) in [
                ("Begin", "End"),
                ("BeginCombo", "EndCombo"),
                ("BeginPopup", "EndPopup"),
                ("BeginDisabled", "EndDisabled"),
                ("PushID", "PopID"),
                ("PushFont", "PopFont"),
            ] {
                // Both lists end the combo that begin_list() began.
                let lists = usize::from(begin == "BeginCombo");
                assert_eq!(count(begin) + lists, count(end), "{begin}");
            }
            for (push, pop) in [
                ("PushStyleColor", "ImGui::PopStyleColor("),
                ("PushStyleVar", "ImGui::PopStyleVar("),
            ] {
                let popped = text.split(pop).skip(1).map(|rest| {
                    let number = &rest[..rest.find(')').unwrap()];
                    if number.is_empty() {
                        1
                    } else {
                        number.parse().unwrap()
                    }
                });
                assert_eq!(count(push), popped.sum::<usize>(), "{push}");
            }
            assert_eq!(text.matches('{').count(), text.matches('}').count());
        }
        let text = generate(&every_kind()).unwrap();
        assert_eq!(draw_body(&text).matches("ImGui::BeginDisabled(").count(), 4);
    }
}
