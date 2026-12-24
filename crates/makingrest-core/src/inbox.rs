//! Messages from the person to a run, and the signal that a run is alive.
//!
//! A message is a small file in `<run folder>/inbox`. The app and `makingrest say` write
//! them; the run reads them at the start of its next step and moves them to
//! `inbox/read`. Files work across processes, so the same path serves the window, the
//! command line, and a run that was started by either.
//!
//! A running process also keeps `live.json` fresh. A sender uses it to tell a run that
//! will read the message soon from one that has ended and has to be continued.

use crate::eventlog::now_ms;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Longest message kept, in characters.
pub const MAX_MESSAGE_CHARS: usize = 8_000;
/// How often a running process refreshes `live.json`.
const BEAT: Duration = Duration::from_secs(2);
/// A `live.json` older than this means the process is gone.
const STALE_MS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queued {
    pub id: String,
    pub at_ms: u64,
    pub text: String,
}

pub fn inbox_dir(run_dir: &Path) -> PathBuf {
    run_dir.join("inbox")
}

/// Where messages to executor `number` of a planner's run wait, when that executor runs
/// inside the planner's process and shares its run folder. Use it as the run folder for
/// `push`, `pending`, and `take`. An executor in a process of its own has a run folder,
/// and an inbox, of its own.
pub fn executor_box(planner_run_dir: &Path, number: u32) -> PathBuf {
    planner_run_dir.join("executors").join(format!("x{number}"))
}

/// The folder of executor `number` of planner run `run`, for its messages and its stop
/// file: its own run folder when it runs in a process of its own, else its box in the
/// planner's folder.
pub fn executor_folder(state_dir: &Path, run: &str, number: u32) -> PathBuf {
    let own = format!("{run}-x{number}");
    if crate::paths::is_executor_run(state_dir, &own) {
        crate::paths::run_dir(state_dir, &own)
    } else {
        executor_box(&crate::paths::run_dir(state_dir, run), number)
    }
}

/// Asks executor `number` of planner run `run` to stop, leaving the planner going.
pub fn stop_executor(state_dir: &Path, run: &str, number: u32) -> Result<(), String> {
    let dir = executor_folder(state_dir, run, number);
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let file = dir.join(crate::paths::STOP_FILE);
    fs::write(&file, "stop\n").map_err(|e| format!("could not write {}: {e}", file.display()))
}

fn live_path(run_dir: &Path) -> PathBuf {
    run_dir.join("live.json")
}

fn compact_path(run_dir: &Path) -> PathBuf {
    run_dir.join("compact.request")
}

/// Asks the run to compact its conversation at the start of its next step.
pub fn request_compact(run_dir: &Path) -> Result<(), String> {
    let path = compact_path(run_dir);
    fs::write(&path, now_ms().to_string())
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// True when a compaction was asked for, clearing the request.
pub fn take_compact_request(run_dir: &Path) -> bool {
    fs::remove_file(compact_path(run_dir)).is_ok()
}

fn executor_model_path(run_dir: &Path) -> PathBuf {
    run_dir.join("executor_model.request")
}

/// Asks a running planner to hand its work to executors on the model `spec` from its
/// next handoff on.
pub fn request_executor_model(run_dir: &Path, spec: &str) -> Result<(), String> {
    let path = executor_model_path(run_dir);
    fs::write(&path, spec).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// The executor model asked for, clearing the request.
pub fn take_executor_model(run_dir: &Path) -> Option<String> {
    let path = executor_model_path(run_dir);
    let spec = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    Some(spec.trim().to_string()).filter(|s| !s.is_empty())
}

/// Drops a request no running planner took, so it cannot undo a later change.
pub fn clear_executor_model(run_dir: &Path) {
    let _ = fs::remove_file(executor_model_path(run_dir));
}

fn planner_model_path(run_dir: &Path) -> PathBuf {
    run_dir.join("planner_model.request")
}

/// Asks a running run to plan (or, without an executor, do its work) on the model `spec`
/// from its next step on.
pub fn request_planner_model(run_dir: &Path, spec: &str) -> Result<(), String> {
    let path = planner_model_path(run_dir);
    fs::write(&path, spec).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// The planner model asked for, clearing the request.
pub fn take_planner_model(run_dir: &Path) -> Option<String> {
    let path = planner_model_path(run_dir);
    let spec = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    Some(spec.trim().to_string()).filter(|s| !s.is_empty())
}

/// Drops a planner request no running run took.
pub fn clear_planner_model(run_dir: &Path) {
    let _ = fs::remove_file(planner_model_path(run_dir));
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Queues a message for the run. Returns its id.
pub fn push(run_dir: &Path, text: &str) -> Result<String, String> {
    let text: String = text.trim().chars().take(MAX_MESSAGE_CHARS).collect();
    if text.is_empty() {
        return Err("The message is empty.".into());
    }
    let dir = inbox_dir(run_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let at_ms = now_ms();
    let id = format!(
        "{at_ms:016}-{:x}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let message = Queued {
        id: id.clone(),
        at_ms,
        text,
    };
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    // Written under another name and renamed, so a reader never sees half a message.
    let temp = dir.join(format!("{id}.tmp"));
    let target = dir.join(format!("{id}.json"));
    fs::write(&temp, body).map_err(|e| format!("could not write {}: {e}", temp.display()))?;
    fs::rename(&temp, &target).map_err(|e| format!("could not queue the message: {e}"))?;
    Ok(id)
}

/// The messages waiting, oldest first.
pub fn pending(run_dir: &Path) -> Vec<Queued> {
    let Ok(entries) = fs::read_dir(inbox_dir(run_dir)) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|p| serde_json::from_str(&fs::read_to_string(p).ok()?).ok())
        .collect()
}

/// Takes the waiting messages out of the inbox, oldest first. They are kept in
/// `inbox/read`.
pub fn take(run_dir: &Path) -> Vec<Queued> {
    let waiting = pending(run_dir);
    if waiting.is_empty() {
        return waiting;
    }
    let read = inbox_dir(run_dir).join("read");
    let _ = fs::create_dir_all(&read);
    for message in &waiting {
        let from = inbox_dir(run_dir).join(format!("{}.json", message.id));
        if fs::rename(&from, read.join(format!("{}.json", message.id))).is_err() {
            let _ = fs::remove_file(&from);
        }
    }
    waiting
}

/// Whether the process with this id exists. When it cannot tell, it says yes.
fn process_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")))
            .unwrap_or(true)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(true)
    }
}

/// Whether a process is running this run right now. A run that was killed leaves its file
/// behind, so the file only counts while it is fresh and its process still exists.
pub fn is_live(run_dir: &Path) -> bool {
    live_process(run_dir).is_some()
}

/// The process that is running this run right now.
fn live_process(run_dir: &Path) -> Option<u32> {
    let text = fs::read_to_string(live_path(run_dir)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let at = value["at_ms"].as_u64().unwrap_or(0);
    let pid = value["pid"].as_u64().unwrap_or(0) as u32;
    (now_ms().saturating_sub(at) < STALE_MS && process_alive(pid)).then_some(pid)
}

/// Ends the process that is running this run, and what it started. It does nothing when
/// none is, or when the run is going in this process.
pub fn end_process(run_dir: &Path) {
    let Some(pid) = live_process(run_dir).filter(|pid| *pid != std::process::id()) else {
        return;
    };
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = std::process::Command::new("taskkill");
        command
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = std::process::Command::new("kill");
        command.args(["-KILL", &pid.to_string()]);
        command
    };
    let _ = command.output();
}

/// Keeps `live.json` fresh while it is alive.
pub struct LiveGuard {
    stop: Arc<AtomicBool>,
    path: Option<PathBuf>,
}

/// Marks the run as running in this process until the guard is dropped. Without a run
/// folder it does nothing.
pub fn mark_live(run_dir: Option<&Path>) -> LiveGuard {
    let stop = Arc::new(AtomicBool::new(false));
    let Some(run_dir) = run_dir else {
        return LiveGuard { stop, path: None };
    };
    let path = live_path(run_dir);
    let _ = fs::create_dir_all(run_dir);
    let beat = |path: &Path| {
        let body = serde_json::json!({"pid": std::process::id(), "at_ms": now_ms()});
        let _ = fs::write(path, body.to_string());
    };
    beat(&path);
    let flag = stop.clone();
    let target = path.clone();
    std::thread::spawn(move || {
        let mut waited = Duration::ZERO;
        while !flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            waited += Duration::from_millis(100);
            if waited >= BEAT {
                waited = Duration::ZERO;
                if !flag.load(Ordering::Relaxed) {
                    beat(&target);
                }
            }
        }
    });
    LiveGuard {
        stop,
        path: Some(path),
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_queue_in_order_and_are_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(pending(dir.path()).is_empty());
        push(dir.path(), "  first  ").unwrap();
        push(dir.path(), "second").unwrap();
        let waiting = pending(dir.path());
        assert_eq!(
            waiting.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            ["first", "second"]
        );
        let taken = take(dir.path());
        assert_eq!(taken, waiting);
        assert!(pending(dir.path()).is_empty());
        assert!(take(dir.path()).is_empty());
        assert!(inbox_dir(dir.path()).join("read").is_dir());
    }

    #[test]
    fn empty_and_huge_messages_are_handled() {
        let dir = tempfile::tempdir().unwrap();
        assert!(push(dir.path(), "   ").is_err());
        push(dir.path(), &"x".repeat(MAX_MESSAGE_CHARS + 500)).unwrap();
        assert_eq!(
            pending(dir.path())[0].text.chars().count(),
            MAX_MESSAGE_CHARS
        );
    }

    #[test]
    fn a_run_is_live_only_while_its_guard_exists() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_live(dir.path()));
        let guard = mark_live(Some(dir.path()));
        assert!(is_live(dir.path()));
        drop(guard);
        assert!(!is_live(dir.path()));
        // A leftover file from a process that died goes stale.
        fs::write(live_path(dir.path()), r#"{"pid":1,"at_ms":1}"#).unwrap();
        assert!(!is_live(dir.path()));
        // And one that is still fresh does not count if its process is gone.
        let fresh = serde_json::json!({"pid": 4_000_000_000u32, "at_ms": now_ms()});
        fs::write(live_path(dir.path()), fresh.to_string()).unwrap();
        assert!(!is_live(dir.path()));
    }
}
