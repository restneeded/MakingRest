#pragma once

// Collects the fields a frame needs in a few large reads, checks them, and publishes them together
// as an immutable snapshot. It never touches a process itself: memory is read through a callback.
// It doesn't find the active camera or walk transforms either. When the matrix or positions have to
// be computed, the application does that in the callbacks it sets in Layout::semantic.
//
//   makingrest_snapshot::Collector collector;
//   collector.update(reader, layout);          // Once per frame, or on a thread of its own
//   const auto snapshot = collector.current(); // Keep this alive while drawing from it
//
// With MAKINGREST_OVERLAY defined, for_each_figure turns a snapshot into figure.hpp's inputs.

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <memory>
#include <mutex>
#include <optional>
#include <utility>
#include <vector>

#ifdef MAKINGREST_OVERLAY
#include "figure.hpp"
#endif

namespace makingrest_snapshot {

inline constexpr std::uint32_t kMaxEntities = 4096;
inline constexpr std::uint32_t kMaxBones = 128;
inline constexpr std::uint32_t kMaxNameBytes = 63;
inline constexpr std::uint64_t kPageSize = 4096;
inline constexpr std::uint64_t kLowestAddress = 0x10000;  // Windows never maps anything below this.

// ---- Reading ----

struct ReadRange {
    std::uint64_t address;
    void* destination;
    std::size_t size;
    std::size_t bytes_read;  // Set by the callback. 0 on entry.
};

struct MemoryReader {
    // Reads every range in one operation and sets how many bytes from the start of each are valid.
    // An unreadable or partly readable range isn't an error: set a smaller bytes_read and return
    // true. Return false only when the operation itself failed, which abandons the update.
    bool (*read)(void* context, ReadRange* ranges, std::size_t count) = nullptr;
    void* context = nullptr;

    // Most ranges the callback takes per call. Leave it at 1 for a reader without batching.
    std::size_t max_ranges = 1;
    // Longest range that merging may produce.
    std::size_t max_range_bytes = 1024 * 1024;
    // Reads this close together become one range, which also reads the bytes between them. Pages
    // that hold no wanted bytes are never touched. Lower it where bytes cost more than calls.
    std::size_t merge_gap = 4096;
};

// Gathers small reads, then issues them as few merged ranges. Results stay valid until clear().
class ReadPlan {
public:
    void clear(std::uint64_t highest_address) {
        highest_address_ = highest_address;
        flushed_ = 0;
        pieces_.clear();
        data_.clear();
    }

    // Queues a read of `size` bytes at base + offset and returns its id. Ids are consecutive. An
    // address that is too low or would wrap is never read, and reports no bytes.
    std::size_t add(std::uint64_t base, std::uint64_t offset, std::size_t size) {
        Piece piece{0, size, data_.size(), 0};
        if (base >= kLowestAddress && base <= highest_address_ &&
            offset <= highest_address_ - base && size <= highest_address_ - base - offset) {
            piece.address = base + offset;
        }
        data_.resize(data_.size() + size);
        pieces_.push_back(piece);
        return pieces_.size() - 1;
    }

    // Reads everything queued since the last flush. Returns false when a callback failed.
    bool flush(const MemoryReader& reader) {
        order_.clear();
        for (; flushed_ < pieces_.size(); ++flushed_) {
            if (pieces_[flushed_].address != 0) order_.push_back(flushed_);
        }
        std::sort(order_.begin(), order_.end(), [&](std::size_t a, std::size_t b) {
            return pieces_[a].address < pieces_[b].address;
        });
        if (!read_pieces(reader, false)) return false;

        // One bad page can fail a whole merged range. Ask again, page by page, for what was lost,
        // so that merging never costs an entity whose own memory is readable.
        std::vector<std::size_t> lost;
        for (const Range& range : ranges_) {
            if (range.count < 2 || page(range.start) == page(range.start + range.size - 1)) continue;
            for (std::size_t i = 0; i < range.count; ++i) {
                const std::size_t id = order_[range.first + i];
                if (!complete(id)) lost.push_back(id);
            }
        }
        if (lost.empty()) return true;
        order_.swap(lost);
        return read_pieces(reader, true);
    }

    const unsigned char* data(std::size_t id) const { return data_.data() + pieces_[id].offset; }
    std::size_t covered(std::size_t id) const { return pieces_[id].covered; }
    bool complete(std::size_t id) const { return pieces_[id].covered == pieces_[id].size; }

    template <typename T>
    T value(std::size_t id) const {
        T result;
        std::memcpy(&result, data(id), sizeof(result));
        return result;
    }

private:
    struct Piece {
        std::uint64_t address;  // 0 when it must not be read
        std::size_t size;
        std::size_t offset;   // Into data_
        std::size_t covered;  // Bytes read, from the start
    };
    struct Range {
        std::uint64_t start;
        std::size_t size;
        std::size_t first, count;  // The pieces it covers, as positions in order_
    };

    static std::uint64_t page(std::uint64_t address) { return address / kPageSize; }

    static bool joins(const Range& range, const Piece& piece, const MemoryReader& reader,
                      bool within_page) {
        const std::uint64_t end = range.start + range.size;
        const std::uint64_t piece_end = piece.address + piece.size;
        if (piece_end - range.start > reader.max_range_bytes) return false;
        if (within_page) return page(range.start) == page((piece_end > end ? piece_end : end) - 1);
        if (piece.address <= end) return true;
        return piece.address - end <= reader.merge_gap && page(piece.address) - page(end - 1) <= 1;
    }

    // Reads the pieces named by order_, which is sorted by address.
    bool read_pieces(const MemoryReader& reader, bool within_page) {
        ranges_.clear();
        for (std::size_t i = 0; i < order_.size(); ++i) {
            const Piece& piece = pieces_[order_[i]];
            if (ranges_.empty() || !joins(ranges_.back(), piece, reader, within_page)) {
                ranges_.push_back({piece.address, piece.size, i, 1});
                continue;
            }
            Range& range = ranges_.back();
            const auto size = static_cast<std::size_t>(piece.address + piece.size - range.start);
            if (size > range.size) range.size = size;
            ++range.count;
        }

        std::size_t total = 0;
        for (const Range& range : ranges_) total += range.size;
        buffer_.resize(total);
        requests_.clear();
        total = 0;
        for (const Range& range : ranges_) {
            requests_.push_back({range.start, buffer_.data() + total, range.size, 0});
            total += range.size;
        }

        for (std::size_t first = 0; first < requests_.size();) {
            const std::size_t left = requests_.size() - first;
            const std::size_t count = left < reader.max_ranges ? left : reader.max_ranges;
            if (!reader.read(reader.context, requests_.data() + first, count)) return false;
            first += count;
        }

        const unsigned char* source = buffer_.data();
        for (std::size_t r = 0; r < ranges_.size(); ++r) {
            const Range& range = ranges_[r];
            const std::size_t received = requests_[r].bytes_read;
            if (received > range.size) return false;  // The callback's counts can't be trusted.
            for (std::size_t i = 0; i < range.count; ++i) {
                Piece& piece = pieces_[order_[range.first + i]];
                const auto offset = static_cast<std::size_t>(piece.address - range.start);
                const std::size_t available = received > offset ? received - offset : 0;
                const std::size_t covered = available < piece.size ? available : piece.size;
                if (covered <= piece.covered) continue;
                std::memcpy(data_.data() + piece.offset, source + offset, covered);
                piece.covered = covered;
            }
            source += range.size;
        }
        return true;
    }

    std::uint64_t highest_address_ = 0;
    std::size_t flushed_ = 0;
    std::vector<Piece> pieces_;
    std::vector<unsigned char> data_;
    std::vector<std::size_t> order_;
    std::vector<Range> ranges_;
    std::vector<unsigned char> buffer_;
    std::vector<ReadRange> requests_;
};

// ---- Layout ----

// U64 values above 2^53 count as unreadable, because a double can't hold them exactly.
enum class ScalarType { None, U8, U16, I32, U32, U64, F32, F64 };

// A number in the entity. A value that is unreadable, not finite, or outside min to max drops the
// entity when the field is required, and is left out of it otherwise.
struct ScalarField {
    ScalarType type = ScalarType::None;  // None means the game has no such field.
    std::uint32_t offset = 0;
    double min = 0.0;
    double max = 100.0;
    double full = 0.0;  // The value of a full meter. 0 means max.
    bool required = true;
};

// UTF-8 text. It ends at a zero byte or after `size` bytes.
struct NameField {
    std::uint32_t size = 0;  // 0 means no name. At most kMaxNameBytes.
    std::uint32_t offset = 0;
    bool indirect = false;  // The offset holds a pointer to the text.
    bool required = false;
};

// Positions of 3 floats each, `stride` bytes apart. An entity has all of its bones or none.
struct BoneField {
    std::uint32_t count = 0;  // 0 means no bones. At most kMaxBones.
    std::uint32_t offset = 0;
    std::uint32_t stride = 12;
    bool indirect = false;  // The offset holds a pointer to the first bone.
    bool required = false;
};

// Flags the game or a scan keeps about what can be seen, and when they were last worked out. They
// are the only source of visibility: nothing is guessed from other fields, from the entity's flag
// for its bones, or the other way round.
struct VisibilityFields {
    // Integers. With no mask, 0 is occluded, 1 is visible and anything else is unknown. With one,
    // the flag is visible when any of the mask's bits is set.
    ScalarType entity_type = ScalarType::None;
    std::uint32_t entity_offset = 0;
    ScalarType bone_type = ScalarType::None;  // One flag per bone, in the order of the bones
    std::uint32_t bone_offset = 0;
    std::uint32_t bone_stride = 1;
    bool bone_indirect = false;  // The offset holds a pointer to the first bone's flag.
    std::uint32_t mask = 0;

    // The update counter or time of the entity's flags, and the address of the game's current one,
    // of the same type. Both are needed for any flag. Flags more than max_age from the current
    // value, in either direction, are unknown.
    ScalarType generation_type = ScalarType::None;
    std::uint32_t generation_offset = 0;
    std::uint64_t clock_address = 0;
    double max_age = 0.0;
};

inline bool has_visibility(const VisibilityFields& fields) {
    return fields.entity_type != ScalarType::None || fields.bone_type != ScalarType::None;
}

// What the callbacks below fill in. `generation` is that of the frame the value belongs to. Leave it
// unset when there is no value, as for a null or unreadable pointer. A value from any generation but
// the update's own is stale and is never used.
struct SemanticMatrix {
    float values[16] = {};  // View-projection. Layout::transpose_matrix applies to it.
    std::optional<std::uint64_t> generation;
};

struct SemanticPosition {
    std::uint32_t index = 0;    // The entity's slot and address, set by the collector
    std::uint64_t address = 0;
    float position[3] = {};     // In world space
    std::optional<std::uint64_t> generation;
};

// Callbacks supplied by the application, for a matrix and positions that no fixed address or offset
// holds, such as the matrix of whichever camera is active, or a position that is the product of a
// transform hierarchy. The callbacks find and compute these. This header only calls them and checks
// what they return. Set all three or none. They replace Layout::view_matrix and Layout::position,
// which must then stay 0: there is no falling back from one kind of source to the other.
//
// Each is called on every update, so a change of camera shows in the next snapshot. Return false
// when the operation itself failed, which abandons the update.
struct SemanticSources {
    // The game's current frame counter. It is read before and after everything else, and an update
    // that it changed during is abandoned. Changes that don't move it can't be noticed.
    bool (*generation)(void* context, const MemoryReader& reader,
                       std::uint64_t& generation) = nullptr;
    // Having no matrix, or a stale one, abandons the update.
    bool (*view_projection)(void* context, const MemoryReader& reader, std::uint64_t generation,
                            SemanticMatrix& matrix) = nullptr;
    // Given every readable entity at once, so that their reads can be batched. An entity whose
    // position is absent, stale, not finite or not believable is left out, and no other.
    bool (*positions)(void* context, const MemoryReader& reader, std::uint64_t generation,
                      SemanticPosition* entities, std::size_t count) = nullptr;
    void* context = nullptr;
};

inline bool has_semantic_sources(const SemanticSources& sources) {
    return sources.generation != nullptr || sources.view_projection != nullptr ||
           sources.positions != nullptr;
}

struct Layout {
    std::uint64_t view_matrix = 0;  // 16 floats
    // Set this for a matrix stored for row vectors (v * M). See project_ndc in projection.hpp.
    bool transpose_matrix = false;

    std::uint64_t entity_list = 0;
    std::uint32_t stride = 8;  // Bytes from one slot to the next
    // Slots hold pointers to entities when true, and the entities themselves when false.
    bool entity_pointers = true;
    std::uint32_t pointer_size = 8;  // 4 for a 32-bit game
    std::uint32_t max_entities = 0;  // At most kMaxEntities
    // Address of a 32-bit slot count. 0 reads max_entities slots every time.
    std::uint64_t count_address = 0;

    // Offsets in the entity. Position and head are always required. With semantic sources, position
    // stays 0 and comes from them.
    std::uint32_t position = 0;
    std::optional<std::uint32_t> head;
    float head_rise[3] = {0.0f, 0.0f, 0.0f};  // Added to position when `head` isn't set.
    float max_coordinate = 1e6f;              // Largest magnitude of a believable coordinate
    ScalarField health;
    ScalarField armor;
    ScalarField team;
    NameField name;
    BoneField bones;
    VisibilityFields visibility;
    SemanticSources semantic;
};

inline std::size_t scalar_size(ScalarType type) {
    switch (type) {
        case ScalarType::U8: return 1;
        case ScalarType::U16: return 2;
        case ScalarType::I32:
        case ScalarType::U32:
        case ScalarType::F32: return 4;
        case ScalarType::U64:
        case ScalarType::F64: return 8;
        case ScalarType::None: break;
    }
    return 0;
}

// Returns the offset just past the entity's last field.
inline std::uint64_t entity_extent(const Layout& layout) {
    std::uint64_t extent = 0;
    const auto include = [&](std::uint64_t offset, std::uint64_t size) {
        if (size > 0 && offset + size > extent) extent = offset + size;
    };
    // With semantic sources only the entity's first byte is read, to see that it is there.
    include(layout.position, has_semantic_sources(layout.semantic) ? 1 : 12);
    if (layout.head) include(*layout.head, 12);
    for (const ScalarField* field : {&layout.health, &layout.armor, &layout.team}) {
        include(field->offset, scalar_size(field->type));
    }
    if (layout.name.size > 0) {
        include(layout.name.offset, layout.name.indirect ? layout.pointer_size : layout.name.size);
    }
    if (layout.bones.count > 0) {
        include(layout.bones.offset,
                layout.bones.indirect
                    ? layout.pointer_size
                    : static_cast<std::uint64_t>(layout.bones.count - 1) * layout.bones.stride + 12);
    }
    const VisibilityFields& visibility = layout.visibility;
    if (has_visibility(visibility)) {
        include(visibility.entity_offset, scalar_size(visibility.entity_type));
        include(visibility.generation_offset, scalar_size(visibility.generation_type));
        if (visibility.bone_type != ScalarType::None && layout.bones.count > 0) {
            include(visibility.bone_offset,
                    visibility.bone_indirect
                        ? layout.pointer_size
                        : static_cast<std::uint64_t>(layout.bones.count - 1) *
                                  visibility.bone_stride +
                              scalar_size(visibility.bone_type));
        }
    }
    return extent;
}

inline bool valid_visibility(const Layout& layout) {
    const VisibilityFields& fields = layout.visibility;
    if (!has_visibility(fields)) return true;
    for (const ScalarType type : {fields.entity_type, fields.bone_type}) {
        if (type == ScalarType::F32 || type == ScalarType::F64) return false;
    }
    if (fields.bone_type != ScalarType::None &&
        (layout.bones.count == 0 || fields.bone_stride < scalar_size(fields.bone_type))) {
        return false;
    }
    return fields.generation_type != ScalarType::None && fields.clock_address != 0 &&
           std::isfinite(fields.max_age) && fields.max_age >= 0.0;
}

// Refuses a matrix from one kind of source with positions from the other, or both kinds for either.
inline bool valid_semantic(const Layout& layout) {
    const SemanticSources& sources = layout.semantic;
    if (!has_semantic_sources(sources)) return true;
    return sources.generation != nullptr && sources.view_projection != nullptr &&
           sources.positions != nullptr && layout.view_matrix == 0 && layout.position == 0;
}

inline bool valid_layout(const Layout& layout) {
    if (!valid_semantic(layout)) return false;
    if (layout.pointer_size != 4 && layout.pointer_size != 8) return false;
    if (layout.max_entities > kMaxEntities) return false;
    if (layout.stride < (layout.entity_pointers ? layout.pointer_size : entity_extent(layout))) {
        return false;
    }
    if (!std::isfinite(layout.max_coordinate) || layout.max_coordinate <= 0.0f) return false;
    for (float rise : layout.head_rise) {
        if (!std::isfinite(rise)) return false;
    }
    for (const ScalarField* field : {&layout.health, &layout.armor, &layout.team}) {
        if (!std::isfinite(field->min) || !std::isfinite(field->max) || field->min > field->max ||
            !std::isfinite(field->full) || field->full < 0.0) {
            return false;
        }
    }
    return valid_visibility(layout) && layout.name.size <= kMaxNameBytes &&
           layout.bones.count <= kMaxBones &&
           (layout.bones.count < 2 || layout.bones.stride >= 12);
}

// ---- Snapshot ----

using Clock = std::chrono::steady_clock;

// Unknown covers a flag that is absent, unreadable, malformed or stale.
enum class Visibility : std::uint8_t { Unknown, Occluded, Visible };

struct Entity {
    std::uint32_t index = 0;    // Its slot in the game's list, whatever happens to other slots
    std::uint64_t address = 0;  // Changes when the slot is reused for another entity.
    float position[3] = {};
    float head[3] = {};
    std::optional<double> health;
    std::optional<double> armor;
    std::optional<double> team;
    float health_meter = 0.0f;  // 0 to 1, when there is health
    float armor_meter = 0.0f;   // 0 to 1, when there is armor
    char health_text[16] = {};  // Empty when there is no health
    char name[kMaxNameBytes + 1] = {};  // Empty when there is no name
    std::size_t first_bone = 0;         // Into Snapshot::bones, in bones
    std::size_t bone_count = 0;         // The layout's count, or 0. A bone's id is its place in it.

    Visibility visibility = Visibility::Unknown;
    // The generation read with this entity's flags and positions, even when it is stale.
    std::optional<double> visibility_generation;
    bool visibility_fresh = false;  // When false, the entity's and all its bones' flags are unknown.
};

struct Snapshot {
    std::uint64_t frame = 0;  // 1 for the first published snapshot. It stops rising while stale.
    Clock::time_point taken_at{};  // Just before the first read
    std::optional<double> visibility_clock;  // The game's current generation, if it was readable
    float view_matrix[16] = {};  // Row major, for column vectors
    std::vector<Entity> entities;  // Ordered by index
    std::vector<float> bones;      // 3 floats per bone
    std::vector<Visibility> bone_visibility;  // One per bone
    // The one generation that everything here was read in, when there are semantic sources
    std::optional<std::uint64_t> source_generation;

    const float* bones_of(const Entity& entity) const {
        return entity.bone_count > 0 ? bones.data() + entity.first_bone * 3 : nullptr;
    }
    const Visibility* bone_visibility_of(const Entity& entity) const {
        return entity.bone_count > 0 ? bone_visibility.data() + entity.first_bone : nullptr;
    }
};

// True only when the snapshot is at most `max_age` old and the entity's own flag is fresh and
// visible. Checking the age matters because failed updates leave the previous snapshot current.
inline bool is_target_candidate(const Snapshot& snapshot, const Entity& entity,
                                Clock::time_point now, Clock::duration max_age) {
    return now - snapshot.taken_at <= max_age && entity.visibility_fresh &&
           entity.visibility == Visibility::Visible;
}

// The same for one bone, by that bone's own flag.
inline bool is_target_candidate(const Snapshot& snapshot, const Entity& entity, std::size_t bone,
                                Clock::time_point now, Clock::duration max_age) {
    return now - snapshot.taken_at <= max_age && entity.visibility_fresh &&
           bone < entity.bone_count &&
           snapshot.bone_visibility_of(entity)[bone] == Visibility::Visible;
}

// Returns the length of the valid UTF-8 text at the start of `text`, or 0 if it has control
// characters or malformed sequences. A sequence cut off by the end of the text is left out.
inline std::size_t utf8_length(const unsigned char* text, std::size_t size) {
    std::size_t i = 0;
    while (i < size) {
        const unsigned char lead = text[i];
        if (lead < 0x20 || lead == 0x7F) return 0;
        if (lead < 0x80) {
            ++i;
            continue;
        }
        const std::size_t length = lead >= 0xC2 && lead <= 0xDF   ? 2
                                   : lead >= 0xE0 && lead <= 0xEF ? 3
                                   : lead >= 0xF0 && lead <= 0xF4 ? 4
                                                                  : 0;
        if (length == 0) return 0;
        for (std::size_t k = 1; k < length && i + k < size; ++k) {
            const unsigned char next = text[i + k];
            // The second byte's range rules out overlong forms, surrogates and huge code points.
            const unsigned char low = k > 1          ? 0x80
                                      : lead == 0xE0 ? 0xA0
                                      : lead == 0xF0 ? 0x90
                                                     : 0x80;
            const unsigned char high = k > 1          ? 0xBF
                                       : lead == 0xED ? 0x9F
                                       : lead == 0xF4 ? 0x8F
                                                      : 0xBF;
            if (next < low || next > high) return 0;
        }
        if (length > size - i) break;
        i += length;
    }
    return i;
}

enum class UpdateStatus {
    Published,
    BadSetup,     // The reader or layout can't be used.
    ReadFailed,   // A callback failed, the matrix, count or whole list was unreadable, or the
                  // semantic matrix was stale or the generation changed during the update.
    InvalidData,  // The matrix isn't finite, or the count is above max_entities.
};

// Call update from one thread at a time. current may be called from any thread.
class Collector {
public:
    // Reads a frame. Entities with missing or invalid required fields are left out one by one.
    // Unless it returns Published, the previous snapshot stays current, whole and unchanged.
    UpdateStatus update(const MemoryReader& reader, const Layout& layout) {
        if (reader.read == nullptr || reader.max_ranges == 0 || !valid_layout(layout)) {
            return UpdateStatus::BadSetup;
        }
        const Clock::time_point taken_at = Clock::now();
        const std::uint64_t highest = layout.pointer_size == 4 ? UINT32_MAX : UINT64_MAX;
        plan_.clear(highest);
        const SemanticSources& sources = layout.semantic;
        const bool semantic = has_semantic_sources(sources);
        std::uint64_t generation = 0;
        if (semantic && !sources.generation(sources.context, reader, generation)) {
            return UpdateStatus::ReadFailed;
        }
        const std::size_t matrix =
            semantic ? 0 : plan_.add(layout.view_matrix, 0, sizeof(float) * 16);

        std::uint32_t count = layout.max_entities;
        if (layout.count_address != 0) {
            const std::size_t id = plan_.add(layout.count_address, 0, sizeof(count));
            if (!plan_.flush(reader) || !plan_.complete(id)) return UpdateStatus::ReadFailed;
            count = plan_.value<std::uint32_t>(id);
            if (count > layout.max_entities) return UpdateStatus::InvalidData;
        }
        if (count > 0) {
            // Both factors fit in 32 bits, so the span can't wrap.
            const std::uint64_t span =
                static_cast<std::uint64_t>(count - 1) * layout.stride +
                (layout.entity_pointers ? layout.pointer_size : entity_extent(layout));
            if (layout.entity_list < kLowestAddress || layout.entity_list > highest ||
                span > highest - layout.entity_list) {
                return UpdateStatus::BadSetup;
            }
        }

        records_.clear();
        bool list_readable = count == 0;
        if (layout.entity_pointers) {
            const std::size_t first = queue_slots(layout, count);
            if (!plan_.flush(reader)) return UpdateStatus::ReadFailed;
            for (std::uint32_t i = 0; i < count; ++i) {
                if (!plan_.complete(first + i)) continue;
                list_readable = true;
                const std::uint64_t address = pointer(layout, first + i);
                if (address != 0) queue_record(layout, i, address);
            }
        } else {
            for (std::uint32_t i = 0; i < count; ++i) {
                queue_record(layout, i,
                             layout.entity_list + static_cast<std::uint64_t>(i) * layout.stride);
            }
        }
        // The current generation is read with the flags, so that the two are close in time.
        const bool visibility = has_visibility(layout.visibility);
        const std::size_t clock =
            visibility ? plan_.add(layout.visibility.clock_address, 0,
                                   scalar_size(layout.visibility.generation_type))
                       : 0;
        if (!plan_.flush(reader)) return UpdateStatus::ReadFailed;
        if (!layout.entity_pointers) {
            for (const Record& record : records_) {
                list_readable = list_readable || plan_.complete(record.position);
            }
        }
        if (!list_readable) return UpdateStatus::ReadFailed;
        SemanticMatrix captured;
        if (semantic) {
            if (!sources.view_projection(sources.context, reader, generation, captured) ||
                captured.generation != generation) {
                return UpdateStatus::ReadFailed;
            }
        } else {
            if (!plan_.complete(matrix)) return UpdateStatus::ReadFailed;
            std::memcpy(captured.values, plan_.data(matrix), sizeof(captured.values));
        }

        auto next = std::make_shared<Snapshot>();
        next->taken_at = taken_at;
        if (semantic) next->source_generation = generation;
        if (visibility) next->visibility_clock = number(layout.visibility.generation_type, clock);
        for (std::size_t i = 0; i < 16; ++i) {
            const float value = captured.values[i];
            if (!std::isfinite(value)) return UpdateStatus::InvalidData;
            next->view_matrix[layout.transpose_matrix ? i % 4 * 4 + i / 4 : i] = value;
        }

        // Pointers are followed only for entities that are still good.
        records_.erase(std::remove_if(records_.begin(), records_.end(),
                                      [&](Record& record) { return !parse_fields(layout, record); }),
                       records_.end());
        if (semantic && !place_records(reader, layout, generation)) return UpdateStatus::ReadFailed;
        for (Record& record : records_) {
            if (layout.name.size > 0 && layout.name.indirect) {
                record.name = plan_.add(pointer(layout, record.name), 0, layout.name.size);
            }
            if (layout.bones.count > 0 && layout.bones.indirect) {
                record.bones = queue_bones(layout, pointer(layout, record.bones), 0);
            }
            if (layout.visibility.bone_type != ScalarType::None && layout.visibility.bone_indirect) {
                record.bone_flags = queue_bone_flags(layout, pointer(layout, record.bone_flags), 0);
            }
            if (reads_bones_later(layout)) {
                record.generation_again =
                    plan_.add(record.entity.address, layout.visibility.generation_offset,
                              scalar_size(layout.visibility.generation_type));
            }
        }
        if (!plan_.flush(reader)) return UpdateStatus::ReadFailed;
        if (semantic) {
            // Everything has been read. If the game moved on meanwhile, it may not belong together.
            std::uint64_t now = 0;
            if (!sources.generation(sources.context, reader, now) || now != generation) {
                return UpdateStatus::ReadFailed;
            }
        }

        next->entities.reserve(records_.size());
        for (Record& record : records_) {
            if (visibility) parse_visibility(layout, record, next->visibility_clock);
            if (layout.name.size > 0 && !parse_name(layout, record) && layout.name.required) {
                continue;
            }
            if (layout.bones.count > 0) {
                if (parse_bones(layout, record, next->bones)) {
                    parse_bone_flags(layout, record, next->bone_visibility);
                } else if (layout.bones.required) {
                    continue;
                }
            }
            next->entities.push_back(record.entity);
        }

        next->frame = current_->frame + 1;
        std::shared_ptr<const Snapshot> published = std::move(next);
        {
            const std::lock_guard<std::mutex> lock(mutex_);
            current_.swap(published);
        }
        return UpdateStatus::Published;
    }

    // The latest published snapshot. Never null: before the first one it is empty, with frame 0.
    std::shared_ptr<const Snapshot> current() const {
        const std::lock_guard<std::mutex> lock(mutex_);
        return current_;
    }

private:
    // An entity being built, with the plan's ids for its fields. Ids of absent fields are unused.
    struct Record {
        Entity entity;
        // With semantic sources, position is the entity's first byte.
        std::size_t position = 0, head = 0, health = 0, armor = 0, team = 0;
        std::size_t name = 0;   // The text, or the pointer to it
        std::size_t bones = 0;  // The first of the bones, or the pointer to them
        std::size_t visible = 0, generation = 0, generation_again = 0;
        std::size_t bone_flags = 0;  // The first of the flags, or the pointer to them
    };

    std::size_t queue_slots(const Layout& layout, std::uint32_t count) {
        std::size_t first = 0;
        for (std::uint32_t i = 0; i < count; ++i) {
            const std::size_t id =
                plan_.add(layout.entity_list, static_cast<std::uint64_t>(i) * layout.stride,
                          layout.pointer_size);
            if (i == 0) first = id;
        }
        return first;
    }

    std::size_t queue_bones(const Layout& layout, std::uint64_t base, std::uint64_t offset) {
        std::size_t first = 0;
        for (std::uint32_t i = 0; i < layout.bones.count; ++i) {
            const std::size_t id = plan_.add(
                base, offset + static_cast<std::uint64_t>(i) * layout.bones.stride, 12);
            if (i == 0) first = id;
        }
        return first;
    }

    std::size_t queue_bone_flags(const Layout& layout, std::uint64_t base, std::uint64_t offset) {
        const std::size_t size = scalar_size(layout.visibility.bone_type);
        std::size_t first = 0;
        for (std::uint32_t i = 0; i < layout.bones.count; ++i) {
            const std::size_t id = plan_.add(
                base, offset + static_cast<std::uint64_t>(i) * layout.visibility.bone_stride, size);
            if (i == 0) first = id;
        }
        return first;
    }

    void queue_record(const Layout& layout, std::uint32_t index, std::uint64_t address) {
        Record record;
        record.entity.index = index;
        record.entity.address = address;
        record.position =
            plan_.add(address, layout.position, has_semantic_sources(layout.semantic) ? 1 : 12);
        if (layout.head) record.head = plan_.add(address, *layout.head, 12);
        const auto scalar = [&](ScalarType type, std::uint32_t offset) {
            const std::size_t size = scalar_size(type);
            return size > 0 ? plan_.add(address, offset, size) : 0;
        };
        record.health = scalar(layout.health.type, layout.health.offset);
        record.armor = scalar(layout.armor.type, layout.armor.offset);
        record.team = scalar(layout.team.type, layout.team.offset);
        const VisibilityFields& visibility = layout.visibility;
        if (has_visibility(visibility)) {
            record.visible = scalar(visibility.entity_type, visibility.entity_offset);
            record.generation = scalar(visibility.generation_type, visibility.generation_offset);
            if (visibility.bone_type != ScalarType::None) {
                record.bone_flags =
                    visibility.bone_indirect
                        ? plan_.add(address, visibility.bone_offset, layout.pointer_size)
                        : queue_bone_flags(layout, address, visibility.bone_offset);
            }
        }
        if (layout.name.size > 0) {
            record.name = plan_.add(address, layout.name.offset,
                                    layout.name.indirect ? layout.pointer_size : layout.name.size);
        }
        if (layout.bones.count > 0) {
            record.bones = layout.bones.indirect
                               ? plan_.add(address, layout.bones.offset, layout.pointer_size)
                               : queue_bones(layout, address, layout.bones.offset);
        }
        records_.push_back(record);
    }

    // Returns 0, which is never read, when the pointer itself is missing.
    std::uint64_t pointer(const Layout& layout, std::size_t id) const {
        if (!plan_.complete(id)) return 0;
        return layout.pointer_size == 4 ? plan_.value<std::uint32_t>(id)
                                        : plan_.value<std::uint64_t>(id);
    }

    static bool believable(const Layout& layout, const float point[3]) {
        for (int i = 0; i < 3; ++i) {
            // NaN fails this comparison too.
            if (!(std::fabs(point[i]) <= layout.max_coordinate)) return false;
        }
        return true;
    }

    bool parse_point(const Layout& layout, std::size_t id, float point[3]) const {
        if (!plan_.complete(id)) return false;
        std::memcpy(point, plan_.data(id), sizeof(float) * 3);
        return believable(layout, point);
    }

    // Returns nothing for a value that is absent, unreadable or not finite.
    std::optional<double> number(ScalarType type, std::size_t id) const {
        if (type == ScalarType::None || !plan_.complete(id)) return std::nullopt;
        double value = 0.0;
        switch (type) {
            case ScalarType::U8: value = plan_.value<std::uint8_t>(id); break;
            case ScalarType::U16: value = plan_.value<std::uint16_t>(id); break;
            case ScalarType::I32: value = plan_.value<std::int32_t>(id); break;
            case ScalarType::U32: value = plan_.value<std::uint32_t>(id); break;
            case ScalarType::U64: {
                const auto whole = plan_.value<std::uint64_t>(id);
                if (whole > (1ull << 53)) return std::nullopt;
                value = static_cast<double>(whole);
                break;
            }
            case ScalarType::F32: value = plan_.value<float>(id); break;
            case ScalarType::F64: value = plan_.value<double>(id); break;
            case ScalarType::None: break;
        }
        if (!std::isfinite(value)) return std::nullopt;
        return value;
    }

    // Returns false only when the field is required and has no valid value.
    bool parse_scalar(const ScalarField& field, std::size_t id, std::optional<double>& output) const {
        if (field.type == ScalarType::None) return true;
        const std::optional<double> value = number(field.type, id);
        if (!value || *value < field.min || *value > field.max) return !field.required;
        output = value;
        return true;
    }

    Visibility flag(ScalarType type, std::uint32_t mask, std::size_t id) const {
        const std::optional<double> value = number(type, id);
        if (!value) return Visibility::Unknown;
        const auto bits = static_cast<std::uint64_t>(static_cast<std::int64_t>(*value));
        if (mask != 0) return (bits & mask) != 0 ? Visibility::Visible : Visibility::Occluded;
        if (bits > 1) return Visibility::Unknown;
        return bits == 1 ? Visibility::Visible : Visibility::Occluded;
    }

    // True when bones or their flags are read a call after the generation. It is then read again
    // with them, and a change means that the flags and positions may not belong together.
    static bool reads_bones_later(const Layout& layout) {
        return layout.visibility.bone_type != ScalarType::None &&
               (layout.visibility.bone_indirect || layout.bones.indirect);
    }

    void parse_visibility(const Layout& layout, Record& record,
                          const std::optional<double>& clock) const {
        const VisibilityFields& fields = layout.visibility;
        Entity& entity = record.entity;
        entity.visibility_generation = number(fields.generation_type, record.generation);
        const std::optional<double>& generation = entity.visibility_generation;
        if (!generation || !clock || std::fabs(*clock - *generation) > fields.max_age) return;
        if (reads_bones_later(layout) &&
            number(fields.generation_type, record.generation_again) != generation) {
            return;
        }
        entity.visibility_fresh = true;
        entity.visibility = flag(fields.entity_type, fields.mask, record.visible);
    }

    // Adds one flag per bone, unknown ones included, so that flags stay in step with bones.
    void parse_bone_flags(const Layout& layout, const Record& record,
                          std::vector<Visibility>& flags) const {
        const VisibilityFields& fields = layout.visibility;
        for (std::uint32_t i = 0; i < layout.bones.count; ++i) {
            flags.push_back(record.entity.visibility_fresh
                                ? flag(fields.bone_type, fields.mask, record.bone_flags + i)
                                : Visibility::Unknown);
        }
    }

    static float meter(const ScalarField& field, const std::optional<double>& value) {
        const double full = field.full > 0.0 ? field.full : field.max;
        if (!value || *value <= 0.0 || full <= 0.0) return 0.0f;
        return *value >= full ? 1.0f : static_cast<float>(*value / full);
    }

    // Works out the head of an entity that has its position.
    bool parse_head(const Layout& layout, Record& record) const {
        Entity& entity = record.entity;
        if (layout.head) return parse_point(layout, record.head, entity.head);
        for (int i = 0; i < 3; ++i) entity.head[i] = entity.position[i] + layout.head_rise[i];
        return believable(layout, entity.head);
    }

    // Asks the semantic source for the position of every record, and drops those without a current
    // one. Returns false when the source failed.
    bool place_records(const MemoryReader& reader, const Layout& layout, std::uint64_t generation) {
        if (records_.empty()) return true;
        positions_.clear();
        for (const Record& record : records_) {
            SemanticPosition request;
            request.index = record.entity.index;
            request.address = record.entity.address;
            positions_.push_back(request);
        }
        const SemanticSources& sources = layout.semantic;
        if (!sources.positions(sources.context, reader, generation, positions_.data(),
                               positions_.size())) {
            return false;
        }
        std::size_t kept = 0;
        for (std::size_t i = 0; i < records_.size(); ++i) {
            const SemanticPosition& found = positions_[i];
            if (found.generation != generation || !believable(layout, found.position)) continue;
            Record& record = records_[i];
            std::copy(found.position, found.position + 3, record.entity.position);
            if (parse_head(layout, record)) records_[kept++] = record;
        }
        records_.resize(kept);
        return true;
    }

    // Parses everything but the name and bones, and semantic positions with the heads that depend on
    // them. Returns false when the entity must be dropped.
    bool parse_fields(const Layout& layout, Record& record) const {
        Entity& entity = record.entity;
        if (has_semantic_sources(layout.semantic)) {
            if (!plan_.complete(record.position)) return false;
        } else if (!parse_point(layout, record.position, entity.position) ||
                   !parse_head(layout, record)) {
            return false;
        }
        if (!parse_scalar(layout.health, record.health, entity.health) ||
            !parse_scalar(layout.armor, record.armor, entity.armor) ||
            !parse_scalar(layout.team, record.team, entity.team)) {
            return false;
        }
        entity.health_meter = meter(layout.health, entity.health);
        entity.armor_meter = meter(layout.armor, entity.armor);
        if (entity.health) {
            std::snprintf(entity.health_text, sizeof(entity.health_text), "%.6g", *entity.health);
        }
        return true;
    }

    bool parse_name(const Layout& layout, Record& record) const {
        const unsigned char* text = plan_.data(record.name);
        const std::size_t covered = plan_.covered(record.name);
        std::size_t size = 0;
        while (size < covered && text[size] != 0) ++size;
        // Text that was cut short by a partial read could be any longer name.
        if (size == covered && covered < layout.name.size) return false;
        const std::size_t length = utf8_length(text, size);
        // Only text that fills its field may end inside a character.
        if (length != size && size < layout.name.size) return false;
        std::memcpy(record.entity.name, text, length);
        record.entity.name[length] = '\0';
        return length > 0;
    }

    bool parse_bones(const Layout& layout, Record& record, std::vector<float>& bones) const {
        const std::size_t start = bones.size();
        for (std::uint32_t i = 0; i < layout.bones.count; ++i) {
            float point[3];
            if (!parse_point(layout, record.bones + i, point)) {
                bones.resize(start);
                return false;
            }
            bones.insert(bones.end(), point, point + 3);
        }
        record.entity.first_bone = start / 3;
        record.entity.bone_count = layout.bones.count;
        return true;
    }

    ReadPlan plan_;
    std::vector<Record> records_;
    std::vector<SemanticPosition> positions_;
    mutable std::mutex mutex_;
    std::shared_ptr<const Snapshot> current_ = std::make_shared<const Snapshot>();
};

// ---- Drawing ----

#ifdef MAKINGREST_OVERLAY

struct FigureOptions {
    float display_width;
    float display_height;
    // Its color is replaced by the role's, so only alpha, thickness and outline matter here.
    makingrest_figure::FigureStyle style = {{0.0f, 0.0f, 0.0f, 1.0f}, 1.0f};
    bool box = true;
    bool connector = false;
    bool show_meters = true;  // Health, and armor to its left
    bool show_label = true;   // The name
    bool show_scalar = true;  // Health as text
};

// Everything draw_figure and draw_links need for one entity. It points into the snapshot.
struct FigureItem {
    const Entity& entity;
    makingrest_figure::Figure figure;
    makingrest_figure::FigureStyle style;
    const float* bones;                 // Null when there are none
    const Visibility* bone_visibility;  // One per bone. Null when there are no bones.
    std::size_t bone_count;
};

// Calls visit(const FigureItem&) for each entity in order. `role(const Entity&)` picks its
// makingrest_figure::StyleRole. The snapshot must outlive any use of the items:
//
//   const auto snapshot = collector.current();
//   for_each_figure(*snapshot, {display.x, display.y}, pick_role, [&](const FigureItem& item) {
//       makingrest_figure::draw_figure(item.figure, item.style);
//   });
template <typename Role, typename Visit>
void for_each_figure(const Snapshot& snapshot, const FigureOptions& options, Role&& role,
                     Visit&& visit) {
    for (const Entity& entity : snapshot.entities) {
        makingrest_figure::Figure figure{entity.position,       entity.head,
                                         snapshot.view_matrix,  options.display_width,
                                         options.display_height, options.box,
                                         options.connector};
        figure.primary_meter = entity.health ? &entity.health_meter : nullptr;
        figure.secondary_meter = entity.armor ? &entity.armor_meter : nullptr;
        figure.label = entity.name;
        figure.scalar_text = entity.health_text;
        figure.show_meters = options.show_meters;
        figure.show_label = options.show_label;
        figure.show_scalar = options.show_scalar;
        const FigureItem item{entity, figure,
                              makingrest_figure::apply_style(options.style, role(entity)),
                              snapshot.bones_of(entity), snapshot.bone_visibility_of(entity),
                              entity.bone_count};
        visit(item);
    }
}

#endif  // MAKINGREST_OVERLAY

}  // namespace makingrest_snapshot
