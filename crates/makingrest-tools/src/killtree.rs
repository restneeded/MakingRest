//! Ending a process and every process it started, without `taskkill`.
//!
//! On some Windows builds `taskkill /T` waits about a minute and then gives up, which made
//! a stop or a shell timeout take that long. This walks the process table itself and ends
//! the youngest processes first, so nothing is left to restart the others.

use std::process::Child;

/// The memory a process tree holds now: the working sets, in bytes, of `root` and of
/// every process under it whose program file is named `exe` (case ignored), such as the
/// executor processes a planner starts. Other programs in the tree, such as test runs,
/// are left out. `None` where this cannot be read.
pub fn tree_working_set(root: u32, exe: &str) -> Option<u64> {
    #[cfg(windows)]
    {
        Some(windows_tree::tree_working_set(root, exe))
    }
    #[cfg(not(windows))]
    {
        let _ = (root, exe);
        None
    }
}

/// The memory `pid` holds now: its working set in bytes. `None` where this cannot be
/// read.
pub fn working_set(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        windows_tree::working_set(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// The most memory `child` held at once, in bytes, as the system counts it. It can be
/// read after the child has exited, until the `Child` is dropped. `None` where this
/// cannot be read.
pub fn peak_working_set(child: &Child) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        windows_tree::peak_of(child.as_raw_handle())
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        None
    }
}

/// Ends `child` and everything it started, then waits for it.
pub fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    windows_tree::kill(child.id());
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// The processes under `root` now, not counting `root`. Empty where this cannot be read.
pub fn descendants(root: u32) -> std::collections::HashSet<u32> {
    #[cfg(windows)]
    {
        windows_tree::descendants(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        std::collections::HashSet::new()
    }
}

/// Ends `child` and everything it started, except the processes in `spare` and the ones
/// they started, then waits for it. Programs an earlier command left running in the
/// background, such as a server, are spared this way when a later one is stopped.
pub fn kill_tree_sparing(child: &mut Child, spare: &std::collections::HashSet<u32>) {
    #[cfg(windows)]
    windows_tree::kill_sparing(child.id(), spare);
    #[cfg(not(windows))]
    let _ = spare;
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
mod windows_tree {
    use std::collections::{HashMap, HashSet};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
    };

    /// Parent process id by process id, for every process running now.
    fn parents() -> HashMap<u32, u32> {
        table()
            .into_iter()
            .map(|(pid, (ppid, _))| (pid, ppid))
            .collect()
    }

    /// Parent process id and program file name by process id, for every process running
    /// now.
    fn table() -> HashMap<u32, (u32, String)> {
        let mut map = HashMap::new();
        // SAFETY: plain Win32 calls on a snapshot handle this function owns and closes.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return map;
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snapshot, &mut entry).is_ok() {
                loop {
                    let name = &entry.szExeFile;
                    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                    map.insert(
                        entry.th32ProcessID,
                        (
                            entry.th32ParentProcessID,
                            String::from_utf16_lossy(&name[..len]),
                        ),
                    );
                    if Process32NextW(snapshot, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snapshot);
        }
        map
    }

    /// `root` and its descendants, each after the ones it started.
    pub(crate) fn tree(root: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
        let mut order = vec![root];
        let mut seen: HashSet<u32> = HashSet::from([root]);
        let mut i = 0;
        while i < order.len() {
            let parent = order[i];
            for (&pid, &ppid) in parents {
                // A process whose parent id was reused can point back at itself or a
                // descendant; `seen` keeps that from looping.
                if ppid == parent && pid != 0 && seen.insert(pid) {
                    order.push(pid);
                }
            }
            i += 1;
        }
        order.reverse();
        order
    }

    fn counters(handle: HANDLE) -> Option<PROCESS_MEMORY_COUNTERS> {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: `counters` is a properly sized buffer that lives through the call.
        unsafe { GetProcessMemoryInfo(handle, &mut counters, counters.cb) }
            .ok()
            .map(|_| counters)
    }

    pub(crate) fn peak_of(raw: std::os::windows::io::RawHandle) -> Option<u64> {
        counters(HANDLE(raw)).map(|c| c.PeakWorkingSetSize as u64)
    }

    pub(crate) fn working_set(pid: u32) -> Option<u64> {
        // SAFETY: the handle is opened here, used once, and closed.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let size = counters(handle).map(|c| c.WorkingSetSize as u64);
            let _ = CloseHandle(handle);
            size
        }
    }

    pub(crate) fn tree_working_set(root: u32, exe: &str) -> u64 {
        let table = table();
        let parents: HashMap<u32, u32> = table.iter().map(|(&p, (pp, _))| (p, *pp)).collect();
        tree(root, &parents)
            .into_iter()
            .filter(|pid| {
                *pid == root
                    || table
                        .get(pid)
                        .is_some_and(|(_, name)| name.eq_ignore_ascii_case(exe))
            })
            .filter_map(|pid| {
                // SAFETY: the handle is opened here, used once, and closed.
                unsafe {
                    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
                    let size = counters(handle).map(|c| c.WorkingSetSize as u64);
                    let _ = CloseHandle(handle);
                    size
                }
            })
            .sum()
    }

    pub(crate) fn descendants(root: u32) -> HashSet<u32> {
        tree(root, &parents())
            .into_iter()
            .filter(|&pid| pid != root)
            .collect()
    }

    /// Like `kill`, but leaves out the spared processes and everything under them.
    pub(crate) fn kill_sparing(root: u32, spare: &HashSet<u32>) {
        let parents: HashMap<u32, u32> = parents()
            .into_iter()
            .filter(|(pid, _)| !spare.contains(pid))
            .collect();
        for pid in tree(root, &parents) {
            // SAFETY: the handle is opened here, used once, and closed.
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                    let _ = TerminateProcess(handle, 1);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    pub(crate) fn kill(root: u32) {
        for pid in tree(root, &parents()) {
            // SAFETY: the handle is opened here, used once, and closed.
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                    let _ = TerminateProcess(handle, 1);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn this_process_reports_the_memory_it_holds() {
            let me = std::process::id();
            let now = tree_working_set(me, "no-such-program.exe");
            assert!(now > 1024 * 1024, "{now}");
        }

        #[test]
        fn descendants_come_before_their_parents() {
            let parents = HashMap::from([(10, 1), (11, 10), (12, 11), (13, 10), (20, 1)]);
            let order = tree(10, &parents);
            assert_eq!(order.last(), Some(&10));
            assert!(!order.contains(&20));
            let pos = |p| order.iter().position(|&x| x == p).unwrap();
            assert!(pos(12) < pos(11));
            assert!(pos(11) < pos(10));
            assert_eq!(order.len(), 4);
        }
    }
}
