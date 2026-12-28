#pragma once
// The screen points of the current scene, from `makingrest-wb goal visual-check --stream`.
//
// The workbench reads and projects the scene. This file only starts it, reads the lines it
// prints (one JSON frame each), and keeps the points of the newest whole frame:
//
//     static makingrest_scene::Provider scene;
//     for (const auto& point : scene.update(width, height)) { ... }
//
// Call update() once per frame on one thread. It never waits for the workbench.
#include <windows.h>

#include <charconv>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <system_error>
#include <utility>
#include <vector>

namespace makingrest_scene {

struct ScreenPoint {
    float x = 0.0f;
    float y = 0.0f;
};

// One entity with at least one position on the screen.
struct ScenePoint {
    std::uint64_t entity = 0;
    std::optional<ScreenPoint> world;
    std::optional<ScreenPoint> head;
};

// The most entities `goal visual-check` prints in one frame.
inline constexpr std::size_t kMaxEntities = 3000;
// A longer line is skipped, so a stream without line ends cannot use up the memory.
inline constexpr std::size_t kMaxLine = 8u << 20;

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

inline bool read_entity(Cursor& cursor, std::vector<ScenePoint>& points) {
    ScenePoint point;
    bool has_id = false;
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "entity") return has_id = cursor.number(point.entity);
        if (key == "world_screen") return read_point(cursor, point.world);
        if (key == "head_screen") return read_point(cursor, point.head);
        return cursor.skip();
    });
    if (!read || !has_id) return false;
    if (point.world || point.head) {
        if (points.size() == kMaxEntities) return false;
        points.push_back(point);
    }
    return true;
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

// Replaces `points` with those of one line. False, changing nothing, for a malformed line.
inline bool parse_frame(std::string_view line, std::vector<ScenePoint>& points) {
    detail::Cursor cursor(line);
    std::vector<ScenePoint> found;
    bool has_entities = false;
    const bool read = cursor.object([&](std::string_view key) {
        if (key != "entities") return cursor.skip();
        found.clear();
        has_entities = true;
        return cursor.array([&] { return detail::read_entity(cursor, found); });
    });
    if (!read || !has_entities || !cursor.at_end()) return false;
    points = std::move(found);
    return true;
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
    Provider() = default;
    Provider(const Provider&) = delete;
    Provider& operator=(const Provider&) = delete;
    ~Provider() { stop(); }

    // The points of the newest frame, for a screen of `width` by `height` pixels. Empty until
    // the first frame, and after an error until the workbench prints a frame again.
    const std::vector<ScenePoint>& update(unsigned width, unsigned height) {
        if (width != width_ || height != height_) {
            // The points of the old size are in the wrong places.
            stop();
            points_.clear();
            width_ = width;
            height_ = height;
            retry_at_ = 0;
        }
        if (width_ == 0 || height_ == 0) return points_;
        if (!process_ && GetTickCount64() >= retry_at_ && !start()) fail();
        if (process_) read();
        return points_;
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
                               L"\" goal visual-check --stream --frames 120 --interval-ms 0"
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
                if (parse_frame(line, points_)) got_frame_ = true;
            });
        }
    }

    // The end of the stream. The points stay until the next one, which starts right away.
    void finish() {
        DWORD code = 1;
        if (!GetExitCodeProcess(process_.get(), &code) || code != 0 || !got_frame_) return fail();
        stop();
    }

    void fail() {
        stop();
        points_.clear();
        retry_at_ = GetTickCount64() + kRetryMs;
    }

    void stop() {
        output_.close();
        if (process_) TerminateProcess(process_.get(), 1);
        process_.close();
        lines_.reset();
        got_frame_ = false;
    }

    std::vector<ScenePoint> points_;
    LineReader lines_;
    detail::Handle process_;
    detail::Handle output_;
    unsigned width_ = 0;
    unsigned height_ = 0;
    ULONGLONG retry_at_ = 0;
    bool got_frame_ = false;
};

} // namespace makingrest_scene
