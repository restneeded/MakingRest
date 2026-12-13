//! Ending a process and every process it started, without `taskkill`.
//!
//! On some Windows builds `taskkill /T` waits about a minute and then gives up, which made
//! a stop or a shell timeout take that long. This walks the process table itself and ends
//! the youngest processes first, so nothing is left to restart the others.

use std::process::Child;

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

#[cfg(windows)]
mod windows_tree {
    use std::collections::{HashMap, HashSet};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    /// Parent process id by process id, for every process running now.
    fn parents() -> HashMap<u32, u32> {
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
                    map.insert(entry.th32ProcessID, entry.th32ParentProcessID);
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
