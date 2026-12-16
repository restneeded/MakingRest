//! The stop switch: a hotkey and a stop file, either of which ends desktop control.
//!
//! The hotkey is Ctrl+Alt+Backspace. On Windows it is registered with `RegisterHotKey`,
//! which only tells this process about that one combination and never sees other keys.
//! The guard refuses to send the combination itself, so the agent cannot press it for
//! you. The stop file works on every platform: `makingrest stop --run <id>` creates it,
//! and the run checks for it before every step and every action.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The key combination that stops a run, as `parse_combo` reads it.
pub const STOP_HOTKEY: &str = "ctrl+alt+backspace";

#[derive(Debug, Clone, Default)]
pub struct StopSignal {
    flag: Arc<AtomicBool>,
    file: Option<PathBuf>,
    /// A wider switch this one also follows, for a part of a run that can be stopped
    /// on its own: stopping the whole stops the part, never the other way round.
    parent: Option<Arc<StopSignal>>,
}

impl StopSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Also stop when this file exists.
    pub fn with_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.file = Some(path.into());
        self
    }

    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// A switch of its own, set by `file`, that also stops when this one does.
    pub fn child(&self, file: impl Into<PathBuf>) -> Self {
        Self {
            flag: Arc::default(),
            file: Some(file.into()),
            parent: Some(Arc::new(self.clone())),
        }
    }

    pub fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        if self.flag.load(Ordering::SeqCst) {
            return true;
        }
        if let Some(file) = &self.file
            && file.exists()
        {
            self.flag.store(true, Ordering::SeqCst);
            return true;
        }
        self.parent.as_ref().is_some_and(|p| p.is_stopped())
    }

    /// Listens for the stop hotkey until the returned guard is dropped. Returns None on
    /// platforms without a hotkey listener, where the stop file still works.
    pub fn watch_hotkey(&self) -> Result<Option<HotkeyWatch>, String> {
        #[cfg(windows)]
        {
            crate::windows::watch_hotkey(self.flag.clone()).map(Some)
        }
        #[cfg(not(windows))]
        {
            Ok(None)
        }
    }
}

/// Keeps the hotkey registered. Dropping it unregisters the hotkey.
pub struct HotkeyWatch {
    #[cfg(windows)]
    pub(crate) thread_id: u32,
    #[cfg(windows)]
    pub(crate) handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HotkeyWatch {
    fn drop(&mut self) {
        #[cfg(windows)]
        crate::windows::stop_hotkey(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_and_file_both_stop() {
        let signal = StopSignal::new();
        assert!(!signal.is_stopped());
        let copy = signal.clone();
        copy.request();
        assert!(signal.is_stopped());

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("STOP");
        let by_file = StopSignal::new().with_file(&file);
        assert!(!by_file.is_stopped());
        std::fs::write(&file, "").unwrap();
        assert!(by_file.is_stopped());
        assert!(crate::parse_combo(STOP_HOTKEY).is_ok());
    }

    #[test]
    fn a_child_stops_alone_or_with_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let parent = StopSignal::new().with_file(dir.path().join("stop"));
        let child_file = dir.path().join("x1-stop");
        let child = parent.child(&child_file);
        std::fs::write(&child_file, "").unwrap();
        assert!(child.is_stopped());
        assert!(!parent.is_stopped());
        let other = parent.child(dir.path().join("x2-stop"));
        assert!(!other.is_stopped());
        parent.request();
        assert!(other.is_stopped());
    }
}
