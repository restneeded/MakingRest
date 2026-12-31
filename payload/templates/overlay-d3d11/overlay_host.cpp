// The overlay window, D3D11 device, ImGui context, and frame loop behind overlay.hpp.
#include "overlay.hpp"

#include <d3d11.h>
#include <dwmapi.h>
#include <dxgi.h>

#include <atomic>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include <string>
#include <vector>

#include <imgui.h>
#include <imgui_internal.h>
#include <imgui_impl_dx11.h>
#include <imgui_impl_win32.h>

extern IMGUI_IMPL_API LRESULT ImGui_ImplWin32_WndProcHandler(HWND, UINT, WPARAM, LPARAM);
extern "C" IMAGE_DOS_HEADER __ImageBase;

namespace makingrest_overlay {
namespace {

constexpr wchar_t kClassName[] = L"MakingRestOverlay";
constexpr unsigned kTargetRescanFrames = 60;

#if defined(MAKINGREST_OVERLAY_NVIDIA) || defined(MAKINGREST_OVERLAY_STEELSERIES)
constexpr bool kBorrowTrustedWindow = true;
#else
constexpr bool kBorrowTrustedWindow = false;
#endif
#ifdef MAKINGREST_OVERLAY_DISCORD
constexpr bool kDiscordFramebuffer = true;
#else
constexpr bool kDiscordFramebuffer = false;
#endif

std::atomic<bool> g_stop{false};

// What key_state() lets through. It is open whenever no host is running.
struct KeyScope {
    bool open = true;
    bool held[256] = {}; // Pressed while closed and not released since.
};
KeyScope g_keys;

// The window that was in front when the menu was last clicked. The overlay never takes the
// focus, so using the menu leaves that window in front.
HWND g_menu_clicked_over = nullptr;

// Called every frame. Reading a key also discards a tap made since the last frame, which
// matters while closed and on the frame that opens again.
void update_key_scope(bool open) {
    const bool discard = !open || !g_keys.open;
    for (int key = 1; key < 256; ++key) {
        if (discard || g_keys.held[key]) {
            g_keys.held[key] = (GetAsyncKeyState(key) & 0x8000) != 0;
        }
    }
    g_keys.open = open;
}

// The module this file is linked into: the EXE, or the DLL for an internal cheat.
HINSTANCE own_module() { return reinterpret_cast<HINSTANCE>(&__ImageBase); }

template <class T>
void release(T*& object) {
    if (object) {
        object->Release();
        object = nullptr;
    }
}

LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam) {
    if (message == WM_LBUTTONDOWN) g_menu_clicked_over = GetForegroundWindow();
    if (ImGui_ImplWin32_WndProcHandler(window, message, wparam, lparam)) return 1;
    switch (message) {
    case WM_MOUSEACTIVATE:
        return MA_NOACTIVATE;
    case WM_CLOSE:
        request_stop();
        return 0;
    default:
        return DefWindowProcW(window, message, wparam, lparam);
    }
}

// Makes this thread see physical pixels. The process setting is left alone because an
// internal cheat shares it with the game.
class ThreadDpi {
public:
    ThreadDpi() {
        set_ = reinterpret_cast<SetContext>(reinterpret_cast<void*>(
            GetProcAddress(GetModuleHandleW(L"user32.dll"), "SetThreadDpiAwarenessContext")));
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        if (set_) previous_ = set_(reinterpret_cast<HANDLE>(static_cast<LONG_PTR>(-4)));
    }
    ~ThreadDpi() {
        if (set_ && previous_) set_(previous_);
    }
    ThreadDpi(const ThreadDpi&) = delete;
    ThreadDpi& operator=(const ThreadDpi&) = delete;

private:
    using SetContext = HANDLE(WINAPI*)(HANDLE);
    SetContext set_ = nullptr;
    HANDLE previous_ = nullptr;
};

// A key press since the last poll, including a tap that began and ended between frames.
class KeyEdge {
public:
    explicit KeyEdge(int key) : key_(key) { poll(); }
    bool poll() {
        if (key_ <= 0) return false;
        const SHORT now = GetAsyncKeyState(key_);
        const bool pressed = !down_ && (now & 0x8001) != 0;
        down_ = (now & 0x8000) != 0;
        return pressed;
    }

private:
    int key_;
    bool down_ = false;
};

struct TargetSearch {
    DWORD pid;
    HWND overlay;
    HWND best;
    LONGLONG best_area;
};

BOOL CALLBACK consider_window(HWND window, LPARAM param) {
    auto& search = *reinterpret_cast<TargetSearch*>(param);
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    RECT client{};
    if (pid != search.pid || window == search.overlay || !IsWindowVisible(window) ||
        IsIconic(window) || GetWindow(window, GW_OWNER) || !GetClientRect(window, &client)) {
        return TRUE;
    }
    const LONGLONG area = static_cast<LONGLONG>(client.right) * client.bottom;
    if (area > search.best_area) {
        search.best_area = area;
        search.best = window;
    }
    return TRUE;
}

class Host {
public:
    explicit Host(DWORD target_pid) : target_pid_(target_pid) {}
    Host(const Host&) = delete;
    Host& operator=(const Host&) = delete;

    ~Host() {
        // A borrowed NVIDIA/SteelSeries window outlives this cheat. Present one transparent
        // frame before restoring it, or its compositor can retain the last boxes on screen.
        if (borrowed_window_ && context_ && target_view_ && swap_chain_) {
            const float clear[4] = {0.0f, 0.0f, 0.0f, 0.0f};
            context_->OMSetRenderTargets(1, &target_view_, nullptr);
            context_->ClearRenderTargetView(target_view_, clear);
            swap_chain_->Present(0, 0);
        }
        if (dx11_ready_) ImGui_ImplDX11_Shutdown();
        if (win32_ready_) ImGui_ImplWin32_Shutdown();
        if (imgui_) ImGui::DestroyContext(imgui_);
        release(staging_);
        release(target_view_);
        release(swap_chain_);
        release(context_);
        release(device_);
        if (discord_view_) UnmapViewOfFile(discord_view_);
        if (discord_mapping_) CloseHandle(discord_mapping_);
        if (window_ && borrowed_window_) {
            SetWindowLongPtrW(window_, GWL_EXSTYLE, borrowed_style_);
            const MARGINS margins{};
            DwmExtendFrameIntoClientArea(window_, &margins);
            if (!borrowed_visible_) ShowWindow(window_, SW_HIDE);
        } else if (window_) {
            DestroyWindow(window_);
        }
        if (class_registered_) UnregisterClassW(kClassName, own_module());
        if (target_process_) CloseHandle(target_process_);
    }

    int start() {
        if (!create_window()) return kWindowFailed;
        if (!create_device()) return kDeviceFailed;
        IMGUI_CHECKVERSION();
        imgui_ = ImGui::CreateContext();
        ImGui::SetCurrentContext(imgui_);
        ImGui::GetIO().IniFilename = nullptr;
        ImGui::StyleColorsDark();
        win32_ready_ = ImGui_ImplWin32_Init(window_);
        if (!win32_ready_) return kWindowFailed;
        dx11_ready_ = ImGui_ImplDX11_Init(device_, context_);
        if (!dx11_ready_) return kDeviceFailed;
        if (target_pid_ && target_pid_ != GetCurrentProcessId()) {
            target_process_ = OpenProcess(SYNCHRONIZE, FALSE, target_pid_);
        }
        return kStopped;
    }

    // False once the window was asked to quit or the target process has exited.
    bool pump() {
        MSG message;
        while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
            if (message.message == WM_QUIT) return false;
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        return !target_process_ || WaitForSingleObject(target_process_, 0) != WAIT_OBJECT_0;
    }

    // Keys pressed in unrelated programs must not toggle or close the overlay.
    bool owns_foreground() const {
        if (!target_pid_) return true;
        DWORD pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &pid);
        return pid == target_pid_ || pid == GetCurrentProcessId();
    }

    // Game hotkeys count while the target is in front, and while the menu is in use: from a
    // click on it until the pointer leaves it or a different window comes to the front.
    bool takes_game_keys() const {
        if (!target_pid_) return true;
        if (click_through_) g_menu_clicked_over = nullptr;
        const HWND front = GetForegroundWindow();
        if (!front) return false;
        DWORD pid = 0;
        GetWindowThreadProcessId(front, &pid);
        return pid == target_pid_ || front == window_ || front == g_menu_clicked_over;
    }

    // Keeps the overlay over the target's client area and hides it while there is none.
    void follow_target() {
        RECT area{};
        const bool found = target_area(area);
        if (!found) {
            if (shown_ && !borrowed_window_ && !kDiscordFramebuffer) {
                ShowWindow(window_, SW_HIDE);
            }
            shown_ = false;
            return;
        }
        if (!borrowed_window_ && !EqualRect(&area, &area_)) {
            SetWindowPos(window_, HWND_TOPMOST, area.left, area.top, area.right - area.left,
                         area.bottom - area.top, SWP_NOACTIVATE);
            area_ = area;
        }
        if (target_is_above()) {
            SetWindowPos(window_, HWND_TOPMOST, 0, 0, 0, 0,
                         SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        if (!shown_ && !kDiscordFramebuffer) ShowWindow(window_, SW_SHOWNOACTIVATE);
        shown_ = true;
    }

    void begin_frame() {
        // on_frame may change the scale after the menu is drawn; that applies next frame.
        drawn_scale_ = menu_scale();
        ImGui_ImplDX11_NewFrame();
        ImGui_ImplWin32_NewFrame();
        // A click-through window gets no mouse messages, so the pointer is read here. That
        // is how the overlay notices it has moved onto the menu.
        POINT pointer{};
        if (GetCursorPos(&pointer) && ScreenToClient(window_, &pointer)) {
            ImGui::GetIO().AddMousePosEvent(static_cast<float>(pointer.x),
                                            static_cast<float>(pointer.y));
        }
        ImGui::NewFrame();
    }

    // False when the device is gone and the loop cannot continue.
    bool end_frame() {
        keep_windows_on_screen();
        ImGui::Render();
        set_click_through(!(makingrest_overlay_menu_visible() && ImGui::GetIO().WantCaptureMouse));
        if (!shown_ && !kBorrowTrustedWindow && !kDiscordFramebuffer) {
            Sleep(16);
            return true;
        }
        // Trusted hosts still need transparent frames while the target has no visible area;
        // otherwise they retain the last scene even though this overlay is logically hidden.
        if (!resize_buffers()) return false;
        const float clear[4] = {0.0f, 0.0f, 0.0f, 0.0f};
        context_->OMSetRenderTargets(1, &target_view_, nullptr);
        context_->ClearRenderTargetView(target_view_, clear);
        ImGui_ImplDX11_RenderDrawData(ImGui::GetDrawData());
        if constexpr (kDiscordFramebuffer) publish_discord();
        const HRESULT presented = swap_chain_->Present(1, 0);
        if (presented == DXGI_STATUS_OCCLUDED) Sleep(16); // Present does not wait for vsync here.
        return SUCCEEDED(presented);
    }

private:
    bool create_window() {
        if constexpr (kBorrowTrustedWindow) {
#ifdef MAKINGREST_OVERLAY_NVIDIA
            window_ = FindWindowW(L"CEF-OSC-WIDGET", L"NVIDIA GeForce Overlay");
#else
            window_ = FindWindowW(L"GameOverlay", nullptr);
#endif
            if (!window_) return false;
            borrowed_window_ = true;
            borrowed_visible_ = IsWindowVisible(window_) != 0;
            borrowed_style_ = GetWindowLongPtrW(window_, GWL_EXSTYLE);
            SetWindowLongPtrW(window_, GWL_EXSTYLE,
                              borrowed_style_ | makingrest_overlay_ex_style());
            const MARGINS margins{-1, -1, -1, -1};
            if (!SetLayeredWindowAttributes(window_, 0, 255, LWA_ALPHA) ||
                FAILED(DwmExtendFrameIntoClientArea(window_, &margins))) {
                return false;
            }
            SetWindowPos(window_, HWND_TOPMOST, 0, 0, 0, 0,
                         SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            ShowWindow(window_, SW_SHOWNOACTIVATE);
            return true;
        }
        WNDCLASSEXW window_class{};
        window_class.cbSize = sizeof(window_class);
        window_class.lpfnWndProc = window_proc;
        window_class.hInstance = own_module();
        window_class.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)); // IDC_ARROW
        window_class.lpszClassName = kClassName;
        class_registered_ = RegisterClassExW(&window_class) != 0;
        if (!class_registered_) return false;
        window_ = CreateWindowExW(makingrest_overlay_ex_style(), kClassName, L"MakingRest overlay",
                                  WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, own_module(), nullptr);
        if (!window_) return false;
        // Opaque as a layered window; DWM then blends by the alpha each frame renders.
        const MARGINS margins{-1, -1, -1, -1};
        return SetLayeredWindowAttributes(window_, 0, 255, LWA_ALPHA) &&
               SUCCEEDED(DwmExtendFrameIntoClientArea(window_, &margins));
    }

    bool create_device() {
        DXGI_SWAP_CHAIN_DESC desc{};
        desc.BufferCount = 1;
        desc.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        desc.OutputWindow = window_;
        desc.SampleDesc.Count = 1;
        desc.Windowed = TRUE;
        desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD; // Flip-model swap chains ignore window alpha.
        const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0};
        for (const D3D_DRIVER_TYPE driver : {D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP}) {
            const HRESULT created = D3D11CreateDeviceAndSwapChain(
                nullptr, driver, nullptr, 0, levels, ARRAYSIZE(levels), D3D11_SDK_VERSION, &desc,
                &swap_chain_, &device_, nullptr, &context_);
            if (SUCCEEDED(created)) return true;
        }
        return false;
    }

    // Discord's in-game module copies this per-target BGRA shared framebuffer. The overlay's
    // own window stays hidden; only Discord's trusted renderer presents these pixels.
    void publish_discord() {
        if (!target_pid_) return;
        if (!discord_view_) {
            const std::string name =
                "DiscordOverlay_Framebuffer_Memory_" + std::to_string(target_pid_);
            discord_mapping_ = OpenFileMappingA(FILE_MAP_ALL_ACCESS, FALSE, name.c_str());
            if (!discord_mapping_) return;
            discord_view_ = MapViewOfFile(discord_mapping_, FILE_MAP_ALL_ACCESS, 0, 0, 0);
            if (!discord_view_) {
                CloseHandle(discord_mapping_);
                discord_mapping_ = nullptr;
                return;
            }
        }
        ID3D11Texture2D* back_buffer = nullptr;
        if (FAILED(swap_chain_->GetBuffer(0, IID_PPV_ARGS(&back_buffer)))) return;
        D3D11_TEXTURE2D_DESC desc{};
        back_buffer->GetDesc(&desc);
        if (!staging_) {
            release(staging_);
            desc.BindFlags = 0;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            desc.MiscFlags = 0;
            if (FAILED(device_->CreateTexture2D(&desc, nullptr, &staging_))) {
                release(back_buffer);
                return;
            }
        }
        context_->CopyResource(staging_, back_buffer);
        release(back_buffer);
        D3D11_MAPPED_SUBRESOURCE mapped{};
        if (FAILED(context_->Map(staging_, 0, D3D11_MAP_READ, 0, &mapped))) return;
        const std::size_t bytes = static_cast<std::size_t>(desc.Width) * desc.Height * 4;
        pixels_.resize(bytes);
        for (UINT y = 0; y < desc.Height; ++y) {
            const auto* source = static_cast<const std::uint8_t*>(mapped.pData) + y * mapped.RowPitch;
            auto* destination = pixels_.data() + static_cast<std::size_t>(y) * desc.Width * 4;
            for (UINT x = 0; x < desc.Width; ++x) {
                destination[x * 4] = source[x * 4 + 2];
                destination[x * 4 + 1] = source[x * 4 + 1];
                destination[x * 4 + 2] = source[x * 4];
                destination[x * 4 + 3] = source[x * 4 + 3];
            }
        }
        context_->Unmap(staging_, 0);
        auto* header = static_cast<UINT*>(discord_view_);
        header[3] = desc.Width;
        header[4] = desc.Height;
        memcpy(header + 5, pixels_.data(), bytes);
        ++header[1];
    }

    // Matches the back buffer to the window, creating the render target the first time.
    bool resize_buffers() {
        RECT client{};
        GetClientRect(window_, &client);
        const UINT width = client.right > 0 ? static_cast<UINT>(client.right) : 1;
        const UINT height = client.bottom > 0 ? static_cast<UINT>(client.bottom) : 1;
        if (target_view_ && width == width_ && height == height_) return true;
        context_->OMSetRenderTargets(0, nullptr, nullptr);
        release(staging_);
        release(target_view_);
        if (FAILED(swap_chain_->ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, 0))) {
            return false;
        }
        ID3D11Texture2D* back_buffer = nullptr;
        if (FAILED(swap_chain_->GetBuffer(0, IID_PPV_ARGS(&back_buffer)))) return false;
        const HRESULT created =
            device_->CreateRenderTargetView(back_buffer, nullptr, &target_view_);
        release(back_buffer);
        width_ = width;
        height_ = height;
        return SUCCEEDED(created);
    }

    bool target_area(RECT& area) {
        if (!target_pid_) {
            area = {0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)};
            return true;
        }
        if (rescan_in_ == 0 || !IsWindowVisible(target_window_) || IsIconic(target_window_)) {
            TargetSearch search{target_pid_, window_, nullptr, 0};
            EnumWindows(consider_window, reinterpret_cast<LPARAM>(&search));
            target_window_ = search.best;
            rescan_in_ = kTargetRescanFrames;
        }
        --rescan_in_;
        POINT origin{};
        if (!target_window_ || !GetClientRect(target_window_, &area) ||
            !ClientToScreen(target_window_, &origin)) {
            return false;
        }
        OffsetRect(&area, origin.x, origin.y);
        return !IsRectEmpty(&area);
    }

    // A borderless game that is topmost itself goes above the overlay when it is activated.
    bool target_is_above() const {
        if (!target_window_) return false;
        for (HWND above = GetWindow(window_, GW_HWNDPREV); above;
             above = GetWindow(above, GW_HWNDPREV)) {
            if (above == target_window_) return true;
        }
        return false;
    }

    void set_click_through(bool enabled) {
        if (borrowed_window_ || enabled == click_through_) return;
        const DWORD style = makingrest_overlay_ex_style();
        SetWindowLongPtrW(window_, GWL_EXSTYLE,
                          static_cast<LONG_PTR>(enabled ? style : style & ~WS_EX_TRANSPARENT));
        click_through_ = enabled;
    }

    // A menu that grew, or a game window that shrank, can leave part of the menu outside
    // the overlay. Only then are windows moved, so dragging one partly off screen sticks.
    void keep_windows_on_screen() {
        const ImVec2 display = ImGui::GetIO().DisplaySize;
        if (!shown_ || (drawn_scale_ == fitted_scale_ && display.x == fitted_display_.x &&
                        display.y == fitted_display_.y)) {
            return;
        }
        bool fitted = false;
        for (ImGuiWindow* window : ImGui::GetCurrentContext()->Windows) {
            if (!window->Active || window->RootWindow != window || window->Hidden ||
                window->IsFallbackWindow) {
                continue;
            }
            const ImVec2 last(ImMax(0.0f, display.x - window->Size.x),
                              ImMax(0.0f, display.y - window->Size.y));
            ImGui::SetWindowPos(window, ImClamp(window->Pos, ImVec2(0.0f, 0.0f), last));
            fitted = true;
        }
        // With the menu hidden there was nothing to move yet, so look again when it opens.
        if (fitted) {
            fitted_scale_ = drawn_scale_;
            fitted_display_ = display;
        }
    }

    DWORD target_pid_;
    HANDLE target_process_ = nullptr;
    HWND target_window_ = nullptr;
    unsigned rescan_in_ = 0;

    HWND window_ = nullptr;
    bool borrowed_window_ = false;
    bool borrowed_visible_ = false;
    LONG_PTR borrowed_style_ = 0;
    bool class_registered_ = false;
    bool shown_ = false;
    bool click_through_ = true;
    RECT area_{};

    ID3D11Device* device_ = nullptr;
    ID3D11DeviceContext* context_ = nullptr;
    IDXGISwapChain* swap_chain_ = nullptr;
    ID3D11RenderTargetView* target_view_ = nullptr;
    ID3D11Texture2D* staging_ = nullptr;
    HANDLE discord_mapping_ = nullptr;
    void* discord_view_ = nullptr;
    std::vector<std::uint8_t> pixels_;
    UINT width_ = 0;
    UINT height_ = 0;

    ImGuiContext* imgui_ = nullptr;
    bool win32_ready_ = false;
    bool dx11_ready_ = false;
    float drawn_scale_ = 1.0f;
    float fitted_scale_ = 0.0f;
    ImVec2 fitted_display_{};
};

unsigned frame_limit(const Options& options) {
    if (options.max_frames) return options.max_frames;
    char text[16] = {};
    const DWORD length =
        GetEnvironmentVariableA("MAKINGREST_OVERLAY_MAX_FRAMES", text, sizeof(text));
    return length > 0 && length < sizeof(text) ? strtoul(text, nullptr, 10) : 0;
}

int run_loop(const Options& options, FrameFn frame, void* context) {
    const ThreadDpi dpi;
    Host host(options.target_pid);
    if (const int failed = host.start()) return failed;
    const unsigned limit = frame_limit(options);
    KeyEdge menu_key(options.menu_key);
    KeyEdge exit_key(options.exit_key);
    for (unsigned frames = 0; !g_stop && (limit == 0 || frames < limit); ++frames) {
        if (!host.pump()) break;
        // Poll both every frame so a press made elsewhere is not left pending.
        const bool toggle = menu_key.poll();
        const bool exit = exit_key.poll();
        if ((toggle || exit) && host.owns_foreground()) {
            if (exit) break;
            makingrest_overlay_menu_visible() = !makingrest_overlay_menu_visible();
        }
        update_key_scope(host.takes_game_keys());
        host.follow_target();
        host.begin_frame();
        frame(context);
        if (!host.end_frame()) return kDeviceLost;
    }
    return kStopped;
}

} // namespace

void request_stop() { g_stop = true; }

SHORT key_state(int key) {
    if (key <= 0 || key >= 256 || !g_keys.open || g_keys.held[key]) return 0;
    return GetAsyncKeyState(key);
}

int run_host(const Options& options, FrameFn frame, void* context) {
    const int result = run_loop(options, frame, context);
    g_stop = false;
    g_keys = {};
    g_menu_clicked_over = nullptr;
    return result;
}

} // namespace makingrest_overlay
