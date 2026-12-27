#pragma once

#include "projection.hpp"
#include "imgui.h"

namespace makingrest_figure {

struct FigureStyle {
    float rgba[4];  // Red, green, blue and alpha from 0 to 1. Values outside that are clamped.
    float thickness;
    bool outline = false;  // Adds a black edge around the figure's box, with the color's alpha.
};

enum StyleRole { Neutral, Friendly, Visible, Active };

// Returns the style with its red, green and blue replaced by the role's color. Alpha, thickness
// and outline are kept. An unknown role is treated as neutral.
inline FigureStyle apply_style(const FigureStyle& base, StyleRole role) {
    FigureStyle style = base;
    const auto set_rgb = [&](float r, float g, float b) {
        style.rgba[0] = r;
        style.rgba[1] = g;
        style.rgba[2] = b;
    };
    switch (role) {
        case Friendly: set_rgb(0.0f, 1.0f, 0.0f); break;  // Green
        case Visible: set_rgb(0.0f, 1.0f, 1.0f); break;   // Cyan
        case Active: set_rgb(1.0f, 0.0f, 0.0f); break;    // Red
        case Neutral:
        default: set_rgb(1.0f, 1.0f, 0.0f); break;  // Yellow
    }
    return style;
}

// Returns an opaque style in the role's color, 1 pixel thick.
inline FigureStyle make_style(StyleRole role, bool outline = false) {
    return apply_style(FigureStyle{{0.0f, 0.0f, 0.0f, 1.0f}, 1.0f, outline}, role);
}

// A line between two points, given by their positions in the point array.
struct PointLink {
    std::uint32_t from, to;
};

struct Figure {
    const float* bottom_world;       // 3 floats
    const float* top_world;          // 3 floats
    const float* row_major_matrix;   // 16 floats, laid out as project_point expects
    float display_width;
    float display_height;
    bool box;
    bool connector;

    // Optional annotations, placed around the box's rectangle whether or not the box is drawn.
    // One that is null, empty or out of range is skipped without affecting the rest.
    const float* primary_meter = nullptr;    // 0 to 1, green, next to the rectangle
    const float* secondary_meter = nullptr;  // 0 to 1, blue, to the left of the primary meter
    const char* label = nullptr;             // UTF-8, above the rectangle
    const char* scalar_text = nullptr;       // UTF-8, below the rectangle
    bool show_meters = false;
    bool show_label = false;
    bool show_scalar = false;
};

inline constexpr float kMeterWidth = 4.0f;
inline constexpr float kAnnotationGap = 2.0f;
inline constexpr ImU32 kMeterBackground = IM_COL32(16, 16, 16, 200);
inline constexpr ImU32 kPrimaryMeterFill = IM_COL32(64, 200, 96, 255);
inline constexpr ImU32 kSecondaryMeterFill = IM_COL32(72, 136, 255, 255);

inline int color_channel(float value) {
    if (value <= 0.0f) return 0;
    if (value >= 1.0f) return 255;
    return static_cast<int>(value * 255.0f + 0.5f);
}

inline bool valid_style(const FigureStyle& style) {
    for (float channel : style.rgba) {
        if (!std::isfinite(channel)) return false;
    }
    return std::isfinite(style.thickness) && style.thickness > 0.0f;
}

inline ImU32 style_color(const FigureStyle& style) {
    return IM_COL32(color_channel(style.rgba[0]), color_channel(style.rgba[1]),
                    color_channel(style.rgba[2]), color_channel(style.rgba[3]));
}

// Copies the meter's value, so the value checked is the value drawn even if the source changes.
inline bool read_meter(const float* meter, float& value) {
    if (meter == nullptr) return false;
    value = *meter;
    return std::isfinite(value) && value >= 0.0f && value <= 1.0f;
}

// Draws a vertical bar that fills from the bottom up.
inline void draw_meter(ImDrawList* draw_list, float right, float top, float bottom, float value,
                       ImU32 fill) {
    const float left = right - kMeterWidth;
    draw_list->AddRectFilled(ImVec2(left, top), ImVec2(right, bottom), kMeterBackground);
    if (value > 0.0f) {
        draw_list->AddRectFilled(ImVec2(left, bottom - (bottom - top) * value),
                                 ImVec2(right, bottom), fill);
    }
}

// Draws text over a black shadow one pixel down and right, with the same alpha as the text.
inline void draw_text(ImDrawList* draw_list, float x, float y, ImU32 color, int alpha,
                      const char* text) {
    draw_list->AddText(ImVec2(x + 1.0f, y + 1.0f), IM_COL32(0, 0, 0, alpha), text);
    draw_list->AddText(ImVec2(x, y), color, text);
}

// Draws a box around, and/or a line between, two world points on ImGui's background draw list,
// with optional meters and text. Call it between ImGui::NewFrame and ImGui::Render. Nothing is
// drawn, and ImGui isn't called, when the style is invalid, either point can't be projected, the
// top isn't above the bottom, or no enabled part is valid.
inline void draw_figure(const Figure& figure, const FigureStyle& style) {
    float primary = 0.0f;
    float secondary = 0.0f;
    const bool has_primary = figure.show_meters && read_meter(figure.primary_meter, primary);
    const bool has_secondary = figure.show_meters && read_meter(figure.secondary_meter, secondary);
    const bool has_label = figure.show_label && figure.label != nullptr && figure.label[0] != '\0';
    const bool has_scalar =
        figure.show_scalar && figure.scalar_text != nullptr && figure.scalar_text[0] != '\0';
    if (!figure.box && !figure.connector && !has_primary && !has_secondary && !has_label &&
        !has_scalar) {
        return;
    }
    if (!valid_style(style)) return;

    makingrest_projection::Vec2 bottom{};
    makingrest_projection::Vec2 top{};
    if (!makingrest_projection::project_point(figure.bottom_world, figure.row_major_matrix,
                                              figure.display_width, figure.display_height, bottom) ||
        !makingrest_projection::project_point(figure.top_world, figure.row_major_matrix,
                                              figure.display_width, figure.display_height, top)) {
        return;
    }
    // Pixel y points down, so the bottom point has the larger y.
    const float height = bottom.y - top.y;
    if (height <= 0.0f) return;

    const int alpha = color_channel(style.rgba[3]);
    const ImU32 color = style_color(style);
    const float center_x = (bottom.x + top.x) * 0.5f;
    const float half_width = height * 0.25f;
    // Half of the box's line lies outside the rectangle, so annotations start beyond it.
    const float margin = style.thickness * 0.5f + kAnnotationGap;

    ImDrawList* draw_list = ImGui::GetBackgroundDrawList();
    if (figure.box) {
        // ImGui 1.92.8 and later take thickness before flags.
        if (style.outline) {
            draw_list->AddRect(ImVec2(center_x - half_width - 1.0f, top.y - 1.0f),
                               ImVec2(center_x + half_width + 1.0f, bottom.y + 1.0f),
                               IM_COL32(0, 0, 0, alpha), 0.0f, style.thickness);
        }
        draw_list->AddRect(ImVec2(center_x - half_width, top.y),
                           ImVec2(center_x + half_width, bottom.y), color, 0.0f, style.thickness);
    }
    if (figure.connector) {
        draw_list->AddLine(ImVec2(bottom.x, bottom.y), ImVec2(top.x, top.y), color,
                           style.thickness);
    }

    // The secondary meter keeps its place when the primary one is missing, so it doesn't jump.
    const float primary_right = center_x - half_width - margin;
    if (has_primary) {
        draw_meter(draw_list, primary_right, top.y, bottom.y, primary, kPrimaryMeterFill);
    }
    if (has_secondary) {
        draw_meter(draw_list, primary_right - kMeterWidth - kAnnotationGap, top.y, bottom.y,
                   secondary, kSecondaryMeterFill);
    }
    if (has_label) {
        const ImVec2 size = ImGui::CalcTextSize(figure.label);
        draw_text(draw_list, center_x - size.x * 0.5f, top.y - margin - size.y, color, alpha,
                  figure.label);
    }
    if (has_scalar) {
        const ImVec2 size = ImGui::CalcTextSize(figure.scalar_text);
        draw_text(draw_list, center_x - size.x * 0.5f, bottom.y + margin, color, alpha,
                  figure.scalar_text);
    }
}

// Draws a line for each link whose two points both project onto the display, and skips the others.
// `world_points` holds `point_count` positions of 3 floats each. ImGui isn't called when nothing
// can be drawn.
inline void draw_links(const float* world_points, size_t point_count, const PointLink* links,
                       size_t link_count, const float* row_major_matrix, float display_width,
                       float display_height, const FigureStyle& style) {
    if (world_points == nullptr || links == nullptr || !valid_style(style)) return;

    const auto project = [&](std::uint32_t index, makingrest_projection::Vec2& output) {
        return index < point_count &&
               makingrest_projection::project_point(world_points + static_cast<size_t>(index) * 3,
                                                    row_major_matrix, display_width,
                                                    display_height, output);
    };
    const ImU32 color = style_color(style);
    ImDrawList* draw_list = nullptr;
    for (size_t i = 0; i < link_count; ++i) {
        makingrest_projection::Vec2 from{};
        makingrest_projection::Vec2 to{};
        if (!project(links[i].from, from) || !project(links[i].to, to)) continue;
        if (draw_list == nullptr) draw_list = ImGui::GetBackgroundDrawList();
        draw_list->AddLine(ImVec2(from.x, from.y), ImVec2(to.x, to.y), color, style.thickness);
    }
}

inline constexpr float kIndicatorInset = 20.0f;
inline constexpr float kIndicatorHalfSize = 7.0f;

// Draws a filled arrow pointing along `direction`, which comes from indicator_direction. The arrow
// is centered where a ray from the display's center meets a rectangle 20 pixels inside its edges.
// Nothing is drawn, and ImGui isn't called, when the direction is zero or non-finite, the style is
// invalid, or the display is too small to have that rectangle.
inline void draw_indicator(const makingrest_projection::Vec2& direction, float display_width,
                           float display_height, const FigureStyle& style) {
    if (!valid_style(style)) return;
    if (!std::isfinite(direction.x) || !std::isfinite(direction.y)) return;
    if (!std::isfinite(display_width) || !std::isfinite(display_height)) return;
    const double half_width = display_width * 0.5 - kIndicatorInset;
    const double half_height = display_height * 0.5 - kIndicatorInset;
    if (half_width <= 0.0 || half_height <= 0.0) return;
    const double length = std::sqrt(static_cast<double>(direction.x) * direction.x +
                                    static_cast<double>(direction.y) * direction.y);
    if (length <= 0.0) return;
    const double x = direction.x / length;
    const double y = direction.y / length;

    // The ray stops at whichever edge it reaches first. Comparing products avoids dividing by zero.
    const double distance = std::fabs(x) * half_height > std::fabs(y) * half_width
                                ? half_width / std::fabs(x)
                                : half_height / std::fabs(y);
    const double center_x = display_width * 0.5 + x * distance;
    const double center_y = display_height * 0.5 + y * distance;

    // Offsets are along the arrow and to its right. This order is clockwise, as ImGui expects.
    const auto corner = [&](double along, double right) {
        return ImVec2(static_cast<float>(center_x + (x * along - y * right) * kIndicatorHalfSize),
                      static_cast<float>(center_y + (y * along + x * right) * kIndicatorHalfSize));
    };
    ImGui::GetBackgroundDrawList()->AddTriangleFilled(corner(1.0, 0.0), corner(-1.0, 1.0),
                                                      corner(-1.0, -1.0), style_color(style));
}

}  // namespace makingrest_figure
