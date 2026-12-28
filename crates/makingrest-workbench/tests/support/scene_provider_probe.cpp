// Checks scene_provider.hpp against fake NDJSON. Compile as C++17 with the external template on
// the include path. It opens no window and needs no game: with arguments, this program stands in
// for makingrest-wb and prints the frames that PROBE_MODE asks for.
#include "scene_provider.hpp"
#include "scene_provider.hpp"

#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

using namespace makingrest_scene;

static int g_failed = 0;

static void check(bool passed, const char* name) {
    printf("%s: %s\n", passed ? "ok" : "FAILED", name);
    if (!passed) g_failed = 1;
}

static const char kOne[] =
    R"({"camera":{"address":4416,"bytes":[0,1],"role":"view_matrix","ty":"f32[16]"},)"
    R"("entities":[{"entity":18446744073709551615,"head":null,"head_screen":null,)"
    R"("world":{"address":1,"bytes":[1,2],"role":"feet","ty":"f32[3]"},)"
    R"("world_screen":{"x":600.0,"y":100.5}}],"errors":[]})";

// Other fields hold the wanted names, escapes, and brackets, and the keys are in another order.
static const char kMany[] =
    R"({"errors":[{"entity":9,"error":{"message":"\"entities\":[{ \\","world_screen":{"x":1}}}],)"
    R"("entities":[ {"world_screen":{"y":-2,"x":1e2},"entity":1,"head_screen":{"x":3,"y":4,"z":5}},)"
    R"({"entity":2,"world_screen":null,"head_screen":{"x":7,"y":8}},)"
    R"({"entity":3,"world_screen":null,"head_screen":null} ],"more":[true,false,null,-1.5e-3]})";

static void check_parser() {
    std::vector<ScenePoint> points;
    check(parse_frame(kOne, points) && points.size() == 1 && points[0].entity == UINT64_MAX &&
              points[0].world && points[0].world->x == 600.0f && points[0].world->y == 100.5f &&
              !points[0].head,
          "one entity");
    check(parse_frame(kMany, points) && points.size() == 2 && points[0].entity == 1 &&
              points[0].world && points[0].world->x == 100.0f && points[0].world->y == -2.0f &&
              points[0].head && points[0].head->x == 3.0f && points[0].head->y == 4.0f &&
              points[1].entity == 2 && !points[1].world && points[1].head &&
              points[1].head->x == 7.0f,
          "several entities, other fields ignored");

    const std::string deep = "{\"entities\":[],\"a\":" + std::string(100000, '[');
    const std::string bad[] = {
        "",
        "null",
        "[]",
        "{}",
        "makingrest",
        deep,
        R"({"entities":null})",
        R"({"entities":[]} x)",
        R"({"entities":[],})",
        R"({"entities":[],"a":nope})",
        R"({"entities":[],"a":"\)",
        R"({"entities":[{"world_screen":{"x":1,"y":2}}]})",
        R"({"entities":[{"entity":-1,"world_screen":{"x":1,"y":2}}]})",
        R"({"entities":[{"entity":1.5,"world_screen":{"x":1,"y":2}}]})",
        R"({"entities":[{"entity":1,"world_screen":{"x":1}}]})",
        R"({"entities":[{"entity":1,"world_screen":{"x":"1","y":2}}]})",
        R"({"entities":[{"entity":1,"world_screen":{"x":nan,"y":2}}]})",
        R"({"entities":[{"entity":1,"world_screen":{"x":1e99,"y":2}}]})",
    };
    bool refused = true;
    for (const std::string& line : bad) {
        if (parse_frame(line, points)) {
            printf("accepted: %.80s\n", line.c_str());
            refused = false;
        }
    }
    // A line can be cut anywhere.
    const std::string_view whole(kMany);
    for (std::size_t length = 0; length < whole.size(); ++length) {
        refused = refused && !parse_frame(whole.substr(0, length), points);
    }
    check(refused && points.size() == 2, "malformed lines change nothing");

    std::string crowd = "{\"entities\":[";
    const std::string entity = R"({"entity":1,"world_screen":{"x":1,"y":2}})";
    for (std::size_t at = 0; at < kMaxEntities; ++at) crowd += (at ? "," : "") + entity;
    check(parse_frame(crowd + "]}", points) && points.size() == kMaxEntities, "a full frame");
    check(!parse_frame(crowd + "," + entity + "]}", points), "too many entities");
    check(parse_frame(R"({"entities":[]})", points) && points.empty(), "an empty frame");
}

static void check_lines() {
    const std::string stream = "one\r\n\n" + std::string(9, 'x') + "\n12345678\npart";
    bool same = true;
    for (std::size_t size = 1; size <= stream.size(); ++size) {
        LineReader reader(8);
        std::vector<std::string> lines;
        const auto keep = [&](std::string_view line) { lines.emplace_back(line); };
        for (std::size_t at = 0; at < stream.size(); at += size) {
            reader.feed(std::string_view(stream).substr(at, size), keep);
        }
        same = same && lines == std::vector<std::string>{"one\r", "", "12345678"};
        reader.feed("\n", keep);
        same = same && lines.size() == 4 && lines.back() == "part";
    }
    check(same, "lines are joined from pieces, and long ones dropped");

    LineReader reader;
    std::vector<ScenePoint> points;
    int frames = 0;
    reader.feed(std::string(kOne) + "\n{\"entities\":[{\n" + kMany + "\r\n",
                [&](std::string_view line) { frames += parse_frame(line, points); });
    check(frames == 2 && points.size() == 2, "a malformed line between two frames is skipped");
}

static const wchar_t kAlive[] = L"Local\\makingrest-scene-probe";

static std::string environment(const char* name) {
    char value[1024] = {};
    const DWORD length = GetEnvironmentVariableA(name, value, sizeof(value));
    return length < sizeof(value) ? std::string(value, length) : std::string();
}

static void print_frame(std::size_t x) {
    printf("{\"entities\":[{\"entity\":1,\"world_screen\":{\"x\":%zu,\"y\":2}}]}\n", x);
    fflush(stdout);
}

// The part of makingrest-wb. Each run adds a byte to PROBE_RUNS and prints their count as x.
static int fake_workbench(int argc, char** argv) {
    std::string arguments;
    for (int at = 1; at < argc; ++at) arguments += std::string(at > 1 ? " " : "") + argv[at];
    if (arguments != "goal visual-check --stream --frames 120 --interval-ms 0 --width 1920 "
                     "--height 1080") {
        return 9;
    }
    HANDLE alive = CreateEventW(nullptr, TRUE, FALSE, kAlive);
    FILE* runs = nullptr;
    if (!alive || fopen_s(&runs, environment("PROBE_RUNS").c_str(), "ab") != 0) return 8;
    fputc('.', runs);
    fseek(runs, 0, SEEK_END);
    const std::size_t run = (std::size_t)ftell(runs);
    fclose(runs);

    const std::string mode = environment("PROBE_MODE");
    if (mode == "silent") return 0;
    printf("not a frame\n");
    print_frame(run);
    if (mode == "hang") Sleep(60000);
    if (mode == "fail") {
        Sleep(300);
        return 1;
    }
    return 0;
}

template <class Done>
static bool wait_for(Done done) {
    for (const ULONGLONG end = GetTickCount64() + 15000; GetTickCount64() < end; Sleep(2)) {
        if (done()) return true;
    }
    return false;
}

static bool fake_is_alive() {
    HANDLE alive = OpenEventW(SYNCHRONIZE, FALSE, kAlive);
    if (alive) CloseHandle(alive);
    return alive != nullptr;
}

static void check_process() {
    wchar_t self[32768] = {};
    GetModuleFileNameW(nullptr, self, 32768);
    char folder[MAX_PATH] = {}, runs[MAX_PATH] = {};
    GetTempPathA(MAX_PATH, folder);
    GetTempFileNameA(folder, "mrs", 0, runs);
    SetEnvironmentVariableA("PROBE_RUNS", runs);

    SetEnvironmentVariableW(L"MAKINGREST_WB", nullptr);
    {
        Provider provider;
        check(provider.update(1920, 1080).empty(), "no workbench, no points");
    }
    SetEnvironmentVariableW(L"MAKINGREST_WB", self);

    SetEnvironmentVariableA("PROBE_MODE", "end");
    {
        Provider provider;
        bool seen = false, kept = true;
        check(wait_for([&] {
                  const auto& points = provider.update(1920, 1080);
                  kept = kept && (!seen || !points.empty());
                  seen = seen || !points.empty();
                  return !points.empty() && points[0].world->x >= 3.0f;
              }),
              "the stream restarts when it ends");
        check(kept, "points stay between two streams");
        check(provider.update(0, 0).empty(), "no screen, no points");
    }

    SetEnvironmentVariableA("PROBE_MODE", "fail");
    {
        Provider provider;
        check(wait_for([&] { return !provider.update(1920, 1080).empty(); }) &&
                  wait_for([&] { return provider.update(1920, 1080).empty(); }),
              "an error clears the points");
        check(wait_for([&] { return !provider.update(1920, 1080).empty(); }),
              "the stream restarts after an error");
    }

    SetEnvironmentVariableA("PROBE_MODE", "hang");
    {
        Provider provider;
        check(wait_for([&] { return !provider.update(1920, 1080).empty(); }) && fake_is_alive(),
              "a frame is read while the stream runs");
    }
    check(wait_for([] { return !fake_is_alive(); }), "the destructor ends the workbench");
    DeleteFileA(runs);
}

int main(int argc, char** argv) {
    if (argc > 1) return fake_workbench(argc, argv);
    check_parser();
    check_lines();
    check_process();
    return g_failed;
}
