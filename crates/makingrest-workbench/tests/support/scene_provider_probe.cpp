// Checks scene_provider.hpp against fake NDJSON. Compile as C++17 with overlay-d3d11 on
// the include path. It opens no window and needs no game: with arguments, this program stands in
// for makingrest-wb and prints the frames that PROBE_MODE asks for.
#include "scene_provider.hpp"
#include "scene_provider.hpp"
#include "finishing_provider.hpp"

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

// One line on its own.
static bool parse_frame(std::string_view line, std::vector<ScenePoint>& points) {
    return FrameReader().read(line, points, 0);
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

// Records what draw() asks of an ImDrawList, as text.
struct FakeDrawList {
    struct Vec2 {
        float x, y;
    };
    std::vector<std::string> calls;

    void add(const char* what, Vec2 a, Vec2 b, std::uint32_t color) {
        const char* name = color == kVisibleColor    ? "visible"
                           : color == kOccludedColor ? "occluded"
                           : color == kUnknownColor  ? "unknown"
                           : color == kWorldColor    ? "world"
                           : color == kHeadColor     ? "head"
                                                     : "?";
        char text[128];
        snprintf(text, sizeof(text), "%s %g,%g %g,%g %s", what, a.x, a.y, b.x, b.y, name);
        calls.emplace_back(text);
    }
    void AddLine(Vec2 a, Vec2 b, std::uint32_t color) { add("line", a, b, color); }
    void AddRect(Vec2 a, Vec2 b, std::uint32_t color, float = 0.0f, float = 1.0f,
                 int = 0) {
        add("rect", a, b, color);
    }
    void AddCircle(Vec2 center, float radius, std::uint32_t color) {
        add("circle", center, {radius, radius}, color);
    }
};

using Calls = std::vector<std::string>;

static Calls drawn(const std::vector<ScenePoint>& points) {
    FakeDrawList list;
    draw(list, points);
    return list.calls;
}

// What is drawn for one line on its own. A malformed line draws "malformed".
static Calls drawn(const std::string& line) {
    std::vector<ScenePoint> points;
    return parse_frame(line, points) ? drawn(points) : Calls{"malformed"};
}

static std::string bone(int index, const char* screen, const char* visibility) {
    return "{\"index\":" + std::to_string(index) +
           ",\"raw\":{\"address\":1,\"bytes\":[1,2],\"role\":\"skeleton_root\"},\"screen\":" + screen +
           ",\"status\":\"OnScreen\",\"visibility\":" + visibility + "}";
}

static const char kAt0[] = R"({"x":0,"y":0})";
static const char kAt10[] = R"({"x":10,"y":20})";
static const char kAt30[] = R"({"x":30,"y":40})";

// A frame of one entity at 100,100 with the other fields in `more`.
static std::string entity_frame(const std::string& more) {
    return R"({"entities":[{"entity":1,"world_screen":{"x":100,"y":100},"head_screen":{"x":100,"y":50})" +
           more + "}]}";
}

static std::string bones_frame(const std::string& bones, const std::string& links) {
    return entity_frame(R"(,"visibility":"visible","bone_links":)" + links + ",\"bones\":" + bones);
}

static Calls markers(const std::string& world, const std::string& head) {
    return {"rect 87.5,50 112.5,100 " + world, "circle 100,50 5,5 " + head};
}

static Calls with_lines(Calls lines) {
    for (const std::string& marker : markers("visible", "visible")) lines.push_back(marker);
    return lines;
}

// What the workbench prints for a recipe without a visibility, without one of bones, or both.
static void check_unbound() {
    const auto frame = [](const std::string& state, const char* bound, const char* bones_bound,
                          const std::string& first, const std::string& second) {
        return entity_frame(",\"visibility\":\"" + state + "\",\"visibility_bound\":" + bound +
                            ",\"visibility_generation\":null,\"bones\":[" +
                            bone(0, kAt0, first.c_str()) + "," + bone(3, kAt10, second.c_str()) +
                            "],\"bone_visibility_bound\":" + bones_bound +
                            ",\"bone_links\":[[0,3]]");
    };
    const auto shown = [](const std::string& line, const std::string& world,
                          const std::string& head) {
        Calls calls{"line 0,0 10,20 " + line};
        for (const std::string& marker : markers(world, head)) calls.push_back(marker);
        return calls;
    };
    const std::string visible = "\"visible\"", occluded = "\"occluded\"";
    check(drawn(frame("visible", "false", "false", visible, visible)) ==
              shown("world", "world", "head"),
          "an unbound visibility has the default colors");
    bool same = true;
    for (const std::string state : {"visible", "occluded", "unknown"}) {
        same = same && drawn(frame(state, "true", "false", visible, visible)) ==
                           shown(state, state, state);
    }
    check(same, "bones with an unbound visibility have that of their entity");
    check(drawn(frame("visible", "false", "true", occluded, occluded)) ==
              shown("occluded", "world", "head"),
          "bones keep their own visibility when that of the entity is unbound");
    check(drawn(frame("occluded", "true", "true", visible, visible)) ==
              shown("visible", "occluded", "occluded"),
          "bound visibilities are independent");
    same = true;
    for (const char* bad : {"null", "0", "\"false\"", "{}"}) {
        same = same && drawn(frame("occluded", bad, bad, visible, visible)) ==
                           shown("visible", "occluded", "occluded");
    }
    check(same, "a malformed flag counts as bound");
}

static void check_drawing() {
    check(drawn(entity_frame("")) == markers("world", "head"), "no visibility, default colors");
    bool same = true;
    for (const std::string state : {"visible", "occluded", "unknown"}) {
        same = same &&
               drawn(entity_frame(",\"visibility\":\"" + state + "\"")) == markers(state, state);
    }
    check(same, "an entity has the color of its visibility");
    for (const char* bad : {"null", "1", "\"Visible\"", "{\"a\":[]}"}) {
        same = same && drawn(entity_frame(std::string(",\"visibility\":") + bad)) ==
                           markers("unknown", "unknown");
    }
    check(same, "a visibility with another value is unknown");
    check_unbound();

    const std::string first = bone(0, kAt0, "\"visible\"");
    const std::string third = bone(7, kAt30, "\"unknown\"");
    same = true;
    for (const std::string state : {"visible", "occluded", "unknown"}) {
        const std::string both = "[" + bone(0, kAt0, ("\"" + state + "\"").c_str()) + "," +
                                 bone(3, kAt10, ("\"" + state + "\"").c_str()) + "]";
        same = same && drawn(bones_frame(both, "[[0,3]]")) == with_lines({"line 0,0 10,20 " + state});
    }
    check(same, "linked bones have the color of their visibility");
    const std::string mixed = first + "," + bone(3, kAt10, "\"occluded\"") + "," + third;
    check(drawn(bones_frame("[" + mixed + "]", "[[0,3],[7,3]]")) ==
              with_lines({"line 0,0 5,10 visible", "line 5,10 10,20 occluded",
                          "line 30,40 20,30 unknown", "line 20,30 10,20 occluded"}),
          "a link between different bones has both colors");
    check(drawn(bones_frame("[" + first + "," + bone(3, "null", "\"visible\"") + "," + third + "]",
                            "[[0,3],[3,7],[0,9],[0,0]]")) == with_lines({}),
          "a link needs two bones on the screen");
    const std::string only = R"({"entities":[{"entity":1,"world_screen":null,"head_screen":null,)"
                             R"("bone_links":[[0,3]],"bones":[)" + mixed + "]}]}";
    check(drawn(only) == Calls{"line 0,0 5,10 visible", "line 5,10 10,20 occluded"},
          "links are drawn without a world or head point");

    // Malformed bones and links, each next to a link that is right.
    same = true;
    const std::string good = first + "," + bone(3, kAt10, "\"visible\"");
    const Calls line = with_lines({"line 0,0 10,20 visible"});
    for (const std::string bad :
         {"null", "5", "[]", "{}", "{\"index\":-1}", "{\"index\":7,\"screen\":{\"x\":1}}",
          "{\"index\":7,\"screen\":{\"x\":1e99,\"y\":1}}", "{\"index\":7,\"screen\":\"here\"}",
          "{\"screen\":{\"x\":1,\"y\":1}}"}) {
        same = same && drawn(bones_frame("[" + bad + "," + good + "]", "[[0,7],[0,3]]")) == line;
    }
    check(same, "a malformed bone is skipped alone");
    same = true;
    for (const std::string bad : {"null", "3", "[]", "[0]", "[0,3,1]", "[0,-1]", "[\"0\",3]", "{}"}) {
        same = same && drawn(bones_frame("[" + good + "]", "[" + bad + ",[0,3]]")) == line;
    }
    check(same, "a malformed link is skipped alone");
    same = true;
    for (const std::string bad : {"null", "3", "{\"a\":1}", "\"x\""}) {
        same = same && drawn(bones_frame(bad, "[[0,3]]")) == with_lines({}) &&
               drawn(bones_frame("[" + good + "]", bad)) == with_lines({});
    }
    check(same, "malformed bones or links keep the world and head points");
    same = drawn(bones_frame("[" + good + ",{\"index\":nope}]", "[[0,3]]")) == Calls{"malformed"};
    const std::string whole = bones_frame("[" + mixed + "]", "[[0,3]]");
    for (std::size_t length = 0; length < whole.size(); ++length) {
        same = same && drawn(whole.substr(0, length)) == Calls{"malformed"};
    }
    check(same, "bones that are not JSON make the line malformed");
}

// One entity with a visible world point and a link from a visible to an occluded bone.
static std::string aged(int entity, const std::string& generation,
                        const std::string& world = kAt0) {
    return "{\"entity\":" + std::to_string(entity) + ",\"world_screen\":" + world +
           ",\"visibility\":\"visible\",\"visibility_generation\":" + generation +
           ",\"bone_links\":[[0,1]],\"bones\":[" + bone(0, kAt0, "\"visible\"") + "," +
           bone(1, kAt10, "\"occluded\"") + "]}";
}

static std::string generation(int value, int max_age_ms = 100) {
    return "{\"raw\":{\"address\":8,\"bytes\":[" + std::to_string(value) +
           ",0,0,0],\"role\":\"visibility_generation\",\"ty\":\"u32\"},\"max_age_ms\":" +
           std::to_string(max_age_ms) + "}";
}

static std::string timed(const std::string& time, const std::string& entities,
                         const std::string& errors = "") {
    return "{\"sequence\":0,\"timestamp_ms\":" + time + ",\"entities\":[" + entities +
           "],\"errors\":[" + errors + "]}";
}

// Feeds lines to one reader, and says for each entity whether its visibility counts.
struct Stream {
    FrameReader reader;
    std::vector<ScenePoint> points;
    // The clock of the caller. The frames have their own times.
    std::uint64_t clock = 50000;

    // "fresh" or "stale" for each entity, or "mixed" when its bones do not agree with it.
    std::string operator()(const std::string& line) {
        return reader.read(line, points, clock) ? shown() : "malformed";
    }

    // The same without a new line, `ms` later.
    std::string after(std::uint64_t ms) {
        clock += ms;
        reader.expire(points, clock);
        return shown();
    }

    std::string shown() const {
        std::string all;
        for (const ScenePoint& point : points) {
            if (!all.empty()) all += " ";
            const Calls calls = drawn(std::vector<ScenePoint>{point});
            const std::string rect = point.world ? "rect -32,-150 32,0 " : "";
            Calls fresh{"line 0,0 5,10 visible", "line 5,10 10,20 occluded"};
            Calls stale{"line 0,0 10,20 unknown"};
            if (point.world) {
                fresh.push_back(rect + "visible");
                stale.push_back(rect + "unknown");
            }
            all += calls == fresh ? "fresh" : calls == stale ? "stale" : "mixed";
        }
        return all;
    }
};

static void check_generations() {
    {
        Stream stream;
        check(stream(timed("1000", aged(1, generation(5)))) == "fresh" &&
                  stream(timed("1099", aged(1, generation(5)))) == "fresh" &&
                  stream(timed("1100", aged(1, generation(5)))) == "stale" &&
                  stream(timed("1200", aged(1, generation(5)))) == "stale",
              "a generation is stale at exactly its maximum age");
        check(stream(timed("1201", aged(1, generation(6)))) == "fresh" &&
                  stream(timed("1300", aged(1, generation(6)))) == "fresh" &&
                  stream(timed("1301", aged(1, generation(6)))) == "stale",
              "a changed generation is fresh again");
    }
    {
        Stream stream;
        stream(timed("1000", aged(1, generation(5)) + "," + aged(2, generation(5, 200))));
        check(stream(timed("1100", aged(1, generation(5)) + "," + aged(2, generation(5, 200)))) ==
                  "stale fresh",
              "each entity has its own age");
        check(stream(timed("1200", aged(2, generation(5, 200)))) == "stale" &&
                  stream(timed("1201", aged(1, generation(5)) + "," +
                                           aged(2, generation(5, 200)))) == "fresh stale",
              "an entity that was gone starts again");
        check(stream(timed("1202", aged(1, generation(9)))) == "fresh",
              "an address with another generation starts again");
    }
    {
        Stream stream;
        stream(timed("1000", aged(1, generation(5))));
        const bool refused = stream("{\"entities\":[") == "malformed" &&
                             stream(timed("1050", aged(1, generation(6)) + ",{}")) == "malformed";
        check(refused && stream(timed("1100", aged(1, generation(5)))) == "stale",
              "a malformed line does not change an age");
    }
    {
        // Off the screen, with nothing to draw.
        const std::string hidden = R"({"entity":1,"world_screen":null,"visibility":"visible",)"
                                   R"("visibility_generation":)" + generation(5) + "}";
        Stream stream;
        check(stream(timed("1000", hidden)).empty() &&
                  stream(timed("1100", aged(1, generation(5)))) == "stale",
              "an entity gets older off the screen");
    }
    {
        const std::string failed = R"({"entity":1,"role":"world_position","status":"ReadFailed"})";
        Stream stream;
        stream(timed("1000", aged(1, generation(5))));
        check(stream(timed("1050", "", failed)).empty() &&
                  stream(timed("1100", aged(1, generation(5)))) == "stale",
              "an entity that cannot be read is not gone");
    }
    {
        Stream stream;
        bool same = stream(timed("1000", aged(1, "null"))) == "fresh" &&
                    stream(timed("9000", aged(1, "null"))) == "fresh";
        check(same, "without a generation in the recipe nothing is stale");
        check(stream(timed("9001", aged(1, "null") + "," + aged(2, generation(5)))) ==
                      "stale fresh" &&
                  stream(timed("9002", aged(1, "null"))) == "stale",
              "a generation that is missing for one entity is unknown");
        stream.reader.reset();
        check(stream(timed("9003", aged(1, "null"))) == "fresh", "a reset forgets the recipe");
        const std::string failed = R"({"entity":1,"role":"visibility_generation"})";
        check(stream(timed("9004", aged(1, "null"), failed)) == "stale",
              "a generation that could not be read is unknown");
    }
    {
        Stream stream;
        stream(timed("1000", aged(1, generation(5))));
        check(stream(timed("1050", aged(1, "null"))) == "stale" &&
                  stream(timed("1060", aged(1, generation(5)))) == "fresh" &&
                  stream(timed("1100", aged(1, generation(5)))) == "stale",
              "a failed read does not start the age again");
    }
    {
        bool same = true;
        for (const std::string bad :
             {"5", "{}", "{\"max_age_ms\":100}", "{\"raw\":{\"bytes\":[]},\"max_age_ms\":100}",
              "{\"raw\":{\"bytes\":[256]},\"max_age_ms\":100}", "{\"raw\":{\"bytes\":[1]}}",
              "{\"raw\":{\"bytes\":[1]},\"max_age_ms\":-1}"}) {
            same = same && Stream()(timed("1000", aged(1, bad))) == "stale";
        }
        for (const std::string bad : {"null", "-1", "\"1000\""}) {
            same = same && Stream()(timed(bad, aged(1, generation(5)))) == "stale";
        }
        check(same, "a malformed generation or time is unknown");
    }
    {
        Stream stream;
        stream(timed("1000", aged(1, generation(5))));
        check(stream(timed("500", aged(1, generation(5)))) == "fresh" &&
                  stream(timed("600", aged(1, generation(5)))) == "stale",
              "a clock that is set back does not keep a generation fresh");
    }
}

static void check_clock() {
    const std::string same_frame = timed("1000", aged(1, generation(5)));
    {
        Stream stream;
        stream(same_frame);
        check(stream.after(99) == "fresh" && stream.after(1) == "stale" &&
                  stream.after(1000) == "stale",
              "a generation gets older while no frame comes");
        check(stream(same_frame) == "stale", "a frame with the same generation stays stale");
        check(stream(timed("1000", aged(1, generation(6)))) == "fresh" &&
                  stream.after(99) == "fresh" && stream.after(1) == "stale",
              "a changed generation starts the clock again");
    }
    {
        Stream stream;
        stream(same_frame);
        stream.clock += 60;
        const bool fresh = stream(timed("500", aged(1, generation(5)))) == "fresh";
        check(fresh && stream.after(39) == "fresh" && stream.after(1) == "stale",
              "frames whose time is set back do not start the clock again");
    }
    {
        Stream stream;
        stream(same_frame);
        stream.reader.end_stream();
        const bool fresh = stream.after(60) == "fresh" && stream(same_frame) == "fresh";
        check(fresh && stream.after(40) == "stale", "an age goes on in the next stream");
        stream.reader.end_stream();
        check(stream.after(0) == "stale" && stream(same_frame) == "stale",
              "a stale entity stays stale in the next stream");
        check(stream(timed("1000", aged(1, "null"))) == "stale",
              "the next stream has the same recipe");
        stream.reader.end_stream();
        check(stream(timed("1000", "")).empty() && stream(same_frame) == "fresh",
              "an entity that is gone in the next stream starts again");
        stream.after(100);
        stream.reader.reset();
        check(stream(same_frame) == "fresh", "a reset starts the ages again");
    }
    {
        // The generation was taken out of the recipe between two streams.
        Stream stream;
        const std::string without = timed("1000", aged(1, "null"));
        stream(same_frame);
        stream.reader.end_stream();
        const bool stale = stream(without) == "stale";
        stream.reader.end_stream();
        check(stale && stream(without) == "fresh" && stream.after(100000) == "fresh",
              "a stream without generations ends the limit");
    }
    {
        // An unbound visibility has nothing that could be stale.
        const std::string unbound =
            R"({"entity":1,"world_screen":{"x":0,"y":0},"visibility":"visible",)"
            R"("visibility_bound":false,"visibility_generation":)" + generation(5) + "}";
        Stream stream;
        stream(timed("1000", unbound));
        stream.after(1000);
        check(drawn(stream.points) == Calls{"rect -32,-150 32,0 world"},
              "an unbound visibility keeps the default color");
    }
    {
        const std::string inherits =
            R"({"entity":1,"world_screen":null,"visibility":"occluded","visibility_generation":)" +
            generation(5) + R"(,"bone_visibility_bound":false,"bone_links":[[0,1]],"bones":[)" +
            bone(0, kAt0, "\"visible\"") + "," + bone(1, kAt10, "\"visible\"") + "]}";
        Stream stream;
        stream(timed("1000", inherits));
        const bool occluded = drawn(stream.points) == Calls{"line 0,0 10,20 occluded"};
        stream.after(100);
        check(occluded && drawn(stream.points) == Calls{"line 0,0 10,20 unknown"},
              "bones get stale with the entity they have their visibility from");
    }
}

static void check_finishing_parser() {
    std::uint64_t entity = 0;
    std::vector<makingrest_finishing::Candidate> joints;
    std::array<std::optional<std::uint64_t>, 22> selected;
    makingrest_finishing::Links links;
    std::string line = R"({"frame":{"entity":99,"joints":[{"id":1234,"name":"head","screen":{"x":4,"y":5}}]},)"
                       R"("selected":[)";
    for (int index = 0; index < 22; ++index) line += index == 4 ? "1234," : "null,";
    line.pop_back();
    line += R"(],"semantic_links":[[0,4]]})";
    const bool read = makingrest_finishing::detail::read_line(line, entity, joints, selected, links);
    check(read && entity == 99 && joints.size() == 1 && joints[0].id == 1234 &&
              joints[0].name == "head" && joints[0].screen && joints[0].screen->x == 4 &&
              selected[4] == std::optional<std::uint64_t>(1234) && links.size() == 1,
          "a finishing frame has candidates, selection and semantic links");
    const std::string candidates =
        R"({"sequence":0,"timestamp_ms":1,"entity":99,"hierarchy":8,"joints":[{"id":1234,"index":0,)"
        R"("name":"head","screen":{"x":4,"y":5},"status":"OnScreen"}],"proposal":[1234],"links":[]})";
    check(drawn(line) == Calls{"malformed"} && drawn(candidates) == Calls{"malformed"},
          "the ordinary scene draws nothing from candidates");
    const bool kept = !makingrest_finishing::detail::read_line(
        R"({"frame":{"entity":99,"joints":[]},"selected":[],"semantic_links":[]})",
        entity, joints, selected, links);
    check(kept && joints.size() == 1 && links.size() == 1,
          "a malformed finishing frame changes nothing");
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

// Long enough for a stream to start and print, so that the first frame is seen fresh.
static constexpr int kProbeAge = 1500;
// Shorter than kMaxFrameAgeMs, so that the visibility gets old before the points do.
static constexpr int kStallAge = 400;

// The part of makingrest-wb. Each run adds a byte to PROBE_RUNS and prints their count as x.
static int fake_workbench(int argc, char** argv) {
    std::string arguments;
    for (int at = 1; at < argc; ++at) arguments += std::string(at > 1 ? " " : "") + argv[at];
    if (arguments != "goal visual-check --stream --frames 4294967295 --interval-ms 0 --width 1920 "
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
    if (mode == "junk") {
        // Runs, but never prints a whole frame. The event says that it is this mode that runs.
        SetEvent(alive);
        for (;; Sleep(5)) {
            printf("not a frame\n{\"entities\":[{\n");
            fflush(stdout);
        }
    }
    if (mode == "aging" || mode == "aging-fail" || mode == "stall") {
        // The time of the frames stands still, so only the clock of the provider goes on.
        const int value = atoi(environment("PROBE_GENERATION").c_str());
        const std::string at = "{\"x\":" + std::to_string(run) + ",\"y\":0}";
        const int age = mode == "stall" ? kStallAge : kProbeAge;
        printf("%s\n", timed("1000", aged(1, generation(value, age), at)).c_str());
        fflush(stdout);
        if (mode == "stall") Sleep(60000);
        return mode == "aging-fail" ? 1 : 0;
    }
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

static ULONGLONG g_now = 0;

static ULONGLONG WINAPI fake_clock() { return g_now; }

// The number of streams started so far.
static long count_runs() {
    FILE* runs = nullptr;
    if (fopen_s(&runs, environment("PROBE_RUNS").c_str(), "rb") != 0) return 0;
    fseek(runs, 0, SEEK_END);
    const long count = ftell(runs);
    fclose(runs);
    return count;
}

// How long the points of a frame stay, by a clock that only moves when the check moves it.
static void check_frame_age() {
    g_now = 50000;
    const auto mode = [](const char* name) { SetEnvironmentVariableA("PROBE_MODE", name); };
    const auto drawn_by = [](Provider& provider) { return drawn(provider.update(1920, 1080)); };
    const auto shown = [&](Provider& provider) { return !drawn_by(provider).empty(); };
    // Updates for long enough that anything a stream printed is read.
    const auto stays = [&](Provider& provider, bool wanted) {
        bool same = true;
        for (int at = 0; at < 50; ++at, Sleep(2)) same = same && shown(provider) == wanted;
        return same;
    };
    for (const ULONGLONG age : {kMaxFrameAgeMs - 1, kMaxFrameAgeMs, kMaxFrameAgeMs + 1}) {
        mode("hang");
        Provider provider(fake_clock);
        const bool seen = wait_for([&] { return shown(provider); });
        g_now += age;
        check(seen && stays(provider, age < kMaxFrameAgeMs) && fake_is_alive(),
              age < kMaxFrameAgeMs    ? "points stay just before the maximum age of a frame"
              : age == kMaxFrameAgeMs ? "points are gone at exactly the maximum age of a frame"
                                      : "points are gone after the maximum age of a frame");
    }
    {
        // A world point and a link, whose visibility gets old first.
        mode("stall");
        SetEnvironmentVariableA("PROBE_GENERATION", "5");
        Provider provider(fake_clock);
        const bool fresh = wait_for([&] { return shown(provider); }) &&
                           drawn_by(provider)[0] == "line 0,0 5,10 visible";
        g_now += kStallAge;
        const Calls old = drawn_by(provider);
        check(fresh && old.size() == 2 && old[0] == "line 0,0 10,20 unknown",
              "the visibility gets old before the points do");
        g_now += kMaxFrameAgeMs - kStallAge - 1;
        const bool kept = drawn_by(provider) == old;
        g_now += 1;
        check(kept && stays(provider, false) && fake_is_alive(),
              "a stream that hangs after one frame ends up with nothing drawn");
    }
    {
        // Every stream has one frame and ends. The clock moves on almost the whole age each time.
        mode("end");
        Provider provider(fake_clock);
        bool kept = wait_for([&] { return shown(provider); });
        float run = 0.0f;
        kept = wait_for([&] {
                   const auto& points = provider.update(1920, 1080);
                   if (points.empty()) return !(kept = false);
                   if (points[0].world->x == run) return false;
                   run = points[0].world->x;
                   g_now += kMaxFrameAgeMs - 1;
                   kept = kept && shown(provider);
                   return !kept || g_now > 60000;
               }) && kept;
        check(kept, "clean restarts do not flicker, and each frame starts the age again");

        // The next streams print lines, but no frame.
        mode("junk");
        const bool started = wait_for([&] {
            shown(provider);
            HANDLE junk = OpenEventW(SYNCHRONIZE, FALSE, kAlive);
            const bool runs = junk && WaitForSingleObject(junk, 0) == WAIT_OBJECT_0;
            if (junk) CloseHandle(junk);
            return runs;
        });
        const bool stayed = stays(provider, true);
        g_now += kMaxFrameAgeMs;
        check(started && stayed && stays(provider, false),
              "a stream without a frame does not start the age again");
    }
    check(wait_for([] { return !fake_is_alive(); }), "the stream without a frame is ended");
    {
        bool cleared = true;
        Provider provider(fake_clock);
        for (int round = 0; round < 3; ++round) {
            mode("end");
            g_now += kMaxFrameAgeMs;
            cleared = cleared && wait_for([&] { return shown(provider); });
            mode("silent");
            // At most the streams that already run have another frame.
            cleared = cleared && wait_for([&] { return !shown(provider); });
            for (int empty = 0; empty < 3; ++empty) {
                const long before = count_runs();
                g_now += kMaxFrameAgeMs;
                cleared = cleared && wait_for([&] {
                    cleared = cleared && !shown(provider);
                    return count_runs() > before;
                });
                cleared = cleared && stays(provider, false);
            }
        }
        check(cleared, "one frame and then empty streams leave nothing drawn, every time");
        mode("hang");
        g_now += kMaxFrameAgeMs;
        check(wait_for([&] { return shown(provider); }) && stays(provider, true),
              "a new frame is drawn at once after the points were gone");
    }
    check(wait_for([] { return !fake_is_alive(); }), "the last stream is ended");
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

    DeleteFileA(runs);
    SetEnvironmentVariableA("PROBE_MODE", "aging");
    {
        Provider provider;
        float run = 0.0f;
        const auto shows = [&](Visibility wanted) {
            const auto& points = provider.update(1920, 1080);
            if (points.empty()) return false;
            run = points[0].world->x;
            return points[0].visibility == wanted;
        };
        const auto visible = [&] { return shows(Visibility::Visible); };
        const auto unknown = [&] { return shows(Visibility::Unknown); };
        // Whether the entity stays stale, and on the screen, for three more streams.
        const auto stays_stale = [&] {
            bool stale = true;
            const float last = run + 3.0f;
            return wait_for([&] {
                       stale = stale && unknown();
                       return !stale || run >= last;
                   }) && stale;
        };
        SetEnvironmentVariableA("PROBE_GENERATION", "5");
        check(wait_for(visible) && wait_for(unknown) && run > 1.0f,
              "an entity gets stale across clean restarts");
        check(stays_stale(), "a restart never shows a stale entity as visible");
        SetEnvironmentVariableA("PROBE_GENERATION", "6");
        check(wait_for(visible) && wait_for(unknown) && stays_stale(),
              "a changed generation is fresh for its maximum age");
        SetEnvironmentVariableA("PROBE_MODE", "aging-fail");
        check(wait_for([&] { return provider.update(1920, 1080).empty(); }),
              "an error clears a stale entity");
        SetEnvironmentVariableA("PROBE_MODE", "aging");
        check(wait_for(visible) && wait_for(unknown), "an error forgets the generations");
        check(provider.update(1280, 720).empty() && wait_for(visible),
              "another screen size forgets the generations");
    }
    SetEnvironmentVariableA("PROBE_MODE", "stall");
    {
        Provider provider;
        const auto shows = [&](Visibility wanted) {
            const auto& points = provider.update(1920, 1080);
            return !points.empty() && points[0].visibility == wanted;
        };
        const auto gone = [&] { return provider.update(1920, 1080).empty(); };
        check(wait_for([&] { return shows(Visibility::Visible); }) &&
                  wait_for([&] { return shows(Visibility::Unknown); }) && fake_is_alive(),
              "an entity gets stale while the stream hangs");
        check(wait_for(gone) && fake_is_alive(), "and is gone soon after, by the real clock");
    }
    check(wait_for([] { return !fake_is_alive(); }), "the stream that hangs is ended");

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
    check_frame_age();
    DeleteFileA(runs);
}

int main(int argc, char** argv) {
    if (argc > 1) return fake_workbench(argc, argv);
    check_parser();
    check_lines();
    check_drawing();
    check_generations();
    check_clock();
    check_finishing_parser();
    check_process();
    return g_failed;
}
