// A stand-in for the parts of ImGui 1.93.1 that the overlay's drawing helpers use. It records calls
// instead of drawing. The signatures match the real header, including thickness before flags in
// AddRect.
#pragma once

#include <cstring>
#include <string>
#include <vector>

using ImU32 = unsigned int;
using ImDrawFlags = int;

#define IM_COL32(R, G, B, A) \
    (((ImU32)(A) << 24) | ((ImU32)(B) << 16) | ((ImU32)(G) << 8) | ((ImU32)(R) << 0))

struct ImVec2 {
    float x, y;
    constexpr ImVec2(float x_, float y_) : x(x_), y(y_) {}
};

struct StubCall {
    ImVec2 a, b;
    ImU32 color;
    float rounding;
    float thickness;
    ImDrawFlags flags;
};

struct StubText {
    ImVec2 position;
    ImU32 color;
    std::string text;
};

struct StubTriangle {
    ImVec2 a, b, c;
    ImU32 color;
};

struct ImDrawList {
    std::vector<StubTriangle> triangles;
    std::vector<StubCall> rects;
    std::vector<StubCall> lines;
    std::vector<StubCall> fills;
    std::vector<StubText> texts;

    void AddLine(const ImVec2& p1, const ImVec2& p2, ImU32 col, float thickness = 1.0f,
                 ImDrawFlags flags = 0) {
        lines.push_back({p1, p2, col, 0.0f, thickness, flags});
    }
    void AddRect(const ImVec2& p_min, const ImVec2& p_max, ImU32 col, float rounding = 0.0f,
                 float thickness = 1.0f, ImDrawFlags flags = 0) {
        rects.push_back({p_min, p_max, col, rounding, thickness, flags});
    }
    void AddRectFilled(const ImVec2& p_min, const ImVec2& p_max, ImU32 col, float rounding = 0.0f,
                       ImDrawFlags flags = 0) {
        fills.push_back({p_min, p_max, col, rounding, 0.0f, flags});
    }
    void AddTriangleFilled(const ImVec2& p1, const ImVec2& p2, const ImVec2& p3, ImU32 col) {
        triangles.push_back({p1, p2, p3, col});
    }
    void AddText(const ImVec2& pos, ImU32 col, const char* text_begin,
                 const char* text_end = nullptr) {
        texts.push_back({pos, col,
                         text_end ? std::string(text_begin, text_end) : std::string(text_begin)});
    }
};

namespace imgui_stub {
// Every byte of text is this wide.
inline constexpr float kCharWidth = 7.0f;
inline constexpr float kLineHeight = 13.0f;

inline ImDrawList background;
inline int imgui_calls = 0;

inline void reset() {
    background = ImDrawList{};
    imgui_calls = 0;
}
}  // namespace imgui_stub

namespace ImGui {
inline ImDrawList* GetBackgroundDrawList() {
    ++imgui_stub::imgui_calls;
    return &imgui_stub::background;
}
inline ImVec2 CalcTextSize(const char* text, const char* text_end = nullptr,
                           bool /*hide_text_after_double_hash*/ = false,
                           float /*wrap_width*/ = -1.0f) {
    ++imgui_stub::imgui_calls;
    const std::size_t length = text_end ? static_cast<std::size_t>(text_end - text)
                                        : std::strlen(text);
    return ImVec2(static_cast<float>(length) * imgui_stub::kCharWidth, imgui_stub::kLineHeight);
}
}  // namespace ImGui
