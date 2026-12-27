// Draws a fixed scene over the primary monitor for a few seconds, to show that the overlay host and
// the drawing helpers work. It reads no game and no memory. `makingrest-wb build --self-test`
// compiles it and `makingrest-wb launch --self-test` starts it. The scene is in
// self_test_scene.hpp, and README.md lists what it draws and where.
//
//     overlay-self-test.exe [--seconds N]    N is 1 to 600; the default is 10.
#include "overlay.hpp"
#include "self_test_scene.hpp"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#include <imgui.h>

namespace {

constexpr int kDefaultSeconds = 10;
constexpr int kMaxSeconds = 600;

// Returns 0 when the arguments aren't valid.
int read_seconds(int argc, char** argv) {
    if (argc == 1) return kDefaultSeconds;
    if (argc != 3 || std::strcmp(argv[1], "--seconds") != 0) return 0;
    char* end = nullptr;
    const long seconds = std::strtol(argv[2], &end, 10);
    if (end == argv[2] || *end != '\0' || seconds < 1 || seconds > kMaxSeconds) return 0;
    return static_cast<int>(seconds);
}

}  // namespace

int main(int argc, char** argv) {
    const int seconds = read_seconds(argc, argv);
    if (seconds == 0) {
        std::fprintf(stderr, "usage: overlay-self-test [--seconds 1..%d]\n", kMaxSeconds);
        return 2;
    }

    using Clock = std::chrono::steady_clock;
    bool started = false;
    Clock::time_point stop_at;
    makingrest_overlay::Options options;
    options.menu_key = 0;  // There is no menu to show.
    const int result = makingrest_overlay::run(options, [&](makingrest_overlay::State&) {
        const Clock::time_point now = Clock::now();
        if (!started) {
            started = true;
            stop_at = now + std::chrono::seconds(seconds);
        }
        const ImVec2 display = ImGui::GetIO().DisplaySize;
        makingrest_self_test::draw(display.x, display.y);
        if (now >= stop_at) makingrest_overlay::request_stop();
    });
    if (result != 0) std::fprintf(stderr, "the overlay host failed with code %d\n", result);
    return result;
}
