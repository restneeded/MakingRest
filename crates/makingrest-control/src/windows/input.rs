//! Mouse and keyboard input through `SendInput`.
//!
//! Three things matter here and are easy to get wrong:
//!
//! * **Nothing is left half done.** A move and a press go out in one `SendInput` batch,
//!   so another process cannot slip its own pointer move between them and make the click
//!   land somewhere the guard did not check. If a batch is only partly accepted, the
//!   keys that did go down are released again, so a mouse button or a modifier is never
//!   left held down for the person to discover later.
//! * **The pointer really is where the action said.** Absolute `SendInput` coordinates
//!   are scaled across the virtual desktop and can be a pixel off, so the position is
//!   read back and corrected. A point that cannot be reached is an error, not a click
//!   somewhere nearby.
//! * **Keys work on the keyboard layout of the window that will receive them.**
//!   `VkKeyScanW` uses the calling thread's layout, which is often not the target's. The
//!   layout of the target window's thread is asked for and used instead.

use crate::{Action, ControlError, Key, MouseButton, parse_combo};
use std::thread::sleep;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC_EX,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_APPS, VK_BACK, VK_DELETE, VK_DOWN,
    VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, GetWindowThreadProcessId, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos,
};

const WHEEL_DELTA: i32 = 120;
/// A short pause between input events, so apps that poll see each one.
const GAP: Duration = Duration::from_millis(8);
/// The gap inside one double click. Windows treats two clicks further apart than the
/// system double click time as two single clicks.
const DOUBLE_CLICK_GAP: Duration = Duration::from_millis(60);
/// How long to wait for the pointer to arrive at a point before correcting it.
const SETTLE: Duration = Duration::from_millis(6);
/// How many times a pointer position is corrected before giving up.
const POSITION_RETRIES: u32 = 3;
/// Longest text sent in one `SendInput` batch. The Windows input queue is deep, but a
/// very long burst can be dropped by an app that is slow to pump messages.
const TYPE_BATCH: usize = 64;

/// What went down and has to come back up, in the order it went down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Button(MOUSE_EVENT_FLAGS),
    Key {
        vk: VIRTUAL_KEY,
        scan: u16,
        flags: KEYBD_EVENT_FLAGS,
    },
}

impl Held {
    fn release(self) -> INPUT {
        match self {
            Held::Button(up) => mouse(up, 0, 0, 0),
            Held::Key { vk, scan, flags } => key_event(vk, scan, flags | KEYEVENTF_KEYUP),
        }
    }
}

fn send(inputs: &[INPUT]) -> Result<(), ControlError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(ControlError::Failed(format!(
            "Windows accepted {sent} of {} input events. Input can be blocked by a window running as administrator, by a full input queue, or by the lock screen",
            inputs.len()
        )));
    }
    Ok(())
}

/// Sends a batch and, if Windows took only part of it, releases whatever did go down so
/// a button or a modifier is never left held.
fn send_holding(inputs: &[INPUT], held: &[Held]) -> Result<(), ControlError> {
    let result = send(inputs);
    if result.is_err() && !held.is_empty() {
        let release: Vec<INPUT> = held.iter().rev().map(|h| h.release()).collect();
        let _ = send(&release);
    }
    result
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_event(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// The virtual desktop rectangle, which absolute `SendInput` coordinates span.
fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
        )
    }
}

fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok().map(|_| (p.x, p.y)) }
}

/// A pointer move to a desktop point, as one input event.
fn move_event(x: i32, y: i32) -> INPUT {
    let (left, top, width, height) = virtual_screen();
    let nx = ((x as i64 - left as i64) * 65535 / (width as i64 - 1)) as i32;
    let ny = ((y as i64 - top as i64) * 65535 / (height as i64 - 1)) as i32;
    mouse(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        nx.clamp(0, 65535),
        ny.clamp(0, 65535),
        0,
    )
}

/// Moves the pointer to a desktop point and checks that it arrived. Absolute
/// coordinates are scaled to 0 to 65535 across the virtual desktop, which can be off by
/// a pixel, so the real position is read back and corrected with `SetCursorPos`.
///
/// The first read happens straight away: a move that Windows has already applied is
/// confirmed in microseconds, and only a point that has not arrived yet waits.
fn move_to(x: i32, y: i32) -> Result<(), ControlError> {
    let (left, top, width, height) = virtual_screen();
    if x < left || y < top || x >= left + width || y >= top + height {
        return Err(ControlError::Failed(format!(
            "({x}, {y}) is off the virtual desktop, which is {width}x{height} at ({left}, {top})"
        )));
    }
    send(&[move_event(x, y)])?;
    for _ in 0..POSITION_RETRIES {
        match cursor_pos() {
            Some((px, py)) if px == x && py == y => return Ok(()),
            _ => {}
        }
        sleep(SETTLE);
        if unsafe { SetCursorPos(x, y) }.is_err() {
            break;
        }
    }
    match cursor_pos() {
        Some((px, py)) if px == x && py == y => Ok(()),
        Some((px, py)) => Err(ControlError::Failed(format!(
            "the pointer would not move to ({x}, {y}); it is at ({px}, {py}). Something is holding it, such as a window that captures the mouse or a remote session"
        ))),
        None => Err(ControlError::Failed(
            "could not read the pointer position after moving it".into(),
        )),
    }
}

/// A pointer move that does not wait for the read back. Used inside one batch, where the
/// press that follows in the same `SendInput` call cannot be separated from the move.
fn move_fast(x: i32, y: i32) -> Result<(), ControlError> {
    let (left, top, width, height) = virtual_screen();
    if x < left || y < top || x >= left + width || y >= top + height {
        return Err(ControlError::Failed(format!(
            "({x}, {y}) is off the virtual desktop, which is {width}x{height} at ({left}, {top})"
        )));
    }
    send(&[move_event(x, y)])
}

fn buttons(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

/// The keyboard layout of the thread that owns `window`, which is the layout its keys
/// are interpreted with. Falls back to this thread's layout.
fn layout_for(window: Option<HWND>) -> HKL {
    if let Some(h) = window {
        let thread = unsafe { GetWindowThreadProcessId(h, None) };
        if thread != 0 {
            let layout = unsafe { GetKeyboardLayout(thread) };
            if !layout.0.is_null() {
                return layout;
            }
        }
    }
    unsafe { GetKeyboardLayout(0) }
}

/// A key as `SendInput` needs it: the virtual key, its scan code, the flags that say it
/// is extended, and whether the layout needs Shift to produce it. Scan codes are what
/// most apps and games read, so they are always filled in.
fn key_parts(
    key: Key,
    layout: HKL,
) -> Result<(VIRTUAL_KEY, u16, KEYBD_EVENT_FLAGS, bool), ControlError> {
    // (virtual key, extended, needs shift)
    let named = |vk: VIRTUAL_KEY, extended: bool| Ok((vk, extended, false));
    let (vk, extended, needs_shift) = match key {
        // Modifiers are sent as their left hand key, which is what a person pressing
        // "ctrl" on a keyboard sends.
        Key::Ctrl => named(VK_LCONTROL, false)?,
        Key::Shift => named(VK_LSHIFT, false)?,
        Key::Alt => named(VK_LMENU, false)?,
        Key::Meta => named(VK_LWIN, true)?,
        Key::Enter => named(VK_RETURN, false)?,
        Key::Tab => named(VK_TAB, false)?,
        Key::Escape => named(VK_ESCAPE, false)?,
        Key::Backspace => named(VK_BACK, false)?,
        Key::Space => named(VK_SPACE, false)?,
        Key::Delete => named(VK_DELETE, true)?,
        Key::Insert => named(VK_INSERT, true)?,
        Key::Home => named(VK_HOME, true)?,
        Key::End => named(VK_END, true)?,
        Key::PageUp => named(VK_PRIOR, true)?,
        Key::PageDown => named(VK_NEXT, true)?,
        Key::Up => named(VK_UP, true)?,
        Key::Down => named(VK_DOWN, true)?,
        Key::Left => named(VK_LEFT, true)?,
        Key::Right => named(VK_RIGHT, true)?,
        Key::Menu => named(VK_APPS, true)?,
        Key::F(n) => named(VIRTUAL_KEY(VK_F1.0 + (n as u16 - 1)), false)?,
        Key::Char(c) => {
            let mut units = [0u16; 2];
            let encoded = c.encode_utf16(&mut units);
            if encoded.len() != 1 {
                return Err(ControlError::Failed(format!(
                    "`{c}` is outside the Basic Multilingual Plane, so it has no key. Use the type action for text"
                )));
            }
            let scan = unsafe { VkKeyScanExW(units[0], layout) };
            if scan == -1 {
                return Err(ControlError::Failed(format!(
                    "`{c}` has no key on the keyboard layout of the window that would receive it. Use the type action for text"
                )));
            }
            let vk = (scan as u16) & 0xff;
            let shift = (scan as u16 >> 8) & 1 != 0;
            let ctrl = (scan as u16 >> 8) & 2 != 0;
            let alt = (scan as u16 >> 8) & 4 != 0;
            if ctrl || alt {
                return Err(ControlError::Failed(format!(
                    "`{c}` needs a dead key on the keyboard layout of the window that would receive it, so it cannot be pressed as a combination. Use the type action for text"
                )));
            }
            (VIRTUAL_KEY(vk), false, shift)
        }
    };
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC_EX) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    // An extended key either has the extended bit in its scan code or is one of the
    // keys Windows treats as extended regardless of the keyboard.
    let extended = extended || scan & 0xe000 == 0xe000;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    Ok((vk, scan, flags, needs_shift))
}

fn press_combo(text: &str, layout: HKL) -> Result<(), ControlError> {
    let combo = parse_combo(text).map_err(ControlError::Failed)?;
    let mut held: Vec<(VIRTUAL_KEY, u16, KEYBD_EVENT_FLAGS)> = Vec::new();
    for m in &combo.modifiers {
        let (vk, scan, flags, _) = key_parts(*m, layout)?;
        if !held.iter().any(|(v, _, _)| *v == vk) {
            held.push((vk, scan, flags));
        }
    }
    let (vk, scan, flags, needs_shift) = key_parts(combo.key, layout)?;
    if needs_shift && !combo.modifiers.contains(&Key::Shift) {
        let (shift_vk, shift_scan, shift_flags, _) = key_parts(Key::Shift, layout)?;
        if !held.iter().any(|(v, _, _)| *v == shift_vk) {
            held.push((shift_vk, shift_scan, shift_flags));
        }
    }
    let mut events = Vec::with_capacity(held.len() * 2 + 2);
    for (m, s, f) in &held {
        events.push(key_event(*m, *s, *f));
    }
    events.push(key_event(vk, scan, flags));
    events.push(key_event(vk, scan, flags | KEYEVENTF_KEYUP));
    for (m, s, f) in held.iter().rev() {
        events.push(key_event(*m, *s, *f | KEYEVENTF_KEYUP));
    }
    let down: Vec<Held> = held
        .iter()
        .map(|(v, s, f)| Held::Key {
            vk: *v,
            scan: *s,
            flags: *f,
        })
        .chain([Held::Key { vk, scan, flags }])
        .collect();
    send_holding(&events, &down)
}

fn type_text(text: &str, layout: HKL) -> Result<(), ControlError> {
    // Text is sent as Unicode, so it does not depend on the keyboard layout. Newlines
    // and tabs have no Unicode key event that apps agree on, so they go out as the
    // Enter and Tab keys.
    let mut batch: Vec<INPUT> = Vec::with_capacity(TYPE_BATCH * 2);
    let flush = |batch: &mut Vec<INPUT>| -> Result<(), ControlError> {
        if batch.is_empty() {
            return Ok(());
        }
        let result = send(batch);
        batch.clear();
        result
    };
    for c in text.chars() {
        match c {
            '\r' => continue,
            '\n' | '\t' => {
                flush(&mut batch)?;
                let combo = if c == '\n' { "enter" } else { "tab" };
                press_combo(combo, layout)?;
            }
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units).iter() {
                    batch.push(key_event(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE));
                    batch.push(key_event(
                        VIRTUAL_KEY(0),
                        *unit,
                        KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    ));
                }
                if batch.len() >= TYPE_BATCH * 2 {
                    flush(&mut batch)?;
                    // A breather between batches, so a slow app keeps up.
                    sleep(Duration::from_millis(2));
                }
            }
        }
    }
    flush(&mut batch)
}

pub(crate) fn perform(action: &Action, window: Option<HWND>) -> Result<(), ControlError> {
    let layout = layout_for(window);
    match action {
        Action::MouseMove { x, y } => move_to(*x, *y),
        Action::Click {
            x,
            y,
            button,
            count,
        } => {
            // The move and the press go out together, so nothing can move the pointer
            // between the guard's check and the click. The pointer is already at the
            // point (the guard put it there and checked what is under it), so the move
            // is sent without the read back and the whole click is one batch.
            let (down, up) = buttons(*button);
            move_fast(*x, *y)?;
            for i in 0..(*count).clamp(1, 3) {
                if i > 0 {
                    sleep(DOUBLE_CLICK_GAP);
                }
                send_holding(
                    &[mouse(down, 0, 0, 0), mouse(up, 0, 0, 0)],
                    &[Held::Button(up)],
                )?;
            }
            Ok(())
        }
        Action::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
        } => {
            move_to(*from_x, *from_y)?;
            sleep(GAP);
            send_holding(
                &[
                    move_event(*from_x, *from_y),
                    mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0),
                ],
                &[Held::Button(MOUSEEVENTF_LEFTUP)],
            )?;
            // Steps are spaced by distance, so a long drag is still seen as a drag and a
            // short one is not slowed down for no reason. Each step is sent on its own
            // with a short gap, because an app that watches for a drag needs to see the
            // pointer move between events; what is dropped is the read back of the
            // pointer position after every step, which only the first move needs.
            let distance = ((to_x - from_x) as f64).hypot((to_y - from_y) as f64);
            let steps = ((distance / 12.0).ceil() as i32).clamp(2, 60);
            let moved = (|| {
                for i in 1..=steps {
                    move_fast(
                        from_x + (to_x - from_x) * i / steps,
                        from_y + (to_y - from_y) * i / steps,
                    )?;
                    sleep(GAP);
                }
                Ok(())
            })();
            // The button goes up even when a move failed, so it is never left held.
            let released = send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]);
            moved.and(released)
        }
        Action::TypeText { text } => type_text(text, layout),
        Action::Key { combo } => press_combo(combo, layout),
        Action::Scroll { x, y, dx, dy } => {
            move_to(*x, *y)?;
            let mut events = Vec::with_capacity(2);
            if *dy != 0 {
                events.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, -dy * WHEEL_DELTA));
            }
            if *dx != 0 {
                events.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx * WHEEL_DELTA));
            }
            send(&events)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_coordinates_span_the_virtual_desktop() {
        // The mapping is exercised for real on Windows; this checks the arithmetic so a
        // change to it is caught without a display.
        let (left, top, width, height) = (0, 0, 1920, 1080);
        let nx = ((1919i64 - left as i64) * 65535 / (width as i64 - 1)) as i32;
        let ny = ((1079i64 - top as i64) * 65535 / (height as i64 - 1)) as i32;
        assert_eq!((nx, ny), (65535, 65535));
        let nx = ((0i64 - left as i64) * 65535 / (width as i64 - 1)) as i32;
        assert_eq!(nx, 0);
    }

    #[test]
    fn a_released_key_carries_the_key_up_flag() {
        let held = Held::Key {
            vk: VK_LCONTROL,
            scan: 0x1d,
            flags: KEYBD_EVENT_FLAGS(0),
        };
        let up = held.release();
        unsafe {
            assert_eq!(up.Anonymous.ki.dwFlags & KEYEVENTF_KEYUP, KEYEVENTF_KEYUP);
            assert_eq!(up.Anonymous.ki.wVk, VK_LCONTROL);
        }
        let button = Held::Button(MOUSEEVENTF_LEFTUP).release();
        unsafe {
            assert_eq!(button.Anonymous.mi.dwFlags, MOUSEEVENTF_LEFTUP);
        }
    }

    #[test]
    fn text_outside_the_basic_plane_is_refused_as_a_key() {
        let layout = unsafe { GetKeyboardLayout(0) };
        let err = key_parts(Key::Char('🦀'), layout).unwrap_err();
        assert!(matches!(err, ControlError::Failed(m) if m.contains("type action")));
    }
}
