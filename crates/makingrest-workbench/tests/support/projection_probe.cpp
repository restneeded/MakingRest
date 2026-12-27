// Checks projection.hpp and mesh_color.hpp, and figure.hpp, scene.hpp and self_test_scene.hpp
// against a recording ImGui stub. Compile as C++17 with the overlay-d3d11 template directory and
// imgui_stub on the include path. Prints one line per check and exits with 1 if any failed.
#include "projection.hpp"
#include "mesh_color.hpp"
#include "figure.hpp"
#include "scene.hpp"
#include "self_test_scene.hpp"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <limits>

using makingrest_projection::project_point;
using makingrest_projection::Vec2;

namespace {

int checks = 0;
int failures = 0;

constexpr float kWidth = 800.0f;
constexpr float kHeight = 600.0f;
constexpr float kUntouched = -12345.0f;

const float kIdentity[16] = {
    1, 0, 0, 0,
    0, 1, 0, 0,
    0, 0, 1, 0,
    0, 0, 0, 1,
};
const float kTranslation[16] = {
    1, 0, 0, 0.5f,
    0, 1, 0, -0.25f,
    0, 0, 1, 3,
    0, 0, 0, 1,
};
// Looks along +z, so clip w is world z. The x scale differs from y to catch swapped rows.
const float kPerspective[16] = {
    1.5f, 0, 0, 0,
    0, 2, 0, 0,
    0, 0, 1, -0.1f,
    0, 0, 1, 0,
};

void report(const char* name, bool passed) {
    ++checks;
    if (!passed) ++failures;
    std::printf("%s %s\n", passed ? "ok  " : "FAIL", name);
}

void expect_at(const char* name, const float* world, const float* matrix, float x, float y) {
    Vec2 out{kUntouched, kUntouched};
    const bool visible = project_point(world, matrix, kWidth, kHeight, out);
    const bool passed = visible && std::fabs(out.x - x) < 0.01f && std::fabs(out.y - y) < 0.01f;
    report(name, passed);
    if (!passed) {
        std::printf("     returned %d (%g, %g), expected (%g, %g)\n", visible, out.x, out.y, x, y);
    }
}

void expect_rejected(const char* name, const float* world, const float* matrix,
                     float width = kWidth, float height = kHeight) {
    Vec2 out{kUntouched, kUntouched};
    const bool visible = project_point(world, matrix, width, height, out);
    const bool passed = !visible && out.x == kUntouched && out.y == kUntouched;
    report(name, passed);
    if (!passed) std::printf("     returned %d (%g, %g)\n", visible, out.x, out.y);
}

using makingrest_figure::draw_figure;
using makingrest_figure::Figure;
using makingrest_figure::FigureStyle;

// With kPerspective these project to (400, 450) and (460, 150): 300 pixels tall, centered on 430.
const float kBottom[3] = {0, -1, 4};
const float kTop[3] = {0.4f, 1, 4};
const Figure kFigure{kBottom, kTop, kPerspective, kWidth, kHeight, true, true};
const FigureStyle kStyle{{1.0f, 0.5f, 0.0f, 0.25f}, 2.0f};
const ImU32 kStyleColor = IM_COL32(255, 128, 0, 64);

bool call_matches(const StubCall& call, float ax, float ay, float bx, float by, ImU32 color,
                  float thickness) {
    const auto near_to = [](float a, float b) { return std::fabs(a - b) < 0.01f; };
    return near_to(call.a.x, ax) && near_to(call.a.y, ay) && near_to(call.b.x, bx) &&
           near_to(call.b.y, by) && call.color == color && call.thickness == thickness &&
           call.rounding == 0.0f && call.flags == 0;
}

void expect_figure(const char* name, const Figure& figure, const FigureStyle& style, ImU32 color) {
    imgui_stub::reset();
    draw_figure(figure, style);
    const auto& rects = imgui_stub::background.rects;
    const auto& lines = imgui_stub::background.lines;
    bool passed = rects.size() == (figure.box ? 1u : 0u) &&
                  lines.size() == (figure.connector ? 1u : 0u) &&
                  imgui_stub::background.fills.empty() && imgui_stub::background.texts.empty();
    if (passed && figure.box) {
        passed = call_matches(rects[0], 355, 150, 505, 450, color, style.thickness);
    }
    if (passed && figure.connector) {
        passed = call_matches(lines[0], 400, 450, 460, 150, color, style.thickness);
    }
    report(name, passed);
}

// Checks that ImGui wasn't called at all, not only that nothing was drawn.
void expect_no_figure(const char* name, const Figure& figure, const FigureStyle& style = kStyle) {
    imgui_stub::reset();
    draw_figure(figure, style);
    // Every draw needs a draw list from ImGui, so no calls also means no drawing.
    report(name, imgui_stub::imgui_calls == 0);
}

const ImU32 kMeterDark = IM_COL32(16, 16, 16, 200);
const ImU32 kMeterGreen = IM_COL32(64, 200, 96, 255);
const ImU32 kMeterBlue = IM_COL32(72, 136, 255, 255);

// The annotations a figure should show. A negative meter or a null string means none.
struct Annotations {
    float primary;
    float secondary;
    const char* label;
    const char* scalar;
};

// Compares every recorded call with what kFigure's projection and kStyle's thickness should give.
void expect_annotated(const char* name, const Figure& figure, const FigureStyle& style,
                      ImU32 color, const Annotations& expected) {
    imgui_stub::reset();
    draw_figure(figure, style);
    const ImDrawList& drawn = imgui_stub::background;

    bool passed = drawn.rects.size() == (figure.box ? 1u : 0u) &&
                  drawn.lines.size() == (figure.connector ? 1u : 0u);
    if (passed && figure.box) {
        passed = call_matches(drawn.rects[0], 355, 150, 505, 450, color, style.thickness);
    }
    if (passed && figure.connector) {
        passed = call_matches(drawn.lines[0], 400, 450, 460, 150, color, style.thickness);
    }

    std::size_t fills = 0;
    const auto check_meter = [&](float value, float left, float right, ImU32 fill) {
        if (value < 0.0f) return;
        passed = passed && fills < drawn.fills.size() &&
                 call_matches(drawn.fills[fills], left, 150, right, 450, kMeterDark, 0.0f);
        ++fills;
        if (value == 0.0f) return;
        passed = passed && fills < drawn.fills.size() &&
                 call_matches(drawn.fills[fills], left, 450 - 300 * value, right, 450, fill, 0.0f);
        ++fills;
    };
    check_meter(expected.primary, 348, 352, kMeterGreen);
    check_meter(expected.secondary, 342, 346, kMeterBlue);

    std::size_t texts = 0;
    const auto check_text = [&](const char* text, float y) {
        if (text == nullptr) return;
        const float x = 430 - static_cast<float>(std::strlen(text)) * 3.5f;
        const auto text_matches = [&](float offset, ImU32 text_color) {
            if (texts >= drawn.texts.size()) return false;
            const StubText& call = drawn.texts[texts++];
            return std::fabs(call.position.x - (x + offset)) < 0.01f &&
                   std::fabs(call.position.y - (y + offset)) < 0.01f &&
                   call.color == text_color && call.text == text;
        };
        // The shadow comes first, so the text is drawn over it. It is black, with the text's alpha.
        passed = passed && text_matches(1, color & 0xFF000000u) && text_matches(0, color);
    };
    check_text(expected.label, 134);
    check_text(expected.scalar, 453);

    passed = passed && fills == drawn.fills.size() && texts == drawn.texts.size();
    report(name, passed);
}

void check_annotations(float nan, float inf) {
    const float full = 1.0f;
    const float empty = 0.0f;
    const float half = 0.5f;
    const float quarter = 0.25f;
    const char* const label = "Zo\xC3\xAB";
    const char* const scalar = "25 m";
    constexpr float none = -1.0f;

    Figure all = kFigure;
    all.primary_meter = &half;
    all.secondary_meter = &quarter;
    all.label = label;
    all.scalar_text = scalar;
    all.show_meters = all.show_label = all.show_scalar = true;

    // Drawn and positioned
    expect_annotated("annotations all", all, kStyle, kStyleColor, {half, quarter, label, scalar});
    Figure figure = all;
    figure.primary_meter = figure.secondary_meter = &full;
    expect_annotated("meters full", figure, kStyle, kStyleColor, {full, full, label, scalar});
    figure.primary_meter = figure.secondary_meter = &empty;
    expect_annotated("meters at 0 have no fill", figure, kStyle, kStyleColor,
                     {empty, empty, label, scalar});

    // Text and shadow alpha
    const FigureStyle transparent{{1.0f, 1.0f, 1.0f, 0.0f}, 2.0f};
    expect_annotated("transparent text and shadow", all, transparent, IM_COL32(255, 255, 255, 0),
                     {half, quarter, label, scalar});
    const FigureStyle opaque{{1.0f, 1.0f, 1.0f, 1.0f}, 2.0f};
    expect_annotated("opaque text and shadow", all, opaque, IM_COL32(255, 255, 255, 255),
                     {half, quarter, label, scalar});

    // Every combination of the five flags
    for (int bits = 1; bits < 32; ++bits) {
        figure = all;
        figure.box = (bits & 1) != 0;
        figure.connector = (bits & 2) != 0;
        figure.show_meters = (bits & 4) != 0;
        figure.show_label = (bits & 8) != 0;
        figure.show_scalar = (bits & 16) != 0;
        char name[64];
        std::snprintf(name, sizeof name, "flags box=%d line=%d meters=%d label=%d scalar=%d",
                      figure.box, figure.connector, figure.show_meters, figure.show_label,
                      figure.show_scalar);
        expect_annotated(name, figure, kStyle, kStyleColor,
                         {figure.show_meters ? half : none, figure.show_meters ? quarter : none,
                          figure.show_label ? label : nullptr,
                          figure.show_scalar ? scalar : nullptr});
    }
    figure = all;
    figure.box = figure.connector = false;
    figure.show_meters = figure.show_label = figure.show_scalar = false;
    expect_no_figure("annotations set, all flags off", figure);

    // An invalid annotation is skipped alone
    const float bad_meters[] = {-0.01f, 1.01f, nan, inf, -inf};
    for (const float& bad : bad_meters) {
        char name[64];
        figure = all;
        figure.primary_meter = &bad;
        std::snprintf(name, sizeof name, "primary meter = %g", bad);
        expect_annotated(name, figure, kStyle, kStyleColor, {none, quarter, label, scalar});
        figure = all;
        figure.secondary_meter = &bad;
        std::snprintf(name, sizeof name, "secondary meter = %g", bad);
        expect_annotated(name, figure, kStyle, kStyleColor, {half, none, label, scalar});
    }
    figure = all;
    figure.primary_meter = nullptr;
    expect_annotated("null primary meter", figure, kStyle, kStyleColor,
                     {none, quarter, label, scalar});
    figure = all;
    figure.secondary_meter = nullptr;
    expect_annotated("null secondary meter", figure, kStyle, kStyleColor,
                     {half, none, label, scalar});
    for (const char* missing : {static_cast<const char*>(nullptr), ""}) {
        const char* const kind = missing ? "empty" : "null";
        char name[64];
        figure = all;
        figure.label = missing;
        std::snprintf(name, sizeof name, "%s label", kind);
        expect_annotated(name, figure, kStyle, kStyleColor, {half, quarter, nullptr, scalar});
        figure = all;
        figure.scalar_text = missing;
        std::snprintf(name, sizeof name, "%s scalar text", kind);
        expect_annotated(name, figure, kStyle, kStyleColor, {half, quarter, label, nullptr});
    }

    // Everything invalid: the box and connector still draw, and without them ImGui isn't called
    figure = all;
    figure.primary_meter = &bad_meters[2];
    figure.secondary_meter = &bad_meters[1];
    figure.label = nullptr;
    figure.scalar_text = "";
    expect_annotated("all annotations invalid", figure, kStyle, kStyleColor,
                     {none, none, nullptr, nullptr});
    figure.box = figure.connector = false;
    expect_no_figure("only invalid annotations", figure);

    // Valid annotations don't draw when the figure itself can't
    const float behind[3] = {0, 0, -4};
    figure = all;
    figure.bottom_world = behind;
    expect_no_figure("annotated, bottom behind camera", figure);
    figure = all;
    figure.top_world = behind;
    expect_no_figure("annotated, top behind camera", figure);
    FigureStyle bad_style = kStyle;
    bad_style.rgba[3] = nan;
    expect_no_figure("annotated, NaN alpha", all, bad_style);
}

void check_figures(float nan, float inf) {
    // Drawn
    Figure figure = kFigure;
    expect_figure("figure box and connector", figure, kStyle, kStyleColor);
    figure.connector = false;
    expect_figure("figure box only", figure, kStyle, kStyleColor);
    figure.box = false;
    figure.connector = true;
    expect_figure("figure connector only", figure, kStyle, kStyleColor);
    const FigureStyle out_of_range{{2.0f, -1.0f, 0.5f, 1e30f}, 1.5f};
    expect_figure("figure color clamped", kFigure, out_of_range, IM_COL32(255, 0, 128, 255));

    // Disabled
    figure.connector = false;
    expect_no_figure("figure both flags off", figure);

    // Either point fails to project
    const float behind[3] = {0, 0, -4};
    const float offscreen[3] = {10, 0, 4};
    figure = kFigure;
    figure.bottom_world = behind;
    expect_no_figure("figure bottom behind camera", figure);
    figure.bottom_world = offscreen;
    expect_no_figure("figure bottom offscreen", figure);
    figure = kFigure;
    figure.top_world = behind;
    expect_no_figure("figure top behind camera", figure);
    figure.top_world = offscreen;
    expect_no_figure("figure top offscreen", figure);

    // Null pointers
    figure = kFigure;
    figure.bottom_world = nullptr;
    expect_no_figure("figure null bottom", figure);
    figure = kFigure;
    figure.top_world = nullptr;
    expect_no_figure("figure null top", figure);
    figure = kFigure;
    figure.row_major_matrix = nullptr;
    expect_no_figure("figure null matrix", figure);

    // Projected height
    figure = kFigure;
    figure.bottom_world = kTop;
    figure.top_world = kBottom;
    expect_no_figure("figure negative height", figure);
    figure.top_world = kTop;
    expect_no_figure("figure zero height", figure);

    // Display size
    figure = kFigure;
    figure.display_width = 0;
    expect_no_figure("figure zero width display", figure);
    figure = kFigure;
    figure.display_height = nan;
    expect_no_figure("figure NaN height display", figure);

    // Style
    for (float bad : {nan, inf, -inf}) {
        for (int i = 0; i < 4; ++i) {
            FigureStyle style = kStyle;
            style.rgba[i] = bad;
            char name[64];
            std::snprintf(name, sizeof name, "figure rgba[%d] = %g", i, bad);
            expect_no_figure(name, kFigure, style);
        }
    }
    for (float bad : {nan, inf, 0.0f, -1.0f}) {
        FigureStyle style = kStyle;
        style.thickness = bad;
        char name[64];
        std::snprintf(name, sizeof name, "figure thickness = %g", bad);
        expect_no_figure(name, kFigure, style);
    }
}

void check_outlines(float nan) {
    FigureStyle style = kStyle;
    style.outline = true;
    const ImU32 black = IM_COL32(0, 0, 0, 64);
    const auto& rects = imgui_stub::background.rects;
    const auto& lines = imgui_stub::background.lines;

    imgui_stub::reset();
    draw_figure(kFigure, style);
    report("outline is black, 1px larger and under the box",
           rects.size() == 2 && call_matches(rects[0], 354, 149, 506, 451, black, 2.0f) &&
               call_matches(rects[1], 355, 150, 505, 450, kStyleColor, 2.0f) &&
               lines.size() == 1 && call_matches(lines[0], 400, 450, 460, 150, kStyleColor, 2.0f));

    Figure figure = kFigure;
    figure.box = false;
    imgui_stub::reset();
    draw_figure(figure, style);
    report("outline without box draws only the connector", rects.empty() && lines.size() == 1);

    figure = kFigure;
    figure.top_world = nullptr;
    expect_no_figure("outline on invalid figure", figure, style);
    figure = kFigure;
    figure.display_width = 0;
    expect_no_figure("outline on zero width display", figure, style);
    style.rgba[0] = nan;
    expect_no_figure("outline with NaN style", kFigure, style);
}

void check_links(float nan, float inf) {
    using makingrest_figure::draw_links;
    using makingrest_figure::PointLink;

    const float points[] = {
        0,    -1, 4,   // 0: (400, 450)
        0.4f, 1,  4,   // 1: (460, 150)
        0,    0,  4,   // 2: (400, 300)
        0,    0,  -4,  // 3: behind the camera
        10,   0,  4,   // 4: offscreen
        nan,  0,  4,   // 5: non-finite
    };
    constexpr std::size_t point_count = 6;
    const auto& lines = imgui_stub::background.lines;

    // Bad links come before, between and after the good ones.
    const PointLink mixed[] = {
        {0, 3}, {0, 1}, {3, 0}, {4, 1}, {1, 4}, {5, 0}, {0, 5},
        {6, 0}, {0, 6}, {0xFFFFFFFFu, 0}, {0, 0xFFFFFFFFu}, {2, 0}, {3, 4},
    };
    imgui_stub::reset();
    draw_links(points, point_count, mixed, 13, kPerspective, kWidth, kHeight, kStyle);
    report("links draw around invalid ones",
           lines.size() == 2 && call_matches(lines[0], 400, 450, 460, 150, kStyleColor, 2.0f) &&
               call_matches(lines[1], 400, 300, 400, 450, kStyleColor, 2.0f));

    const auto expect_no_links = [&](const char* name, const float* world, std::size_t count,
                                     const PointLink* links, std::size_t link_count,
                                     const float* matrix, float width, float height,
                                     const FigureStyle& style) {
        imgui_stub::reset();
        draw_links(world, count, links, link_count, matrix, width, height, style);
        report(name, imgui_stub::imgui_calls == 0);
    };
    const PointLink good[] = {{0, 1}, {1, 2}};
    for (const PointLink& link : mixed) {
        if (link.from < 3 && link.to < 3) continue;
        char name[64];
        std::snprintf(name, sizeof name, "link %u to %u alone", link.from, link.to);
        expect_no_links(name, points, point_count, &link, 1, kPerspective, kWidth, kHeight, kStyle);
    }
    expect_no_links("links null points", nullptr, point_count, good, 2, kPerspective, kWidth,
                    kHeight, kStyle);
    expect_no_links("links null links", points, point_count, nullptr, 2, kPerspective, kWidth,
                    kHeight, kStyle);
    expect_no_links("links null matrix", points, point_count, good, 2, nullptr, kWidth, kHeight,
                    kStyle);
    expect_no_links("links zero points", points, 0, good, 2, kPerspective, kWidth, kHeight, kStyle);
    expect_no_links("links zero links", points, point_count, good, 0, kPerspective, kWidth,
                    kHeight, kStyle);
    expect_no_links("links zero width", points, point_count, good, 2, kPerspective, 0, kHeight,
                    kStyle);
    expect_no_links("links zero height", points, point_count, good, 2, kPerspective, kWidth, 0,
                    kStyle);
    FigureStyle style = kStyle;
    style.rgba[2] = nan;
    expect_no_links("links NaN style", points, point_count, good, 2, kPerspective, kWidth, kHeight,
                    style);
    style = kStyle;
    style.thickness = inf;
    expect_no_links("links infinite thickness", points, point_count, good, 2, kPerspective, kWidth,
                    kHeight, style);
}

void check_directions(float nan, float inf) {
    using makingrest_projection::indicator_direction;

    const auto expect_direction = [](const char* name, float wx, float wy, float wz,
                                     const float* matrix, float x, float y) {
        const float world[3] = {wx, wy, wz};
        Vec2 out{kUntouched, kUntouched};
        const bool found = indicator_direction(world, matrix, kWidth, kHeight, out);
        report(name, found && std::fabs(out.x - x) < 1e-5f && std::fabs(out.y - y) < 1e-5f);
    };
    const auto expect_none = [](const char* name, const float* world, const float* matrix,
                                float width = kWidth, float height = kHeight) {
        Vec2 out{kUntouched, kUntouched};
        const bool found = indicator_direction(world, matrix, width, height, out);
        report(name, !found && out.x == kUntouched && out.y == kUntouched);
    };

    const float diagonal = std::sqrt(0.5f);
    expect_direction("direction right", 3, 0, 0, kIdentity, 1, 0);
    expect_direction("direction left", -3, 0, 0, kIdentity, -1, 0);
    expect_direction("direction up", 0, 3, 0, kIdentity, 0, -1);
    expect_direction("direction down", 0, -3, 0, kIdentity, 0, 1);
    // The display is 4:3, so equal NDC offsets give a 4:3 direction.
    expect_direction("direction up right", 2, 2, 0, kIdentity, 0.8f, -0.6f);
    expect_direction("direction down left", -2, -2, 0, kIdentity, -0.8f, 0.6f);
    expect_direction("direction 45 degrees in pixels", 3, -4, 0, kIdentity, diagonal, diagonal);
    expect_direction("direction just past edge", 1.001f, 0, 0, kIdentity, 1, 0);
    expect_direction("direction in perspective", 8, 6, 4, kPerspective, 0.8f, -0.6f);
    expect_direction("direction of huge point", std::numeric_limits<float>::max(), 0, 0, kIdentity,
                     1, 0);

    const float center[3] = {0, 0, 0};
    const float corner[3] = {1, 1, 0};
    const float outside[3] = {3, 0, 0};
    const float behind[3] = {10, 0, -4};
    const float at_camera[3] = {10, 0, 0};
    expect_none("direction on screen", center, kIdentity);
    expect_none("direction on screen corner", corner, kIdentity);
    expect_none("direction behind camera", behind, kPerspective);
    expect_none("direction at camera, w = 0", at_camera, kPerspective);
    expect_none("direction null world", nullptr, kIdentity);
    expect_none("direction null matrix", outside, nullptr);
    expect_none("direction zero width", outside, kIdentity, 0, kHeight);
    expect_none("direction zero height", outside, kIdentity, kWidth, 0);
    expect_none("direction negative width", outside, kIdentity, -kWidth, kHeight);
    expect_none("direction NaN height", outside, kIdentity, kWidth, nan);
    expect_none("direction infinite width", outside, kIdentity, inf, kHeight);
    for (float bad : {nan, inf, -inf}) {
        char name[64];
        const float world[3] = {3, bad, 0};
        std::snprintf(name, sizeof name, "direction world = %g", bad);
        expect_none(name, world, kIdentity);
        float matrix[16];
        for (int i = 0; i < 16; ++i) matrix[i] = kIdentity[i];
        matrix[6] = bad;
        std::snprintf(name, sizeof name, "direction matrix = %g", bad);
        expect_none(name, outside, matrix);
    }
}

void check_indicators(float nan, float inf) {
    using makingrest_figure::draw_indicator;

    const auto& triangles = imgui_stub::background.triangles;
    const auto near_to = [](const ImVec2& p, float x, float y) {
        return std::fabs(p.x - x) < 0.01f && std::fabs(p.y - y) < 0.01f;
    };
    const auto expect_arrow = [&](const char* name, Vec2 direction, ImVec2 tip, ImVec2 right,
                                  ImVec2 left) {
        imgui_stub::reset();
        draw_indicator(direction, kWidth, kHeight, kStyle);
        report(name, triangles.size() == 1 && near_to(triangles[0].a, tip.x, tip.y) &&
                         near_to(triangles[0].b, right.x, right.y) &&
                         near_to(triangles[0].c, left.x, left.y) &&
                         triangles[0].color == kStyleColor);
    };
    expect_arrow("arrow right", {1, 0}, {787, 300}, {773, 307}, {773, 293});
    expect_arrow("arrow left", {-1, 0}, {13, 300}, {27, 293}, {27, 307});
    expect_arrow("arrow up", {0, -1}, {400, 13}, {407, 27}, {393, 27});
    expect_arrow("arrow down", {0, 1}, {400, 587}, {393, 573}, {407, 573});
    const float d = std::sqrt(0.5f);
    const float s = 7 * d;
    expect_arrow("arrow up right", {d, -d}, {680 + s, 20 - s}, {680, 20 + 2 * s}, {680 - 2 * s, 20});
    expect_arrow("arrow direction is normalized", {5, 0}, {787, 300}, {773, 307}, {773, 293});

    bool placed = true;
    for (int degrees = 0; degrees < 360; ++degrees) {
        const float angle = static_cast<float>(degrees) * 3.14159265f / 180.0f;
        const Vec2 direction{std::cos(angle), std::sin(angle)};
        imgui_stub::reset();
        draw_indicator(direction, kWidth, kHeight, kStyle);
        if (triangles.size() != 1) {
            placed = false;
            break;
        }
        const StubTriangle& t = triangles[0];
        const float base_x = (t.b.x + t.c.x) * 0.5f;
        const float base_y = (t.b.y + t.c.y) * 0.5f;
        const float across = std::fabs((t.a.x + base_x) * 0.5f - 400);
        const float down = std::fabs((t.a.y + base_y) * 0.5f - 300);
        // The center is on the inset rectangle, which is 380 by 280 from the middle.
        placed &= across < 380.01f && down < 280.01f && (across > 379.99f || down > 279.99f);
        // The arrow is 14 pixels long and points along the direction.
        placed &= std::fabs(t.a.x - base_x - 14 * direction.x) < 0.01f &&
                  std::fabs(t.a.y - base_y - 14 * direction.y) < 0.01f;
        // Positive in y-down coordinates means clockwise.
        placed &= (t.b.x - t.a.x) * (t.c.y - t.a.y) - (t.b.y - t.a.y) * (t.c.x - t.a.x) > 0;
        for (const ImVec2& p : {t.a, t.b, t.c}) {
            placed &= p.x > 0 && p.x < kWidth && p.y > 0 && p.y < kHeight;
        }
    }
    report("arrow placement at every degree", placed);

    const auto expect_no_arrow = [](const char* name, Vec2 direction, float width, float height,
                                    const FigureStyle& style) {
        imgui_stub::reset();
        draw_indicator(direction, width, height, style);
        report(name, imgui_stub::imgui_calls == 0);
    };
    expect_no_arrow("arrow zero direction", {0, 0}, kWidth, kHeight, kStyle);
    expect_no_arrow("arrow NaN x", {nan, 0}, kWidth, kHeight, kStyle);
    expect_no_arrow("arrow NaN y", {1, nan}, kWidth, kHeight, kStyle);
    expect_no_arrow("arrow infinite x", {inf, 0}, kWidth, kHeight, kStyle);
    expect_no_arrow("arrow zero width", {1, 0}, 0, kHeight, kStyle);
    expect_no_arrow("arrow zero height", {1, 0}, kWidth, 0, kStyle);
    expect_no_arrow("arrow negative width", {1, 0}, -kWidth, kHeight, kStyle);
    expect_no_arrow("arrow NaN width", {1, 0}, nan, kHeight, kStyle);
    expect_no_arrow("arrow infinite height", {1, 0}, kWidth, inf, kStyle);
    expect_no_arrow("arrow 40px display has no inset", {1, 0}, 40, 40, kStyle);
    FigureStyle style = kStyle;
    style.rgba[1] = nan;
    expect_no_arrow("arrow NaN style", {1, 0}, kWidth, kHeight, style);
    style = kStyle;
    style.thickness = 0;
    expect_no_arrow("arrow zero thickness", {1, 0}, kWidth, kHeight, style);
}

// Runs indicator_direction into draw_indicator on displays of several shapes.
void check_aspect_ratios() {
    struct Case {
        const char* name;
        float width, height;
        float ndc_x, ndc_y;      // Up and right of the center; the other quadrants are mirrored.
        float ratio_x, ratio_y;  // The expected direction before normalizing, with y up.
        float arrow_x, arrow_y;  // The expected arrow center, relative to the display's, y up.
    };
    const Case cases[] = {
        {"1:1 corner", 1000, 1000, 2, 2, 1, 1, 480, 480},
        {"4:3 corner", 800, 600, 2, 2, 4, 3, 373.3333f, 280},
        {"16:9 corner", 1920, 1080, 2, 2, 16, 9, 924.4444f, 520},
        {"64:27 corner", 2560, 1080, 2, 2, 64, 27, 1232.5926f, 520},
        {"9:16 corner", 1080, 1920, 2, 2, 9, 16, 520, 924.4444f},
        {"16:9 diagonal", 1920, 1080, 3, 4, 4, 3, 693.3333f, 520},
        {"9:16 diagonal", 1080, 1920, 4, 3, 3, 4, 520, 693.3333f},
    };
    const auto& triangles = imgui_stub::background.triangles;
    for (const Case& c : cases) {
        const float length = std::sqrt(c.ratio_x * c.ratio_x + c.ratio_y * c.ratio_y);
        for (int quadrant = 0; quadrant < 4; ++quadrant) {
            const float sx = (quadrant & 1) ? -1.0f : 1.0f;
            const float sy = (quadrant & 2) ? -1.0f : 1.0f;
            const float world[3] = {sx * c.ndc_x, sy * c.ndc_y, 0};
            Vec2 direction{};
            bool passed = makingrest_projection::indicator_direction(world, kIdentity, c.width,
                                                                     c.height, direction) &&
                          std::fabs(direction.x - sx * c.ratio_x / length) < 1e-5f &&
                          std::fabs(direction.y + sy * c.ratio_y / length) < 1e-5f;
            imgui_stub::reset();
            makingrest_figure::draw_indicator(direction, c.width, c.height, kStyle);
            passed = passed && triangles.size() == 1;
            if (passed) {
                const StubTriangle& t = triangles[0];
                const float x = t.a.x * 0.5f + (t.b.x + t.c.x) * 0.25f;
                const float y = t.a.y * 0.5f + (t.b.y + t.c.y) * 0.25f;
                passed = std::fabs(x - (c.width * 0.5f + sx * c.arrow_x)) < 0.01f &&
                         std::fabs(y - (c.height * 0.5f - sy * c.arrow_y)) < 0.01f;
            }
            char name[64];
            std::snprintf(name, sizeof name, "%s, %s %s", c.name, sy > 0 ? "up" : "down",
                          sx > 0 ? "right" : "left");
            report(name, passed);
        }
    }
}

void check_roles() {
    using namespace makingrest_figure;

    const auto style_is = [](const FigureStyle& style, float r, float g, float b, float a,
                             float thickness, bool outline) {
        return style.rgba[0] == r && style.rgba[1] == g && style.rgba[2] == b &&
               style.rgba[3] == a && style.thickness == thickness && style.outline == outline;
    };
    struct Case {
        const char* name;
        StyleRole role;
        float r, g, b;
    };
    const Case cases[] = {
        {"neutral yellow", Neutral, 1, 1, 0},
        {"friendly green", Friendly, 0, 1, 0},
        {"visible cyan", Visible, 0, 1, 1},
        {"active red", Active, 1, 0, 0},
    };
    const FigureStyle base{{0.2f, 0.3f, 0.4f, 0.25f}, 3.5f, true};
    const FigureStyle plain_base{{0.2f, 0.3f, 0.4f, 0.0f}, 0.5f, false};
    for (const Case& c : cases) {
        char name[64];
        std::snprintf(name, sizeof name, "make_style %s", c.name);
        report(name, style_is(make_style(c.role), c.r, c.g, c.b, 1, 1, false) &&
                         style_is(make_style(c.role, true), c.r, c.g, c.b, 1, 1, true));
        std::snprintf(name, sizeof name, "apply_style %s", c.name);
        report(name, style_is(apply_style(base, c.role), c.r, c.g, c.b, 0.25f, 3.5f, true) &&
                         style_is(apply_style(plain_base, c.role), c.r, c.g, c.b, 0, 0.5f, false));
    }
    report("apply_style leaves its base alone", style_is(base, 0.2f, 0.3f, 0.4f, 0.25f, 3.5f, true));
    expect_figure("figure drawn with active style", kFigure, make_style(Active),
                  IM_COL32(255, 0, 0, 255));
}

// How many of each primitive a scene drew, and how often it called ImGui.
struct Counts {
    std::size_t rects, lines, fills, texts, triangles;
    int imgui_calls;
};

void expect_scene(const char* name, const makingrest_figure::Scene& scene, const Counts& expected) {
    imgui_stub::reset();
    makingrest_figure::draw_scene(scene);
    const ImDrawList& drawn = imgui_stub::background;
    const Counts got{drawn.rects.size(), drawn.lines.size(),     drawn.fills.size(),
                     drawn.texts.size(), drawn.triangles.size(), imgui_stub::imgui_calls};
    const bool passed = got.rects == expected.rects && got.lines == expected.lines &&
                        got.fills == expected.fills && got.texts == expected.texts &&
                        got.triangles == expected.triangles &&
                        got.imgui_calls == expected.imgui_calls;
    report(name, passed);
    if (!passed) {
        std::printf("     rects %zu, lines %zu, fills %zu, texts %zu, triangles %zu, calls %d\n",
                    got.rects, got.lines, got.fills, got.texts, got.triangles, got.imgui_calls);
    }
}

void check_scenes(float nan, float inf) {
    using namespace makingrest_figure;

    const float half = 0.5f;
    const float behind[3] = {0, 0, -4};
    const float outside_bottom[3] = {10, -1, 4};
    const float outside_top[3] = {10, 1, 4};
    const float broken[3] = {nan, 0, 4};
    const float points[] = {
        0,    -1, 4,   // 0: (400, 450)
        0.4f, 1,  4,   // 1: (460, 150)
        0,    0,  4,   // 2: (400, 300)
        0,    0,  -4,  // 3: behind the camera
    };
    const PointLink good[] = {{0, 1}, {2, 0}};
    const PointLink half_bad[] = {{3, 0}, {0, 1}, {0, 9}};

    // Each valid figure has an invalid one before it, and 5 to 7 are each only partly valid.
    const SceneFigure mixed[] = {
        // 0: no bottom point
        {nullptr, kTop, Neutral, &half, &half, "lost", "lost"},
        // 1: box, primary meter, label and one of its three links
        {kBottom, kTop, Visible, &half, nullptr, "near", nullptr, points, 4, half_bad, 3},
        // 2: behind the camera, which also means no arrow
        {behind, behind, Active, &half, &half, "lost", "lost"},
        // 3: off screen, so only an arrow
        {outside_bottom, outside_top, Active, &half, &half, "lost", "lost"},
        // 4: not finite
        {broken, kTop, Neutral, &half, &half, "lost", "lost"},
        // 5: box and scalar text, with a bad meter and an empty label
        {kBottom, kTop, Friendly, &nan, nullptr, "", "far"},
        // 6: upside down, so only its two links
        {kTop, kBottom, Neutral, &half, &half, "lost", "lost", points, 4, good, 2},
        // 7: no points of its own, so only its two links
        {nullptr, nullptr, Active, nullptr, nullptr, nullptr, nullptr, points, 4, good, 2},
    };
    constexpr std::size_t count = sizeof mixed / sizeof mixed[0];
    const Counts nothing{0, 0, 0, 0, 0, 0};
    const Counts all{2, 5, 2, 4, 1, 8};
    const Counts alone[count] = {
        nothing, {1, 1, 2, 2, 0, 3}, nothing,           {0, 0, 0, 0, 1, 1},
        nothing, {1, 0, 0, 2, 0, 2}, {0, 2, 0, 0, 0, 1}, {0, 2, 0, 0, 0, 1},
    };

    Scene scene{kPerspective, kWidth, kHeight, mixed, count};
    scene.style = {{0.0f, 0.0f, 0.0f, 0.25f}, 2.0f};
    expect_scene("scene mixed", scene, all);

    // What the mixed scene drew, in order and in each role's color.
    const ImU32 yellow = IM_COL32(255, 255, 0, 64);
    const ImU32 green = IM_COL32(0, 255, 0, 64);
    const ImU32 cyan = IM_COL32(0, 255, 255, 64);
    const ImU32 red = IM_COL32(255, 0, 0, 64);
    const ImDrawList drawn = imgui_stub::background;
    report("scene boxes",
           drawn.rects.size() == 2 && call_matches(drawn.rects[0], 355, 150, 505, 450, cyan, 2) &&
               call_matches(drawn.rects[1], 355, 150, 505, 450, green, 2));
    report("scene links",
           drawn.lines.size() == 5 && call_matches(drawn.lines[0], 400, 450, 460, 150, cyan, 2) &&
               call_matches(drawn.lines[1], 400, 450, 460, 150, yellow, 2) &&
               call_matches(drawn.lines[2], 400, 300, 400, 450, yellow, 2) &&
               call_matches(drawn.lines[3], 400, 450, 460, 150, red, 2) &&
               call_matches(drawn.lines[4], 400, 300, 400, 450, red, 2));
    report("scene meter",
           drawn.fills.size() == 2 &&
               call_matches(drawn.fills[0], 348, 150, 352, 450, kMeterDark, 0) &&
               call_matches(drawn.fills[1], 348, 300, 352, 450, kMeterGreen, 0));
    report("scene texts", drawn.texts.size() == 4 && drawn.texts[1].text == "near" &&
                              drawn.texts[1].color == cyan && drawn.texts[3].text == "far" &&
                              drawn.texts[3].color == green);
    report("scene arrow", drawn.triangles.size() == 1 &&
                              std::fabs(drawn.triangles[0].a.x - 787) < 0.01f &&
                              std::fabs(drawn.triangles[0].a.y - 300) < 0.01f &&
                              drawn.triangles[0].color == red);

    char name[64];
    for (std::size_t i = 0; i < count; ++i) {
        scene.figures = &mixed[i];
        scene.figure_count = 1;
        std::snprintf(name, sizeof name, "scene figure %zu alone", i);
        expect_scene(name, scene, alone[i]);
    }

    // The same figures draw wherever the invalid ones are.
    SceneFigure rotated[count];
    std::copy(mixed, mixed + count, rotated);
    scene.figures = rotated;
    scene.figure_count = count;
    for (std::size_t i = 1; i < count; ++i) {
        std::rotate(rotated, rotated + 1, rotated + count);
        std::snprintf(name, sizeof name, "scene starting at figure %zu", i);
        expect_scene(name, scene, all);
    }

    // Each switch removes only its own part.
    scene.figures = mixed;
    const auto expect_with = [&](const char* label, bool Scene::*flag, bool value,
                                 const Counts& expected) {
        Scene changed = scene;
        changed.*flag = value;
        expect_scene(label, changed, expected);
    };
    // Figures 1 and 5 still have a meter or text, so they still ask for the draw list.
    expect_with("scene without boxes", &Scene::box, false, {0, 5, 2, 4, 1, 8});
    expect_with("scene with connectors", &Scene::connector, true, {2, 7, 2, 4, 1, 8});
    expect_with("scene without meters", &Scene::show_meters, false, {2, 5, 0, 4, 1, 8});
    expect_with("scene without labels", &Scene::show_label, false, {2, 5, 2, 2, 1, 7});
    expect_with("scene without scalar text", &Scene::show_scalar, false, {2, 5, 2, 2, 1, 7});
    expect_with("scene without links", &Scene::show_links, false, {2, 0, 2, 4, 1, 5});
    expect_with("scene without indicators", &Scene::show_indicators, false, {2, 5, 2, 4, 0, 7});

    Scene changed = scene;
    changed.style.outline = true;
    expect_scene("scene with outlines", changed, {4, 5, 2, 4, 1, 8});
    changed = scene;
    changed.style.rgba[0] = nan;  // The role replaces it.
    expect_scene("scene style's own color is unused", changed, all);

    // Nothing to draw: ImGui isn't called.
    const SceneFigure invalid[] = {mixed[0], mixed[2], mixed[4]};
    changed = scene;
    changed.figures = invalid;
    changed.figure_count = 3;
    expect_scene("scene of only invalid figures", changed, nothing);
    changed = scene;
    changed.figures = nullptr;
    expect_scene("scene null figures", changed, nothing);
    changed = scene;
    changed.figure_count = 0;
    expect_scene("scene zero figures", changed, nothing);
    changed = scene;
    changed.row_major_matrix = nullptr;
    expect_scene("scene null matrix", changed, nothing);
    changed = scene;
    changed.display_width = 0;
    expect_scene("scene zero width", changed, nothing);
    changed = scene;
    changed.display_height = inf;
    expect_scene("scene infinite height", changed, nothing);
    changed = scene;
    changed.style.rgba[3] = nan;
    expect_scene("scene NaN alpha", changed, nothing);
    changed = scene;
    changed.style.thickness = 0;
    expect_scene("scene zero thickness", changed, nothing);

    // The middle of two points near the float limit is still found.
    const float largest = std::numeric_limits<float>::max();
    const float huge_bottom[3] = {largest, -1, 4};
    const float huge_top[3] = {largest, 1, 4};
    const SceneFigure huge{huge_bottom, huge_top};
    changed = scene;
    changed.figures = &huge;
    changed.figure_count = 1;
    expect_scene("scene arrow to a huge position", changed, {0, 0, 0, 0, 1, 1});
}

struct ColorLog {
    int calls = 0;
    makingrest_mesh_color::Color last{};
};

void log_color(void* context, makingrest_mesh_color::Color color) {
    ColorLog* log = static_cast<ColorLog*>(context);
    ++log->calls;
    log->last = color;
}

int null_context_calls = 0;

void count_null_context(void* context, makingrest_mesh_color::Color) {
    if (context == nullptr) ++null_context_calls;
}

void check_mesh_colors(float nan, float inf) {
    using namespace makingrest_mesh_color;

    // Values above 1 check that colors aren't clamped.
    const MeshAppearance appearance{{0.1f, 0.2f, 1.5f, 0.5f}, {0.6f, 0.7f, 0.8f, 1.0f}};
    const auto color_is = [](const Color& color, const Color& rgb, float alpha) {
        return color.r == rgb.r && color.g == rgb.g && color.b == rgb.b && color.a == alpha;
    };

    struct Case {
        const char* name;
        float opacity;
        float factor;
    };
    const Case cases[] = {
        {"opacity 1", 1, 1},          {"opacity 0.5", 0.5f, 0.5f}, {"opacity 0", 0, 0},
        {"opacity -2 clamps", -2, 0}, {"opacity 3 clamps", 3, 1},
    };
    report("mesh default opacity",
           color_is(appearance_for(appearance, true), appearance.visible, 0.5f) &&
               color_is(appearance_for(appearance, false), appearance.occluded, 1.0f));
    for (const Case& c : cases) {
        for (bool visible : {true, false}) {
            const Color& source = visible ? appearance.visible : appearance.occluded;
            const float alpha = source.a * c.factor;
            ColorLog log;
            const bool applied = apply_appearance(&log, log_color, appearance, visible, c.opacity);
            char name[64];
            std::snprintf(name, sizeof name, "mesh %s, %s", visible ? "visible" : "occluded",
                          c.name);
            report(name, color_is(appearance_for(appearance, visible, c.opacity), source, alpha) &&
                             applied && log.calls == 1 && color_is(log.last, source, alpha));
        }
    }

    ColorLog repeated;
    for (int i = 0; i < 5; ++i) apply_appearance(&repeated, log_color, appearance, i % 2 == 0);
    report("mesh callback runs once per call",
           repeated.calls == 5 && color_is(repeated.last, appearance.visible, 0.5f));

    // Any bad channel in either color blocks both branches.
    for (float bad : {nan, inf, -inf}) {
        ColorLog log;
        bool rejected = true;
        for (int i = 0; i < 8; ++i) {
            MeshAppearance broken = appearance;
            Color& color = i < 4 ? broken.visible : broken.occluded;
            float* const channels[] = {&color.r, &color.g, &color.b, &color.a};
            *channels[i % 4] = bad;
            rejected &= !apply_appearance(&log, log_color, broken, true);
            rejected &= !apply_appearance(&log, log_color, broken, false);
        }
        char name[64];
        std::snprintf(name, sizeof name, "mesh %g in each channel, no callback", bad);
        report(name, rejected && log.calls == 0);

        rejected = !apply_appearance(&log, log_color, appearance, true, bad) &&
                   !apply_appearance(&log, log_color, appearance, false, bad);
        const Color result = appearance_for(appearance, true, bad);
        std::snprintf(name, sizeof name, "mesh opacity %g, no callback", bad);
        report(name, rejected && log.calls == 0 && std::isnan(result.a) &&
                         result.r == appearance.visible.r);
    }

    report("mesh null callback", !apply_appearance(nullptr, nullptr, appearance, true));
    report("mesh null context is passed on",
           apply_appearance(nullptr, count_null_context, appearance, true) &&
               null_context_calls == 1);
}

// Checks everything the self-test draws. Positions are pixels from the display's center, except for
// the arrow's, and match the table in the template's README.md.
void check_self_test() {
    using namespace makingrest_self_test;

    const ImU32 black = IM_COL32(0, 0, 0, 255);
    const ImU32 yellow = IM_COL32(255, 255, 0, 255);
    const ImU32 green = IM_COL32(0, 255, 0, 255);
    const ImU32 cyan = IM_COL32(0, 255, 255, 255);
    const ImU32 red = IM_COL32(255, 0, 0, 255);
    const ImU32 orange = IM_COL32(255, 128, 0, 255);
    const ImU32 purple = IM_COL32(128, 0, 255, 255);

    struct Shape {
        float ax, ay, bx, by;
        ImU32 color;
    };
    const Shape boxes[] = {
        {-275, -150, -125, 150, cyan}, {150, -100, 250, 100, green}, {-185, 195, -135, 295, yellow},
        {-25, 195, 25, 295, yellow},   {135, 195, 185, 295, yellow},
    };
    const Shape lines[] = {
        {-200, -120, -200, -80, cyan}, {-200, -80, -200, 20, cyan},  {-200, -80, -250, -20, cyan},
        {-200, -80, -150, -20, cyan},  {-200, 20, -240, 140, cyan}, {-200, 20, -160, 140, cyan},
    };
    const Shape fills[] = {
        {-282, -150, -278, 150, kMeterDark}, {-282, -75, -278, 150, kMeterGreen},
        {-288, -150, -284, 150, kMeterDark}, {-288, 30, -284, 150, kMeterBlue},
        {143, -100, 147, 100, kMeterDark},   {143, 50, 147, 100, kMeterGreen},
    };
    struct Text {
        const char* text;
        float middle, top;
        ImU32 color;
    };
    const Text texts[] = {
        {"SELF-TEST NEAR", -200, -166, cyan},     {"75 / 40", -200, 153, cyan},
        {"SELF-TEST FAR", 200, -116, green},      {"25", 200, 103, green},
        {"SELF-TEST VISIBLE", -160, 179, yellow}, {"SELF-TEST OCCLUDED", 0, 179, yellow},
        {"SELF-TEST UNKNOWN", 160, 179, yellow},
    };
    struct Mesh {
        float middle;
        ImU32 color;
    };
    const Mesh meshes[] = {{-160, orange}, {0, purple}};  // Nothing at 160, the unknown one.

    const float displays[][2] = {{800, 600},   {1280, 720},  {1920, 1080},
                                 {2560, 1440}, {3440, 1440}, {1080, 1920}};
    for (const auto& display : displays) {
        const float x = display[0] * 0.5f;
        const float y = display[1] * 0.5f;
        imgui_stub::reset();
        draw(display[0], display[1]);
        const ImDrawList& drawn = imgui_stub::background;
        const auto check = [&](const char* part, bool passed) {
            char name[64];
            std::snprintf(name, sizeof name, "self-test %gx%g %s", display[0], display[1], part);
            report(name, passed);
        };
        const auto at = [&](const ImVec2& p, float px, float py) {
            return std::fabs(p.x - (x + px)) < 0.01f && std::fabs(p.y - (y + py)) < 0.01f;
        };
        const auto shape_is = [&](const StubCall& call, const Shape& s, float grow, ImU32 color,
                                  float thickness) {
            return call_matches(call, x + s.ax - grow, y + s.ay - grow, x + s.bx + grow,
                                y + s.by + grow, color, thickness);
        };

        // Near: 2 draw lists and 2 texts. Far: 1 and 2. The arrow: 1. Each mesh's box and label: 2.
        // Each of the two appearance callbacks: 1.
        check("ImGui calls", imgui_stub::imgui_calls == 16);

        bool passed = drawn.rects.size() == 10;
        for (std::size_t i = 0; passed && i < 5; ++i) {
            passed = shape_is(drawn.rects[i * 2], boxes[i], 1, black, 2) &&
                     shape_is(drawn.rects[i * 2 + 1], boxes[i], 0, boxes[i].color, 2);
        }
        check("boxes", passed);

        passed = drawn.lines.size() == 6;
        for (std::size_t i = 0; passed && i < 6; ++i) {
            passed = shape_is(drawn.lines[i], lines[i], 0, lines[i].color, 2);
        }
        check("skeleton", passed);

        passed = drawn.fills.size() == 6;
        for (std::size_t i = 0; passed && i < 6; ++i) {
            passed = shape_is(drawn.fills[i], fills[i], 0, fills[i].color, 0);
        }
        check("meters", passed);

        passed = drawn.texts.size() == 14;
        for (std::size_t i = 0; passed && i < 7; ++i) {
            const Text& t = texts[i];
            const float left = t.middle - static_cast<float>(std::strlen(t.text)) * 3.5f;
            const StubText& shadow = drawn.texts[i * 2];
            const StubText& text = drawn.texts[i * 2 + 1];
            passed = shadow.text == t.text && shadow.color == black &&
                     at(shadow.position, left + 1, t.top + 1) && text.text == t.text &&
                     text.color == t.color && at(text.position, left, t.top);
        }
        check("text", passed);

        // The arrow, then two triangles for each mesh whose visibility is known.
        passed = drawn.triangles.size() == 5 && drawn.triangles[0].color == red &&
                 at(drawn.triangles[0].a, x - 13, 0) && at(drawn.triangles[0].b, x - 27, 7) &&
                 at(drawn.triangles[0].c, x - 27, -7);
        for (std::size_t i = 0; passed && i < 2; ++i) {
            const Mesh& m = meshes[i];
            const StubTriangle& upper = drawn.triangles[1 + i * 2];
            const StubTriangle& lower = drawn.triangles[2 + i * 2];
            passed = upper.color == m.color && lower.color == m.color &&
                     at(upper.a, m.middle, 200) && at(upper.b, m.middle + 20, 245) &&
                     at(upper.c, m.middle - 20, 245) && at(lower.a, m.middle, 290) &&
                     at(lower.b, m.middle - 20, 245) && at(lower.c, m.middle + 20, 245);
        }
        check("arrow and meshes", passed);
    }

    // The appearance callback runs once for each known visibility and never for an unknown one.
    const auto color_is = [](const makingrest_mesh_color::Color& a,
                             const makingrest_mesh_color::Color& b) {
        return a.r == b.r && a.g == b.g && a.b == b.b && a.a == b.a;
    };
    ColorLog visible, occluded, unknown;
    report("self-test visible item, one callback",
           kMeshItems[0].visibility.state == Visibility::Visible &&
               apply_item(kMeshItems[0], &visible, log_color) && visible.calls == 1 &&
               color_is(visible.last, kMeshAppearance.visible));
    report("self-test occluded item, one callback",
           kMeshItems[1].visibility.state == Visibility::Occluded &&
               apply_item(kMeshItems[1], &occluded, log_color) && occluded.calls == 1 &&
               color_is(occluded.last, kMeshAppearance.occluded));
    report("self-test visible and occluded colors differ", !color_is(visible.last, occluded.last));
    report("self-test unknown item, no callback",
           kMeshItems[2].visibility.state == Visibility::Unknown &&
               !apply_item(kMeshItems[2], &unknown, log_color) && unknown.calls == 0);
    ColorLog stale;
    bool applied = false;
    for (MeshItem item : kMeshItems) {
        item.visibility.generation = kGeneration + 1;
        applied = apply_item(item, &stale, log_color) || applied;
    }
    report("self-test stale items, no callback", !applied && stale.calls == 0);

    imgui_stub::reset();
    draw(0, 600);
    draw(800, 0);
    report("self-test empty display", imgui_stub::imgui_calls == 0);
}

}  // namespace

int main() {
    const float nan = std::numeric_limits<float>::quiet_NaN();
    const float inf = std::numeric_limits<float>::infinity();
    const float largest = std::numeric_limits<float>::max();
    const float origin[3] = {0, 0, 0};

    // Identity
    expect_at("identity center", origin, kIdentity, 400, 300);
    const float upper_right[3] = {0.5f, 0.5f, 0};
    expect_at("identity +y is up", upper_right, kIdentity, 600, 150);
    const float top_left[3] = {-1, 1, 0};
    expect_at("identity top left edge", top_left, kIdentity, 0, 0);
    const float bottom_right[3] = {1, -1, 0};
    expect_at("identity bottom right edge", bottom_right, kIdentity, 800, 600);

    // Translation
    expect_at("translation of origin", origin, kTranslation, 600, 375);
    const float cancels[3] = {-0.5f, 0.25f, 0};
    expect_at("translation cancelled", cancels, kTranslation, 400, 300);

    // Perspective
    const float near_point[3] = {1, 1, 4};
    expect_at("perspective near", near_point, kPerspective, 550, 150);
    const float far_point[3] = {1, 1, 8};
    expect_at("perspective far", far_point, kPerspective, 475, 225);

    // Behind the camera
    const float behind[3] = {0, 0, -4};
    expect_rejected("behind camera", behind, kPerspective);
    expect_rejected("at camera, w = 0", origin, kPerspective);
    const float at_limit[3] = {0, 0, 0.00005f};
    expect_rejected("w below 0.0001", at_limit, kPerspective);
    const float past_limit[3] = {0, 0, 0.001f};
    expect_at("w just above 0.0001", past_limit, kPerspective, 400, 300);

    // Non-finite input, in every position
    const float bad_values[3] = {nan, inf, -inf};
    bool world_rejected = true;
    bool matrix_rejected = true;
    for (float bad : bad_values) {
        for (int i = 0; i < 3; ++i) {
            float world[3] = {0, 0, 0};
            world[i] = bad;
            Vec2 out{};
            world_rejected &= !project_point(world, kIdentity, kWidth, kHeight, out);
        }
        for (int i = 0; i < 16; ++i) {
            float matrix[16];
            for (int j = 0; j < 16; ++j) matrix[j] = kIdentity[j];
            matrix[i] = bad;
            Vec2 out{};
            matrix_rejected &= !project_point(origin, matrix, kWidth, kHeight, out);
        }
    }
    report("NaN/inf in each world element", world_rejected);
    report("NaN/inf in each matrix element", matrix_rejected);
    expect_rejected("NaN width", origin, kIdentity, nan, kHeight);
    expect_rejected("NaN height", origin, kIdentity, kWidth, nan);
    expect_rejected("infinite width", origin, kIdentity, inf, kHeight);
    expect_rejected("infinite height", origin, kIdentity, kWidth, inf);

    // Clip x and w both exceed the float range here, but their ratio is 0.5.
    const float huge_world[3] = {0, 0, largest};
    const float huge_matrix[16] = {
        0, 0, largest / 2, 0,
        0, 0, 0, 0,
        0, 0, 0, 0,
        0, 0, largest, 0,
    };
    expect_at("finite input beyond float range", huge_world, huge_matrix, 600, 300);

    // Display size
    expect_rejected("zero width", origin, kIdentity, 0, kHeight);
    expect_rejected("zero height", origin, kIdentity, kWidth, 0);
    expect_rejected("negative width", origin, kIdentity, -kWidth, kHeight);
    expect_rejected("negative height", origin, kIdentity, kWidth, -kHeight);

    // Offscreen
    const float left[3] = {-1.01f, 0, 0};
    expect_rejected("offscreen left", left, kIdentity);
    const float right[3] = {1.01f, 0, 0};
    expect_rejected("offscreen right", right, kIdentity);
    const float above[3] = {0, 1.01f, 0};
    expect_rejected("offscreen above", above, kIdentity);
    const float below[3] = {0, -1.01f, 0};
    expect_rejected("offscreen below", below, kIdentity);
    const float wide[3] = {10, 0, 4};
    expect_rejected("offscreen in perspective", wide, kPerspective);

    // Null pointers
    expect_rejected("null world", nullptr, kIdentity);
    expect_rejected("null matrix", origin, nullptr);

    check_figures(nan, inf);
    check_annotations(nan, inf);
    check_outlines(nan);
    check_links(nan, inf);
    check_directions(nan, inf);
    check_indicators(nan, inf);
    check_aspect_ratios();
    check_roles();
    check_scenes(nan, inf);
    check_mesh_colors(nan, inf);
    check_self_test();

    std::printf("%d checks, %d failed\n", checks, failures);
    return failures == 0 ? 0 : 1;
}
