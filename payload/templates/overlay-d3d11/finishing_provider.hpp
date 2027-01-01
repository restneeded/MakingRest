#pragma once
// Interactive semantic candidate finishing. The ordinary scene Provider remains independent.
#include "imgui.h"
#include "scene_provider.hpp"
#include <array>
#include <cstdio>

namespace makingrest_finishing {

struct Candidate {
    std::uint64_t id = 0;
    std::string name;
    std::optional<makingrest_scene::ScreenPoint> screen;
};
using Links = std::vector<std::pair<std::uint32_t, std::uint32_t>>;

namespace detail {
using makingrest_scene::detail::Cursor;
using makingrest_scene::detail::Handle;
using makingrest_scene::LineReader;
using makingrest_scene::detail::read_point;

bool read_joint(Cursor& cursor, std::vector<Candidate>& joints) {
    Candidate found;
    bool has_id = false;
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "id") return has_id = cursor.number(found.id);
        if (key == "name") {
            std::string_view name;
            if (!cursor.string(name)) return cursor.take_null();
            found.name.assign(name);
            return true;
        }
        if (key == "screen") return read_point(cursor, found.screen);
        return cursor.skip();
    });
    if (!read || !has_id || joints.size() == 2048) return false;
    joints.push_back(std::move(found));
    return true;
}

bool read_selected(Cursor& cursor, std::array<std::optional<std::uint64_t>, 22>& selected) {
    std::size_t index = 0;
    return cursor.array([&] {
        if (index >= 22) return false;
        auto& out = selected[index++];
        out.reset();
        if (cursor.take_null()) return true;
        std::uint64_t id = 0;
        if (!cursor.number(id)) return false;
        out = id;
        return true;
    }) && index == 22;
}

bool read_semantic_links(Cursor& cursor, Links& links) {
    links.clear();
    return cursor.array([&] {
        std::pair<std::uint32_t, std::uint32_t> link;
        if (!cursor.take('[') || !cursor.number(link.first) || !cursor.take(',') ||
            !cursor.number(link.second) || !cursor.take(']')) return false;
        links.push_back(link);
        return true;
    });
}

bool read_frame(Cursor& cursor, std::uint64_t& entity, std::vector<Candidate>& joints) {
    entity = 0;
    joints.clear();
    bool has_entity = false, has_joints = false;
    return cursor.object([&](std::string_view key) {
        if (key == "entity") return has_entity = cursor.number(entity);
        if (key == "joints") {
            has_joints = true;
            return cursor.array([&] { return cursor.attempt([&] { return read_joint(cursor, joints); }); });
        }
        return cursor.skip();
    }) && has_entity && has_joints;
}

bool read_line(std::string_view line, std::uint64_t& entity, std::vector<Candidate>& joints,
               std::array<std::optional<std::uint64_t>, 22>& selected, Links& links) {
    std::uint64_t found_entity = 0;
    std::vector<Candidate> found_joints;
    auto found_selected = selected;
    Links found_links;
    Cursor cursor(line);
    bool frame = false, has_selected = false, has_links = false;
    const bool read = cursor.object([&](std::string_view key) {
        if (key == "frame") return frame = read_frame(cursor, found_entity, found_joints);
        if (key == "selected") return has_selected = read_selected(cursor, found_selected);
        if (key == "semantic_links") return has_links = read_semantic_links(cursor, found_links);
        return cursor.skip();
    });
    if (!read || !frame || !has_selected || !has_links || !cursor.at_end()) return false;
    entity = found_entity;
    joints = std::move(found_joints);
    selected = std::move(found_selected);
    links = std::move(found_links);
    return true;
}

const char* const kJointNames[] = {
    "spine 1", "spine 2", "spine 3", "neck", "head 1", "head 2",
    "left arm 0", "left arm 1", "left arm 2", "left arm 3",
    "right arm 0", "right arm 1", "right arm 2", "right arm 3",
    "left leg 1", "left leg 2", "left leg 3", "right leg 1", "right leg 2", "right leg 3",
    "left foot 1", "right foot 1",
};
} // namespace detail

class Provider {
public:
    Provider() = default;
    Provider(const Provider&) = delete;
    ~Provider() { stop(); }

    bool active() const { return active_; }
    void toggle() {
        if (active_) stop();
        else active_ = true;
    }

    void update(unsigned width, unsigned height, const makingrest_scene::Provider& scene) {
        if (!active_) return;
        if (width != width_ || height != height_) {
            stop();
            active_ = true;
            width_ = width;
            height_ = height;
        }
        if (process_) {
            send("{\"op\":\"sample\"}\n");
            read();
        } else if (!ImGui::GetIO().WantCaptureMouse && ImGui::IsMouseClicked(ImGuiMouseButton_Left)) {
            const auto point = ImGui::GetIO().MousePos;
            if (const auto entity = scene.pick(point.x, point.y)) start(*entity);
        }
    }

    void draw() {
        if (!active_) return;
        render_preview();
        ImGui::SetNextWindowSize({520.0f, 650.0f}, ImGuiCond_FirstUseEver);
        if (!ImGui::Begin("Semantic visual finishing", nullptr)) return ImGui::End();
        ImGui::TextWrapped("Click a visible character, then replace or delete semantic joints. Changes preview immediately and save as names, never addresses.");
        if (!process_) {
            ImGui::TextDisabled("No character selected");
            if (ImGui::Button("Close")) stop();
            return ImGui::End();
        }
        for (std::uint32_t joint = 0; joint < 22; ++joint) {
            ImGui::PushID(joint);
            ImGui::TextUnformatted(detail::kJointNames[joint]);
            ImGui::SameLine(120.0f);
            const Candidate* current = find(selected_[joint]);
            const std::string label = current && !current->name.empty()
                ? current->name : current ? std::to_string(current->id) : "<none>";
            if (ImGui::BeginCombo("##candidate", label.c_str())) {
                if (ImGui::Selectable("<none>", !selected_[joint])) select(joint, std::nullopt);
                for (const Candidate& candidate : joints_) {
                    ImGui::PushID(static_cast<int>(candidate.id & 0x7fffffff));
                    const std::string item = candidate.name.empty()
                        ? std::to_string(candidate.id) : candidate.name + "##" + std::to_string(candidate.id);
                    if (ImGui::Selectable(item.c_str(), selected_[joint] == std::optional(candidate.id)))
                        select(joint, candidate.id);
                    ImGui::PopID();
                }
                ImGui::EndCombo();
            }
            ImGui::PopID();
        }
        ImGui::Separator();
        for (std::size_t index = 0; index < links_.size(); ++index) {
            ImGui::PushID(static_cast<int>(index));
            ImGui::Text("link %u - %u", links_[index].first, links_[index].second);
            ImGui::SameLine();
            if (ImGui::SmallButton("delete")) {
                links_.erase(links_.begin() + index);
                send_links();
                ImGui::PopID();
                break;
            }
            ImGui::PopID();
        }
        ImGui::InputInt("from", &from_);
        ImGui::InputInt("to", &to_);
        if (ImGui::Button("Add link") && from_ >= 0 && from_ < 22 && to_ >= 0 && to_ < 22 && from_ != to_ &&
            selected_[from_] && selected_[to_]) {
            links_.push_back({static_cast<std::uint32_t>(from_), static_cast<std::uint32_t>(to_)});
            send_links();
        }
        if (ImGui::Button("Save semantic recipe")) send("{\"op\":\"save\"}\n");
        ImGui::SameLine();
        if (ImGui::Button("Close")) stop();
        ImGui::End();
    }

private:
    const Candidate* find(std::optional<std::uint64_t> id) const {
        if (!id) return nullptr;
        for (const Candidate& candidate : joints_) if (candidate.id == *id) return &candidate;
        return nullptr;
    }

    void render_preview() {
        auto* list = ImGui::GetBackgroundDrawList();
        for (const Candidate& candidate : joints_) {
            if (candidate.screen) list->AddCircleFilled({candidate.screen->x, candidate.screen->y}, 2.0f,
                                                       IM_COL32(180, 180, 180, 180));
        }
        makingrest_scene::ScenePoint preview;
        preview.entity = entity_;
        if (const Candidate* root = find(selected_[0]); root && root->screen) preview.world = root->screen;
        if (const Candidate* head = find(selected_[4]); head && head->screen) preview.head = head->screen;
        for (const auto& [a, b] : links_) {
            const Candidate* first = find(selected_[a]);
            const Candidate* second = find(selected_[b]);
            if (first && second && first->screen && second->screen) {
                preview.links.push_back({makingrest_scene::SceneBone{a, *first->screen, std::nullopt},
                                         makingrest_scene::SceneBone{b, *second->screen, std::nullopt}});
            }
        }
        const std::vector<makingrest_scene::ScenePoint> points{std::move(preview)};
        makingrest_scene::draw(*list, points);
    }

    void start(std::uint64_t entity) {
        const std::wstring exe = makingrest_scene::Provider::workbench_path();
        if (exe.empty()) return;
        wchar_t address[32]{};
        swprintf_s(address, L"%llx", static_cast<unsigned long long>(entity));
        std::wstring command = L"\"" + exe + L"\" goal visual-finish --entity " + address +
            L" --width " + std::to_wstring(width_) + L" --height " + std::to_wstring(height_);
        SECURITY_ATTRIBUTES inherit{sizeof(inherit), nullptr, TRUE};
        HANDLE out_read = nullptr, out_write = nullptr, in_read = nullptr, in_write = nullptr;
        if (!CreatePipe(&out_read, &out_write, &inherit, 1u << 20) ||
            !CreatePipe(&in_read, &in_write, &inherit, 1u << 20)) return;
        detail::Handle output(out_read), process_output(out_write), process_input(in_read), input(in_write);
        SetHandleInformation(output.get(), HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(input.get(), HANDLE_FLAG_INHERIT, 0);
        const detail::Handle nothing(CreateFileW(L"NUL", GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE, &inherit, OPEN_EXISTING, 0, nullptr));
        STARTUPINFOW startup{};
        startup.cb = sizeof(startup);
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = process_input.get();
        startup.hStdOutput = process_output.get();
        startup.hStdError = nothing.get();
        PROCESS_INFORMATION started{};
        if (!CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, TRUE, CREATE_NO_WINDOW,
                            nullptr, nullptr, &startup, &started)) return;
        CloseHandle(started.hThread);
        process_ = detail::Handle(started.hProcess);
        output_ = std::move(output);
        input_ = std::move(input);
    }

    void send(std::string_view text) {
        if (!input_) return;
        DWORD written = 0;
        WriteFile(input_.get(), text.data(), static_cast<DWORD>(text.size()), &written, nullptr);
    }
    void select(std::uint32_t joint, std::optional<std::uint64_t> id) {
        selected_[joint] = id;
        char command[128]{};
        if (id) sprintf_s(command, "{\"op\":\"select\",\"joint\":%u,\"id\":%llu}\n", joint,
                          static_cast<unsigned long long>(*id));
        else sprintf_s(command, "{\"op\":\"select\",\"joint\":%u,\"id\":null}\n", joint);
        send(command);
    }
    void send_links() {
        std::string command = "{\"op\":\"links\",\"links\":[";
        for (std::size_t index = 0; index < links_.size(); ++index) {
            if (index) command += ',';
            command += '[' + std::to_string(links_[index].first) + ',' + std::to_string(links_[index].second) + ']';
        }
        command += "]}\n";
        send(command);
    }

    void read() {
        char buffer[16384];
        for (int count = 0; count < 256; ++count) {
            DWORD ready = 0;
            if (!PeekNamedPipe(output_.get(), nullptr, 0, nullptr, &ready, nullptr) || ready == 0) return;
            DWORD bytes = 0;
            const DWORD wanted = ready < sizeof(buffer) ? ready : DWORD{sizeof(buffer)};
            if (!ReadFile(output_.get(), buffer, wanted, &bytes, nullptr)) return stop();
            lines_.feed({buffer, bytes}, [&](std::string_view line) {
                detail::read_line(line, entity_, joints_, selected_, links_);
            });
        }
    }

    void stop() {
        active_ = false;
        if (input_) send("{\"op\":\"close\"}\n");
        input_.close();
        output_.close();
        if (process_) TerminateProcess(process_.get(), 1);
        process_.close();
        lines_.reset();
        joints_.clear();
        links_.clear();
        for (auto& selected : selected_) selected.reset();
    }

    bool active_ = false;
    unsigned width_ = 0, height_ = 0;
    std::uint64_t entity_ = 0;
    std::vector<Candidate> joints_;
    std::array<std::optional<std::uint64_t>, 22> selected_;
    Links links_;
    int from_ = 0, to_ = 1;
    detail::Handle process_, output_, input_;
    detail::LineReader lines_;
};

void draw_preview(makingrest_scene::Provider& ordinary) {
    (void)ordinary;
}

} // namespace makingrest_finishing
