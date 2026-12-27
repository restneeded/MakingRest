#pragma once

#include <cmath>
#include <limits>

namespace makingrest_mesh_color {

struct Color {
    float r, g, b, a;
};

struct MeshAppearance {
    Color visible;
    Color occluded;
};

inline bool finite_color(const Color& color) {
    return std::isfinite(color.r) && std::isfinite(color.g) && std::isfinite(color.b) &&
           std::isfinite(color.a);
}

// Picks the visible or occluded color and multiplies its alpha by `opacity`, clamped to 0 to 1.
// The color's own values aren't clamped. A non-finite opacity gives a NaN alpha, so check the
// result with finite_color, or use apply_appearance, which does.
inline Color appearance_for(const MeshAppearance& appearance, bool is_visible,
                            float opacity = 1.0f) {
    Color color = is_visible ? appearance.visible : appearance.occluded;
    if (!std::isfinite(opacity)) {
        color.a = std::numeric_limits<float>::quiet_NaN();
        return color;
    }
    if (opacity < 0.0f) opacity = 0.0f;
    if (opacity > 1.0f) opacity = 1.0f;
    color.a *= opacity;
    return color;
}

// Passes the color from appearance_for to `set_color`, along with `context`, which may be null.
// Returns false without calling it when `set_color` is null, or when either of the appearance's
// colors or the opacity is non-finite. Checking both colors means a bad appearance is never
// applied, rather than being applied only while the mesh is visible or only while it is occluded.
inline bool apply_appearance(void* context, void (*set_color)(void*, Color),
                             const MeshAppearance& appearance, bool is_visible,
                             float opacity = 1.0f) {
    if (set_color == nullptr) return false;
    if (!finite_color(appearance.visible) || !finite_color(appearance.occluded)) return false;
    const Color color = appearance_for(appearance, is_visible, opacity);
    if (!finite_color(color)) return false;
    set_color(context, color);
    return true;
}

}  // namespace makingrest_mesh_color
