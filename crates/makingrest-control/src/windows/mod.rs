//! The Windows backend.
//!
//! * Capture: DXGI desktop duplication for monitors and regions, `PrintWindow` for single
//!   windows (so a covered window still draws itself), and GDI `BitBlt` as the fallback
//!   for both.
//! * Input: `SendInput` for the mouse, the keyboard, and the wheel. Text is sent as
//!   Unicode characters, so it does not depend on the keyboard layout.
//! * UI trees: UI Automation, walking the control view of a window.
//!
//! The process is made per monitor DPI aware (version 2) when the backend starts, so
//! window rectangles, capture sizes, and mouse positions all use the same physical pixels
//! on every monitor, whatever its scaling. A host program may have fixed another awareness
//! for the process before that, so every call that reads or uses a position also switches
//! its own thread for as long as it runs.

mod capture;
mod identify;
mod input;
mod names;
mod ocr;
mod uia;

use crate::stop::HotkeyWatch;
use crate::{
    Action, Capture, CaptureTarget, ControlError, Desktop, Monitor, Rect, TreeLimits, UiNode,
    WindowInfo,
};
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW,
    OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
    MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_BACK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor,
    GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsIconic, IsWindow, IsWindowVisible, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW,
    PostThreadMessageW, SW_RESTORE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow,
    SetWindowPos, ShowWindow, WM_CLOSE, WM_HOTKEY, WM_QUIT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WindowFromPoint,
};
use windows::core::{BOOL, PWSTR};

pub(crate) fn hwnd(id: u64) -> HWND {
    HWND(id as usize as *mut c_void)
}

pub(crate) fn id_of(h: HWND) -> u64 {
    h.0 as usize as u64
}

pub(crate) fn rect_of(r: RECT) -> Rect {
    Rect::new(
        r.left,
        r.top,
        (r.right - r.left).max(0) as u32,
        (r.bottom - r.top).max(0) as u32,
    )
}

fn failed(what: &str, e: windows::core::Error) -> ControlError {
    ControlError::Failed(format!("{what}: {e}"))
}

/// Makes this process per monitor DPI aware. Safe to call more than once: later calls
/// fail harmlessly because the awareness is already set.
pub(crate) fn make_dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Physical pixels on this thread until it is dropped, even in a process whose own DPI
/// awareness was fixed to something else before the backend started. Without it Windows
/// hands such a process scaled rectangles, which are wrong by a different factor on each
/// monitor.
pub(crate) struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    pub(crate) fn enter() -> Self {
        make_dpi_aware();
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        // Null means the switch failed, so there is nothing to put back.
        if !self.0.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

pub struct WindowsDesktop {
    uia: Option<uia::Uia>,
    ocr: ocr::Reader<ocr::WindowsOcr>,
    capturer: capture::Capturer,
}

impl WindowsDesktop {
    pub fn new() -> Result<Self, ControlError> {
        make_dpi_aware();
        Ok(Self {
            uia: None,
            ocr: ocr::Reader::new(),
            capturer: capture::Capturer::new(),
        })
    }

    fn uia(&mut self) -> Result<&uia::Uia, ControlError> {
        if self.uia.is_none() {
            self.uia = Some(uia::Uia::new()?);
        }
        Ok(self.uia.as_ref().expect("just set"))
    }
}

/// The visible frame of a window, without the invisible resize border.
pub(crate) fn window_bounds(h: HWND) -> Option<Rect> {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
            && r.right > r.left
        {
            return Some(rect_of(r));
        }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        Some(rect_of(r))
    }
}

fn window_title(h: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(h);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or("").to_string()
    }
}

fn is_cloaked(h: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

/// Whether this thread's input desktop is the one a person is working on.
///
/// While the screen is locked the input desktop is `Winlogon`, and while a session is
/// being closed or switched it is not `Default` either. Asking Windows is more reliable
/// than looking for a lock screen window, which may not be in front. A process that
/// cannot open the input desktop at all (a service, a session with no desktop) has
/// nowhere safe to send input, so that counts as locked too.
fn input_desktop_is_interactive() -> bool {
    unsafe {
        let Ok(desktop) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return false;
        };
        let mut needed = 0u32;
        let mut name = [0u16; 64];
        let read = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr() as *mut c_void),
            (name.len() * std::mem::size_of::<u16>()) as u32,
            Some(&mut needed),
        )
        .is_ok();
        let _ = CloseDesktop(desktop);
        if !read {
            return false;
        }
        let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..len]);
        name.eq_ignore_ascii_case("Default")
    }
}

unsafe extern "system" fn collect_window(h: HWND, data: LPARAM) -> BOOL {
    let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    list.push(h);
    BOOL(1)
}

fn info_of(h: HWND, foreground: HWND) -> Option<WindowInfo> {
    unsafe {
        if !IsWindowVisible(h).as_bool() || is_cloaked(h) {
            return None;
        }
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        let title = window_title(h);
        if title.trim().is_empty() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let owner = GetWindow(h, GW_OWNER)
            .ok()
            .filter(|o| !o.is_invalid())
            .map(id_of);
        Some(WindowInfo {
            id: id_of(h),
            title,
            process_id: pid,
            process_name: process_name(pid),
            bounds: window_bounds(h).unwrap_or_default(),
            minimized: IsIconic(h).as_bool(),
            foreground: h == foreground,
            owner,
        })
    }
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    list.push(m);
    BOOL(1)
}

pub(crate) fn list_monitors() -> Result<Vec<Monitor>, ControlError> {
    let _pixels = PhysicalPixels::enter();
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(&mut handles as *mut Vec<HMONITOR> as isize),
        );
    }
    let names = names::monitor_names();
    let mut out = Vec::new();
    for (index, m) in handles.into_iter().enumerate() {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let ok =
            unsafe { GetMonitorInfoW(m, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) };
        if !ok.as_bool() {
            continue;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        let name_len = info
            .szDevice
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..name_len]);
        let (friendly_name, id) = names.get(&name).cloned().unwrap_or_default();
        out.push(Monitor {
            index,
            // Without a device path, the device name is the best id there is.
            id: if id.is_empty() { name.clone() } else { id },
            friendly_name,
            name,
            bounds: rect_of(info.monitorInfo.rcMonitor),
            work_area: rect_of(info.monitorInfo.rcWork),
            scale: dx as f64 / 96.0,
            primary: info.monitorInfo.dwFlags & 1 != 0,
        });
    }
    if out.is_empty() {
        return Err(ControlError::Failed(
            "Windows reported no monitors. Is this a desktop session?".into(),
        ));
    }
    Ok(out)
}

impl Desktop for WindowsDesktop {
    fn backend(&self) -> &str {
        "windows"
    }

    fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError> {
        list_monitors()
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        let _pixels = PhysicalPixels::enter();
        let mut handles: Vec<HWND> = Vec::new();
        unsafe {
            EnumWindows(
                Some(collect_window),
                LPARAM(&mut handles as *mut Vec<HWND> as isize),
            )
            .map_err(|e| failed("could not list windows", e))?;
        }
        let foreground = unsafe { GetForegroundWindow() };
        Ok(handles
            .into_iter()
            .filter_map(|h| info_of(h, foreground))
            .collect())
    }

    fn window_bounds(&mut self, window: u64) -> Result<Option<Rect>, ControlError> {
        let _pixels = PhysicalPixels::enter();
        Ok(window_bounds(hwnd(window)))
    }

    fn window_at(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        let _pixels = PhysicalPixels::enter();
        let h = unsafe { WindowFromPoint(POINT { x, y }) };
        if h.is_invalid() {
            return Ok(None);
        }
        let root = unsafe { GetAncestor(h, GA_ROOT) };
        Ok(Some(id_of(if root.is_invalid() { h } else { root })))
    }

    /// The top-level window that would receive a click: visible windows front to back,
    /// skipping click-through (`WS_EX_TRANSPARENT`) overlays.
    fn window_at_input(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
        for w in self.windows()? {
            if w.minimized || !w.bounds.contains(x, y) {
                continue;
            }
            let ex = unsafe { GetWindowLongW(hwnd(w.id), GWL_EXSTYLE) } as u32;
            if ex & WS_EX_TRANSPARENT.0 != 0 {
                continue;
            }
            return Ok(Some(w.id));
        }
        Ok(None)
    }

    /// Whether an overlay neither takes clicks nor focus: `WS_EX_TRANSPARENT` and
    /// `WS_EX_NOACTIVATE`. Such a window can sit above the game without stealing input.
    fn window_passes_input(&mut self, window: u64) -> Result<bool, ControlError> {
        let ex = unsafe { GetWindowLongW(hwnd(window), GWL_EXSTYLE) } as u32;
        Ok(ex & WS_EX_TRANSPARENT.0 != 0 && ex & WS_EX_NOACTIVATE.0 != 0)
    }

    fn foreground(&mut self) -> Result<Option<u64>, ControlError> {
        let h = unsafe { GetForegroundWindow() };
        Ok((!h.is_invalid()).then(|| id_of(h)))
    }
    fn focus(&mut self, window: u64) -> Result<(), ControlError> {
        self.capturer.forget_frame();
        let h = hwnd(window);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return Err(ControlError::NotFound(format!("window {window} is gone")));
            }
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
                return Ok(());
            }
            // Windows only lets the process that has the input move the foreground. Joining
            // the input queue of the current foreground thread for a moment counts.
            let front = GetForegroundWindow();
            let front_thread = GetWindowThreadProcessId(front, None);
            let me = GetCurrentThreadId();
            let attached = front_thread != 0
                && front_thread != me
                && AttachThreadInput(me, front_thread, true).as_bool();
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
            if attached {
                let _ = AttachThreadInput(me, front_thread, false);
            }
            // The change can take a moment to show; it is looked for until it does, for
            // up to 50 ms.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
            while GetForegroundWindow() != h && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if GetForegroundWindow() != h {
                // Still refused. Lifting the window to the top of the z order is always
                // allowed, so at least it is no longer covered; a click on it then gives
                // it the focus the normal way.
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        Ok(())
    }

    fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        let _pixels = PhysicalPixels::enter();
        self.capturer.capture(target)
    }

    fn capture_fresh(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        self.capturer.forget_frame();
        self.capture(target)
    }

    fn perform(&mut self, action: &Action) -> Result<(), ControlError> {
        // Whatever was captured before this is not what the screen shows after it, even
        // when only part of the input gets through.
        self.capturer.forget_frame();
        let _pixels = PhysicalPixels::enter();
        // Keys are interpreted with the keyboard layout of the window that has focus.
        let focus = unsafe { GetForegroundWindow() };
        input::perform(action, (!focus.is_invalid()).then_some(focus))
    }

    fn ui_tree(&mut self, window: u64, limits: TreeLimits) -> Result<UiNode, ControlError> {
        let _pixels = PhysicalPixels::enter();
        self.uia()?.tree(hwnd(window), limits, None)
    }

    fn ui_tree_within(
        &mut self,
        window: u64,
        limits: TreeLimits,
        time: std::time::Duration,
    ) -> Result<UiNode, ControlError> {
        let _pixels = PhysicalPixels::enter();
        self.uia()?.tree(hwnd(window), limits, Some(time))
    }

    fn read_text(&mut self, frame: &crate::Frame) -> Result<Vec<crate::TextLine>, ControlError> {
        self.ocr.read(frame)
    }

    fn identify(&mut self, duration: std::time::Duration) -> Result<(), ControlError> {
        let _pixels = PhysicalPixels::enter();
        let monitors = list_monitors()?;
        identify::identify(&monitors, duration)
    }

    fn locked(&mut self) -> bool {
        // The reliable signal is the input desktop: while the screen is locked, or the
        // session is being closed, the thread's input desktop is not the one the person
        // uses. Everything else is a guess from window names.
        if !input_desktop_is_interactive() {
            return true;
        }
        // The lock screen is a LockApp.exe window over everything. It may or may not hold
        // the foreground, so look at what is in front at a point on the primary monitor too.
        let candidates = unsafe { [GetForegroundWindow(), WindowFromPoint(POINT { x: 8, y: 8 })] };
        candidates.into_iter().any(|h| {
            if h.is_invalid() {
                return false;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            pid != 0 && process_name(pid).eq_ignore_ascii_case("LockApp.exe")
        })
    }

    fn close_window(&mut self, window: u64) -> Result<(), ControlError> {
        self.capturer.forget_frame();
        unsafe {
            PostMessageW(Some(hwnd(window)), WM_CLOSE, WPARAM(0), LPARAM(0))
                .map_err(|e| failed("could not ask the window to close", e))
        }
    }
}

pub(crate) fn watch_hotkey(flag: Arc<AtomicBool>) -> Result<HotkeyWatch, String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<u32, String>>();
    let handle = std::thread::spawn(move || unsafe {
        let thread_id = GetCurrentThreadId();
        if let Err(e) = RegisterHotKey(
            None,
            1,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_BACK.0 as u32,
        ) {
            let _ = tx.send(Err(format!(
                "could not register the stop hotkey Ctrl+Alt+Backspace (another program may own it): {e}"
            )));
            return;
        }
        let mut msg = MSG::default();
        // Makes sure the thread has a message queue before anyone posts to it.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let _ = tx.send(Ok(thread_id));
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                flag.store(true, Ordering::SeqCst);
            }
        }
        let _ = UnregisterHotKey(None, 1);
    });
    match rx.recv() {
        Ok(Ok(thread_id)) => Ok(HotkeyWatch {
            thread_id,
            handle: Some(handle),
        }),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(e)
        }
        Err(_) => Err("the stop hotkey thread ended early".into()),
    }
}

pub(crate) fn stop_hotkey(watch: &mut HotkeyWatch) {
    unsafe {
        let _ = PostThreadMessageW(watch.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
    }
    if let Some(handle) = watch.handle.take() {
        let _ = handle.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Frame;
    use windows::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_UNAWARE, GetThreadDpiAwarenessContext,
    };

    #[test]
    fn positions_are_physical_whatever_awareness_the_thread_has() {
        // A session with no display has nothing to compare.
        let Ok(aware) = list_monitors() else { return };
        unsafe {
            let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
            let inside = {
                let _pixels = PhysicalPixels::enter();
                GetThreadDpiAwarenessContext()
            };
            let monitors = list_monitors().unwrap();
            let after = GetThreadDpiAwarenessContext();
            SetThreadDpiAwarenessContext(before);
            assert!(
                AreDpiAwarenessContextsEqual(inside, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                    .as_bool()
            );
            assert_eq!(monitors, aware);
            assert!(
                AreDpiAwarenessContextsEqual(after, DPI_AWARENESS_CONTEXT_UNAWARE).as_bool(),
                "the thread gets its own awareness back"
            );
        }
    }

    #[test]
    fn a_frame_from_before_an_input_is_never_handed_out_after_it() {
        let area = Rect::new(0, 0, 8, 8);
        let old = Frame::solid(8, 8, [1, 2, 3, 255]);
        let mut desktop = WindowsDesktop::new().unwrap();
        // None of these reach the real desktop: there is no text, and no such window.
        let inputs: [fn(&mut WindowsDesktop); 3] = [
            |d| {
                let _ = d.perform(&Action::TypeText {
                    text: String::new(),
                });
            },
            |d| assert!(d.focus(0).is_err()),
            |d| assert!(d.close_window(u64::from(u32::MAX) - 1).is_err()),
        ];
        for (i, input) in inputs.into_iter().enumerate() {
            desktop.capturer.keep_frame(area, old.clone());
            assert!(desktop.capturer.kept_frame(area).is_some());
            input(&mut desktop);
            assert!(desktop.capturer.kept_frame(area).is_none(), "input {i}");
        }
        // A fresh capture does not answer from the kept frame either, and one that is
        // refused before it reaches the screen still lets go of it.
        desktop.capturer.keep_frame(area, old);
        let _ = desktop.capture_fresh(&CaptureTarget::Region(Rect::default()));
        assert!(desktop.capturer.kept_frame(area).is_none());
    }

    /// The colors of the live test's window: one for each quarter.
    const QUARTERS: [[u8; 4]; 4] = [
        [220, 30, 30, 255],
        [30, 220, 30, 255],
        [30, 30, 220, 255],
        [220, 220, 30, 255],
    ];

    unsafe extern "system" fn paint_quarters(
        h: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Graphics::Gdi::{
            BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
        };
        use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetClientRect, WM_PAINT};
        unsafe {
            if msg != WM_PAINT {
                return DefWindowProcW(h, msg, w, l);
            }
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let (mx, my) = (r.right / 2, r.bottom / 2);
            for (i, c) in QUARTERS.iter().enumerate() {
                let (x, y) = ((i as i32 % 2) * mx, (i as i32 / 2) * my);
                let quarter = RECT {
                    left: x,
                    top: y,
                    right: x + mx,
                    bottom: y + my,
                };
                let color = u32::from_le_bytes([c[0], c[1], c[2], 0]);
                let brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(color));
                FillRect(dc, &quarter, brush);
                let _ = DeleteObject(brush.into());
            }
            let _ = EndPaint(h, &ps);
            windows::Win32::Foundation::LRESULT(0)
        }
    }

    /// Shows a small window over the edge between two real monitors for a moment and
    /// checks that every kind of capture puts it where it is. It looks only at its own
    /// window's pixels and saves nothing. Run it on a desktop with two or more monitors:
    /// `cargo test -p makingrest-control -- --ignored live_`
    #[test]
    #[ignore = "shows a window on the real desktop and needs two monitors that touch"]
    fn live_a_window_across_two_monitors_is_captured_in_place() {
        use windows::Win32::Graphics::Gdi::UpdateWindow;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PM_REMOVE, RegisterClassW,
            SW_SHOWNOACTIVATE, WNDCLASSW, WS_EX_TOPMOST, WS_POPUP,
        };
        use windows::core::w;

        let _pixels = PhysicalPixels::enter();
        let mut desktop = WindowsDesktop::new().unwrap();
        let monitors = desktop.monitors().unwrap();
        let primary = monitors.iter().find(|m| m.primary).unwrap().bounds;
        // The middle of the edge the primary shares with another monitor.
        let (other, cx, cy) = monitors
            .iter()
            .filter(|m| !m.primary)
            .find_map(|m| {
                let b = m.bounds;
                let mid = |a0: i32, a1: i32, b0: i32, b1: i32| {
                    let (from, to) = (a0.max(b0), a1.min(b1));
                    (to - from >= 200).then_some((from + to) / 2)
                };
                if b.bottom() == primary.y || b.y == primary.bottom() {
                    let x = mid(b.x, b.right(), primary.x, primary.right())?;
                    let y = if b.y < primary.y { primary.y } else { b.y };
                    Some((b, x, y))
                } else if b.right() == primary.x || b.x == primary.right() {
                    let y = mid(b.y, b.bottom(), primary.y, primary.bottom())?;
                    let x = if b.x < primary.x { primary.x } else { b.x };
                    Some((b, x, y))
                } else {
                    None
                }
            })
            .expect("two monitors that touch along an edge");
        let at = Rect::new(cx - 80, cy - 60, 160, 120);

        let h = unsafe {
            let class = w!("MakingRestCaptureTest");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(paint_quarters),
                lpszClassName: class,
                ..Default::default()
            });
            let h = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                class,
                w!("MakingRest capture test"),
                WS_POPUP,
                at.x,
                at.y,
                at.width as i32,
                at.height as i32,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(h);
            h
        };
        let until = std::time::Instant::now() + std::time::Duration::from_millis(400);
        while std::time::Instant::now() < until {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let index = |b: Rect| monitors.iter().find(|m| m.bounds == b).unwrap().index;
        let shots: Vec<_> = [
            CaptureTarget::Window(id_of(h)),
            CaptureTarget::Region(at),
            CaptureTarget::Monitor(index(primary)),
            CaptureTarget::Monitor(index(other)),
            CaptureTarget::Desktop,
        ]
        .into_iter()
        .map(|t| (desktop.capture(&t), t))
        .collect();
        unsafe {
            let _ = DestroyWindow(h);
        }

        for (shot, target) in shots {
            let shot = shot.unwrap_or_else(|e| panic!("{target:?}: {e}"));
            eprintln!("{target:?}: {} by {}", shot.area, shot.method);
            let color = |frame: &Frame, x: i32, y: i32| {
                frame.pixel((x - shot.area.x) as u32, (y - shot.area.y) as u32)
            };
            let mut seen = 0;
            for (i, want) in QUARTERS.iter().enumerate() {
                let x = at.x + 40 + (i as i32 % 2) * 80;
                let y = at.y + 30 + (i as i32 / 2) * 60;
                // Points near the outside corner and near the middle of the quarter's edge.
                for (px, py) in [(x, y), (x - 35, y - 25), (x + 35, y + 25)] {
                    if !shot.area.contains(px, py) {
                        continue;
                    }
                    seen += 1;
                    let got = color(&shot.frame, px, py).unwrap();
                    let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(*b) <= 12);
                    assert!(close, "{target:?} at ({px}, {py}): {got:?}, not {want:?}");
                }
            }
            assert!(
                seen >= 6,
                "{target:?} shows only {seen} of the window's points"
            );
        }
    }
}
