#pragma once

#include "figure.hpp"

namespace makingrest_figure {

// One figure of a Scene. Everything but the two points and the role is optional, and a part that
// is null, empty or out of range is skipped without affecting the rest.
struct SceneFigure {
    const float* bottom_world;  // 3 floats
    const float* top_world;     // 3 floats
    StyleRole role = Neutral;

    const float* primary_meter = nullptr;    // 0 to 1
    const float* secondary_meter = nullptr;  // 0 to 1
    const char* label = nullptr;             // UTF-8
    const char* scalar_text = nullptr;       // UTF-8

    // The skeleton: `point_count` positions of 3 floats each, and the lines between them.
    const float* points = nullptr;
    size_t point_count = 0;
    const PointLink* links = nullptr;
    size_t link_count = 0;
};

// A frame's figures, with the camera, display and settings they share.
struct Scene {
    const float* row_major_matrix;  // 16 floats, laid out as project_point expects
    float display_width;
    float display_height;
    const SceneFigure* figures;
    size_t figure_count;

    // Each figure is drawn in this style with its role's color, so only alpha, thickness and
    // outline matter here.
    FigureStyle style = {{0.0f, 0.0f, 0.0f, 1.0f}, 1.0f};
    bool box = true;
    bool connector = false;
    bool show_meters = true;
    bool show_label = true;
    bool show_scalar = true;
    bool show_links = true;
    bool show_indicators = true;  // An arrow for each figure whose middle is off screen.
};

// Finds the point halfway between a figure's two points. Returns false when either is null.
inline bool scene_figure_middle(const SceneFigure& figure, float middle[3]) {
    if (figure.bottom_world == nullptr || figure.top_world == nullptr) return false;
    for (int i = 0; i < 3; ++i) {
        // Halving first keeps the sum of two large values finite.
        middle[i] = figure.bottom_world[i] * 0.5f + figure.top_world[i] * 0.5f;
    }
    return true;
}

// Draws every figure in order, each with its skeleton, or with an arrow at the display's edge when
// it is off screen. Call it between ImGui::NewFrame and ImGui::Render.
//
// Figures are independent, and so are the parts of one: whatever can't be drawn is skipped alone.
// ImGui isn't called when nothing can be drawn. A figure behind the camera gets no arrow.
inline void draw_scene(const Scene& scene) {
    if (scene.figures == nullptr) return;
    for (size_t i = 0; i < scene.figure_count; ++i) {
        const SceneFigure& item = scene.figures[i];
        const FigureStyle style = apply_style(scene.style, item.role);

        Figure figure{item.bottom_world,   item.top_world,       scene.row_major_matrix,
                      scene.display_width, scene.display_height, scene.box,
                      scene.connector};
        figure.primary_meter = item.primary_meter;
        figure.secondary_meter = item.secondary_meter;
        figure.label = item.label;
        figure.scalar_text = item.scalar_text;
        figure.show_meters = scene.show_meters;
        figure.show_label = scene.show_label;
        figure.show_scalar = scene.show_scalar;
        draw_figure(figure, style);

        if (scene.show_links) {
            draw_links(item.points, item.point_count, item.links, item.link_count,
                       scene.row_major_matrix, scene.display_width, scene.display_height, style);
        }

        float middle[3];
        makingrest_projection::Vec2 direction{};
        if (scene.show_indicators && scene_figure_middle(item, middle) &&
            makingrest_projection::indicator_direction(middle, scene.row_major_matrix,
                                                       scene.display_width, scene.display_height,
                                                       direction)) {
            draw_indicator(direction, scene.display_width, scene.display_height, style);
        }
    }
}

}  // namespace makingrest_figure
