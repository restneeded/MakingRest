//! Local control pipe so `--uninstall` can ask the hidden background agent to stop.

use crate::protocol::CONTROL_PIPE;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::time::Duration;

fn pipe_path() -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\{CONTROL_PIPE}"))
}

/// Spawns the listener thread. It blocks on the named pipe; the pipe is only contacted
/// by `send_stop`, so a normal exit ends the process.
pub fn spawn_listener(stop: Arc<AtomicBool>) {
    #[cfg(windows)]
    std::thread::spawn(move || {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
        use windows::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
            PIPE_TYPE_BYTE, PIPE_WAIT,
        };
        use windows::core::PCWSTR;
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let name = to_wide(&format!(r"\\.\pipe\{CONTROL_PIPE}"));
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(name.as_ptr()),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    512,
                    512,
                    0,
                    None,
                )
            };
            if handle == HANDLE::default() || handle.is_invalid() {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let _ = unsafe { ConnectNamedPipe(handle, None) };
            let mut buf = [0u8; 32];
            let mut got = 0u32;
            let _ = unsafe {
                windows::Win32::Storage::FileSystem::ReadFile(
                    handle,
                    Some(&mut buf),
                    Some(&mut got),
                    None,
                )
            };
            let _ = unsafe { DisconnectNamedPipe(handle) };
            let _ = unsafe { CloseHandle(handle) };
            if buf[..got as usize].starts_with(b"stop") {
                stop.store(true, Ordering::Relaxed);
                break;
            }
        }
    });
    #[cfg(not(windows))]
    {
        let _ = stop;
    }
}

/// Asks a running agent to stop. Returns false when no agent is listening.
pub fn send_stop() -> bool {
    match std::fs::OpenOptions::new().write(true).open(pipe_path()) {
        Ok(mut f) => f.write_all(b"stop").is_ok(),
        Err(_) => false,
    }
}

#[cfg(windows)]
fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
