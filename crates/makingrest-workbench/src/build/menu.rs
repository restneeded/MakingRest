//! Deterministic menu-template to ImGui C++ generation.
//!
//! The generator emits a standalone header (`generated-menu.hpp`) with one stable state
//! member per stateful widget and a `draw()` entry point. Blueprint coordinates are
//! logical pixels; `draw()` takes an origin and a scale so the overlay can place the menu
//! over a game at any resolution.
//!
//! A widget with a `bind` name gets a member of that name; the others are named after their
//! id. Keybinds are `Keybind` members with `is_active()`, buttons get a `consume_<member>()`,
//! and `reset()`, `save()`, `load()`, and `close()` do what the built-in button actions do.

use makingrest_wbcore::WbResult;
use makingrest_wbcore::menu::{
    MENU_KEYS, MenuAction, MenuAlign, MenuKeyMode, MenuTemplate, MenuWidget, MenuWidgetKind,
    parse_hex_color,
};

pub const GENERATED_MENU_FILE: &str = "generated-menu.hpp";

const INCLUDES: &str = r#"#pragma once

#include <windows.h>

#include <charconv>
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
const RUNTIME: &str = r#"inline const char* key_name(int code) {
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
inline void draw_keybind(const char* id, const char* label, Keybind& bind, ImVec2 size, float scale) {
    KeyCapture& capture = key_capture();
    const bool clicked = ImGui::Button(id, size) && bind.mode() != KeyMode::Always;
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
    const ImVec2 p0 = ImGui::GetItemRectMin();
    const ImVec2 p1 = ImGui::GetItemRectMax();
    const float pad = 8.0f * scale;
    const float y = p0.y + (p1.y - p0.y - ImGui::GetTextLineHeight()) * 0.5f;
    ImDrawList* draw_list = ImGui::GetWindowDrawList();
    draw_list->AddText(ImVec2(p0.x + pad, y), kText, label);
    draw_list->AddText(ImVec2(p1.x - pad - ImGui::CalcTextSize(value).x, y), kAccent, value);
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

// Settings files hold one `widget-id=value` per line after this first line.
inline constexpr std::string_view kSettingsHeader = "makingrest-menu-settings 1";

inline void add_setting(std::string& text, const char* id, std::string_view value) {
    text.append(id).append("=").append(value).append("\n");
}

inline std::string number_text(float value) {
    char text[32];
    return std::string(text, std::to_chars(text, text + sizeof(text), value).ptr);
}

template <size_t N>
const char* option_text(const char* const (&options)[N], int index) {
    return options[index >= 0 && index < static_cast<int>(N) ? index : 0];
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

inline void read_number(std::string_view text, float& value, float low, float high) {
    float number = 0.0f;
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

inline void read_key(std::string_view text, Keybind& value) {
    if (const int code = key_code(text)) value.set_key(code);
}

"#;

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

    let bg = css_rgba(&template.style.background, template.style.opacity);
    let panel = css_rgba(&template.style.panel, template.style.opacity);
    let text = css_rgba(&template.style.text, 1.0);
    let accent = css_rgba(&template.style.accent, 1.0);
    let button = css_rgba(&template.style.accent, 0.22);
    let button_hover = css_rgba(&template.style.accent, 0.34);
    let frame = css_rgba(&template.style.panel, 0.92);
    let muted = css_rgba(&template.style.text, 0.18);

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
    out.push_str(";\n\n");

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
            MenuWidgetKind::Combo => {
                has_state = true;
                let index = combo_default_index(widget);
                out.push_str(&format!("    int {name} = {index};\n"));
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

    // Option tables for combo boxes live at namespace scope so pointers stay stable.
    for widget in &template.widgets {
        if widget.kind != MenuWidgetKind::Combo {
            continue;
        }
        let options = widget.options.as_deref().unwrap_or(&[]);
        out.push_str(&format!(
            "inline const char* const kOptions_{}[] = {{",
            member(widget)
        ));
        for (index, option) in options.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            // One line each, as the list draws them and the settings file stores them.
            out.push_str(&cpp_string(&comment_text(option)));
        }
        out.push_str("};\n");
    }
    if template
        .widgets
        .iter()
        .any(|w| w.kind == MenuWidgetKind::Combo)
    {
        out.push('\n');
    }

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
    // Style pushes, in the same order for every template.
    let style_colors = [
        ("WindowBg", bg),
        ("Text", text),
        ("FrameBg", frame),
        ("FrameBgHovered", button_hover),
        ("Button", button),
        ("ButtonHovered", button_hover),
        ("CheckMark", accent),
        ("SliderGrab", accent),
        ("SliderGrabActive", text),
        ("Header", button),
        ("HeaderHovered", button_hover),
        ("Separator", muted),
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
    out.push_str("    ImGui::PushStyleVar(ImGuiStyleVar_WindowBorderSize, 0.0f);\n");
    out.push_str(&format!(
        "    if (ImGui::Begin({}, nullptr, ImGuiWindowFlags_NoTitleBar | ImGuiWindowFlags_NoResize | ImGuiWindowFlags_NoCollapse | ImGuiWindowFlags_NoScrollbar | ImGuiWindowFlags_NoSavedSettings)) {{\n",
        cpp_string(&format!("{}##makingrest_menu", template.name.trim()))
    ));
    out.push_str("        ImGui::SetWindowFontScale(scale);\n");
    out.push_str("        ImDrawList* draw_list = ImGui::GetWindowDrawList();\n");
    out.push_str("        const ImVec2 window_pos = ImGui::GetWindowPos();\n");

    let mut ordered: Vec<&MenuWidget> = template.widgets.iter().collect();
    ordered.sort_by(|a, b| {
        z_order(a)
            .cmp(&z_order(b))
            .then_with(|| a.y.total_cmp(&b.y))
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.id.cmp(&b.id))
    });
    for widget in ordered {
        emit_widget(&mut out, widget, template);
    }

    out.push_str("    }\n");
    out.push_str("    ImGui::End();\n");
    out.push_str("    ImGui::PopStyleVar(4);\n");
    out.push_str(&format!(
        "    ImGui::PopStyleColor({});\n",
        style_colors.len()
    ));
    out.push_str("}\n\n");
    out.push_str("} // namespace makingrest_menu\n\n");
    out.push_str("#ifdef MAKINGREST_OVERLAY\n#include \"overlay.hpp\"\n#endif\n");
    Ok(out)
}

/// `reset`, `save`, and `load` over every widget that holds a setting. Clicks that have not
/// been consumed are left alone, and a toggle's on or off is not saved.
fn emit_settings(out: &mut String, template: &MenuTemplate) {
    let (mut reset, mut save, mut load) = (String::new(), String::new(), String::new());
    for widget in &template.widgets {
        let name = member(widget);
        let id = cpp_string(&widget.id);
        let (text, read) = match widget.kind {
            MenuWidgetKind::Checkbox => (
                format!("s.{name} ? \"true\" : \"false\""),
                format!("read_bool(value, s.{name})"),
            ),
            MenuWidgetKind::Slider => {
                let (min, max) = slider_range(widget);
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
        save.push_str(&format!("    add_setting(text, {id}, {text});\n"));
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

fn emit_widget(out: &mut String, widget: &MenuWidget, template: &MenuTemplate) {
    let name = member(widget);
    let x = float_lit(widget.x);
    let y = float_lit(widget.y);
    let w = float_lit(widget.w);
    let h = float_lit(widget.h);
    let label = cpp_string(widget.label.trim());
    let color = widget
        .color
        .as_deref()
        .map(|hex| css_rgba(hex, 1.0))
        .unwrap_or_else(|| css_rgba(&template.style.panel, template.style.opacity));
    let text_color = css_rgba(&template.style.text, 1.0);
    let accent = css_rgba(&template.style.accent, 1.0);
    match widget.kind {
        MenuWidgetKind::Panel | MenuWidgetKind::Group => {
            let radius = float_lit(template.style.radius.max(2.0));
            out.push_str("        {\n");
            out.push_str(&format!(
                "            const ImVec2 p0(window_pos.x + {x} * scale, window_pos.y + {y} * scale);\n"
            ));
            out.push_str(&format!(
                "            const ImVec2 p1(p0.x + {w} * scale, p0.y + {h} * scale);\n"
            ));
            out.push_str(&format!(
                "            draw_list->AddRectFilled(p0, p1, {}, {radius} * scale);\n",
                im_u32(color)
            ));
            out.push_str(&format!(
                "            draw_list->AddRect(p0, p1, {}, {radius} * scale, 0, 1.0f);\n",
                im_u32(css_rgba(&template.style.accent, 0.22))
            ));
            if !widget.label.trim().is_empty() && widget.kind == MenuWidgetKind::Group {
                out.push_str(&format!(
                    "            draw_list->AddText(ImVec2(p0.x + 12.0f * scale, p0.y + 8.0f * scale), {}, {label});\n",
                    im_u32(accent)
                ));
            }
            out.push_str("        }\n");
        }
        MenuWidgetKind::Separator => {
            out.push_str("        {\n");
            out.push_str(&format!(
                "            const float y_mid = window_pos.y + ({y} + {h} * 0.5f) * scale;\n"
            ));
            out.push_str(&format!(
                "            draw_list->AddLine(ImVec2(window_pos.x + {x} * scale, y_mid), ImVec2(window_pos.x + ({x} + {w}) * scale, y_mid), {}, 1.0f);\n",
                im_u32(css_rgba(&template.style.text, 0.18))
            ));
            out.push_str("        }\n");
        }
        MenuWidgetKind::Label => {
            let align = widget.align.unwrap_or(MenuAlign::Left);
            out.push_str("        {\n");
            out.push_str(&format!(
                "            const ImVec2 text_size = ImGui::CalcTextSize({label});\n"
            ));
            out.push_str(&format!("            float text_x = {x} * scale;\n"));
            match align {
                MenuAlign::Left => {}
                MenuAlign::Center => {
                    out.push_str(&format!(
                        "            text_x += ({w} * scale - text_size.x) * 0.5f;\n"
                    ));
                }
                MenuAlign::Right => {
                    out.push_str(&format!(
                        "            text_x += {w} * scale - text_size.x;\n"
                    ));
                }
            }
            out.push_str(&format!(
                "            const float text_y = {y} * scale + ({h} * scale - text_size.y) * 0.5f;\n"
            ));
            out.push_str(&format!(
                "            draw_list->AddText(ImVec2(window_pos.x + text_x, window_pos.y + text_y), {}, {label});\n",
                im_u32(text_color)
            ));
            out.push_str("        }\n");
        }
        MenuWidgetKind::Checkbox => {
            out.push_str(&format!(
                "        ImGui::SetCursorPos(ImVec2({x} * scale, {y} * scale));\n"
            ));
            out.push_str(&format!(
                "        ImGui::Checkbox({}, &state().{name});\n",
                cpp_string(&format!("{}##{}", widget.label, widget.id))
            ));
        }
        MenuWidgetKind::Slider => {
            let (min, max) = slider_range(widget);
            out.push_str(&format!(
                "        ImGui::SetCursorPos(ImVec2({x} * scale, {y} * scale));\n"
            ));
            out.push_str(&format!("        ImGui::SetNextItemWidth({w} * scale);\n"));
            out.push_str(&format!(
                "        ImGui::SliderFloat({}, &state().{name}, {min}, {max}, \"%.2f\");\n",
                cpp_string(&format!("{}##{}", widget.label, widget.id)),
            ));
        }
        MenuWidgetKind::Keybind => {
            out.push_str(&format!(
                "        ImGui::SetCursorPos(ImVec2({x} * scale, {y} * scale));\n"
            ));
            out.push_str(&format!(
                "        draw_keybind({}, {label}, state().{name}, ImVec2({w} * scale, {h} * scale), scale);\n",
                cpp_string(&format!("##{}", widget.id))
            ));
        }
        MenuWidgetKind::Combo => {
            let options = widget.options.as_deref().unwrap_or(&[]);
            out.push_str(&format!(
                "        ImGui::SetCursorPos(ImVec2({x} * scale, {y} * scale));\n"
            ));
            out.push_str(&format!("        ImGui::SetNextItemWidth({w} * scale);\n"));
            out.push_str(&format!(
                "        ImGui::Combo({}, &state().{name}, kOptions_{name}, {});\n",
                cpp_string(&format!("{}##{}", widget.label, widget.id)),
                options.len()
            ));
        }
        MenuWidgetKind::Button => {
            out.push_str(&format!(
                "        ImGui::SetCursorPos(ImVec2({x} * scale, {y} * scale));\n"
            ));
            out.push_str(&format!(
                "        if (ImGui::Button({}, ImVec2({w} * scale, {h} * scale))) {{\n",
                cpp_string(&format!("{}##{}", widget.label, widget.id))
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
}

fn z_order(widget: &MenuWidget) -> i32 {
    widget.z.unwrap_or(match widget.kind {
        MenuWidgetKind::Panel => 0,
        MenuWidgetKind::Group => 1,
        MenuWidgetKind::Separator => 2,
        _ => 3,
    })
}

fn slider_range(widget: &MenuWidget) -> (String, String) {
    (
        float_lit(widget.min.unwrap_or(0.0)),
        float_lit(widget.max.unwrap_or(100.0)),
    )
}

fn slider_default(widget: &MenuWidget) -> f64 {
    widget
        .default
        .as_ref()
        .and_then(|v| v.as_f64())
        .or(widget.min)
        .unwrap_or(0.0)
}

fn combo_default_index(widget: &MenuWidget) -> usize {
    let Some(options) = widget.options.as_deref() else {
        return 0;
    };
    widget
        .default
        .as_ref()
        .and_then(|v| v.as_str())
        .and_then(|text| options.iter().position(|option| option == text))
        .unwrap_or(0)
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

fn bool_lit(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn float_lit(value: f64) -> String {
    let mut text = format!("{value:.4}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.push('0');
    }
    text.push('f');
    text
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

fn css_rgba(text: &str, alpha: f64) -> [u8; 4] {
    let [r, g, b, a] = parse_hex_color(text).unwrap_or([255, 255, 255, 255]);
    let alpha = (a as f64 / 255.0 * alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    [r, g, b, alpha]
}

fn im_u32(c: [u8; 4]) -> String {
    format!("IM_COL32({}, {}, {}, {})", c[0], c[1], c[2], c[3])
}

fn im_vec4(c: [u8; 4]) -> String {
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
    use makingrest_wbcore::menu::{MenuCanvas, MenuStyle, MenuWidget};

    fn sample() -> MenuTemplate {
        MenuTemplate {
            schema: 1,
            id: "sample".into(),
            name: "Sample \"menu\"".into(),
            canvas: MenuCanvas::default(),
            style: MenuStyle::default(),
            widgets: vec![
                MenuWidget {
                    id: "title".into(),
                    kind: MenuWidgetKind::Label,
                    label: "Hello".into(),
                    x: 20.0,
                    y: 20.0,
                    w: 200.0,
                    h: 28.0,
                    group: None,
                    z: None,
                    default: None,
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: Some(MenuAlign::Center),
                },
                MenuWidget {
                    id: "toggle".into(),
                    kind: MenuWidgetKind::Checkbox,
                    label: "On".into(),
                    x: 20.0,
                    y: 60.0,
                    w: 160.0,
                    h: 28.0,
                    group: None,
                    z: None,
                    default: Some(serde_json::json!(true)),
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
                MenuWidget {
                    id: "style".into(),
                    kind: MenuWidgetKind::Combo,
                    label: "Style".into(),
                    x: 20.0,
                    y: 100.0,
                    w: 180.0,
                    h: 32.0,
                    group: None,
                    z: None,
                    default: Some(serde_json::json!("Both")),
                    min: None,
                    max: None,
                    step: None,
                    options: Some(vec!["Boxes".into(), "Skeleton".into(), "Both".into()]),
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
            ],
        }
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
        assert!(first.contains("ImGui::Checkbox(\"On##toggle\", &state().w_toggle);"));
        assert!(first.contains("Sample \\\"menu\\\"##makingrest_menu"));
        assert!(!first.contains("Sample \"menu\"##"));
    }

    #[test]
    fn every_widget_kind_has_a_draw_call() {
        let template = MenuTemplate {
            schema: 1,
            id: "all".into(),
            name: "All".into(),
            canvas: MenuCanvas::default(),
            style: MenuStyle::default(),
            widgets: vec![
                MenuWidget {
                    id: "panel".into(),
                    kind: MenuWidgetKind::Panel,
                    label: "".into(),
                    x: 0.0,
                    y: 0.0,
                    w: 460.0,
                    h: 560.0,
                    group: None,
                    z: Some(-5),
                    default: None,
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
                MenuWidget {
                    id: "slider".into(),
                    kind: MenuWidgetKind::Slider,
                    label: "Volume".into(),
                    x: 20.0,
                    y: 40.0,
                    w: 200.0,
                    h: 32.0,
                    group: None,
                    z: None,
                    default: Some(serde_json::json!(0.5)),
                    min: Some(0.0),
                    max: Some(1.0),
                    step: Some(0.1),
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
                MenuWidget {
                    id: "key".into(),
                    kind: MenuWidgetKind::Keybind,
                    label: "Key".into(),
                    x: 20.0,
                    y: 80.0,
                    w: 180.0,
                    h: 32.0,
                    group: None,
                    z: None,
                    default: None,
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: Some("INSERT".into()),
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
                MenuWidget {
                    id: "btn".into(),
                    kind: MenuWidgetKind::Button,
                    label: "Save".into(),
                    x: 20.0,
                    y: 120.0,
                    w: 120.0,
                    h: 32.0,
                    group: None,
                    z: None,
                    default: None,
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
                MenuWidget {
                    id: "rule".into(),
                    kind: MenuWidgetKind::Separator,
                    label: "".into(),
                    x: 20.0,
                    y: 170.0,
                    w: 300.0,
                    h: 2.0,
                    group: None,
                    z: None,
                    default: None,
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
                MenuWidget {
                    id: "heading".into(),
                    kind: MenuWidgetKind::Label,
                    label: "Heading".into(),
                    x: 20.0,
                    y: 190.0,
                    w: 200.0,
                    h: 26.0,
                    group: None,
                    z: None,
                    default: None,
                    min: None,
                    max: None,
                    step: None,
                    options: None,
                    key: None,
                    mode: None,
                    bind: None,
                    action: None,
                    color: None,
                    align: None,
                },
            ],
        };
        let text = generate(&template).unwrap();
        assert!(text.contains("ImGui::SliderFloat("));
        assert!(text.contains("Keybind w_key{0x2D, KeyMode::Hold}; // INSERT"));
        assert!(text.contains("draw_keybind(\"##key\", \"Key\", state().w_key, "));
        assert!(!text.contains("ImGui::InputText("));
        assert!(text.contains("ImGui::Button("));
        assert!(text.contains("AddRectFilled("));
        assert!(text.contains("AddLine("));
        assert!(text.contains("draw_list->AddText("));
        // The panel sorts before the controls, whatever the template order.
        let panel = text.find("AddRectFilled(").unwrap();
        let slider = text.find("ImGui::SliderFloat(").unwrap();
        assert!(panel < slider);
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
            "ImGui::Combo(\"##style\", &state().esp_style, kOptions_esp_style, 2);",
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
            "ImVec2(90.0f * scale, 30.0f * scale))) {\n            state().fire_pressed = true;\n"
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
            let start = text[..end].rfind("if (ImGui::Button(").unwrap();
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
}
