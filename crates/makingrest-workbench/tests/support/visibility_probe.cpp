// visibility_probe.cpp - standalone checks for overlay-d3d11/visibility.hpp.
// Build: cl /nologo /EHsc /std:c++17 /W4 /WX visibility_probe.cpp
#include "../../../../payload/templates/overlay-d3d11/visibility.hpp"
// Second, so that visibility.hpp can't lean on it.
#include "../../../../payload/templates/external/entity_snapshot.hpp"

#include <cstdio>
#include <limits>
#include <type_traits>

using namespace makingrest::visibility;

// A plain cast between the two headers' states must keep its meaning, in both directions.
using SnapshotVisibility = makingrest_snapshot::Visibility;
static_assert(static_cast<int>(Visibility::Unknown) == 0, "Unknown is 0");
static_assert(static_cast<int>(Visibility::Occluded) == 1, "Occluded is 1");
static_assert(static_cast<int>(Visibility::Visible) == 2, "Visible is 2");
static_assert(Visibility{} == Visibility::Unknown, "a zeroed state is Unknown");
static_assert(std::is_same<std::underlying_type_t<Visibility>,
                           std::underlying_type_t<SnapshotVisibility>>::value,
              "both states have the same size");
static_assert(static_cast<Visibility>(SnapshotVisibility::Unknown) == Visibility::Unknown &&
                  static_cast<Visibility>(SnapshotVisibility::Occluded) == Visibility::Occluded &&
                  static_cast<Visibility>(SnapshotVisibility::Visible) == Visibility::Visible,
              "snapshot states cast to selection states");
static_assert(
    static_cast<SnapshotVisibility>(Visibility::Unknown) == SnapshotVisibility::Unknown &&
        static_cast<SnapshotVisibility>(Visibility::Occluded) == SnapshotVisibility::Occluded &&
        static_cast<SnapshotVisibility>(Visibility::Visible) == SnapshotVisibility::Visible,
    "selection states cast to snapshot states");

static int g_failures = 0;
static int g_checks = 0;

#define CHECK(cond)                                                           \
    do {                                                                      \
        ++g_checks;                                                           \
        if (!(cond)) {                                                        \
            ++g_failures;                                                     \
            std::printf("FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond);        \
        }                                                                     \
    } while (0)

static const std::uint64_t kGen = 42;

static TargetCandidate cand(std::uint64_t entity, std::uint32_t bone, float x, float y,
                            float dist, Visibility v, std::uint64_t gen = kGen,
                            std::uint64_t ts = 1000) {
    TargetCandidate c;
    c.entity_id = entity;
    c.bone_id = bone;
    c.screen_x = x;
    c.screen_y = y;
    c.distance = dist;
    c.visibility.state = v;
    c.visibility.generation = gen;
    c.visibility.timestamp_us = ts;
    return c;
}

static SelectionParams params() {
    SelectionParams p;
    p.center_x = 500.0f;
    p.center_y = 500.0f;
    p.fov_radius_px = 100.0f;
    p.max_distance = 200.0f;
    p.freshness.current_generation = kGen;
    p.freshness.now_us = 1000;
    p.freshness.max_age_us = 0;
    return p;
}

template <std::size_t N>
static SelectionResult run(const TargetCandidate (&c)[N], const SelectionParams& p,
                           TargetLock& lock) {
    return select_target(c, N, p, lock);
}

static void test_visible_vs_occluded_bones() {
    // Entity 1: head occluded and closest to crosshair, chest visible.
    const TargetCandidate c[] = {
        cand(1, 8, 500.0f, 500.0f, 50.0f, Visibility::Occluded),
        cand(1, 5, 520.0f, 500.0f, 50.0f, Visibility::Visible),
    };
    TargetLock lock;
    const SelectionResult r = run(c, params(), lock);
    CHECK(r.target == &c[1]);
    CHECK(r.target && r.target->bone_id == 5);
    CHECK(r.stats.rejected_occluded == 1);
    CHECK(r.stats.eligible == 1);
    CHECK(lock.active && lock.entity_id == 1 && lock.bone_id == 5);
    CHECK(!r.retained && !r.released);
}

static void test_fallback_to_other_entity() {
    // Entity 1 entirely occluded; entity 2 farther from crosshair but visible.
    const TargetCandidate c[] = {
        cand(1, 8, 501.0f, 500.0f, 10.0f, Visibility::Occluded),
        cand(1, 5, 502.0f, 500.0f, 10.0f, Visibility::Occluded),
        cand(2, 8, 560.0f, 500.0f, 150.0f, Visibility::Visible),
    };
    TargetLock lock;
    const SelectionResult r = run(c, params(), lock);
    CHECK(r.target == &c[2]);
    CHECK(lock.entity_id == 2 && lock.bone_id == 8);
    CHECK(r.stats.rejected_occluded == 2);
}

static void test_all_occluded() {
    const TargetCandidate c[] = {
        cand(1, 8, 500.0f, 500.0f, 10.0f, Visibility::Occluded),
        cand(2, 8, 510.0f, 500.0f, 10.0f, Visibility::Occluded),
        cand(3, 5, 520.0f, 500.0f, 10.0f, Visibility::Occluded),
    };
    TargetLock lock;
    const SelectionResult r = run(c, params(), lock);
    CHECK(r.target == nullptr);
    CHECK(!lock.active);
    CHECK(r.stats.rejected_occluded == 3);
    CHECK(r.stats.eligible == 0);
    CHECK(r.stats.rejected_fov == 0 && r.stats.rejected_distance == 0);
}

static void test_unknown_and_stale() {
    SelectionParams p = params();
    p.freshness.max_age_us = 100;
    p.freshness.now_us = 1000;
    const TargetCandidate c[] = {
        cand(1, 8, 500.0f, 500.0f, 10.0f, Visibility::Unknown),
        cand(2, 8, 500.0f, 500.0f, 10.0f, Visibility::Visible, kGen - 1),     // old gen
        cand(3, 8, 500.0f, 500.0f, 10.0f, Visibility::Visible, kGen + 1),     // future gen
        cand(4, 8, 500.0f, 500.0f, 10.0f, Visibility::Visible, kGen, 800),    // too old
        cand(5, 8, 500.0f, 500.0f, 10.0f, Visibility::Visible, kGen, 1001),   // future ts
        cand(6, 8, 500.0f, 500.0f, 10.0f, Visibility::Occluded, kGen - 1),    // stale occl.
    };
    TargetLock lock;
    const SelectionResult r = run(c, p, lock);
    CHECK(r.target == nullptr);
    CHECK(!lock.active);
    CHECK(r.stats.rejected_unknown == 1);
    CHECK(r.stats.rejected_stale == 5);
    CHECK(r.stats.rejected_occluded == 0);

    // Boundary: exactly max_age old is still fresh.
    const TargetCandidate edge[] = {
        cand(7, 8, 500.0f, 500.0f, 10.0f, Visibility::Visible, kGen, 900),
    };
    TargetLock lock2;
    const SelectionResult r2 = run(edge, p, lock2);
    CHECK(r2.target == &edge[0]);
}

static void test_visibility_gate_runs_before_geometry() {
    // Non-visible candidates that are also outside FOV / too far / invalid are
    // counted under their visibility reason, never under geometry.
    const float nan = std::numeric_limits<float>::quiet_NaN();
    const TargetCandidate c[] = {
        cand(1, 8, 900.0f, 900.0f, 10.0f, Visibility::Occluded),
        cand(2, 8, 500.0f, 500.0f, 999.0f, Visibility::Unknown),
        cand(3, 8, nan, 500.0f, 10.0f, Visibility::Visible, kGen - 1),
        cand(4, 8, 900.0f, 900.0f, 10.0f, Visibility::Visible),   // outside fov
        cand(5, 8, 500.0f, 500.0f, 999.0f, Visibility::Visible),  // too far
        cand(6, 8, nan, 500.0f, 10.0f, Visibility::Visible),      // invalid
    };
    TargetLock lock;
    const SelectionResult r = run(c, params(), lock);
    CHECK(r.target == nullptr);
    CHECK(r.stats.rejected_occluded == 1);
    CHECK(r.stats.rejected_unknown == 1);
    CHECK(r.stats.rejected_stale == 1);
    CHECK(r.stats.rejected_fov == 1);
    CHECK(r.stats.rejected_distance == 1);
    CHECK(r.stats.rejected_invalid == 1);
    CHECK(r.stats.considered == 6);

    CHECK(gate_candidate(c[0], params()) == Gate::Occluded);
    CHECK(gate_candidate(c[1], params()) == Gate::Unknown);
    CHECK(gate_candidate(c[2], params()) == Gate::Stale);
}

static void test_retention_and_release() {
    SelectionParams p = params();
    TargetLock lock;

    // Frame 1: pick entity 1 bone 8.
    {
        const TargetCandidate c[] = {
            cand(1, 8, 505.0f, 500.0f, 50.0f, Visibility::Visible),
            cand(2, 8, 540.0f, 500.0f, 50.0f, Visibility::Visible),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(r.target == &c[0]);
        CHECK(lock.entity_id == 1 && lock.bone_id == 8);
    }
    // Frame 2: entity 2 is now closer to crosshair, but held bone still
    // visible -> retained.
    p.freshness.current_generation = kGen + 1;
    {
        const TargetCandidate c[] = {
            cand(1, 8, 550.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 1),
            cand(2, 8, 500.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 1),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(r.retained);
        CHECK(!r.released);
        CHECK(r.target == &c[0]);
        CHECK(lock.entity_id == 1 && lock.bone_id == 8);
    }
    // Frame 3: held bone occluded, another bone of the same entity visible.
    // Lock releases immediately; the visible bone (or best) is chosen.
    p.freshness.current_generation = kGen + 2;
    {
        const TargetCandidate c[] = {
            cand(1, 8, 500.0f, 500.0f, 50.0f, Visibility::Occluded, kGen + 2),
            cand(1, 5, 510.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 2),
            cand(2, 8, 560.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 2),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(!r.retained);
        CHECK(r.released);
        CHECK(r.release_reason == Gate::Occluded);
        CHECK(r.target == &c[1]);
        CHECK(lock.entity_id == 1 && lock.bone_id == 5);
    }
    // Frame 4: held bone reported with an old generation -> stale -> release.
    p.freshness.current_generation = kGen + 3;
    {
        const TargetCandidate c[] = {
            cand(1, 5, 500.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 2),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(r.released);
        CHECK(r.release_reason == Gate::Stale);
        CHECK(r.target == nullptr);
        CHECK(!lock.active);
    }
    // Frame 5: reacquire, then held bone goes Unknown -> release.
    p.freshness.current_generation = kGen + 4;
    {
        const TargetCandidate c[] = {
            cand(3, 8, 500.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 4),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(r.target == &c[0]);
        CHECK(lock.active && lock.entity_id == 3);
    }
    p.freshness.current_generation = kGen + 5;
    {
        const TargetCandidate c[] = {
            cand(3, 8, 500.0f, 500.0f, 50.0f, Visibility::Unknown, kGen + 5),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(r.released);
        CHECK(r.release_reason == Gate::Unknown);
        CHECK(r.target == nullptr);
        CHECK(!lock.active);
    }
    // Frame 6: held bone missing entirely -> released as stale.
    p.freshness.current_generation = kGen + 6;
    {
        const TargetCandidate a[] = {
            cand(4, 8, 500.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 6),
        };
        run(a, p, lock);
        CHECK(lock.active && lock.entity_id == 4);
        const TargetCandidate b[] = {
            cand(5, 8, 520.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 6),
        };
        const SelectionResult r = run(b, p, lock);
        CHECK(r.released);
        CHECK(r.release_reason == Gate::Stale);
        CHECK(r.target == &b[0]);
        CHECK(lock.entity_id == 5);
    }
    // Frame 7: duplicate entry for the held bone where one report is occluded
    // -> release.
    {
        const TargetCandidate c[] = {
            cand(5, 8, 520.0f, 500.0f, 50.0f, Visibility::Visible, kGen + 6),
            cand(5, 8, 520.0f, 500.0f, 50.0f, Visibility::Occluded, kGen + 6),
        };
        const SelectionResult r = run(c, p, lock);
        CHECK(r.released);
        CHECK(!r.retained);
        CHECK(r.release_reason == Gate::Occluded);
        CHECK(r.target == nullptr);  // contradicted bone is not re-picked
        CHECK(!lock.active);
        CHECK(r.stats.rejected_conflict == 1);
        CHECK(r.stats.rejected_occluded == 1);
    }
}

static void test_ranking() {
    const TargetCandidate c[] = {
        cand(1, 8, 530.0f, 500.0f, 10.0f, Visibility::Visible),   // 30 px
        cand(2, 8, 510.0f, 500.0f, 150.0f, Visibility::Visible),  // 10 px, farther
        cand(3, 8, 500.0f, 510.0f, 100.0f, Visibility::Visible),  // 10 px, nearer
        cand(4, 8, 500.0f, 500.0f, 10.0f, Visibility::Occluded),  // 0 px, occluded
        cand(5, 8, 501.0f, 500.0f, 10.0f, Visibility::Unknown),   // 1 px, unknown
    };
    TargetLock lock;
    const SelectionResult r = run(c, params(), lock);
    CHECK(r.target == &c[2]);  // tie on screen distance broken by world distance

    // Tie on everything but ids -> lower entity, then lower bone.
    const TargetCandidate t[] = {
        cand(9, 3, 510.0f, 500.0f, 20.0f, Visibility::Visible),
        cand(7, 4, 490.0f, 500.0f, 20.0f, Visibility::Visible),
        cand(7, 2, 500.0f, 510.0f, 20.0f, Visibility::Visible),
    };
    TargetLock lock2;
    const SelectionResult r2 = run(t, params(), lock2);
    CHECK(r2.target == &t[2]);

    // FOV and distance limits apply to visible candidates.
    SelectionParams p = params();
    p.fov_radius_px = 5.0f;
    TargetLock lock3;
    const SelectionResult r3 = run(c, p, lock3);
    CHECK(r3.target == nullptr);
    CHECK(r3.stats.rejected_fov == 3);
    CHECK(r3.stats.rejected_occluded == 1);
    CHECK(r3.stats.rejected_unknown == 1);

    // Empty / null input.
    TargetLock lock4;
    const SelectionResult r4 = select_target(nullptr, 0, params(), lock4);
    CHECK(r4.target == nullptr && r4.stats.considered == 0);
}

static void test_appearance_callbacks() {
    Freshness f;
    f.current_generation = kGen;
    f.now_us = 1000;
    f.max_age_us = 50;

    const TargetCandidate c[] = {
        cand(1, 8, 0.0f, 0.0f, 0.0f, Visibility::Visible),
        cand(2, 8, 0.0f, 0.0f, 0.0f, Visibility::Visible),
        cand(3, 8, 0.0f, 0.0f, 0.0f, Visibility::Occluded),
        cand(4, 8, 0.0f, 0.0f, 0.0f, Visibility::Unknown),
        cand(5, 8, 0.0f, 0.0f, 0.0f, Visibility::Visible, kGen - 1),
        cand(6, 8, 0.0f, 0.0f, 0.0f, Visibility::Occluded, kGen - 1),
        cand(7, 8, 0.0f, 0.0f, 0.0f, Visibility::Visible, kGen, 900),  // too old
        cand(8, 8, 0.0f, 0.0f, 0.0f, Visibility::Occluded, kGen, 2000),  // future
    };
    int visible_calls = 0;
    int occluded_calls = 0;
    int none = 0;
    for (const TargetCandidate& x : c) {
        const Appearance a = apply_appearance(
            x, f, [&](const TargetCandidate&) { ++visible_calls; },
            [&](const TargetCandidate&) { ++occluded_calls; });
        if (a == Appearance::None) {
            ++none;
        }
    }
    CHECK(visible_calls == 2);
    CHECK(occluded_calls == 1);
    CHECK(none == 5);

    CHECK(select_appearance(c[0].visibility, f) == Appearance::Visible);
    CHECK(select_appearance(c[2].visibility, f) == Appearance::Occluded);
    CHECK(select_appearance(c[3].visibility, f) == Appearance::None);
    CHECK(select_appearance(c[4].visibility, f) == Appearance::None);
    CHECK(select_appearance(c[5].visibility, f) == Appearance::None);
}

int main() {
    test_visible_vs_occluded_bones();
    test_fallback_to_other_entity();
    test_all_occluded();
    test_unknown_and_stale();
    test_visibility_gate_runs_before_geometry();
    test_retention_and_release();
    test_ranking();
    test_appearance_callbacks();
    if (g_failures != 0) {
        std::printf("visibility_probe: %d/%d checks failed\n", g_failures, g_checks);
        return 1;
    }
    std::printf("visibility_probe: ok (%d checks)\n", g_checks);
    return 0;
}
