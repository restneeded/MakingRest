#pragma once

// The fixed scene that self_test.cpp draws. It is only for the self-test, so overlay.hpp doesn't
// include it. README.md lists what is drawn and where; keep the two in step.
#include "mesh_color.hpp"
#include "scene.hpp"
#include "visibility.hpp"

namespace makingrest_self_test {

using makingrest_figure::PointLink;
using makingrest_figure::SceneFigure;

// The camera looks along +z. A point lands kFocal * x / z pixels right of the display's center and
// kFocal * y / z pixels above it, so pixel offsets are the same on every display.
inline constexpr float kFocal = 500.0f;

// 5 units away, so 1 unit is 100 pixels.
inline constexpr float kNearBottom[3] = {-2.0f, -1.5f, 5.0f};
inline constexpr float kNearTop[3] = {-2.0f, 1.5f, 5.0f};
inline constexpr float kNearPrimary = 0.75f;
inline constexpr float kNearSecondary = 0.4f;
inline constexpr float kNearPoints[] = {
    -2.0f, 1.2f,  5.0f,  // 0: head
    -2.0f, 0.8f,  5.0f,  // 1: neck
    -2.0f, -0.2f, 5.0f,  // 2: hips
    -2.5f, 0.2f,  5.0f,  // 3: left hand
    -1.5f, 0.2f,  5.0f,  // 4: right hand
    -2.4f, -1.4f, 5.0f,  // 5: left foot
    -1.6f, -1.4f, 5.0f,  // 6: right foot
};
inline constexpr PointLink kNearLinks[] = {{0, 1}, {1, 2}, {1, 3}, {1, 4}, {2, 5}, {2, 6}};

// 10 units away, so 1 unit is 50 pixels.
inline constexpr float kFarBottom[3] = {4.0f, -2.0f, 10.0f};
inline constexpr float kFarTop[3] = {4.0f, 2.0f, 10.0f};
inline constexpr float kFarPrimary = 0.25f;

// 100,000 pixels right of the center, and level with it.
inline constexpr float kOutsideBottom[3] = {1000.0f, -1.0f, 5.0f};
inline constexpr float kOutsideTop[3] = {1000.0f, 1.0f, 5.0f};

// Three copies of one mesh, 5 units away and below the other figures.
inline constexpr float kVisibleBottom[3] = {-1.6f, -2.95f, 5.0f};
inline constexpr float kVisibleTop[3] = {-1.6f, -1.95f, 5.0f};
inline constexpr float kOccludedBottom[3] = {0.0f, -2.95f, 5.0f};
inline constexpr float kOccludedTop[3] = {0.0f, -1.95f, 5.0f};
inline constexpr float kUnknownBottom[3] = {1.6f, -2.95f, 5.0f};
inline constexpr float kUnknownTop[3] = {1.6f, -1.95f, 5.0f};

// The meshes' boxes all have the same role, so only the appearance tells the meshes apart.
inline constexpr SceneFigure kFigures[] = {
    {kNearBottom, kNearTop, makingrest_figure::Visible, &kNearPrimary, &kNearSecondary,
     "SELF-TEST NEAR", "75 / 40", kNearPoints, 7, kNearLinks, 6},
    {kFarBottom, kFarTop, makingrest_figure::Friendly, &kFarPrimary, nullptr, "SELF-TEST FAR",
     "25"},
    {kOutsideBottom, kOutsideTop, makingrest_figure::Active},
    {kVisibleBottom, kVisibleTop, makingrest_figure::Neutral, nullptr, nullptr,
     "SELF-TEST VISIBLE"},
    {kOccludedBottom, kOccludedTop, makingrest_figure::Neutral, nullptr, nullptr,
     "SELF-TEST OCCLUDED"},
    {kUnknownBottom, kUnknownTop, makingrest_figure::Neutral, nullptr, nullptr,
     "SELF-TEST UNKNOWN"},
};
inline constexpr size_t kFigureCount = sizeof kFigures / sizeof kFigures[0];

using makingrest::visibility::Visibility;

struct MeshItem {
    const float* origin;  // 3 floats, added to each of the mesh's vertices
    makingrest::visibility::VisibilitySample visibility;
};

// The samples are fixed, so they all belong to one generation and have no age limit.
inline constexpr std::uint64_t kGeneration = 1;
inline constexpr makingrest::visibility::Freshness kFreshness = {kGeneration, 0, 0};

inline constexpr MeshItem kMeshItems[] = {
    {kVisibleBottom, {Visibility::Visible, kGeneration, 0}},
    {kOccludedBottom, {Visibility::Occluded, kGeneration, 0}},
    {kUnknownBottom, {Visibility::Unknown, kGeneration, 0}},
};

// Orange while visible and purple while occluded.
inline constexpr makingrest_mesh_color::MeshAppearance kMeshAppearance = {
    {1.0f, 0.5f, 0.0f, 1.0f}, {0.5f, 0.0f, 1.0f, 1.0f}};

// A diamond, as two triangles that are clockwise on screen.
inline constexpr float kMeshVertices[2][3][3] = {
    {{0.0f, 0.95f, 0.0f}, {0.2f, 0.5f, 0.0f}, {-0.2f, 0.5f, 0.0f}},
    {{0.0f, 0.05f, 0.0f}, {-0.2f, 0.5f, 0.0f}, {0.2f, 0.5f, 0.0f}},
};

// Passes the item's color to `set_color`. visibility.hpp picks it. An item whose visibility is
// unknown or stale has no right color, so `set_color` isn't called for it and this returns false.
inline bool apply_item(const MeshItem& item, void* context,
                       void (*set_color)(void*, makingrest_mesh_color::Color)) {
    using makingrest::visibility::TargetCandidate;
    TargetCandidate candidate;
    candidate.visibility = item.visibility;
    bool applied = false;
    const auto apply = [&](bool is_visible) {
        applied = makingrest_mesh_color::apply_appearance(context, set_color, kMeshAppearance,
                                                          is_visible);
    };
    makingrest::visibility::apply_appearance(
        candidate, kFreshness, [&](const TargetCandidate&) { apply(true); },
        [&](const TargetCandidate&) { apply(false); });
    return applied;
}

struct MeshDraw {
    const float* origin;
    const float* row_major_matrix;
    float display_width;
    float display_height;
};

// The appearance callback: fills the mesh in `color`. `context` is a MeshDraw.
inline void draw_mesh(void* context, makingrest_mesh_color::Color color) {
    const MeshDraw& mesh = *static_cast<const MeshDraw*>(context);
    const ImU32 fill =
        makingrest_figure::style_color({{color.r, color.g, color.b, color.a}, 1.0f});
    ImDrawList* draw_list = ImGui::GetBackgroundDrawList();
    for (const auto& triangle : kMeshVertices) {
        makingrest_projection::Vec2 corners[3]{};
        bool projected = true;
        for (int i = 0; i < 3; ++i) {
            const float world[3] = {mesh.origin[0] + triangle[i][0],
                                    mesh.origin[1] + triangle[i][1],
                                    mesh.origin[2] + triangle[i][2]};
            projected = projected && makingrest_projection::project_point(
                                         world, mesh.row_major_matrix, mesh.display_width,
                                         mesh.display_height, corners[i]);
        }
        if (!projected) continue;
        draw_list->AddTriangleFilled(ImVec2(corners[0].x, corners[0].y),
                                     ImVec2(corners[1].x, corners[1].y),
                                     ImVec2(corners[2].x, corners[2].y), fill);
    }
}

// Draws the whole scene. Everything fits on a display of 800 by 600 pixels or more.
inline void draw(float display_width, float display_height) {
    if (!(display_width > 0.0f) || !(display_height > 0.0f)) return;
    const float matrix[16] = {
        2.0f * kFocal / display_width, 0, 0, 0,
        0, 2.0f * kFocal / display_height, 0, 0,
        0, 0, 1, 0,
        0, 0, 1, 0,
    };
    makingrest_figure::Scene scene{matrix, display_width, display_height, kFigures, kFigureCount};
    scene.style.thickness = 2.0f;
    scene.style.outline = true;
    makingrest_figure::draw_scene(scene);

    for (const MeshItem& item : kMeshItems) {
        MeshDraw mesh{item.origin, matrix, display_width, display_height};
        apply_item(item, &mesh, draw_mesh);
    }
}

}  // namespace makingrest_self_test
