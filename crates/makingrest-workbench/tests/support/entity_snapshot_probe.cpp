// Checks entity_snapshot.hpp against fake memory. Compile as C++17 with the external template
// directory on the include path. With MAKINGREST_OVERLAY defined it also checks the figures, and
// needs the overlay-d3d11 template directory and imgui_stub. Prints one line per check and exits
// with 1 if any failed.

// First, and twice, so that it can't lean on another header.
#include "entity_snapshot.hpp"
#include "entity_snapshot.hpp"

#include "../../../../payload/templates/overlay-d3d11/visibility.hpp"

#include <array>
#include <cstdio>
#include <functional>
#include <limits>
#include <map>
#include <string>

using namespace makingrest_snapshot;

namespace {

int checks = 0;
int failures = 0;

void report(const char* name, bool passed) {
    ++checks;
    if (!passed) ++failures;
    std::printf("%s %s\n", passed ? "ok  " : "FAIL", name);
}

constexpr float kNan = std::numeric_limits<float>::quiet_NaN();
constexpr float kInf = std::numeric_limits<float>::infinity();

// Pages of memory. Pages that were never written, or were removed, can't be read.
struct Memory {
    std::map<std::uint64_t, std::array<unsigned char, kPageSize>> pages;
    bool all_or_nothing = false;  // A partly readable range reads nothing, like some drivers.
    int fail_call = -1;           // The call that fails, counted from 0
    bool lie = false;             // Reports more bytes than were asked for
    std::function<void(int)> before_call;  // Given the call's number
    int calls = 0;
    std::size_t ranges = 0;
    std::size_t largest_batch = 0;
    std::size_t largest_range = 0;

    template <typename T>
    void put(std::uint64_t address, const T& value) {
        const auto* bytes = reinterpret_cast<const unsigned char*>(&value);
        for (std::size_t i = 0; i < sizeof(value); ++i) {
            pages[(address + i) / kPageSize][static_cast<std::size_t>((address + i) % kPageSize)] =
                bytes[i];
        }
    }

    void reset_counts() {
        calls = 0;
        ranges = largest_batch = largest_range = 0;
    }

    static bool read(void* context, ReadRange* list, std::size_t count) {
        Memory& memory = *static_cast<Memory*>(context);
        if (memory.before_call) memory.before_call(memory.calls);
        const bool fails = memory.calls++ == memory.fail_call;
        memory.ranges += count;
        if (count > memory.largest_batch) memory.largest_batch = count;
        for (std::size_t r = 0; r < count; ++r) {
            ReadRange& range = list[r];
            if (range.size > memory.largest_range) memory.largest_range = range.size;
            std::size_t done = 0;
            for (; done < range.size; ++done) {
                const auto page = memory.pages.find((range.address + done) / kPageSize);
                if (page == memory.pages.end()) break;
                static_cast<unsigned char*>(range.destination)[done] =
                    page->second[static_cast<std::size_t>((range.address + done) % kPageSize)];
            }
            range.bytes_read = memory.all_or_nothing && done < range.size ? 0 : done;
            if (memory.lie) range.bytes_read = range.size + 1;
        }
        return !fails;
    }

    MemoryReader reader(std::size_t max_ranges = 1) {
        MemoryReader result;
        result.read = read;
        result.context = this;
        result.max_ranges = max_ranges;
        return result;
    }
};

constexpr std::uint64_t kMatrix = 0x100000;
constexpr std::uint64_t kCount = 0x100100;
constexpr std::uint64_t kClock = 0x100200;
constexpr std::uint64_t kFlags = 0x40000000;
constexpr std::uint64_t kList = 0x200000;
constexpr std::uint64_t kHeap = 0x10000000;
constexpr std::uint64_t kBones = 0x20000000;
constexpr std::uint64_t kNames = 0x30000000;

constexpr std::uint32_t kHealth = 0x00;
constexpr std::uint32_t kArmor = 0x04;
constexpr std::uint32_t kTeam = 0x08;
constexpr std::uint32_t kPosition = 0x10;
constexpr std::uint32_t kHead = 0x20;
constexpr std::uint32_t kName = 0x30;
constexpr std::uint32_t kBonePointer = 0x40;
constexpr std::uint32_t kNamePointer = 0x48;
constexpr std::uint32_t kVisible = 0x50;
constexpr std::uint32_t kGeneration = 0x54;
constexpr std::uint32_t kBoneFlags = 0x58;  // 3 bytes, or a pointer to them

struct Point {
    float x, y, z;
};

void put_entity(Memory& memory, std::uint64_t address, int number) {
    const float x = static_cast<float>(number);
    memory.put<std::int32_t>(address + kHealth, 50 + number);
    memory.put(address + kArmor, 25.0f);
    memory.put<std::uint8_t>(address + kTeam, static_cast<std::uint8_t>(number % 2));
    memory.put(address + kPosition, Point{x, -1.0f, 4.0f});
    memory.put(address + kHead, Point{x, 1.0f, 4.0f});
    char name[16] = {};
    std::snprintf(name, sizeof(name), "unit %d", number);
    memory.put(address + kName, name);
    memory.put<std::uint64_t>(address + kBonePointer, 0);
    memory.put<std::uint64_t>(address + kNamePointer, 0);
}

void put_matrix(Memory& memory) {
    const float matrix[16] = {1.5f, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1, -0.1f, 0, 0, 1, 0};
    memory.put(kMatrix, matrix);
}

Layout base_layout(std::uint32_t count) {
    Layout layout;
    layout.view_matrix = kMatrix;
    layout.entity_list = kList;
    layout.max_entities = count;
    layout.position = kPosition;
    layout.head = kHead;
    layout.health.type = ScalarType::I32;
    layout.health.offset = kHealth;
    layout.armor.type = ScalarType::F32;
    layout.armor.offset = kArmor;
    layout.team.type = ScalarType::U8;
    layout.team.offset = kTeam;
    layout.name.size = 16;
    layout.name.offset = kName;
    return layout;
}

// Entities stored in the list itself.
struct InlineWorld {
    Memory memory;
    Layout layout;
    explicit InlineWorld(int count, std::uint32_t stride = 0x100)
        : layout(base_layout(static_cast<std::uint32_t>(count))) {
        put_matrix(memory);
        layout.entity_pointers = false;
        layout.stride = stride;
        for (int i = 0; i < count; ++i) put_entity(memory, at(i), i);
    }
    std::uint64_t at(int i) const {
        return kList + static_cast<std::uint64_t>(i) * layout.stride;
    }
};

// A list of pointers to entities `spacing` bytes apart.
struct PointerWorld {
    Memory memory;
    Layout layout;
    std::uint64_t spacing;
    explicit PointerWorld(int count, std::uint64_t spacing_ = 0x10000)
        : layout(base_layout(static_cast<std::uint32_t>(count))), spacing(spacing_) {
        put_matrix(memory);
        for (int i = 0; i < count; ++i) {
            put_entity(memory, at(i), i);
            memory.put<std::uint64_t>(slot(i), at(i));
        }
    }
    std::uint64_t at(int i) const { return kHeap + static_cast<std::uint64_t>(i) * spacing; }
    std::uint64_t slot(int i) const {
        return kList + static_cast<std::uint64_t>(i) * layout.stride;
    }
};

std::string indices(const Snapshot& snapshot) {
    std::string result;
    for (const Entity& entity : snapshot.entities) {
        if (!result.empty()) result += ' ';
        result += std::to_string(entity.index);
    }
    return result;
}

// Updates a new collector and checks which slots survived.
template <typename World>
void expect_indices(const char* name, World& world, const char* expected,
                    std::size_t max_ranges = 64) {
    Collector collector;
    const UpdateStatus status = collector.update(world.memory.reader(max_ranges), world.layout);
    const std::string found = indices(*collector.current());
    const bool passed = status == UpdateStatus::Published && found == expected;
    report(name, passed);
    if (!passed) {
        std::printf("     status %d, slots \"%s\", expected \"%s\"\n", static_cast<int>(status),
                    found.c_str(), expected);
    }
}

template <typename World>
void expect_status(const char* name, World& world, UpdateStatus expected) {
    Collector collector;
    const UpdateStatus status = collector.update(world.memory.reader(64), world.layout);
    const bool passed = status == expected && collector.current()->frame == 0;
    report(name, passed);
    if (!passed) std::printf("     status %d\n", static_cast<int>(status));
}

void check_values() {
    InlineWorld world(3);
    Collector collector;
    report("empty before the first update", collector.current() != nullptr &&
                                                collector.current()->frame == 0 &&
                                                collector.current()->entities.empty());
    collector.update(world.memory.reader(), world.layout);
    const auto snapshot = collector.current();
    report("every entity published", snapshot->frame == 1 && indices(*snapshot) == "0 1 2");
    if (snapshot->entities.size() != 3) return;
    const Entity& entity = snapshot->entities[2];
    report("position and head", entity.position[0] == 2.0f && entity.position[1] == -1.0f &&
                                    entity.position[2] == 4.0f && entity.head[1] == 1.0f);
    report("scalars", entity.health == 52.0 && entity.armor == 25.0 && entity.team == 0.0);
    report("meters", std::fabs(entity.health_meter - 0.52f) < 1e-6f && entity.armor_meter == 0.25f);
    report("texts", std::string(entity.name) == "unit 2" &&
                        std::string(entity.health_text) == "52");
    report("address", entity.address == world.at(2));
    report("no bones", snapshot->bones_of(entity) == nullptr);
    report("matrix kept", snapshot->view_matrix[11] == -0.1f && snapshot->view_matrix[14] == 1.0f);

    world.layout.transpose_matrix = true;
    collector.update(world.memory.reader(), world.layout);
    report("matrix transposed", collector.current()->view_matrix[14] == -0.1f &&
                                    collector.current()->view_matrix[11] == 1.0f);

    world.layout.head.reset();
    world.layout.head_rise[1] = 1.75f;
    world.layout.health.full = 26.0;
    collector.update(world.memory.reader(), world.layout);
    report("head from rise", collector.current()->entities[0].head[1] == 0.75f);
    report("overfull meter clamped", collector.current()->entities[0].health_meter == 1.0f);

    PointerWorld narrow(2);
    narrow.layout.pointer_size = 4;
    narrow.layout.stride = 4;
    for (int i = 0; i < 2; ++i) {
        narrow.memory.put(narrow.slot(i), static_cast<std::uint32_t>(narrow.at(i)));
    }
    expect_indices("32-bit pointers", narrow, "0 1");
}

void check_coalescing() {
    {
        // The matrix is far from the list, and 40 entities of 0x100 bytes fill 2.5 pages.
        InlineWorld world(40);
        Collector collector;
        collector.update(world.memory.reader(), world.layout);
        report("contiguous reader: matrix and list in 2 calls",
               world.memory.calls == 2 && world.memory.ranges == 2 &&
                   collector.current()->entities.size() == 40);
        world.memory.reset_counts();
        collector.update(world.memory.reader(8), world.layout);
        report("batched reader: everything in 1 call",
               world.memory.calls == 1 && world.memory.ranges == 2);
    }
    {
        PointerWorld world(20);
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        report("pointers: one call for the list, one for the entities",
               world.memory.calls == 2 && world.memory.ranges == 2 + 20);
        world.memory.reset_counts();
        collector.update(world.memory.reader(8), world.layout);
        report("batches split only at max_ranges",
               world.memory.calls == 1 + 3 && world.memory.largest_batch == 8 &&
                   collector.current()->entities.size() == 20);
        world.memory.reset_counts();
        collector.update(world.memory.reader(1), world.layout);
        report("contiguous reader: one call per entity",
               world.memory.calls == 2 + 20 && world.memory.largest_batch == 1);
    }
    {
        InlineWorld world(40);
        MemoryReader reader = world.memory.reader();
        reader.max_range_bytes = 0x400;
        Collector collector;
        collector.update(reader, world.layout);
        report("max_range_bytes respected",
               world.memory.largest_range <= 0x400 && world.memory.calls == 1 + 10 &&
                   collector.current()->entities.size() == 40);
        world.memory.reset_counts();
        reader.max_range_bytes = 1 << 20;
        reader.merge_gap = 16;
        collector.update(reader, world.layout);
        report("merge_gap respected", world.memory.calls == 1 + 40);
    }
    {
        // Whole pages lie between these entities, so a merged range would touch unwanted pages.
        InlineWorld world(4, 0x2800);
        MemoryReader reader = world.memory.reader();
        reader.merge_gap = 1 << 20;
        Collector collector;
        collector.update(reader, world.layout);
        report("unwanted pages never touched",
               world.memory.calls == 1 + 4 && world.memory.largest_range < kPageSize);
    }
    {
        PointerWorld world(3);
        world.memory.put<std::uint64_t>(world.slot(2), world.at(0));
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        report("duplicate pointers share a range",
               world.memory.ranges == 2 + 2 && indices(*collector.current()) == "0 1 2");
    }
}

void check_partial_reads() {
    for (const bool all_or_nothing : {false, true}) {
        // 16 entities per page. The middle page of three is gone.
        InlineWorld world(48);
        world.memory.all_or_nothing = all_or_nothing;
        world.memory.pages.erase(kList / kPageSize + 1);
        expect_indices(all_or_nothing ? "lost page, all or nothing" : "lost page, partial counts",
                       world,
                       "0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 32 33 34 35 36 37 38 39 40 41 42 43 "
                       "44 45 46 47",
                       1);
        report("lost page costs one call per page", world.memory.calls <= 2 + 3);
    }
    {
        PointerWorld world(4);
        world.memory.pages.erase(world.at(1) / kPageSize);
        expect_indices("unmapped entity omitted", world, "0 2 3");
    }
    {
        // The entity's name is on the next page, which is gone. Then its head is too.
        PointerWorld world(3);
        const std::uint64_t edge = kHeap + 0x90000 + kPageSize;
        put_entity(world.memory, edge - kName, 7);
        world.memory.pages.erase(edge / kPageSize);
        world.memory.put<std::uint64_t>(world.slot(1), edge - kName);
        expect_indices("optional field missing", world, "0 1 2");
        Collector collector;
        collector.update(world.memory.reader(), world.layout);
        report("missing name is empty", collector.current()->entities[1].name[0] == '\0' &&
                                            collector.current()->entities[1].health == 57.0);
        world.layout.name.required = true;
        expect_indices("required name missing", world, "0 2");
        world.layout.name.required = false;
        put_entity(world.memory, edge - kHead - 4, 7);
        world.memory.pages.erase(edge / kPageSize);
        world.memory.put<std::uint64_t>(world.slot(1), edge - kHead - 4);
        expect_indices("head cut in half", world, "0 2");
    }
    {
        // 512 pointers per page.
        PointerWorld world(600);
        world.layout.health.max = 1000.0;  // Health rises with the slot.
        world.memory.pages.erase(kList / kPageSize);
        Collector collector;
        const UpdateStatus status = collector.update(world.memory.reader(64), world.layout);
        const auto snapshot = collector.current();
        report("list partly readable", status == UpdateStatus::Published &&
                                           snapshot->entities.size() == 88 &&
                                           snapshot->entities[0].index == 512);
    }
}

void check_stale() {
    PointerWorld world(3);
    world.layout.count_address = kCount;
    world.memory.put<std::uint32_t>(kCount, 3);
    world.layout.bones.count = 2;
    world.layout.bones.offset = kBonePointer;
    world.layout.bones.indirect = true;
    for (int i = 0; i < 3; ++i) {
        const std::uint64_t bones = kBones + static_cast<std::uint64_t>(i) * 0x100;
        world.memory.put<std::uint64_t>(world.at(i) + kBonePointer, bones);
        world.memory.put(bones, Point{0, 0, 4});
        world.memory.put(bones + 12, Point{0, 1, 4});
    }
    Collector collector;
    const auto update = [&] { return collector.update(world.memory.reader(64), world.layout); };
    report("first snapshot", update() == UpdateStatus::Published && world.memory.calls == 4);
    const auto before = collector.current();

    const auto expect_stale = [&](const char* name, UpdateStatus expected) {
        const UpdateStatus status = update();
        const auto now = collector.current();
        report(name, status == expected && now == before && now->frame == 1 &&
                         now->entities.size() == 3 && now->entities[0].health == 50.0 &&
                         now->entities[2].position[0] == 2.0f);
    };
    // New values are in memory, and each of the 4 calls fails in turn.
    world.memory.put<std::int32_t>(world.at(0) + kHealth, 11);
    world.memory.put(world.at(2) + kPosition, Point{9, -1, 4});
    const char* const names[] = {"stale: matrix and count call failed", "stale: list call failed",
                                 "stale: entity call failed", "stale: bone call failed"};
    for (int i = 0; i < 4; ++i) {
        world.memory.reset_counts();
        world.memory.fail_call = i;
        expect_stale(names[i], UpdateStatus::ReadFailed);
    }
    world.memory.fail_call = -1;

    world.memory.lie = true;
    expect_stale("stale: impossible byte count", UpdateStatus::ReadFailed);
    world.memory.lie = false;

    world.memory.put(kMatrix, kNan);
    expect_stale("stale: matrix not finite", UpdateStatus::InvalidData);
    put_matrix(world.memory);

    world.memory.put<std::uint32_t>(kCount, 0xFFFFFFFFu);
    expect_stale("stale: count out of range", UpdateStatus::InvalidData);
    world.memory.put<std::uint32_t>(kCount, 3);

    const auto saved = world.memory.pages;
    world.memory.pages.erase(kList / kPageSize);
    expect_stale("stale: list unreadable", UpdateStatus::ReadFailed);
    world.memory.pages.erase(kMatrix / kPageSize);
    expect_stale("stale: nothing readable", UpdateStatus::ReadFailed);
    world.memory.pages = saved;

    report("recovers", update() == UpdateStatus::Published);
    const auto after = collector.current();
    report("new values together", after->frame == 2 && after->entities[0].health == 11.0 &&
                                      after->entities[2].position[0] == 9.0f);
    report("old snapshot unchanged", before->frame == 1 && before->entities[0].health == 50.0 &&
                                         before->entities[2].position[0] == 2.0f);

    world.memory.put<std::uint32_t>(kCount, 0);
    report("empty list is published", update() == UpdateStatus::Published &&
                                          collector.current()->frame == 3 &&
                                          collector.current()->entities.empty());
}

void check_invalid_entities() {
    InlineWorld world(9);
    Memory& memory = world.memory;
    memory.put(world.at(1) + kPosition, kNan);
    memory.put(world.at(2) + kHead + 8, kInf);
    memory.put(world.at(3) + kPosition + 4, -2e6f);
    memory.put<std::int32_t>(world.at(4) + kHealth, -1);
    memory.put<std::int32_t>(world.at(5) + kHealth, 101);
    memory.put(world.at(6) + kArmor, kNan);
    memory.put<std::uint8_t>(world.at(7) + kTeam, 255);
    expect_indices("NaN and out of range entities omitted", world, "0 8");

    world.layout.health.required = false;
    world.layout.armor.required = false;
    world.layout.team.required = false;
    expect_indices("optional scalars don't omit", world, "0 4 5 6 7 8");
    Collector collector;
    collector.update(memory.reader(), world.layout);
    const auto& entities = collector.current()->entities;
    report("invalid optional scalars absent",
           !entities[1].health && entities[1].health_text[0] == '\0' && entities[1].armor &&
               !entities[3].armor && !entities[4].team);

    const auto name_after = [&](const auto& bytes) {
        memory.put(world.at(0) + kName, bytes);
        collector.update(memory.reader(), world.layout);
        return std::string(collector.current()->entities[0].name);
    };
    report("full field without a zero", name_after("ABCDEFGHIJKLMNOP") == "ABCDEFGHIJKLMNOP");
    report("character cut by the field", name_after("ABCDEFGHIJKLMNO\xC3") == "ABCDEFGHIJKLMNO");
    report("multibyte name", name_after("J\xC3\xBCrgen \xF0\x9F\x98\x80") ==
                                 "J\xC3\xBCrgen \xF0\x9F\x98\x80");
    report("malformed name absent", name_after("bad\xFFname").empty());
    report("overlong name absent", name_after("bad\xC0\x80").empty());
    report("cut character before a zero absent", name_after("bad\xE2\x82").empty());
    report("control character absent", name_after("bad\nname").empty());
}

void check_bones() {
    PointerWorld world(4);
    world.layout.bones.count = 3;
    world.layout.bones.offset = kBonePointer;
    world.layout.bones.stride = 0x30;
    world.layout.bones.indirect = true;
    world.layout.name.offset = kNamePointer;
    world.layout.name.indirect = true;
    for (int i = 0; i < 4; ++i) {
        const std::uint64_t bones = kBones + static_cast<std::uint64_t>(i) * 0x10000;
        const std::uint64_t name = kNames + static_cast<std::uint64_t>(i) * 0x10000;
        world.memory.put<std::uint64_t>(world.at(i) + kBonePointer, bones);
        world.memory.put<std::uint64_t>(world.at(i) + kNamePointer, name);
        for (int b = 0; b < 3; ++b) {
            world.memory.put(bones + static_cast<std::uint64_t>(b) * 0x30,
                             Point{static_cast<float>(i), static_cast<float>(b), 4});
        }
        const char text[16] = {'p', static_cast<char>('0' + i)};
        world.memory.put(name, text);
    }
    world.memory.put(kBones + 0x10000 + 0x30, kNan);
    world.memory.put<std::uint64_t>(world.at(2) + kBonePointer, 0);
    Collector collector;
    collector.update(world.memory.reader(64), world.layout);
    const auto snapshot = collector.current();
    report("names and bones add one call", world.memory.calls == 3);
    report("bad bones keep the entity", indices(*snapshot) == "0 1 2 3");
    if (snapshot->entities.size() != 4) return;
    const auto& entities = snapshot->entities;
    report("bones all or none", entities[0].bone_count == 3 && entities[1].bone_count == 0 &&
                                    entities[2].bone_count == 0 && entities[3].bone_count == 3 &&
                                    snapshot->bones.size() == 18);
    const float* bones = snapshot->bones_of(entities[3]);
    report("bone values", bones != nullptr && bones[0] == 3.0f && bones[7] == 2.0f);
    report("names through pointers", std::string(entities[3].name) == "p3");
    world.layout.bones.required = true;
    expect_indices("required bones", world, "0 3");
}

void check_bounds() {
    {
        PointerWorld world(4);
        world.layout.count_address = kCount;
        world.memory.put<std::uint32_t>(kCount, 2);
        expect_indices("count limits the slots", world, "0 1");
        world.memory.put<std::uint32_t>(kCount, 5);
        expect_status("count above max_entities", world, UpdateStatus::InvalidData);
    }
    const auto rejected = [](const char* name, auto change) {
        InlineWorld world(2);
        change(world.layout);
        expect_status(name, world, UpdateStatus::BadSetup);
        report("  without reading", world.memory.calls == 0);
    };
    rejected("too many entities", [](Layout& l) { l.max_entities = kMaxEntities + 1; });
    rejected("zero stride", [](Layout& l) { l.stride = 0; });
    rejected("stride inside the entity", [](Layout& l) { l.stride = kHead; });
    rejected("list wraps", [](Layout& l) { l.entity_list = UINT64_MAX - 0x100; });
    rejected("huge stride wraps", [](Layout& l) {
        l.entity_list = UINT64_MAX - 0xFFFFFFFFull * 100;
        l.stride = 0xFFFFFFFFu;
        l.max_entities = kMaxEntities;
    });
    rejected("list past 32 bits", [](Layout& l) {
        l.pointer_size = 4;
        l.entity_list = 0xFFFFFF00u;
    });
    rejected("null list", [](Layout& l) { l.entity_list = 0; });
    rejected("pointer size", [](Layout& l) { l.pointer_size = 6; });
    rejected("name too long", [](Layout& l) { l.name.size = kMaxNameBytes + 1; });
    rejected("too many bones", [](Layout& l) { l.bones.count = kMaxBones + 1; });
    rejected("overlapping bones", [](Layout& l) {
        l.bones.count = 2;
        l.bones.stride = 4;
    });
    rejected("scalar range", [](Layout& l) { l.health.min = 200; });

    PointerWorld world(5);
    world.memory.put<std::uint64_t>(world.slot(0), 0);
    world.memory.put<std::uint64_t>(world.slot(1), 0x20);
    world.memory.put<std::uint64_t>(world.slot(2), UINT64_MAX - 0x18);
    expect_indices("null, low and wrapping pointers omitted", world, "3 4");

    Collector collector;
    report("null callback", collector.update(MemoryReader{}, world.layout) == UpdateStatus::BadSetup);
    report("zero max_ranges",
           collector.update(world.memory.reader(0), world.layout) == UpdateStatus::BadSetup);
}

void check_order() {
    // Addresses run against the slots, so reads happen in the opposite order.
    PointerWorld world(5);
    for (int i = 0; i < 5; ++i) world.memory.put<std::uint64_t>(world.slot(i), world.at(4 - i));
    Collector collector;
    collector.update(world.memory.reader(64), world.layout);
    auto snapshot = collector.current();
    report("ordered by slot, not address", indices(*snapshot) == "0 1 2 3 4" &&
                                               snapshot->entities[0].position[0] == 4.0f &&
                                               snapshot->entities[4].position[0] == 0.0f);
    world.memory.put<std::uint64_t>(world.slot(1), 0);
    world.memory.put(world.at(1) + kPosition, kNan);
    collector.update(world.memory.reader(64), world.layout);
    snapshot = collector.current();
    report("indices survive removals", indices(*snapshot) == "0 2 4" &&
                                           snapshot->entities[1].position[0] == 2.0f);
    world.memory.put<std::uint64_t>(world.slot(1), world.at(3));
    collector.update(world.memory.reader(64), world.layout);
    report("returning entity gets its slot back", indices(*collector.current()) == "0 1 2 4");
}

// Three entities with three bones each, and fresh flags that say everything is visible.
struct VisibleWorld : PointerWorld {
    explicit VisibleWorld() : PointerWorld(3) {
        layout.bones.count = 3;
        layout.bones.offset = kBonePointer;
        layout.bones.indirect = true;
        layout.visibility.entity_type = ScalarType::U8;
        layout.visibility.entity_offset = kVisible;
        layout.visibility.bone_type = ScalarType::U8;
        layout.visibility.bone_offset = kBoneFlags;
        layout.visibility.generation_type = ScalarType::U32;
        layout.visibility.generation_offset = kGeneration;
        layout.visibility.clock_address = kClock;
        layout.visibility.max_age = 2;
        memory.put<std::uint32_t>(kClock, 100);
        for (int i = 0; i < 3; ++i) put_visible(at(i), i, 100);
    }
    void put_visible(std::uint64_t address, int number, std::uint32_t generation) {
        const std::uint64_t bones = kBones + static_cast<std::uint64_t>(number) * 0x100;
        memory.put<std::uint64_t>(address + kBonePointer, bones);
        for (int b = 0; b < 3; ++b) {
            memory.put(bones + static_cast<std::uint64_t>(b) * 12,
                       Point{static_cast<float>(number), static_cast<float>(b), 4});
        }
        memory.put<std::uint8_t>(address + kVisible, 1);
        memory.put(address + kGeneration, generation);
        put_flags(address + kBoneFlags, 1, 1, 1);
    }
    void put_flags(std::uint64_t address, int a, int b, int c) {
        const std::array<std::uint8_t, 3> flags{static_cast<std::uint8_t>(a),
                                                static_cast<std::uint8_t>(b),
                                                static_cast<std::uint8_t>(c)};
        memory.put(address, flags);
    }
    // Moves an entity so that `offset` in it is the first byte of a page that can't be read.
    std::uint64_t cut(int i, std::uint32_t offset, std::uint32_t generation) {
        const std::uint64_t edge =
            kHeap + 0x90000 + static_cast<std::uint64_t>(i) * 0x10000 + kPageSize;
        put_entity(memory, edge - offset, i);
        put_visible(edge - offset, i, generation);
        memory.pages.erase(edge / kPageSize);
        memory.put<std::uint64_t>(slot(i), edge - offset);
        return edge - offset;
    }
};

// The entity's flag, then each bone's: V, O or ? for visible, occluded or unknown.
std::string flags_of(const Snapshot& snapshot, std::size_t place) {
    const Entity& entity = snapshot.entities.at(place);
    const auto letter = [](Visibility flag) {
        return flag == Visibility::Visible ? 'V' : flag == Visibility::Occluded ? 'O' : '?';
    };
    std::string result(1, letter(entity.visibility));
    for (std::size_t b = 0; b < entity.bone_count; ++b) {
        result += letter(snapshot.bone_visibility_of(entity)[b]);
    }
    return result;
}

// The same for candidates: 1 or 0 for the entity, then for each bone.
std::string candidates_of(const Snapshot& snapshot, std::size_t place,
                          Clock::duration age = Clock::duration::zero()) {
    const Entity& entity = snapshot.entities.at(place);
    const Clock::time_point now = snapshot.taken_at + age;
    const auto limit = std::chrono::milliseconds(50);
    std::string result = is_target_candidate(snapshot, entity, now, limit) ? "1" : "0";
    for (std::size_t b = 0; b < entity.bone_count; ++b) {
        result += is_target_candidate(snapshot, entity, b, now, limit) ? '1' : '0';
    }
    return result;
}

void expect_flags(const char* name, const Snapshot& snapshot, std::size_t place, const char* flags,
                  const char* candidates) {
    const std::string found = flags_of(snapshot, place);
    const std::string targets = candidates_of(snapshot, place);
    const bool passed = found == flags && targets == candidates;
    report(name, passed);
    if (!passed) std::printf("     flags %s, candidates %s\n", found.c_str(), targets.c_str());
}

void check_visibility() {
    {
        VisibleWorld world;
        Collector collector;
        const auto update = [&] {
            world.memory.reset_counts();
            collector.update(world.memory.reader(64), world.layout);
            return collector.current();
        };
        auto snapshot = update();
        report("visibility adds no call to a batch", world.memory.calls == 3);
        report("clock and generation kept", snapshot->visibility_clock == 100.0 &&
                                                snapshot->entities[0].visibility_generation == 100.0);

        world.put_flags(world.at(0) + kBoneFlags, 1, 0, 1);
        world.memory.put<std::uint8_t>(world.at(1) + kVisible, 0);
        world.memory.put<std::uint8_t>(world.at(2) + kVisible, 7);
        world.put_flags(world.at(2) + kBoneFlags, 0, 0xCC, 1);
        snapshot = update();
        expect_flags("mixed visible and occluded bones", *snapshot, 0, "VVOV", "1101");
        expect_flags("occluded entity with visible bones", *snapshot, 1, "OVVV", "0111");
        expect_flags("malformed flags unknown", *snapshot, 2, "?O?V", "0001");
        report("no such bone", !is_target_candidate(*snapshot, snapshot->entities[0], 3,
                                                    snapshot->taken_at, std::chrono::hours(1)));

        // Bone ids don't depend on which entities or bones are around them.
        world.memory.put(world.at(0) + kPosition, kNan);
        world.memory.put(kBones + 0x100 + 12, kNan);
        snapshot = update();
        report("entity with bad bones has no bone flags", flags_of(*snapshot, 0) == "O");
        expect_flags("bone ids stable after removals", *snapshot, 1, "?O?V", "0001");
        const float* bones = snapshot->bones_of(snapshot->entities[1]);
        report("bone flags in step with bones", snapshot->bones.size() == 9 &&
                                                    snapshot->bone_visibility.size() == 3 &&
                                                    bones[0] == 2.0f && bones[7] == 2.0f);
    }
    {
        VisibleWorld world;
        world.memory.put<std::uint32_t>(world.at(0) + kGeneration, 98);
        world.memory.put<std::uint32_t>(world.at(1) + kGeneration, 97);
        world.memory.put<std::uint32_t>(world.at(2) + kGeneration, 103);
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        auto snapshot = collector.current();
        expect_flags("generation at max_age", *snapshot, 0, "VVVV", "1111");
        expect_flags("stale generation unknown", *snapshot, 1, "????", "0000");
        expect_flags("generation from the future unknown", *snapshot, 2, "????", "0000");
        report("stale generation still reported",
               snapshot->entities[1].visibility_generation == 97.0 &&
                   !snapshot->entities[1].visibility_fresh &&
                   snapshot->entities[1].position[0] == 1.0f);

        world.layout.visibility.clock_address = 0x50000000;
        report("unreadable clock still publishes",
               collector.update(world.memory.reader(64), world.layout) == UpdateStatus::Published);
        expect_flags("unreadable clock unknown", *collector.current(), 0, "????", "0000");
    }
    {
        VisibleWorld world;
        world.layout.name.size = 0;
        Collector collector;
        const auto update = [&] {
            collector.update(world.memory.reader(64), world.layout);
            return collector.current();
        };
        const auto before = update();
        world.memory.put<std::uint32_t>(kClock, 101);
        // Slot 0 loses its generation, slot 1 all bone flags, slot 2 those after its first bone.
        world.cut(0, kGeneration, 101);
        world.cut(1, kBoneFlags, 101);
        world.cut(2, kBoneFlags + 1, 101);
        const auto after = update();
        report("partial reads keep the entities", after->frame == 2 && indices(*after) == "0 1 2");
        expect_flags("lost generation: no old or unproven flags", *after, 0, "????", "0000");
        report("lost generation absent", !after->entities[0].visibility_generation);
        expect_flags("lost bone flags aren't taken from the entity", *after, 1, "V???", "1000");
        expect_flags("partly lost bone flags", *after, 2, "VV??", "1100");
        report("generation of the partial read", after->entities[2].visibility_generation == 101.0);
        expect_flags("earlier snapshot keeps its flags", *before, 0, "VVVV", "1111");
    }
    {
        VisibleWorld world;
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        const auto before = collector.current();
        world.memory.put<std::uint32_t>(kClock, 200);
        for (int i = 0; i < 3; ++i) {
            world.memory.put(world.at(i) + kPosition, Point{9, -1, 4});
            world.memory.put<std::uint32_t>(world.at(i) + kGeneration, 200);
            world.memory.put<std::uint8_t>(world.at(i) + kVisible, 0);
        }
        bool preserved = true;
        for (int call = 0; call < 3; ++call) {
            world.memory.reset_counts();
            world.memory.fail_call = call;
            preserved = preserved &&
                        collector.update(world.memory.reader(64), world.layout) ==
                            UpdateStatus::ReadFailed &&
                        collector.current() == before;
        }
        report("failed calls keep positions, flags and generation together",
               preserved && before->visibility_clock == 100.0 &&
                   before->entities[1].visibility_generation == 100.0 &&
                   before->entities[1].position[0] == 1.0f && flags_of(*before, 1) == "VVVV");
        report("a preserved snapshot stops giving candidates",
               candidates_of(*before, 1, std::chrono::milliseconds(50)) == "1111" &&
                   candidates_of(*before, 1, std::chrono::milliseconds(51)) == "0000");
        world.memory.fail_call = -1;
        collector.update(world.memory.reader(64), world.layout);
        const auto after = collector.current();
        report("new positions and generation arrive together",
               after->entities[1].visibility_generation == 200.0 &&
                   after->entities[1].position[0] == 9.0f && flags_of(*after, 1) == "OVVV");
    }
    {
        VisibleWorld world;
        world.layout.visibility.bone_indirect = true;
        for (int i = 0; i < 3; ++i) {
            const std::uint64_t flags = kFlags + static_cast<std::uint64_t>(i) * 0x100;
            world.memory.put<std::uint64_t>(world.at(i) + kBoneFlags, flags);
            world.put_flags(flags, 0, 1, 0);
        }
        world.memory.put<std::uint64_t>(world.at(2) + kBoneFlags, 0);
        // Slot 1's flags are worked out again between the entity call and the bone call.
        world.memory.before_call = [&](int call) {
            if (call == 2) world.memory.put<std::uint32_t>(world.at(1) + kGeneration, 101);
        };
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        const auto snapshot = collector.current();
        report("bone flags through pointers in the same call", world.memory.calls == 3);
        expect_flags("bone flags through pointers", *snapshot, 0, "VOVO", "1010");
        expect_flags("generation changed during the update", *snapshot, 1, "????", "0000");
        expect_flags("null bone flag pointer", *snapshot, 2, "V???", "1000");
    }
    {
        // The flags are in the entity, but the positions are read a call later.
        VisibleWorld world;
        world.memory.before_call = [&](int call) {
            if (call == 2) world.memory.put<std::uint32_t>(world.at(1) + kGeneration, 101);
        };
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        const auto snapshot = collector.current();
        expect_flags("generation unchanged with later positions", *snapshot, 0, "VVVV", "1111");
        expect_flags("generation changed before the positions", *snapshot, 1, "????", "0000");
    }
    {
        VisibleWorld world;
        world.layout.visibility.mask = 0x4;
        world.memory.put<std::uint8_t>(world.at(0) + kVisible, 0x84);
        world.put_flags(world.at(0) + kBoneFlags, 4, 3, 0xFF);
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        expect_flags("flags with a mask", *collector.current(), 0, "VVOV", "1101");

        world.layout.visibility = VisibilityFields{};
        collector.update(world.memory.reader(64), world.layout);
        expect_flags("no visibility fields: unknown", *collector.current(), 0, "????", "0000");
    }
    const auto rejected = [](const char* name, auto change) {
        VisibleWorld world;
        change(world.layout);
        expect_status(name, world, UpdateStatus::BadSetup);
    };
    rejected("flags without a generation",
             [](Layout& l) { l.visibility.generation_type = ScalarType::None; });
    rejected("flags without a clock", [](Layout& l) { l.visibility.clock_address = 0; });
    rejected("float flag", [](Layout& l) { l.visibility.entity_type = ScalarType::F32; });
    rejected("bone flags without bones", [](Layout& l) { l.bones.count = 0; });
    rejected("overlapping bone flags", [](Layout& l) { l.visibility.bone_stride = 0; });
    rejected("max_age not finite", [](Layout& l) { l.visibility.max_age = kNan; });
}

// Snapshot flags cast to visibility.hpp's states, through its gate, selection and appearance.
void check_visibility_casts() {
    namespace vis = makingrest::visibility;
    VisibleWorld world;
    // The unknown and occluded bones are nearer the middle than the visible one.
    world.put_flags(world.at(0) + kBoneFlags, 7, 0, 1);
    world.memory.put<std::uint32_t>(world.at(1) + kGeneration, 97);  // Stale, so all unknown
    Collector collector;
    collector.update(world.memory.reader(64), world.layout);
    const auto snapshot = collector.current();
    expect_flags("flags to cast", *snapshot, 0, "V?OV", "1001");
    expect_flags("stale flags to cast", *snapshot, 1, "????", "0000");

    vis::SelectionParams params;
    params.fov_radius_px = 100.0f;
    params.freshness.current_generation = snapshot->frame;
    const auto candidates_for = [&](const Entity& entity) {
        std::vector<vis::TargetCandidate> result;
        for (std::size_t b = 0; b < entity.bone_count; ++b) {
            vis::TargetCandidate candidate;
            candidate.screen_x = static_cast<float>(b);
            candidate.bone_id = static_cast<std::uint32_t>(b);
            candidate.entity_id = entity.address;
            candidate.visibility.state =
                static_cast<vis::Visibility>(snapshot->bone_visibility_of(entity)[b]);
            candidate.visibility.generation = snapshot->frame;
            result.push_back(candidate);
        }
        return result;
    };

    const auto mixed = candidates_for(snapshot->entities[0]);
    report("cast flags keep their gates",
           mixed.size() == 3 &&
               vis::gate_candidate(mixed[0], params) == vis::Gate::Unknown &&
               vis::gate_candidate(mixed[1], params) == vis::Gate::Occluded &&
               vis::gate_candidate(mixed[2], params) == vis::Gate::Eligible);
    report("cast flags keep their appearance",
           mixed.size() == 3 &&
               vis::select_appearance(mixed[0].visibility, params.freshness) ==
                   vis::Appearance::None &&
               vis::select_appearance(mixed[1].visibility, params.freshness) ==
                   vis::Appearance::Occluded &&
               vis::select_appearance(mixed[2].visibility, params.freshness) ==
                   vis::Appearance::Visible);
    vis::TargetLock lock;
    const auto chosen = vis::select_target(mixed.data(), mixed.size(), params, lock);
    report("only the visible bone is selected after a cast",
           chosen.target != nullptr && chosen.target->bone_id == 2 && chosen.stats.eligible == 1);

    const auto stale = candidates_for(snapshot->entities[1]);
    vis::TargetLock stale_lock;
    const auto none = vis::select_target(stale.data(), stale.size(), params, stale_lock);
    report("cast unknown flags select nothing", none.target == nullptr && !stale_lock.active &&
                                                    none.stats.rejected_unknown == 3);
}

constexpr std::uint64_t kFrame = 0x51000000;
constexpr std::uint64_t kActiveCamera = 0x52000000;  // A pointer to one of the cameras
constexpr std::uint64_t kCameras = 0x53000000;
constexpr std::uint64_t kCameraMatrix = 0x40;
constexpr std::uint64_t kCameraFrame = 0x80;
constexpr std::uint64_t kTransforms = 0x60000000;
constexpr std::uint32_t kTransform = 0x60;  // In the entity, a pointer to its transform

// Entities whose positions are sums over a transform hierarchy, seen by the active camera. What is
// stored at kPosition and kHead in them is wrong, so that any use of it shows.
struct SemanticWorld : VisibleWorld {
    static constexpr int kDepth = 3;
    int generation_calls = 0;
    int matrix_calls = 0;
    int position_calls = 0;
    std::vector<std::uint32_t> asked;  // Slots of the last position call
    bool positions_fail = false;
    bool failed = false;  // A read failed as a whole.

    SemanticWorld() {
        layout.view_matrix = 0;
        layout.position = 0;
        layout.head.reset();
        layout.head_rise[1] = 2.0f;
        layout.semantic.generation = read_generation;
        layout.semantic.view_projection = read_matrix;
        layout.semantic.positions = read_positions;
        layout.semantic.context = this;
        put_frame(7, 0, 10.0f);
        for (int i = 0; i < 3; ++i) memory.put<std::uint64_t>(at(i) + kTransform, transform(i));
    }
    SemanticWorld(const SemanticWorld&) = delete;
    SemanticWorld& operator=(const SemanticWorld&) = delete;

    static std::uint64_t transform(int i) {
        return kTransforms + static_cast<std::uint64_t>(i) * 0x10000;
    }
    static std::uint64_t hierarchy(int i) { return transform(i) + 0x1000; }
    static std::uint64_t camera(int number) {
        return kCameras + static_cast<std::uint64_t>(number) * 0x1000;
    }

    // Everything the game changes in one frame. Entity i ends up at (x + i, 2, 5).
    void put_frame(std::uint32_t frame, int active, float x) {
        memory.put(kFrame, frame);
        memory.put<std::uint64_t>(kActiveCamera, camera(active));
        for (int c = 0; c < 2; ++c) {
            const float matrix[16] = {1.5f + static_cast<float>(c), 0, 0, 0, 0, 2, 0, 0, 0, 0, 1,
                                      -0.1f, 0, 0, 1, 0};
            memory.put(camera(c) + kCameraMatrix, matrix);
            memory.put(camera(c) + kCameraFrame, frame);
        }
        for (int i = 0; i < 3; ++i) {
            memory.put<std::uint64_t>(transform(i), hierarchy(i));
            memory.put<std::int32_t>(transform(i) + 8, kDepth - 1);
            memory.put<std::uint64_t>(hierarchy(i), hierarchy(i) + 0x1000);
            memory.put<std::uint64_t>(hierarchy(i) + 8, hierarchy(i) + 0x2000);
            memory.put(hierarchy(i) + 16, frame);
            const Point locals[kDepth] = {{x, 0, 5}, {static_cast<float>(i), 0, 0}, {0, 2, 0}};
            const std::int32_t parents[kDepth] = {-1, 0, 1};
            memory.put(hierarchy(i) + 0x1000, locals);
            memory.put(hierarchy(i) + 0x2000, parents);
        }
    }

    template <typename T>
    bool fetch(const MemoryReader& reader, std::uint64_t address, T& value) {
        if (address < kLowestAddress) return false;
        ReadRange range{address, &value, sizeof(value), 0};
        if (!reader.read(reader.context, &range, 1)) {
            failed = true;
            return false;
        }
        return range.bytes_read == sizeof(value);
    }

    static bool read_generation(void* context, const MemoryReader& reader,
                                std::uint64_t& generation) {
        SemanticWorld& world = *static_cast<SemanticWorld*>(context);
        ++world.generation_calls;
        std::uint32_t frame = 0;
        if (!world.fetch(reader, kFrame, frame)) return false;
        generation = frame;
        return true;
    }

    static bool read_matrix(void* context, const MemoryReader& reader, std::uint64_t,
                            SemanticMatrix& matrix) {
        SemanticWorld& world = *static_cast<SemanticWorld*>(context);
        ++world.matrix_calls;
        world.failed = false;
        std::uint64_t active = 0;
        std::uint32_t frame = 0;
        if (world.fetch(reader, kActiveCamera, active) && active != 0 &&
            world.fetch(reader, active + kCameraMatrix, matrix.values) &&
            world.fetch(reader, active + kCameraFrame, frame)) {
            matrix.generation = frame;
        }
        return !world.failed;
    }

    static bool read_positions(void* context, const MemoryReader& reader, std::uint64_t,
                               SemanticPosition* entities, std::size_t count) {
        SemanticWorld& world = *static_cast<SemanticWorld*>(context);
        ++world.position_calls;
        world.failed = false;
        world.asked.clear();
        for (std::size_t i = 0; i < count; ++i) {
            world.asked.push_back(entities[i].index);
            world.read_position(reader, entities[i]);
        }
        return !world.failed && !world.positions_fail;
    }

    void read_position(const MemoryReader& reader, SemanticPosition& entity) {
        std::uint64_t address = 0, tree = 0, locals = 0, parents = 0;
        std::int32_t node = -1;
        std::uint32_t frame = 0;
        if (!fetch(reader, entity.address + kTransform, address) ||
            !fetch(reader, address, tree) || !fetch(reader, address + 8, node) ||
            !fetch(reader, tree, locals) || !fetch(reader, tree + 8, parents) ||
            !fetch(reader, tree + 16, frame)) {
            return;
        }
        for (int depth = 0; node >= 0; ++depth) {
            Point local{};
            const auto place = static_cast<std::uint64_t>(node);
            if (depth == kDepth || !fetch(reader, locals + place * sizeof(local), local) ||
                !fetch(reader, parents + place * sizeof(node), node)) {
                return;
            }
            entity.position[0] += local.x;
            entity.position[1] += local.y;
            entity.position[2] += local.z;
        }
        entity.generation = frame;
    }
};

// True when the matrix, every position and the generation are all of one put_frame.
bool holds_frame(const Snapshot& snapshot, std::uint64_t frame, int camera, float x) {
    if (snapshot.source_generation != frame ||
        snapshot.view_matrix[0] != 1.5f + static_cast<float>(camera)) {
        return false;
    }
    for (const Entity& entity : snapshot.entities) {
        if (entity.position[0] != x + static_cast<float>(entity.index) ||
            entity.position[1] != 2.0f || entity.position[2] != 5.0f) {
            return false;
        }
    }
    return true;
}

void check_semantic_values() {
    SemanticWorld world;
    Collector collector;
    const auto update = [&] { return collector.update(world.memory.reader(64), world.layout); };
    report("semantic snapshot published", update() == UpdateStatus::Published);
    const auto first = collector.current();
    report("semantic matrix and positions",
           indices(*first) == "0 1 2" && holds_frame(*first, 7, 0, 10.0f));
    report("semantic head from rise", first->entities[1].head[0] == 11.0f &&
                                          first->entities[1].head[1] == 4.0f &&
                                          first->entities[1].head[2] == 5.0f);
    report("other fields beside semantic positions",
           first->entities[1].health == 51.0 && std::string(first->entities[1].name) == "unit 1" &&
               first->entities[1].address == world.at(1) && flags_of(*first, 1) == "VVVV");
    report("one matrix and one position call per update",
           world.matrix_calls == 1 && world.position_calls == 1 && world.generation_calls == 2 &&
               world.asked == std::vector<std::uint32_t>{0, 1, 2});

    world.put_frame(8, 1, 20.0f);
    report("active camera changed", update() == UpdateStatus::Published);
    report("new camera and positions in the next snapshot",
           collector.current()->frame == 2 && holds_frame(*collector.current(), 8, 1, 20.0f));
    report("earlier semantic snapshot unchanged", holds_frame(*first, 7, 0, 10.0f));
    world.memory.put<std::uint64_t>(kActiveCamera, SemanticWorld::camera(0));
    update();
    report("camera change alone", holds_frame(*collector.current(), 8, 0, 20.0f));

    world.layout.transpose_matrix = true;
    update();
    const float* matrix = collector.current()->view_matrix;
    report("semantic matrix transposed",
           matrix[0] == 1.5f && matrix[14] == -0.1f && matrix[11] == 1.0f);
    world.layout.transpose_matrix = false;

    // The entity's own head offset is still allowed, and is read in the same generation.
    world.layout.head = kHead;
    update();
    report("head from the entity", collector.current()->entities[2].head[0] == 2.0f &&
                                       collector.current()->entities[2].position[0] == 22.0f);

    world.layout.max_entities = 0;
    report("no entities: no position call",
           update() == UpdateStatus::Published && world.position_calls == 5 &&
               collector.current()->entities.empty());
}

void check_semantic_partial() {
    const auto omits = [](const char* name, const char* expected, auto change) {
        SemanticWorld world;
        change(world);
        expect_indices(name, world, expected);
        Collector collector;
        collector.update(world.memory.reader(1), world.layout);
        report("  others keep their positions", indices(*collector.current()) == expected &&
                                                    holds_frame(*collector.current(), 7, 0, 10.0f));
    };
    omits("null transform omitted", "0 2", [](SemanticWorld& w) {
        w.memory.put<std::uint64_t>(w.at(1) + kTransform, 0);
    });
    omits("stale transform omitted", "0 2", [](SemanticWorld& w) {
        w.memory.put<std::uint32_t>(SemanticWorld::hierarchy(1) + 16, 6);
    });
    omits("transform from a later generation omitted", "0 2", [](SemanticWorld& w) {
        w.memory.put<std::uint32_t>(SemanticWorld::hierarchy(1) + 16, 8);
    });
    omits("unreadable hierarchy omitted", "1 2", [](SemanticWorld& w) {
        w.memory.pages.erase((SemanticWorld::hierarchy(0) + 0x1000) / kPageSize);
    });
    omits("semantic NaN omitted", "0 1", [](SemanticWorld& w) {
        w.memory.put(SemanticWorld::hierarchy(2) + 0x1000, kNan);
    });
    omits("semantic infinity omitted", "0 1", [](SemanticWorld& w) {
        w.memory.put(SemanticWorld::hierarchy(2) + 0x1000, kInf);
    });
    omits("semantic position out of range omitted", "0 1", [](SemanticWorld& w) {
        w.memory.put(SemanticWorld::hierarchy(2) + 0x1000, 2e6f);
    });
    omits("every transform null: empty snapshot", "", [](SemanticWorld& w) {
        for (int i = 0; i < 3; ++i) w.memory.put<std::uint64_t>(w.at(i) + kTransform, 0);
    });

    SemanticWorld world;
    world.memory.pages.erase(world.at(0) / kPageSize);
    world.memory.put<std::int32_t>(world.at(2) + kHealth, -1);
    expect_indices("unreadable and invalid entities omitted", world, "1");
    report("  without asking for their positions", world.asked == std::vector<std::uint32_t>{1});

    // Entities in the list itself. All are gone, so the list is unreadable, and then one is back.
    SemanticWorld in_list;
    in_list.layout.entity_pointers = false;
    in_list.layout.entity_list = kHeap;
    in_list.layout.stride = 0x10000;
    expect_indices("semantic positions of inline entities", in_list, "0 1 2");
    const auto pages = in_list.memory.pages;
    for (int i = 0; i < 3; ++i) in_list.memory.pages.erase(in_list.at(i) / kPageSize);
    expect_status("inline entities unreadable", in_list, UpdateStatus::ReadFailed);
    in_list.memory.pages = pages;
    in_list.memory.pages.erase(in_list.at(1) / kPageSize);
    expect_indices("one inline entity unreadable", in_list, "0 2");

    SemanticWorld narrow;
    narrow.layout.pointer_size = 4;
    narrow.layout.stride = 4;
    for (int i = 0; i < 3; ++i) {
        narrow.memory.put(narrow.slot(i), static_cast<std::uint32_t>(narrow.at(i)));
    }
    expect_indices("semantic positions through 32-bit pointers", narrow, "0 1 2");
}

void check_semantic_stale() {
    // Each change leaves new positions in memory, none of which may show.
    const auto preserves = [](const char* name, UpdateStatus expected, auto change) {
        SemanticWorld world;
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        const auto before = collector.current();
        world.put_frame(8, 1, 20.0f);
        change(world);
        const UpdateStatus status = collector.update(world.memory.reader(64), world.layout);
        const bool passed = status == expected && collector.current() == before &&
                            before->frame == 1 && indices(*before) == "0 1 2" &&
                            holds_frame(*before, 7, 0, 10.0f);
        report(name, passed);
        if (!passed) std::printf("     status %d\n", static_cast<int>(status));
    };
    const auto active = SemanticWorld::camera(1);
    preserves("stale: no active camera", UpdateStatus::ReadFailed, [](SemanticWorld& w) {
        w.memory.put<std::uint64_t>(kActiveCamera, 0);
    });
    preserves("stale: camera unreadable", UpdateStatus::ReadFailed, [&](SemanticWorld& w) {
        w.memory.pages.erase(active / kPageSize);
    });
    preserves("stale: matrix from an earlier generation", UpdateStatus::ReadFailed,
              [&](SemanticWorld& w) { w.memory.put<std::uint32_t>(active + kCameraFrame, 7); });
    preserves("stale: semantic matrix not finite", UpdateStatus::InvalidData,
              [&](SemanticWorld& w) { w.memory.put(active + kCameraMatrix + 60, kNan); });
    preserves("stale: generation unreadable", UpdateStatus::ReadFailed,
              [](SemanticWorld& w) { w.memory.pages.erase(kFrame / kPageSize); });
    preserves("stale: position source failed", UpdateStatus::ReadFailed,
              [](SemanticWorld& w) { w.positions_fail = true; });
    preserves("stale: no fixed matrix instead", UpdateStatus::BadSetup, [](SemanticWorld& w) {
        w.memory.put<std::uint64_t>(kActiveCamera, 0);
        w.layout.view_matrix = kMatrix;
    });

    // The game moves on, or a read fails, at each read of an update in turn.
    SemanticWorld counted;
    Collector counter;
    counter.update(counted.memory.reader(64), counted.layout);
    const int calls = counted.memory.calls;
    bool moved = true, failed = true;
    for (int i = 0; i < calls; ++i) {
        SemanticWorld world;
        Collector collector;
        collector.update(world.memory.reader(64), world.layout);
        const auto before = collector.current();
        world.memory.reset_counts();
        world.memory.before_call = [&](int call) {
            if (call == i) world.put_frame(8, 1, 20.0f);
        };
        const UpdateStatus status = collector.update(world.memory.reader(64), world.layout);
        const auto after = collector.current();
        // Only a change before the first read is in time for this update.
        moved = moved && (i == 0 ? status == UpdateStatus::Published &&
                                       holds_frame(*after, 8, 1, 20.0f) && indices(*after) == "0 1 2"
                                 : status == UpdateStatus::ReadFailed && after == before);
        world.memory.before_call = nullptr;
        world.memory.reset_counts();
        world.memory.fail_call = i;
        failed = failed &&
                 collector.update(world.memory.reader(64), world.layout) ==
                     UpdateStatus::ReadFailed &&
                 collector.current() == after;
        world.memory.fail_call = -1;
        moved = moved &&
                collector.update(world.memory.reader(64), world.layout) ==
                    UpdateStatus::Published &&
                holds_frame(*collector.current(), 8, 1, 20.0f);
    }
    report("generations never mixed, whenever the game moves on", calls > 10 && moved);
    report("any failed read keeps the semantic snapshot", failed);

    SemanticWorld world;
    Collector collector;
    collector.update(world.memory.reader(64), world.layout);
    const auto before = collector.current();
    world.memory.put<std::uint64_t>(kActiveCamera, 0);
    collector.update(world.memory.reader(64), world.layout);
    report("a preserved semantic snapshot keeps its age and expires",
           collector.current() == before &&
               candidates_of(*before, 1, std::chrono::milliseconds(50)) == "1111" &&
               candidates_of(*before, 1, std::chrono::milliseconds(51)) == "0000");
}

void check_semantic_setup() {
    const auto rejected = [](const char* name, auto change) {
        SemanticWorld world;
        change(world.layout);
        expect_status(name, world, UpdateStatus::BadSetup);
        report("  without reading", world.memory.calls == 0 && world.generation_calls == 0 &&
                                        world.matrix_calls == 0 && world.position_calls == 0);
    };
    rejected("both matrix sources", [](Layout& l) { l.view_matrix = kMatrix; });
    rejected("both position sources", [](Layout& l) { l.position = kPosition; });
    rejected("semantic matrix with fixed positions", [](Layout& l) {
        l.semantic.positions = nullptr;
        l.position = kPosition;
    });
    rejected("fixed matrix with semantic positions", [](Layout& l) {
        l.semantic.view_projection = nullptr;
        l.view_matrix = kMatrix;
    });
    rejected("semantic matrix alone", [](Layout& l) { l.semantic.positions = nullptr; });
    rejected("semantic positions alone", [](Layout& l) { l.semantic.view_projection = nullptr; });
    rejected("semantic sources without a generation",
             [](Layout& l) { l.semantic.generation = nullptr; });

    // The same collector can change between the two kinds, but never within a snapshot.
    SemanticWorld world;
    Collector collector;
    const Layout semantic = world.layout;
    Layout fixed = semantic;
    fixed.semantic = SemanticSources{};
    fixed.semantic.context = &world;  // Not a source by itself
    fixed.view_matrix = kMatrix;
    fixed.position = kPosition;
    collector.update(world.memory.reader(64), semantic);
    collector.update(world.memory.reader(64), fixed);
    const auto snapshot = collector.current();
    report("fixed layout after a semantic one",
           snapshot->frame == 2 && !snapshot->source_generation && world.matrix_calls == 1 &&
               snapshot->entities.size() == 3 && snapshot->entities[1].position[0] == 1.0f &&
               snapshot->entities[1].position[1] == -1.0f);
}

#ifdef MAKINGREST_OVERLAY
void check_semantic_figures() {
    SemanticWorld world;
    world.memory.put<std::uint64_t>(world.at(1) + kTransform, 0);
    world.put_frame(7, 0, -1.0f);  // Near the middle of the view
    world.layout.head_rise[1] = 0.25f;  // Any higher and it is above the view.
    Collector collector;
    const auto draw = [&] {
        collector.update(world.memory.reader(64), world.layout);
        const auto snapshot = collector.current();
        bool matches = true;
        std::string slots;
        imgui_stub::reset();
        for_each_figure(
            *snapshot, FigureOptions{800.0f, 600.0f},
            [](const Entity&) { return makingrest_figure::StyleRole::Neutral; },
            [&](const FigureItem& item) {
                slots += std::to_string(item.entity.index);
                matches = matches && item.figure.bottom_world == item.entity.position &&
                          item.figure.row_major_matrix == snapshot->view_matrix;
                makingrest_figure::draw_figure(item.figure, item.style);
            });
        return matches && slots == "02" && imgui_stub::background.rects.size() == 2;
    };
    // Entity 2 is at x = 1 and depth 5, so it is right of the middle by 1.5 / 5 of half the width,
    // then by 2.5 / 5 once the other camera is active.
    const auto middle = [] {
        const auto& rects = imgui_stub::background.rects;
        return rects.size() == 2 ? (rects[1].a.x + rects[1].b.x) / 2.0f : kNan;
    };
    report("semantic figures drawn", draw());
    report("semantic figure place", std::fabs(middle() - 520.0f) < 1.0f);
    world.put_frame(8, 1, -1.0f);
    report("semantic figures drawn after a camera change", draw());
    report("figure follows the active camera", std::fabs(middle() - 600.0f) < 1.0f);
    world.memory.put<std::uint64_t>(kActiveCamera, 0);
    report("figures stay while there is no camera",
           draw() && std::fabs(middle() - 600.0f) < 1.0f && collector.current()->frame == 2);
}

void check_figures() {
    using makingrest_figure::StyleRole;
    InlineWorld world(3);
    world.layout.armor.required = false;
    world.memory.put(world.at(0) + kArmor, kNan);
    world.memory.put(world.at(1) + kPosition, kNan);
    world.layout.bones.count = 2;  // The position and head, 16 bytes apart
    world.layout.bones.offset = kPosition;
    world.layout.bones.stride = kHead - kPosition;
    Collector collector;
    collector.update(world.memory.reader(), world.layout);
    const auto snapshot = collector.current();

    FigureOptions options{800.0f, 600.0f};
    options.style.thickness = 2.0f;
    options.style.rgba[3] = 0.5f;
    options.connector = true;
    std::vector<std::uint32_t> visited;
    imgui_stub::reset();
    const makingrest_figure::PointLink link{0, 1};
    for_each_figure(
        *snapshot, options,
        [](const Entity& entity) {
            return entity.index == 0 ? StyleRole::Friendly : StyleRole::Active;
        },
        [&](const FigureItem& item) {
            visited.push_back(item.entity.index);
            const makingrest_figure::Figure& figure = item.figure;
            const bool first = item.entity.index == 0;
            report("figure inputs",
                   figure.bottom_world == item.entity.position &&
                       figure.top_world == item.entity.head &&
                       figure.row_major_matrix == snapshot->view_matrix &&
                       figure.display_width == 800.0f && figure.display_height == 600.0f &&
                       figure.box && figure.connector && figure.show_meters &&
                       figure.primary_meter == &item.entity.health_meter &&
                       (figure.secondary_meter == nullptr) == first);
            report("figure style", item.style.rgba[first ? 1 : 0] == 1.0f &&
                                       item.style.rgba[first ? 0 : 1] == 0.0f &&
                                       item.style.rgba[3] == 0.5f && item.style.thickness == 2.0f);
            makingrest_figure::draw_figure(figure, item.style);
            makingrest_figure::draw_links(item.bones, item.bone_count, &link, 1,
                                          figure.row_major_matrix, figure.display_width,
                                          figure.display_height, item.style);
        });
    report("figures visited in order", visited == std::vector<std::uint32_t>{0, 2});
    // Two boxes, each with a connector, a bone, a health meter, and two shadowed texts. The second
    // also has an armor meter. A meter is a background and a fill.
    const ImDrawList& drawn = imgui_stub::background;
    report("figures drawn", drawn.rects.size() == 2 && drawn.lines.size() == 4 &&
                                drawn.fills.size() == 6 && drawn.texts.size() == 8 &&
                                drawn.texts[1].text == "unit 0" && drawn.texts[3].text == "50");

    int calls = 0;
    for_each_figure(
        Snapshot{}, options, [](const Entity&) { return StyleRole::Neutral; },
        [&](const FigureItem&) { ++calls; });
    report("empty snapshot has no figures", calls == 0);
}
#endif

}  // namespace

int main() {
    check_values();
    check_coalescing();
    check_partial_reads();
    check_stale();
    check_invalid_entities();
    check_bones();
    check_bounds();
    check_order();
    check_visibility();
    check_visibility_casts();
    check_semantic_values();
    check_semantic_partial();
    check_semantic_stale();
    check_semantic_setup();
#ifdef MAKINGREST_OVERLAY
    check_figures();
    check_semantic_figures();
#endif
    std::printf("%d checks, %d failed\n", checks, failures);
    return failures == 0 ? 0 : 1;
}
