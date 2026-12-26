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
    let _ = try_kill_tree(child);
}

/// A process the system refused to end, such as one that runs as administrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Survivor {
    pub pid: u32,
    /// Tells it from a later process that was given the same id.
    #[cfg(windows)]
    started: Option<u64>,
}

impl Survivor {
    pub fn is_running(&self) -> bool {
        #[cfg(windows)]
        {
            windows_tree::is_running(self.pid, self.started)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// `pid`, taken to be a process that would not end.
    #[cfg(all(test, windows))]
    pub(crate) fn of(pid: u32) -> Self {
        Self {
            pid,
            started: windows_tree::started(pid),
        }
    }
}

/// Ends `child` and everything it started, and gives back the processes the system
/// refused to end. Only Windows says which those are.
pub fn try_kill_tree(child: &mut Child) -> Vec<Survivor> {
    #[cfg(windows)]
    let left = windows_tree::kill(child.id());
    #[cfg(not(windows))]
    let left = {
        signal_group(child.id(), "KILL");
        Vec::new()
    };
    let _ = child.kill();
    left
}

/// Sends `signal` to the process group that `leader` started.
#[cfg(not(windows))]
fn signal_group(leader: u32, signal: &str) {
    let _ = std::process::Command::new("kill")
        .args(["-s", signal, "--", &format!("-{leader}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Ends `child` and everything it started, and waits for it. Where there are signals the
/// tree is asked to end first, so a program such as git can remove its lock files, and
/// what is left a second later is killed.
pub(crate) fn stop_tree(child: &mut Child) {
    #[cfg(not(windows))]
    {
        use std::time::{Duration, Instant};
        signal_group(child.id(), "TERM");
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    kill_tree(child);
    let _ = child.wait();
    // What `child` started between the look at the process table and its own end, as when
    // Git for Windows' launcher is stopped just as it starts the real git.
    #[cfg(windows)]
    kill_tree(child);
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

/// Holds on to a process and everything it starts, for what `kill_tree` cannot reach: a
/// process whose parent has already exited, and the whole tree when this process is itself
/// killed and never gets to clean up. On Windows it is a job object, which the system ends
/// with its last handle. Elsewhere it is the process group, which `end` signals.
pub struct TreeGuard {
    /// None when the system refused one; `kill_tree` is then all there is.
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(not(windows))]
    group: u32,
}

impl TreeGuard {
    /// Guards `child`, which should have just been started: what it started before this
    /// is not held.
    pub fn new(child: &Child) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            Self {
                job: windows_tree::guard(child.as_raw_handle()),
            }
        }
        #[cfg(not(windows))]
        {
            Self { group: child.id() }
        }
    }

    /// Ends everything still held.
    pub fn end(&self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            use std::os::windows::io::AsRawHandle;
            windows_tree::end_guarded(job.as_raw_handle());
        }
        #[cfg(not(windows))]
        {
            signal_group(self.group, "KILL");
        }
    }
}

#[cfg(windows)]
mod windows_tree {
    use super::Survivor;
    use std::collections::{HashMap, HashSet};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, STILL_ACTIVE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE, TerminateProcess,
    };
    use windows::core::PCWSTR;

    /// A job object holding `process`, that ends what it holds when its handle is closed.
    pub(crate) fn guard(process: RawHandle) -> Option<OwnedHandle> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job handle is made here and owned from then on, `process` is open for
        // the length of the call, and `limits` is the structure the class asks for.
        unsafe {
            let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null()).ok()?.0);
            let handle = HANDLE(job.as_raw_handle());
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .ok()?;
            AssignProcessToJobObject(handle, HANDLE(process)).ok()?;
            Some(job)
        }
    }

    pub(crate) fn end_guarded(job: RawHandle) {
        // SAFETY: the caller owns the job handle and keeps it open through the call.
        unsafe {
            let _ = TerminateJobObject(HANDLE(job), 1);
        }
    }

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

    /// When `pid` started, in the system's own units. None where it is gone or this may
    /// not be read.
    pub(crate) fn started(pid: u32) -> Option<u64> {
        let (mut start, mut exit, mut kernel, mut user) = Default::default();
        // SAFETY: the handle is opened here, used once, and closed, and the times are
        // written to locals that live through the call.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let read = GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user);
            let _ = CloseHandle(handle);
            read.ok()?;
        }
        Some(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
    }

    /// `root` and its descendants, each after the ones it started.
    ///
    /// A process keeps its parent's id after the parent is gone, and the system gives that
    /// id to a new process. When `root` got such an id, programs that have nothing to do
    /// with it look like its children, and one of them can be what started this process.
    /// Those started before `root` did, which `started` tells, so they are left out.
    pub(crate) fn tree(
        root: u32,
        parents: &HashMap<u32, u32>,
        started: impl Fn(u32) -> Option<u64>,
    ) -> Vec<u32> {
        let mut order = vec![root];
        // The earliest each process's children can have started. One whose own time cannot
        // be read passes on its parent's.
        let mut since = HashMap::from([(root, started(root).unwrap_or(0))]);
        let mut i = 0;
        while i < order.len() {
            let parent = order[i];
            let earliest = since[&parent];
            for (&pid, &ppid) in parents {
                // `since` also keeps processes that point at each other from looping.
                if ppid != parent || pid == 0 || since.contains_key(&pid) {
                    continue;
                }
                let start = started(pid).unwrap_or(earliest);
                if start >= earliest {
                    since.insert(pid, start);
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
        tree(root, &parents, started)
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
        let table = table();
        let parents: HashMap<u32, u32> =
            table.iter().map(|(&pid, (ppid, _))| (pid, *ppid)).collect();
        tree(root, &parents, started)
            .into_iter()
            // conhost is the console's companion process, not work left by a command.
            .filter(|&pid| {
                pid != root
                    && table
                        .get(&pid)
                        .is_none_or(|(_, name)| !name.eq_ignore_ascii_case("conhost.exe"))
            })
            .collect()
    }

    /// Like `kill`, but leaves out the spared processes and everything under them.
    pub(crate) fn kill_sparing(root: u32, spare: &HashSet<u32>) {
        let parents: HashMap<u32, u32> = parents()
            .into_iter()
            .filter(|(pid, _)| !spare.contains(pid))
            .collect();
        for pid in tree(root, &parents, started) {
            // SAFETY: the handle is opened here, used once, and closed.
            unsafe {
                if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                    let _ = TerminateProcess(handle, 1);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    /// Whether `pid` is still the process that started at `since`, and has not ended.
    pub(crate) fn is_running(pid: u32, since: Option<u64>) -> bool {
        // SAFETY: the handle is opened here, used once, and closed, and the code is
        // written to a local that lives through the call.
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(handle) => {
                    let mut code = 0;
                    let read = GetExitCodeProcess(handle, &mut code);
                    let _ = CloseHandle(handle);
                    read.is_ok()
                        && code == STILL_ACTIVE.0 as u32
                        && (since.is_none() || started(pid) == since)
                }
                // It is there, and may not even be looked at.
                Err(e) => e.code() == E_ACCESSDENIED,
            }
        }
    }

    /// Ends `root` and what it started, and gives back those that would not end.
    pub(crate) fn kill(root: u32) -> Vec<Survivor> {
        let mut left = Vec::new();
        for pid in tree(root, &parents(), started) {
            // SAFETY: the handle is opened here, used once, and closed.
            let ended = unsafe {
                OpenProcess(PROCESS_TERMINATE, false, pid).and_then(|handle| {
                    let ended = TerminateProcess(handle, 1);
                    let _ = CloseHandle(handle);
                    ended
                })
            };
            // One that had already ended cannot be ended either.
            if ended.is_err() {
                let survivor = Survivor {
                    pid,
                    started: started(pid),
                };
                if survivor.is_running() {
                    left.push(survivor);
                }
            }
        }
        left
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
            let order = tree(10, &parents, |_| None);
            assert_eq!(order.last(), Some(&10));
            assert!(!order.contains(&20));
            let pos = |p| order.iter().position(|&x| x == p).unwrap();
            assert!(pos(12) < pos(11));
            assert!(pos(11) < pos(10));
            assert_eq!(order.len(), 4);
        }

        #[test]
        fn a_program_whose_dead_parent_had_the_same_id_is_left_out() {
            // 10 is new. 20 is an old terminal whose parent, long gone, was also 10, and
            // 21 is this process under it. 11 is really 10's, and 12 cannot be read.
            let parents = HashMap::from([(10, 21), (20, 10), (21, 20), (11, 10), (12, 11)]);
            let times = HashMap::from([(10, 500), (20, 100), (21, 400), (11, 600)]);
            let order = tree(10, &parents, |pid| times.get(&pid).copied());
            assert_eq!(order, [12, 11, 10]);
        }
    }
}
