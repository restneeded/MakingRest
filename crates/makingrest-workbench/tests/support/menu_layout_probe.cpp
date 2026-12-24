// Draws the generated menu of fixtures/menu/layout.json without a window and checks that what
// ImGui was given to render is where the fixture says, at several scales, then uses the
// controls. Built in place of the external scaffold's main.cpp, with the fixture's cases in
// layout-cases.hpp. Exits 0, or prints the checks that failed and exits 1.
#include <windows.h>
#include <cfloat>
#include <cstdio>
#include <cstring>

static SHORT no_key_state(int) { return 0; }
#define GetAsyncKeyState no_key_state
#include "generated-menu.hpp"
#undef GetAsyncKeyState

// Rectangles are logical pixels.
struct Box {
    const char* what;
    float x, y, w, h;
    ImU32 color;
};
struct Word {
    Box box;
    float align;
};
struct Step {
    double low, high, step, raw, value;
    int places;
    const char* text;
};
#include "layout-cases.hpp" // kFills, kArrows, kWords, kSteps

static int g_failures = 0;
static float g_scale = 1.0f;

static bool check(bool passed, const char* what, const char* problem) {
    if (!passed) {
        printf("at scale %g, %s: %s\n", g_scale, what, problem);
        ++g_failures;
    }
    return passed;
}

static void frame() {
    ImGui::GetIO().DeltaTime = 1.0f / 60.0f;
    ImGui::NewFrame();
    makingrest_menu::draw(0.0f, 0.0f, g_scale);
    ImGui::Render();
    for (ImTextureData* texture : *ImGui::GetDrawData()->Textures) {
        if (texture->Status == ImTextureStatus_WantDestroy) {
            texture->SetTexID(ImTextureID_Invalid);
            texture->SetStatus(ImTextureStatus_Destroyed);
        } else if (texture->Status != ImTextureStatus_OK) {
            texture->SetTexID(1);
            texture->SetStatus(ImTextureStatus_OK);
        }
    }
}

static void point_at(float x, float y) {
    ImGui::GetIO().AddMousePosEvent(x * g_scale, y * g_scale);
    frame();
    frame();
}

static void hold(bool down) {
    ImGui::GetIO().AddMouseButtonEvent(0, down);
    frame();
    frame();
}

static void click(float x, float y) {
    point_at(x, y);
    hold(true);
    hold(false);
}

static bool inside(const Box& box, const ImVec2& p, float slack) {
    return p.x >= box.x * g_scale - slack && p.x <= (box.x + box.w) * g_scale + slack &&
           p.y >= box.y * g_scale - slack && p.y <= (box.y + box.h) * g_scale + slack;
}

// Around everything of the box's colour that is drawn in the box.
struct Bounds {
    float x0 = FLT_MAX, y0 = FLT_MAX, x1 = -FLT_MAX, y1 = -FLT_MAX;
    bool empty() const { return x1 < x0; }
};

template <class Visit>
static void each_vertex(Visit visit) {
    for (const ImDrawList* list : ImGui::GetDrawData()->CmdLists) {
        for (const ImDrawVert& vertex : list->VtxBuffer) visit(vertex);
    }
}

static Bounds drawn_in(const Box& box) {
    Bounds found;
    each_vertex([&](const ImDrawVert& vertex) {
        if (vertex.col != box.color || !inside(box, vertex.pos, 0.75f)) return;
        found.x0 = vertex.pos.x < found.x0 ? vertex.pos.x : found.x0;
        found.y0 = vertex.pos.y < found.y0 ? vertex.pos.y : found.y0;
        found.x1 = vertex.pos.x > found.x1 ? vertex.pos.x : found.x1;
        found.y1 = vertex.pos.y > found.y1 ? vertex.pos.y : found.y1;
    });
    return found;
}

static void check_drawing() {
    for (const Box& box : kFills) {
        const Bounds found = drawn_in(box);
        // Smooth edges put the solid corners half a pixel inside.
        const bool same = fabsf(found.x0 - box.x * g_scale) < 0.76f &&
                          fabsf(found.y0 - box.y * g_scale) < 0.76f &&
                          fabsf(found.x1 - (box.x + box.w) * g_scale) < 0.76f &&
                          fabsf(found.y1 - (box.y + box.h) * g_scale) < 0.76f;
        if (!check(same, box.what, "is not filled as the fixture says")) {
            printf("  drawn %g,%g to %g,%g\n", found.x0, found.y0, found.x1, found.y1);
        }
    }
    for (const Box& box : kArrows) {
        const Bounds found = drawn_in(box);
        const float mid = (box.x + box.w * 0.5f) * g_scale;
        check(!found.empty() && fabsf((found.x0 + found.x1) * 0.5f - mid) < 1.0f, box.what,
              "has no arrow in its middle");
    }
    for (const Word& word : kWords) {
        const Box& box = word.box;
        const Bounds found = drawn_in(box);
        if (!check(!found.empty(), box.what, "has no text")) continue;
        const float left = found.x0 - box.x * g_scale;
        const float right = (box.x + box.w) * g_scale - found.x1;
        // Letters have a little space of their own around them.
        const float slack = 3.0f * g_scale + 1.0f;
        const bool placed = word.align == 0.0f   ? left <= slack
                            : word.align == 1.0f ? right <= slack
                                                 : fabsf(left - right) <= slack;
        if (!check(placed, box.what, "is not aligned")) printf("  %g left, %g right\n", left, right);
    }
    // Nothing in a text's colour may be anywhere else, such as past the edge of its widget.
    int strays = 0;
    each_vertex([&](const ImDrawVert& vertex) {
        bool is_text = false;
        bool expected = false;
        for (const Word& word : kWords) {
            if (vertex.col != word.box.color) continue;
            is_text = true;
            expected = expected || inside(word.box, vertex.pos, 0.01f);
        }
        for (const Box& box : kFills) expected = expected || (vertex.col == box.color && inside(box, vertex.pos, 0.01f));
        for (const Box& box : kArrows) expected = expected || (vertex.col == box.color && inside(box, vertex.pos, 0.01f));
        if (is_text && !expected && strays++ == 0) printf("stray text at %g,%g\n", vertex.pos.x, vertex.pos.y);
    });
    check(strays == 0, "the menu", "draws text outside of its areas");
}

static void check_controls() {
    makingrest_menu::State& state = makingrest_menu::state();
    const auto open = [] { return ImGui::IsPopupOpen("", ImGuiPopupFlags_AnyPopup); };

    // The slider's grab can travel 264 pixels, from the middle at 40.
    click(40.0f + 264.0f * 0.73f, 237.0f);
    check(state.w_smooth == 7.5f, "smooth", "did not go to the nearest step");
    click(200.0f, 220.0f);
    check(state.w_smooth == 7.5f, "smooth", "reacts above its control");
    point_at(100.0f, 237.0f);
    hold(true);
    point_at(900.0f, 500.0f);
    check(state.w_smooth == 10.0f, "smooth", "does not stop at its end");
    point_at(-50.0f, 0.0f);
    hold(false);
    check(state.w_smooth == 0.0f, "smooth", "does not stop at its start");
    click(172.0f, 308.0f);
    check(state.w_tall_2d_slider == 50.0f, "tall-slider", "does not react near its bottom edge");

    click(220.0f, 190.0f);
    check(!state.w_enabled, "enabled", "does not react to a click on its label");
    click(41.0f, 190.0f);
    check(state.w_enabled, "enabled", "does not react to a click on its box");

    click(60.0f, 368.0f);
    check(!makingrest_menu::is_capturing(state.w_toggle), "toggle", "reacts on its label");
    click(190.0f, 382.0f);
    check(makingrest_menu::is_capturing(state.w_toggle), "toggle", "does not react on its field");
    click(190.0f, 382.0f);

    click(60.0f, 409.0f);
    check(!open(), "style", "reacts on its label");
    click(190.0f, 424.0f);
    check(open(), "style", "does not open its list");
    // The second entry of the list under the control.
    const float line = 13.0f * g_scale + ImGui::GetStyle().ItemSpacing.y;
    click(190.0f, 426.0f + 5.0f + line * 1.5f / g_scale);
    check(state.w_style == 1 && !open(), "style", "did not take the second option");

    click(320.0f, 485.0f);
    check(state.consume_w_close(), "close", "does not react near its bottom edge");
    click(100.0f, 474.0f);
    check(!state.consume_w_reset(), "reset", "reacts below its edge");

    makingrest_menu::reset();
    point_at(-50.0f, -50.0f);
}

static void check_steps() {
    for (const Step& step : kSteps) {
        const makingrest_menu::SliderRange range{step.low, step.high, step.step, step.places};
        const double value = makingrest_menu::snap_slider(step.raw, range);
        char text[64];
        snprintf(text, sizeof(text), "%.*f", range.places, static_cast<float>(value));
        if (value != step.value || strcmp(text, step.text) != 0) {
            printf("%g in %g..%g by %g is %.17g (%s), not %s\n", step.raw, step.low, step.high,
                   step.step, value, text, step.text);
            ++g_failures;
        }
    }
}

int main() {
    ImGui::CreateContext();
    ImGuiIO& io = ImGui::GetIO();
    io.IniFilename = nullptr;
    io.DisplaySize = ImVec2(1600.0f, 1600.0f);
    io.BackendFlags |= ImGuiBackendFlags_RendererHasTextures;
    check_steps();
    for (const float scale : {1.0f, 2.0f, 1.25f, 0.5f}) {
        g_scale = scale;
        point_at(-50.0f, -50.0f);
        check_drawing();
        check_controls();
    }
    return g_failures == 0 ? 0 : 1;
}
