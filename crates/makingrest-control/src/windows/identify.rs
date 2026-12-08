//! Flashes each monitor's number on that monitor for a moment, so a person can tell
//! which monitor is which before choosing one.

use crate::{ControlError, Monitor};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    EndPaint, FW_NORMAL, FillRect, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetWindowLongPtrW, IDC_ARROW, LWA_ALPHA, LoadCursorW, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

const SIZE: i32 = 260;

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        let number = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        let brush = unsafe { CreateSolidBrush(COLORREF(0x000C_0B0B)) };
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: SIZE,
            bottom: SIZE,
        };
        unsafe { FillRect(hdc, &rect, brush) };
        let font = unsafe {
            CreateFontW(
                170,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                w!("Georgia"),
            )
        };
        let old = unsafe { SelectObject(hdc, HGDIOBJ(font.0)) };
        unsafe {
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(0x00F0_F2F2));
        }
        let mut text: Vec<u16> = number.to_string().encode_utf16().collect();
        rect.top = 0;
        unsafe {
            DrawTextW(
                hdc,
                &mut text,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            )
        };
        unsafe {
            SelectObject(hdc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Shows each monitor's index in a box in its middle for `duration`. The boxes do not
/// take focus and clicks pass through them.
pub fn identify(monitors: &[Monitor], duration: Duration) -> Result<(), ControlError> {
    let class = w!("MakingRestIdentify");
    let mut windows = Vec::new();
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        for m in monitors {
            let x = m.bounds.x + (m.bounds.width as i32 - SIZE) / 2;
            let y = m.bounds.y + (m.bounds.height as i32 - SIZE) / 2;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                class,
                w!(""),
                WS_POPUP,
                x,
                y,
                SIZE,
                SIZE,
                None,
                None,
                Some(instance),
                None,
            )
            .map_err(|e| {
                ControlError::Failed(format!("could not show the monitor numbers: {e}"))
            })?;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, m.index as isize);
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, true);
            windows.push(hwnd);
        }
        let end = Instant::now() + duration;
        while Instant::now() < end {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        for hwnd in windows {
            let _ = DestroyWindow(hwnd);
        }
    }
    Ok(())
}
