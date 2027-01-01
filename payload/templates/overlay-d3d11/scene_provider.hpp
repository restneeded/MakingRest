#pragma once
// The screen points of the current scene, from `makingrest-wb goal visual-check --stream`.
//
// The workbench reads and projects the scene. This file only starts it, reads the lines it
// prints (one JSON frame each), and keeps the points of the newest whole frame:
//
//     static makingrest_scene::Provider scene;
//     makingrest_scene::draw(*ImGui::GetBackgroundDrawList(), scene.update(width, height));
//
// Call update() once per frame on one thread. It never waits for the workbench.
#include <windows.h>

#include <charconv>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <iterator>
#include <optional>
#include <string>
#include <string_view>
#include <system_error>
#include <unordered_map>
#include <utility>
#include <vector>

namespace makingrest_scene {

struct ScreenPoint {
    float x = 0.0f;
    float y = 0.0f;
};

// What the game says of an entity or a bone. Unknown is also a visibility that is stale, that
// could not be read, or that has a value this file does not know.
enum class Visibility : std::uint8_t { Unknown, Occluded, Visible };

// One end of a skeleton link.
struct SceneBone {
    std::uint32_t index = 0;
    ScreenPoint screen;
    // That of the entity when the recipe has none for bones, so it is empty when that is.
    std::optional<Visibility> visibility;
};

// Two bones to join, both on the screen.
struct SceneLink {
    SceneBone from;
    SceneBone to;
};

// One entity with at least one position or link on the screen.
struct ScenePoint {
    std::uint64_t entity = 0;
    std::optional<ScreenPoint> world;
    std::optional<ScreenPoint> head;
    // Empty when the recipe has none or the frame does not say, which is not the same as Unknown.
    std::optional<Visibility> visibility;
    std::vector<SceneLink> links;
};

// The most entities `goal visual-check` prints in one frame.
inline constexpr std::size_t kMaxEntities = 3000;
// The most bones it reads of one entity. Any more are ignored.
inline constexpr std::size_t kMaxBones = 128;
// A longer line is skipped, so a stream without line ends cannot use up the memory.
inline constexpr std::size_t kMaxLine = 8u << 20;
// How long the points of a frame are shown while no other frame comes. Long enough for the next
// stream to start, so that they do not flicker between two.
inline constexpr std::uint64_t kMaxFrameAgeMs = 1000;

namespace detail {

// Reads one line from left to right and never past its end. Every function returns false when
// the line is not what it expects, which makes the whole line malformed.
class Cursor {
public:
    explicit Cursor(std::string_view text) : text_(text) {}

    bool at_end() {
        skip_space();
        return at_ == text_.size();
    }

    bool take(char wanted) {
        skip_space();
        if (at_ == text_.size() || text_[at_] != wanted) return false;
        ++at_;
        return true;
    }

    bool take_null() {
        skip_space();
        if (text_.substr(at_, 4) != "null") return false;
        at_ += 4;
        return true;
    }

    // The text between the quotes, with its escapes as they are.
    bool string(std::string_view& out) {
        if (!take('"')) return false;
        const std::size_t start = at_;
        for (; at_ < text_.size(); ++at_) {
            if (text_[at_] == '\\') {
                ++at_;
            } else if (text_[at_] == '"') {
                out = text_.substr(start, at_++ - start);
                return true;
            }
        }
        return false;
    }

    template <class Number>
    bool number(Number& out) {
        const std::string_view text = word();
        const char* end = text.data() + text.size();
        const auto [stop, error] = std::from_chars(text.data(), end, out);
        return !text.empty() && error == std::errc{} && stop == end;
    }

    // Calls member(key) with the cursor at each value, which member must read.
    template <class Member>
    bool object(Member member) {
        if (!take('{')) return false;
        if (take('}')) return true;
        do {
            std::string_view key;
            if (!string(key) || !take(':') || !member(key)) return false;
        } while (take(','));
        return take('}');
    }

    // Calls item() with the cursor at each value, which item must read.
    template <class Item>
    bool array(Item item) {
        if (!take('[')) return false;
        if (take(']')) return true;
        do {
            if (!item()) return false;
        } while (take(','));
        return take(']');
    }

    // Calls read() at a value that the rest of the line does not depend on. When it fails, the
    // value is skipped instead, so this only fails if the value is not JSON.
    template <class Read>
    bool attempt(Read read) {
        const std::size_t start = at_;
        if (read()) return true;
        at_ = start;
        return skip();
    }

    bool boolean(bool& out) {
        const std::string_view text = word();
        if (text != "true" && text != "false") return false;
        out = text == "true";
        return true;
    }

    // Reads any value and keeps nothing of it.
    bool skip(int depth = 0) {
        if (depth > kMaxDepth) return false;
        skip_space();
        if (at_ == text_.size()) return false;
        switch (text_[at_]) {
        case '{': return object([&](std::string_view) { return skip(depth + 1); });
        case '[': return array([&] { return skip(depth + 1); });
        case '"': {
            std::string_view ignored;
            return string(ignored);
        }
        default: {
            const std::size_t start = at_;
            const std::string_view text = word();
            if (text == "null" || text == "true" || text == "false") return true;
            at_ = start;
            double ignored = 0.0;
            return number(ignored);
        }
        }
    }

private:
    static constexpr int kMaxDepth = 32;

    void skip_space() {
        while (at_ < text_.size() && (text_[at_] == ' ' || text_[at_] == '\t' ||
                                      text_[at_] == '\r' || text_[at_] == '\n')) {
            ++at_;
        }
    }

    // A number, true, false, or null.
    std::string_view word() {
        skip_space();
        const std::size_t start = at_;
        while (at_ < text_.size()) {
            const char c = text_[at_];
            const bool part = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || c == 'E' ||
                              c == '+' || c == '-' || c == '.';
            if (!part) break;
            ++at_;
        }
        return text_.substr(start, at_ - start);
    }

    std::string_view text_;
    std::size_t at_ = 0;
};

// A screen point, or null when the position is not on the screen.
inline bool read_point(Cursor& cursor, std::optional<ScreenPoint>& out) {
    out.reset();
    if (cursor.take_null()) return true;
    std::optional<float> x, y;
    const auto coordinate = [&](std::optional<float>& to) {
        float value = 0.0f;
        if (!cursor.number(value) || !std::isfinite(value)) return false;
        to = value;
        return true;
    };
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "x") return coordinate(x);
        if (key == "y") return coordinate(y);
        return cursor.skip();
    });
    if (!read || !x || !y) return false;
    out = ScreenPoint{*x, *y};
    return true;
}

// The value that changes when the game updates the visibility of an entity.
struct Generation {
    std::string bytes;
    std::uint64_t max_age_ms = 0;
};

// One entity of a line, on the screen or not.
struct FrameEntity {
    ScenePoint point;
    std::optional<Generation> generation;
    // The line has a generation, even if it is malformed.
    bool has_generation = false;
};

struct Frame {
    std::optional<std::uint64_t> timestamp_ms;
    std::vector<FrameEntity> entities;
    // The entities with an error. They are still in the list of the game.
    std::vector<std::uint64_t> failed;
    // The generation of an entity could not be read, so the recipe has one.
    bool generation_failed = false;
};

inline bool read_visibility(Cursor& cursor, std::optional<Visibility>& out) {
    out = Visibility::Unknown;
    return cursor.attempt([&] {
        std::string_view name;
        if (!cursor.string(name)) return false;
        if (name == "visible") out = Visibility::Visible;
        if (name == "occluded") out = Visibility::Occluded;
        return true;
    });
}

inline bool read_generation(Cursor& cursor, FrameEntity& out) {
    out.generation.reset();
    out.has_generation = false;
    if (cursor.take_null()) return true;
    out.has_generation = true;
    return cursor.attempt([&] {
        Generation found;
        bool has_age = false;
        const auto byte = [&] {
            std::uint8_t value = 0;
            if (!cursor.number(value)) return false;
            found.bytes.push_back(static_cast<char>(value));
            return true;
        };
        const auto raw = [&](std::string_view key) {
            if (key != "bytes") return cursor.skip();
            found.bytes.clear();
            return cursor.array(byte);
        };
        const bool read = cursor.object([&](std::string_view key) {
            if (key == "raw") return cursor.object(raw);
            if (key == "max_age_ms") return has_age = cursor.number(found.max_age_ms);
            return cursor.skip();
        });
        if (!read || !has_age || found.bytes.empty()) return false;
        out.generation = std::move(found);
        return true;
    });
}

// Keeps the bones that are on the screen. A malformed one is skipped alone.
inline bool read_bones(Cursor& cursor, std::vector<SceneBone>& bones) {
    bones.clear();
    const auto bone = [&] {
        SceneBone found;
        bool has_index = false;
        std::optional<ScreenPoint> screen;
        std::optional<Visibility> visibility;
        const bool read = cursor.object([&](std::string_view key) {
            if (key == "index") return has_index = cursor.number(found.index);
            if (key == "screen") return read_point(cursor, screen);
            if (key == "visibility") return read_visibility(cursor, visibility);
            return cursor.skip();
        });
        if (!read || !has_index) return false;
        if (screen && bones.size() < kMaxBones) {
            found.screen = *screen;
            found.visibility = visibility.value_or(Visibility::Unknown);
            bones.push_back(found);
        }
        return true;
    };
    return cursor.attempt([&] { return cursor.array([&] { return cursor.attempt(bone); }); });
}

using LinkIndexes = std::pair<std::uint32_t, std::uint32_t>;

// A malformed link is skipped alone.
inline bool read_links(Cursor& cursor, std::vector<LinkIndexes>& links) {
    links.clear();
    const auto link = [&] {
        LinkIndexes found;
        if (!cursor.take('[') || !cursor.number(found.first) || !cursor.take(',') ||
            !cursor.number(found.second) || !cursor.take(']')) {
            return false;
        }
        links.push_back(found);
        return true;
    };
    return cursor.attempt([&] { return cursor.array([&] { return cursor.attempt(link); }); });
}

inline bool read_entity(Cursor& cursor, std::vector<FrameEntity>& entities) {
    FrameEntity found;
    ScenePoint& point = found.point;
    std::vector<SceneBone> bones;
    std::vector<LinkIndexes> links;
    bool has_id = false;
    // A visibility that the recipe does not have is only a default.
    bool visibility_bound = true, bone_visibility_bound = true;
    const auto flag = [&](bool& to) { return cursor.attempt([&] { return cursor.boolean(to); }); };
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "entity") return has_id = cursor.number(point.entity);
        if (key == "world_screen") return read_point(cursor, point.world);
        if (key == "head_screen") return read_point(cursor, point.head);
        if (key == "visibility") return read_visibility(cursor, point.visibility);
        if (key == "visibility_bound") return flag(visibility_bound);
        if (key == "visibility_generation") return read_generation(cursor, found);
        if (key == "bone_visibility_bound") return flag(bone_visibility_bound);
        if (key == "bones") return read_bones(cursor, bones);
        if (key == "bone_links") return read_links(cursor, links);
        return cursor.skip();
    });
    if (!read || !has_id || entities.size() == kMaxEntities) return false;
    if (!visibility_bound) point.visibility.reset();
    if (!bone_visibility_bound) {
        for (SceneBone& bone : bones) bone.visibility = point.visibility;
    }
    const auto find = [&](std::uint32_t index) -> const SceneBone* {
        for (const SceneBone& bone : bones) {
            if (bone.index == index) return &bone;
        }
        return nullptr;
    };
    for (const auto& [first, second] : links) {
        const SceneBone* from = find(first);
        const SceneBone* to = find(second);
        if (from && to && from != to) point.links.push_back({*from, *to});
    }
    entities.push_back(std::move(found));
    return true;
}

inline bool read_error(Cursor& cursor, Frame& frame) {
    std::uint64_t entity = 0;
    std::string_view role;
    bool has_id = false;
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "entity") return has_id = cursor.number(entity);
        if (key == "role") return cursor.string(role);
        return cursor.skip();
    });
    if (!read || !has_id) return false;
    frame.failed.push_back(entity);
    if (role == "visibility_generation") frame.generation_failed = true;
    return true;
}

// False for a malformed line. Only the ids and the world and head points must be right: a bone,
// link, visibility, generation, or error that is not is skipped or unknown on its own.
inline bool read_frame(std::string_view line, Frame& frame) {
    Cursor cursor(line);
    bool has_entities = false;
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "timestamp_ms") {
            return cursor.attempt([&] {
                std::uint64_t value = 0;
                if (!cursor.number(value)) return false;
                frame.timestamp_ms = value;
                return true;
            });
        }
        if (key == "errors") {
            return cursor.attempt([&] {
                return cursor.array(
                    [&] { return cursor.attempt([&] { return read_error(cursor, frame); }); });
            });
        }
        if (key != "entities") return cursor.skip();
        frame.entities.clear();
        has_entities = true;
        return cursor.array([&] { return read_entity(cursor, frame.entities); });
    });
    return read && has_entities && cursor.at_end();
}

class Handle {
public:
    Handle() = default;
    explicit Handle(HANDLE handle) : handle_(handle == INVALID_HANDLE_VALUE ? nullptr : handle) {}
    Handle(Handle&& other) noexcept : handle_(std::exchange(other.handle_, nullptr)) {}
    Handle& operator=(Handle&& other) noexcept {
        std::swap(handle_, other.handle_);
        other.close();
        return *this;
    }
    ~Handle() { close(); }

    void close() {
        if (handle_) CloseHandle(std::exchange(handle_, nullptr));
    }
    HANDLE get() const { return handle_; }
    explicit operator bool() const { return handle_ != nullptr; }

private:
    HANDLE handle_ = nullptr;
};

} // namespace detail

// Reads the frames of one or more streams in order, and finds the visibility that is no longer
// updated.
//
// The visibility of an entity and its bones is Unknown once its generation has been the same for
// max_age_ms, by the timestamps of the frames or by the clock of the caller. The second also
// counts while no frame comes. It is also Unknown while a generation that the recipe has could
// not be read. A recipe without one has no such limit.
//
// `clock_ms` is the time now by a clock that never goes back, such as GetTickCount64().
class FrameReader {
public:
    // Replaces `points` with those of one line. False, changing nothing, for a malformed line.
    bool read(std::string_view line, std::vector<ScenePoint>& points, std::uint64_t clock_ms) {
        detail::Frame frame;
        if (!detail::read_frame(line, frame)) return false;
        ++frame_;
        bool has_generation = frame.generation_failed, readable = false;
        for (const auto& found : frame.entities) {
            has_generation = has_generation || found.has_generation;
            // The workbench reads no generation for a visibility that it could not read.
            readable = readable || found.point.visibility != Visibility::Unknown;
        }
        has_generation_ = has_generation_ || has_generation;
        stream_has_generation_ = stream_has_generation_ || has_generation;
        stream_lacks_generation_ = stream_lacks_generation_ || (readable && !has_generation);
        points.clear();
        for (auto& found : frame.entities) {
            ScenePoint& point = found.point;
            // Asked for every entity, since one that is off the screen gets older too.
            if (has_generation_ && !is_fresh(found, frame.timestamp_ms, clock_ms)) forget(point);
            if (point.world || point.head || !point.links.empty()) {
                points.push_back(std::move(point));
            }
        }
        for (const std::uint64_t entity : frame.failed) keep(entity);
        // An entity that is gone starts again if its address is used again.
        for (auto at = ages_.begin(); at != ages_.end();) {
            at = at->second.frame == frame_ ? std::next(at) : ages_.erase(at);
        }
        return true;
    }

    // Makes the visibility of the points of the last frame Unknown once it is too old.
    void expire(std::vector<ScenePoint>& points, std::uint64_t clock_ms) const {
        for (ScenePoint& point : points) {
            const auto at = ages_.find(point.entity);
            if (at != ages_.end() && at->second.is_old(clock_ms)) forget(point);
        }
    }

    // The next line is of a new stream of the same scene. The generations keep their ages, unless
    // the recipe no longer had one in the stream that ended.
    void end_stream() {
        if (stream_lacks_generation_ && !stream_has_generation_) reset();
        stream_has_generation_ = stream_lacks_generation_ = false;
    }

    // Forgets everything, for another scene or after an error.
    void reset() {
        ages_.clear();
        has_generation_ = stream_has_generation_ = stream_lacks_generation_ = false;
    }

private:
    // A generation, and when it was first read.
    struct Age {
        std::string bytes;
        std::uint64_t since_ms = 0;
        // The same by the clock of the caller.
        std::uint64_t since_clock_ms = 0;
        std::uint64_t max_age_ms = 0;
        // The last frame that listed the entity.
        std::uint64_t frame = 0;

        bool is_old(std::uint64_t clock_ms) const {
            return clock_ms - since_clock_ms >= max_age_ms;
        }
    };

    // A visibility that the recipe does not have stays empty.
    static void forget(ScenePoint& point) {
        const auto unknown = [](std::optional<Visibility>& visibility) {
            if (visibility) visibility = Visibility::Unknown;
        };
        unknown(point.visibility);
        for (SceneLink& link : point.links) {
            unknown(link.from.visibility);
            unknown(link.to.visibility);
        }
    }

    void keep(std::uint64_t entity) {
        const auto at = ages_.find(entity);
        if (at != ages_.end()) at->second.frame = frame_;
    }

    bool is_fresh(const detail::FrameEntity& found, std::optional<std::uint64_t> now_ms,
                  std::uint64_t clock_ms) {
        if (!found.generation || !now_ms) {
            // The age goes on from the last generation that was read.
            keep(found.point.entity);
            return false;
        }
        const auto [at, added] = ages_.try_emplace(found.point.entity);
        Age& age = at->second;
        if (added || age.bytes != found.generation->bytes) {
            age.bytes = found.generation->bytes;
            age.since_ms = *now_ms;
            age.since_clock_ms = clock_ms;
        }
        // A clock that was set back must not keep a generation fresh until it catches up.
        if (*now_ms < age.since_ms) age.since_ms = *now_ms;
        age.max_age_ms = found.generation->max_age_ms;
        age.frame = frame_;
        return *now_ms - age.since_ms < age.max_age_ms && !age.is_old(clock_ms);
    }

    std::unordered_map<std::uint64_t, Age> ages_;
    std::uint64_t frame_ = 0;
    bool has_generation_ = false;
    // What the frames since the last end_stream() say of the recipe.
    bool stream_has_generation_ = false;
    bool stream_lacks_generation_ = false;
};

// A color as IM_COL32 packs it.
constexpr std::uint32_t rgb(std::uint32_t red, std::uint32_t green, std::uint32_t blue) {
    return red | green << 8 | blue << 16 | 0xFF000000u;
}

inline constexpr std::uint32_t kVisibleColor = rgb(80, 220, 240);  // Cyan
inline constexpr std::uint32_t kOccludedColor = rgb(170, 90, 255); // Purple
inline constexpr std::uint32_t kUnknownColor = rgb(160, 160, 160); // Gray
// Without a visibility.
inline constexpr std::uint32_t kWorldColor = rgb(80, 220, 120); // Green
inline constexpr std::uint32_t kHeadColor = rgb(240, 200, 80);  // Yellow

constexpr std::uint32_t color_of(Visibility visibility) {
    switch (visibility) {
    case Visibility::Visible: return kVisibleColor;
    case Visibility::Occluded: return kOccludedColor;
    default: return kUnknownColor;
    }
}

// Draws each entity's skeleton links, an ESP box, and a circle at its head. When the recipe has
// a head position the box spans head to feet; otherwise its fixed height starts at the world
// position. A link between bones of different visibility has the color of each on its half, and
// one without a visibility has that of the world position. `list` is an ImDrawList, or anything
// with the same drawing functions.
template <class DrawList>
void draw(DrawList& list, const std::vector<ScenePoint>& points) {
    const auto color = [](const std::optional<Visibility>& visibility, std::uint32_t otherwise) {
        return visibility ? color_of(*visibility) : otherwise;
    };
    for (const ScenePoint& point : points) {
        for (const SceneLink& link : point.links) {
            const ScreenPoint a = link.from.screen, b = link.to.screen;
            const std::uint32_t from = color(link.from.visibility, kWorldColor);
            const std::uint32_t to = color(link.to.visibility, kWorldColor);
            if (from == to) {
                list.AddLine({a.x, a.y}, {b.x, b.y}, from);
                continue;
            }
            // Halving first keeps the sum of two large values finite.
            const ScreenPoint middle{a.x * 0.5f + b.x * 0.5f, a.y * 0.5f + b.y * 0.5f};
            list.AddLine({a.x, a.y}, {middle.x, middle.y}, from);
            list.AddLine({middle.x, middle.y}, {b.x, b.y}, to);
        }
        if (point.world) {
            const auto [x, y] = *point.world;
            const float top = point.head ? point.head->y : y - 150.0f;
            const float half_width = point.head
                ? (y - top > 40.0f ? (y - top) * 0.25f : 10.0f)
                : 32.0f;
            list.AddRect({x - half_width, top}, {x + half_width, y},
                         color(point.visibility, kWorldColor), 0.0f, 0, 2.0f);
        }
        if (point.head) {
            list.AddCircle({point.head->x, point.head->y}, 5.0f,
                           color(point.visibility, kHeadColor));
        }
    }
}

// Joins the pieces of a stream into lines of at most `limit` bytes and drops longer ones.
class LineReader {
public:
    explicit LineReader(std::size_t limit = kMaxLine) : limit_(limit) {}

    template <class OnLine>
    void feed(std::string_view data, OnLine on_line) {
        while (!data.empty()) {
            const std::size_t end = data.find('\n');
            const std::string_view piece = data.substr(0, end);
            if (too_long_ || piece.size() > limit_ - line_.size()) {
                too_long_ = true;
                line_.clear();
            } else {
                line_.append(piece);
            }
            if (end == std::string_view::npos) return;
            if (!too_long_) on_line(std::string_view(line_));
            reset();
            data.remove_prefix(end + 1);
        }
    }

    void reset() {
        line_.clear();
        too_long_ = false;
    }

private:
    std::size_t limit_;
    std::string line_;
    bool too_long_ = false;
};

class Provider {
public:
    // The milliseconds of a clock that never goes back.
    using Clock = ULONGLONG(WINAPI*)();

    explicit Provider(Clock clock = GetTickCount64) : clock_(clock) {}
    Provider(const Provider&) = delete;
    Provider& operator=(const Provider&) = delete;
    ~Provider() { stop(); }

    // The points of the newest frame, for a screen of `width` by `height` pixels. Empty until
    // the first frame, and after an error or kMaxFrameAgeMs without a frame until the workbench
    // prints one again.
    const std::vector<ScenePoint>& update(unsigned width, unsigned height) {
        if (width != width_ || height != height_) {
            // The points of the old size are in the wrong places.
            stop();
            frames_.reset();
            points_.clear();
            width_ = width;
            height_ = height;
            retry_at_ = 0;
        }
        if (width_ == 0 || height_ == 0) return points_;
        if (!process_ && clock_() >= retry_at_ && !start()) fail();
        if (process_) read();
        // Without another frame, the points of the last one stay only for a short time, and their
        // visibility for no longer than its own limit.
        const ULONGLONG now = clock_();
        if (now - frame_at_ >= kMaxFrameAgeMs) points_.clear();
        frames_.expire(points_, now);
        return points_;
    }

    static std::wstring workbench_path() { return workbench(); }

    // The visible entity nearest to a pointer, for candidate finishing.
    std::optional<std::uint64_t> pick(float x, float y) const {
        std::optional<std::uint64_t> found;
        float nearest = 30.0f * 30.0f;
        for (const ScenePoint& point : points_) {
            const auto test = [&](const ScreenPoint& screen) {
                const float dx = screen.x - x, dy = screen.y - y;
                const float distance = dx * dx + dy * dy;
                if (distance <= nearest) {
                    nearest = distance;
                    found = point.entity;
                }
            };
            if (point.world) test(*point.world);
            if (point.head) test(*point.head);
            for (const SceneLink& link : point.links) {
                test(link.from.screen);
                test(link.to.screen);
            }
        }
        return found;
    }

private:
    static constexpr ULONGLONG kRetryMs = 500;
    static constexpr DWORD kPipeBytes = 1u << 20;
    // The most bytes one update() reads, so that a fast stream cannot hold up the overlay.
    static constexpr std::size_t kUpdateBytes = 4u << 20;

    bool start() {
        const std::wstring exe = workbench();
        if (exe.empty()) return false;
        std::wstring command = L"\"" + exe +
                               L"\" goal visual-check --stream --frames 4294967295 --interval-ms 0"
                               L" --width " + std::to_wstring(width_) +
                               L" --height " + std::to_wstring(height_);

        SECURITY_ATTRIBUTES inherit{sizeof(inherit), nullptr, TRUE};
        HANDLE read_end = nullptr, write_end = nullptr;
        if (!CreatePipe(&read_end, &write_end, &inherit, kPipeBytes)) return false;
        detail::Handle output(read_end);
        const detail::Handle input(write_end);
        // The workbench must not hold the reading end of its own pipe.
        if (!SetHandleInformation(output.get(), HANDLE_FLAG_INHERIT, 0)) return false;
        const detail::Handle nothing(CreateFileW(L"NUL", GENERIC_READ | GENERIC_WRITE,
                                                 FILE_SHARE_READ | FILE_SHARE_WRITE, &inherit,
                                                 OPEN_EXISTING, 0, nullptr));
        if (!nothing) return false;

        STARTUPINFOW startup{};
        startup.cb = sizeof(startup);
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = nothing.get();
        startup.hStdOutput = input.get();
        startup.hStdError = nothing.get();
        PROCESS_INFORMATION started{};
        if (!CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, TRUE, CREATE_NO_WINDOW,
                            nullptr, nullptr, &startup, &started)) {
            return false;
        }
        CloseHandle(started.hThread);
        process_ = detail::Handle(started.hProcess);
        output_ = std::move(output);
        return true;
    }

    static std::wstring workbench() {
        std::wstring path(32768, L'\0');
        const DWORD length = GetEnvironmentVariableW(L"MAKINGREST_WB", path.data(),
                                                     static_cast<DWORD>(path.size()));
        path.resize(length < path.size() ? length : 0);
        return path;
    }

    void read() {
        // Checked before the pipe, so that what it printed last is still read.
        const bool exited = WaitForSingleObject(process_.get(), 0) == WAIT_OBJECT_0;
        char buffer[16384];
        for (std::size_t total = 0; total < kUpdateBytes;) {
            DWORD ready = 0;
            if (!PeekNamedPipe(output_.get(), nullptr, 0, nullptr, &ready, nullptr) &&
                GetLastError() != ERROR_BROKEN_PIPE) {
                return fail();
            }
            if (ready == 0) {
                if (exited) finish();
                return;
            }
            DWORD count = 0;
            const DWORD wanted = ready < sizeof(buffer) ? ready : DWORD{sizeof(buffer)};
            if (!ReadFile(output_.get(), buffer, wanted, &count, nullptr)) return fail();
            total += count;
            lines_.feed({buffer, count}, [&](std::string_view line) {
                const ULONGLONG now = clock_();
                if (!frames_.read(line, points_, now)) return;
                got_frame_ = true;
                frame_at_ = now;
            });
        }
    }

    // The end of the stream. The next one starts right away, so the points stay until it prints a
    // frame or they are too old, and the ages of the generations go on.
    void finish() {
        DWORD code = 1;
        if (!GetExitCodeProcess(process_.get(), &code) || code != 0 || !got_frame_) return fail();
        stop();
        frames_.end_stream();
    }

    void fail() {
        stop();
        frames_.reset();
        points_.clear();
        retry_at_ = clock_() + kRetryMs;
    }

    void stop() {
        output_.close();
        if (process_) TerminateProcess(process_.get(), 1);
        process_.close();
        lines_.reset();
        got_frame_ = false;
    }

    Clock clock_;
    std::vector<ScenePoint> points_;
    LineReader lines_;
    FrameReader frames_;
    detail::Handle process_;
    detail::Handle output_;
    unsigned width_ = 0;
    unsigned height_ = 0;
    ULONGLONG retry_at_ = 0;
    // When the last whole frame was read, from any stream.
    ULONGLONG frame_at_ = 0;
    bool got_frame_ = false;
};

} // namespace makingrest_scene
