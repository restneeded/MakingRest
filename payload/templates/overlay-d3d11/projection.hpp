#pragma once

#include <cmath>
#include <cstdint>  // Used by figure.hpp

namespace makingrest_projection {

struct Vec2 {
    float x, y;
};

// Finds a world position's normalized device coordinates, where the display spans -1 to 1 on each
// axis and y points up. They may lie outside that range.
//
// The matrix is stored row by row and multiplies a column vector: clip = M * (x, y, z, 1), so
// translation is in elements 3, 7 and 11, and clip w comes from elements 12 to 15. A matrix stored
// for row vectors (v * M) must be transposed first.
//
// Returns false for null or non-finite input, an empty display, or a point at or behind the
// camera. Clip z is not tested, because its range depends on the graphics API.
inline bool project_ndc(const float world[3], const float row_major_matrix[16],
                        float display_width, float display_height, double& ndc_x, double& ndc_y) {
    if (world == nullptr || row_major_matrix == nullptr) return false;
    if (!std::isfinite(display_width) || !std::isfinite(display_height)) return false;
    if (display_width <= 0.0f || display_height <= 0.0f) return false;
    for (int i = 0; i < 3; ++i) {
        if (!std::isfinite(world[i])) return false;
    }
    for (int i = 0; i < 16; ++i) {
        if (!std::isfinite(row_major_matrix[i])) return false;
    }

    // Doubles hold any product of two floats, so finite input can't overflow here.
    const auto clip_row = [&](int row) {
        const float* m = row_major_matrix + row * 4;
        return static_cast<double>(m[0]) * world[0] + static_cast<double>(m[1]) * world[1] +
               static_cast<double>(m[2]) * world[2] + static_cast<double>(m[3]);
    };
    const double clip_w = clip_row(3);
    if (clip_w <= 0.0001) return false;

    ndc_x = clip_row(0) / clip_w;
    ndc_y = clip_row(1) / clip_w;
    return true;
}

inline bool ndc_on_screen(double ndc_x, double ndc_y) {
    return ndc_x >= -1.0 && ndc_x <= 1.0 && ndc_y >= -1.0 && ndc_y <= 1.0;
}

// Projects a world position to pixels, with the origin at the top left and y pointing down.
// Returns false, leaving `output` untouched, when project_ndc fails or the point is outside the
// display.
inline bool project_point(const float world[3], const float row_major_matrix[16],
                          float display_width, float display_height, Vec2& output) {
    double ndc_x = 0.0;
    double ndc_y = 0.0;
    if (!project_ndc(world, row_major_matrix, display_width, display_height, ndc_x, ndc_y) ||
        !ndc_on_screen(ndc_x, ndc_y)) {
        return false;
    }
    output.x = static_cast<float>((ndc_x + 1.0) * 0.5 * display_width);
    output.y = static_cast<float>((1.0 - ndc_y) * 0.5 * display_height);
    return true;
}

// Finds the unit direction, in pixels with y pointing down, from the display's center towards a
// point outside it.
// Returns false, leaving `direction` untouched, when project_ndc fails or the point is on screen.
inline bool indicator_direction(const float world[3], const float row_major_matrix[16],
                                float display_width, float display_height, Vec2& direction) {
    double ndc_x = 0.0;
    double ndc_y = 0.0;
    if (!project_ndc(world, row_major_matrix, display_width, display_height, ndc_x, ndc_y) ||
        ndc_on_screen(ndc_x, ndc_y)) {
        return false;
    }
    // Scaling by the display size makes the angle match the pixels when the display isn't square.
    // Off-screen points have an NDC coordinate beyond 1, so the length can't be zero.
    const double pixel_x = ndc_x * display_width;
    const double pixel_y = -ndc_y * display_height;
    const double length = std::sqrt(pixel_x * pixel_x + pixel_y * pixel_y);
    direction.x = static_cast<float>(pixel_x / length);
    direction.y = static_cast<float>(pixel_y / length);
    return true;
}

}  // namespace makingrest_projection
