// visibility.hpp - visibility-gated target selection and appearance selection.
//
// Self-contained: standard C++ headers only.
//
// Rules enforced here:
//   * Visibility is an explicit input (Visible / Occluded / Unknown) stamped
//     with a generation and timestamp by whatever produced it. Nothing in this
//     header infers visibility from health, team, distance or projection.
//   * Occluded, Unknown and stale samples are rejected BEFORE any FOV or
//     distance test, and before ranking.
//   * Candidates are per bone; an entity may contribute several bones and only
//     its fresh Visible bones can be chosen.
//   * A held target is kept only while the same entity+bone stays fresh
//     Visible (and inside the gates); it is released immediately otherwise.
//   * Appearance callbacks fire only for fresh Visible or fresh Occluded.
//     Unknown or stale produce no callback.
#pragma once

#include <cmath>
#include <cstddef>
#include <cstdint>

namespace makingrest {
namespace visibility {

// The values match makingrest_snapshot::Visibility in entity_snapshot.hpp, so a cast between the
// two keeps its meaning. Unknown is 0, so zeroed memory is never visible.
enum class Visibility : std::uint8_t {
    Unknown = 0,
    Occluded = 1,
    Visible = 2,
};

struct VisibilitySample {
    Visibility state = Visibility::Unknown;
    std::uint64_t generation = 0;    // producer frame/pass that wrote the state
    std::uint64_t timestamp_us = 0;  // producer clock when the state was written
};

struct TargetCandidate {
    float screen_x = 0.0f;
    float screen_y = 0.0f;
    float distance = 0.0f;
    std::uint32_t bone_id = 0;
    std::uint64_t entity_id = 0;
    VisibilitySample visibility{};
};

// What "fresh" means for this frame. A sample is fresh only when its
// generation equals current_generation and, if max_age_us is non-zero, its
// timestamp is not in the future and not older than max_age_us.
struct Freshness {
    std::uint64_t current_generation = 0;
    std::uint64_t now_us = 0;
    std::uint64_t max_age_us = 0;  // 0 disables the age check
};

enum class Gate : std::uint8_t {
    Eligible,
    Occluded,
    Unknown,
    Stale,
    Invalid,      // non-finite coordinates or distance
    OutsideFov,
    TooFar,
};

inline bool is_fresh(const VisibilitySample& s, const Freshness& f) noexcept {
    if (s.generation != f.current_generation) {
        return false;
    }
    if (f.max_age_us != 0) {
        if (s.timestamp_us > f.now_us) {
            return false;
        }
        if (f.now_us - s.timestamp_us > f.max_age_us) {
            return false;
        }
    }
    return true;
}

// Visibility-only gate. Runs before anything geometric.
inline Gate visibility_gate(const VisibilitySample& s, const Freshness& f) noexcept {
    if (!is_fresh(s, f)) {
        return Gate::Stale;
    }
    switch (s.state) {
    case Visibility::Visible:
        return Gate::Eligible;
    case Visibility::Occluded:
        return Gate::Occluded;
    case Visibility::Unknown:
    default:
        return Gate::Unknown;
    }
}

struct SelectionParams {
    float center_x = 0.0f;
    float center_y = 0.0f;
    float fov_radius_px = 0.0f;  // <= 0 rejects everything
    float max_distance = 0.0f;   // <= 0 disables the distance limit
    Freshness freshness{};
};

namespace detail {

inline float screen_dist_sq(const TargetCandidate& c, const SelectionParams& p) noexcept {
    const float dx = c.screen_x - p.center_x;
    const float dy = c.screen_y - p.center_y;
    return dx * dx + dy * dy;
}

inline Gate geometric_gate(const TargetCandidate& c, const SelectionParams& p) noexcept {
    if (!std::isfinite(c.screen_x) || !std::isfinite(c.screen_y) || !std::isfinite(c.distance) ||
        c.distance < 0.0f) {
        return Gate::Invalid;
    }
    if (!(p.fov_radius_px > 0.0f) || !std::isfinite(p.fov_radius_px)) {
        return Gate::OutsideFov;
    }
    if (screen_dist_sq(c, p) > p.fov_radius_px * p.fov_radius_px) {
        return Gate::OutsideFov;
    }
    if (p.max_distance > 0.0f && c.distance > p.max_distance) {
        return Gate::TooFar;
    }
    return Gate::Eligible;
}

// Strict ordering for ranking: closest to crosshair, then nearest in world,
// then entity id, then bone id, so the result is deterministic.
inline bool ranks_before(const TargetCandidate& a, const TargetCandidate& b,
                         const SelectionParams& p) noexcept {
    const float da = screen_dist_sq(a, p);
    const float db = screen_dist_sq(b, p);
    if (da != db) {
        return da < db;
    }
    if (a.distance != b.distance) {
        return a.distance < b.distance;
    }
    if (a.entity_id != b.entity_id) {
        return a.entity_id < b.entity_id;
    }
    return a.bone_id < b.bone_id;
}

}  // namespace detail

// Full gate, visibility first. A candidate that is both occluded and out of
// FOV reports Occluded: geometry is never evaluated for non-visible samples.
inline Gate gate_candidate(const TargetCandidate& c, const SelectionParams& p) noexcept {
    const Gate vis = visibility_gate(c.visibility, p.freshness);
    if (vis != Gate::Eligible) {
        return vis;
    }
    return detail::geometric_gate(c, p);
}

struct TargetLock {
    bool active = false;
    std::uint64_t entity_id = 0;
    std::uint32_t bone_id = 0;

    void release() noexcept {
        active = false;
        entity_id = 0;
        bone_id = 0;
    }
};

struct SelectionStats {
    std::size_t considered = 0;
    std::size_t rejected_occluded = 0;
    std::size_t rejected_unknown = 0;
    std::size_t rejected_stale = 0;
    std::size_t rejected_invalid = 0;
    std::size_t rejected_fov = 0;
    std::size_t rejected_distance = 0;
    std::size_t rejected_conflict = 0;  // visible report contradicted by a
                                        // non-visible report for the same bone
    std::size_t eligible = 0;
};

struct SelectionResult {
    const TargetCandidate* target = nullptr;  // points into the input array
    bool retained = false;   // the previous lock was kept this frame
    bool released = false;   // a previous lock was dropped this frame
    Gate release_reason = Gate::Eligible;  // why it was dropped, if released
    SelectionStats stats{};
};

// Selects a target from per-bone candidates and updates `lock`.
//
// 1. Every candidate passes the visibility gate first; Occluded, Unknown and
//    stale are discarded and never reach FOV/distance tests.
// 2. If a lock is held, it is retained only if the same entity+bone is present
//    and passes every gate. Otherwise it is released immediately.
// 3. With no retained lock, the best eligible bone is chosen by ranking and
//    becomes the new lock. A release and a new pick may happen in one call.
inline SelectionResult select_target(const TargetCandidate* candidates, std::size_t count,
                                     const SelectionParams& params, TargetLock& lock) noexcept {
    SelectionResult out{};
    const TargetCandidate* best = nullptr;
    const TargetCandidate* held = nullptr;
    bool held_seen = false;
    Gate held_gate = Gate::Stale;  // missing from the list counts as stale

    for (std::size_t i = 0; candidates != nullptr && i < count; ++i) {
        const TargetCandidate& c = candidates[i];
        ++out.stats.considered;

        const bool is_held =
            lock.active && c.entity_id == lock.entity_id && c.bone_id == lock.bone_id;

        Gate g = gate_candidate(c, params);

        // Conflicting duplicate reports for the same entity+bone: if any
        // report fails the visibility gate, no report for that bone is
        // eligible.
        bool conflict = false;
        if (g == Gate::Eligible) {
            for (std::size_t j = 0; j < count; ++j) {
                const TargetCandidate& o = candidates[j];
                if (j == i || o.entity_id != c.entity_id || o.bone_id != c.bone_id) {
                    continue;
                }
                const Gate og = visibility_gate(o.visibility, params.freshness);
                if (og != Gate::Eligible) {
                    g = og;
                    conflict = true;
                    break;
                }
            }
        }

        if (is_held && (!held_seen || g != Gate::Eligible)) {
            // First report, or any failing report, decides the held bone.
            held_gate = held_seen && held_gate != Gate::Eligible ? held_gate : g;
            held_seen = true;
        }

        if (conflict) {
            ++out.stats.rejected_conflict;
            continue;
        }

        switch (g) {
        case Gate::Occluded:   ++out.stats.rejected_occluded; continue;
        case Gate::Unknown:    ++out.stats.rejected_unknown; continue;
        case Gate::Stale:      ++out.stats.rejected_stale; continue;
        case Gate::Invalid:    ++out.stats.rejected_invalid; continue;
        case Gate::OutsideFov: ++out.stats.rejected_fov; continue;
        case Gate::TooFar:     ++out.stats.rejected_distance; continue;
        case Gate::Eligible:   break;
        }

        ++out.stats.eligible;
        if (is_held && held == nullptr) {
            held = &c;
        }
        if (best == nullptr || detail::ranks_before(c, *best, params)) {
            best = &c;
        }
    }

    if (lock.active) {
        if (held != nullptr && held_gate == Gate::Eligible) {
            out.target = held;
            out.retained = true;
            return out;
        }
        out.released = true;
        out.release_reason = held_gate;
        lock.release();
    }

    if (best != nullptr) {
        out.target = best;
        lock.active = true;
        lock.entity_id = best->entity_id;
        lock.bone_id = best->bone_id;
    }
    return out;
}

// ---------------------------------------------------------------------------
// Appearance selection
// ---------------------------------------------------------------------------

enum class Appearance : std::uint8_t {
    None,      // Unknown or stale: draw nothing state-dependent
    Visible,
    Occluded,
};

inline Appearance select_appearance(const VisibilitySample& s, const Freshness& f) noexcept {
    if (!is_fresh(s, f)) {
        return Appearance::None;
    }
    switch (s.state) {
    case Visibility::Visible:
        return Appearance::Visible;
    case Visibility::Occluded:
        return Appearance::Occluded;
    case Visibility::Unknown:
    default:
        return Appearance::None;
    }
}

// Invokes on_visible(c) or on_occluded(c) for explicit fresh states only.
// Unknown or stale invokes neither. Returns which branch ran.
template <class OnVisible, class OnOccluded>
inline Appearance apply_appearance(const TargetCandidate& c, const Freshness& f,
                                   OnVisible&& on_visible, OnOccluded&& on_occluded) {
    const Appearance a = select_appearance(c.visibility, f);
    if (a == Appearance::Visible) {
        on_visible(c);
    } else if (a == Appearance::Occluded) {
        on_occluded(c);
    }
    return a;
}

}  // namespace visibility
}  // namespace makingrest
