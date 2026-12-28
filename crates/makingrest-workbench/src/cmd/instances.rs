//! Which running processes were started from one EXE, so `launch` can tie a pid to a binary.
//!
//! Windows does not let a running image be written or deleted, and reports its new path once it
//! is renamed. The file at a process's reported path is therefore the binary it is running, even
//! after a rebuild moved it aside. Elsewhere the process list is empty and nothing is found.

use makingrest_access::roots::process::{
    ProcessEntry, is_alive, list_processes, process_image_path,
};
use makingrest_wbcore::{BinaryId, WbResult};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

/// How long `launch` looks for a copy its program starts of itself, such as an elevated one.
const RELAUNCH_WATCH: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Instance {
    pub pid: u32,
    pub parent_pid: u32,
    /// None when Windows does not let this process see the other's path. Only its name matched.
    pub exe: Option<PathBuf>,
    pub sha256: Option<String>,
}

/// Every process running `exe`, or running a file beside it that was `exe` when it started.
pub fn running(exe: &Path) -> WbResult<Vec<Instance>> {
    let exe = canonical(exe);
    let processes = list_processes()?;
    Ok(processes
        .iter()
        .filter_map(|process| instance_of(process, &exe))
        .collect())
}

/// The copies of `exe` that `child` has started. Returns as soon as there is one or `child` has
/// ended, and otherwise after [`RELAUNCH_WATCH`]. Holding `child` keeps its pid from being reused.
pub fn relaunched(exe: &Path, child: &mut Child, before: &[Instance]) -> Vec<Instance> {
    let exe = canonical(exe);
    let deadline = Instant::now() + RELAUNCH_WATCH;
    loop {
        // Checked before the list is taken, so a copy started just before the end is still seen.
        let last = !matches!(child.try_wait(), Ok(None)) || Instant::now() >= deadline;
        let found: Vec<Instance> = list_processes()
            .unwrap_or_default()
            .iter()
            .filter(|process| process.parent_pid == child.id())
            .filter(|process| before.iter().all(|old| old.pid != process.pid))
            .filter_map(|process| instance_of(process, &exe))
            .collect();
        if last || !found.is_empty() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn instance_of(process: &ProcessEntry, exe: &Path) -> Option<Instance> {
    let name = exe.file_name()?;
    // The list keeps the name a process was started under, whatever its file is called now.
    let started_as_exe = name.eq_ignore_ascii_case(&process.name);
    let instance = |exe, sha256| Instance {
        pid: process.pid,
        parent_pid: process.parent_pid,
        exe,
        sha256,
    };
    let image = match process_image_path(process.pid) {
        Ok(path) => PathBuf::from(path),
        // A process that has ended but is still held open has no readable image either.
        Err(e) if started_as_exe && e.code != "ProcessNotFound" => {
            return is_alive(process.pid).then(|| instance(None, None));
        }
        Err(_) => return None,
    };
    if !started_as_exe && !image.file_name()?.eq_ignore_ascii_case(name) {
        return None;
    }
    let found = canonical(&image);
    let same = found == exe || (started_as_exe && found.parent() == exe.parent());
    if !same || !is_alive(process.pid) {
        return None;
    }
    let sha256 = BinaryId::of_file(&image).ok().map(|id| id.0);
    Some(instance(Some(image), sha256))
}
