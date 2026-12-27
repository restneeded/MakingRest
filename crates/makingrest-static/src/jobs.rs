//! Limits how many analysis processes run at once, and lets equal requests made at the same
//! time share one run.

use makingrest_wbcore::WbResult;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How often a waiting caller looks at its cancel flag and at the free memory.
const POLL: Duration = Duration::from_millis(50);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The memory new processes can still use: what is free of both RAM and the page file.
/// None where that is not known.
#[cfg(windows)]
pub(crate) fn available_memory() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a writable MEMORYSTATUSEX with its length set.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(status.ullAvailPhys.min(status.ullAvailPageFile))
}

#[cfg(not(windows))]
pub(crate) fn available_memory() -> Option<u64> {
    None
}

/// How much memory a process and those it starts have taken.
#[cfg(windows)]
#[derive(Debug)]
struct Usage(Option<std::os::windows::io::OwnedHandle>);

#[cfg(windows)]
impl Usage {
    fn new() -> Self {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows::Win32::System::JobObjects::CreateJobObjectW;
        // SAFETY: both arguments are optional, and nothing else owns the new handle.
        let job = unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) };
        // SAFETY: as above.
        Self(
            job.ok()
                .map(|job| unsafe { OwnedHandle::from_raw_handle(job.0) }),
        )
    }

    fn watch(&self, child: &Child) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        if let Some(job) = &self.0 {
            // SAFETY: both handles are open for as long as they are borrowed here. Should it
            // fail, all that the process needs stays reserved.
            let _ = unsafe {
                AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle()))
            };
        }
    }

    /// The most they had at one time, or 0 when that is not known.
    fn peak(&self) -> u64 {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            QueryInformationJobObject,
        };
        let Some(job) = &self.0 else { return 0 };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: `info` is writable and has the type and size that go with this class.
        let read = unsafe {
            QueryInformationJobObject(
                Some(HANDLE(job.as_raw_handle())),
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                std::mem::size_of_val(&info) as u32,
                None,
            )
        };
        read.map_or(0, |()| info.PeakJobMemoryUsed as u64)
    }
}

#[cfg(not(windows))]
#[derive(Debug)]
struct Usage;

#[cfg(not(windows))]
impl Usage {
    fn new() -> Self {
        Self
    }

    fn watch(&self, _: &Child) {}

    fn peak(&self) -> u64 {
        0
    }
}

/// Lets a limited number of processes run at once, first come first served. One may always
/// run, so nobody waits for memory that never comes. Another starts only when the memory
/// free now would hold it and what those running have yet to take.
#[derive(Debug)]
pub(crate) struct ProcessGate {
    most: usize,
    available: fn() -> Option<u64>,
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Debug)]
struct GateState {
    running: Vec<Running>,
    next: u64,
    waiting: VecDeque<u64>,
}

#[derive(Debug)]
struct Running {
    ticket: u64,
    need: u64,
    usage: Arc<Usage>,
}

impl GateState {
    /// The bytes that those running need and have not taken.
    fn reserved(&self) -> u64 {
        self.running
            .iter()
            .map(|running| running.need.saturating_sub(running.usage.peak()))
            .fold(0, u64::saturating_add)
    }
}

/// A place at a gate, given back when dropped.
#[derive(Debug)]
pub(crate) struct Slot<'a> {
    gate: &'a ProcessGate,
    ticket: u64,
    usage: Arc<Usage>,
}

impl Slot<'_> {
    /// Counts the memory of this process, and of those it starts, as that of this place.
    pub(crate) fn watch(&self, child: &Child) {
        self.usage.watch(child);
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.gate.state);
        state
            .running
            .retain(|running| running.ticket != self.ticket);
        drop(state);
        self.gate.changed.notify_all();
    }
}

impl ProcessGate {
    pub(crate) fn new(most: usize, available: fn() -> Option<u64>) -> Self {
        Self {
            most: most.max(1),
            available,
            state: Mutex::new(GateState {
                running: Vec::new(),
                next: 0,
                waiting: VecDeque::new(),
            }),
            changed: Condvar::new(),
        }
    }

    fn has_room(&self, running: usize, reserved: u64, need: u64) -> bool {
        running == 0
            || running < self.most
                && (self.available)().is_none_or(|free| free >= reserved.saturating_add(need))
    }

    /// Waits for a place for a process that needs `need` bytes. None when cancelled.
    pub(crate) fn enter(&self, need: u64, cancel: &dyn Fn() -> bool) -> Option<Slot<'_>> {
        let mut state = lock(&self.state);
        let ticket = state.next;
        state.next += 1;
        state.waiting.push_back(ticket);
        loop {
            if cancel() {
                state.waiting.retain(|waiting| *waiting != ticket);
                self.changed.notify_all();
                return None;
            }
            if state.waiting.front() == Some(&ticket)
                && self.has_room(state.running.len(), state.reserved(), need)
            {
                state.waiting.pop_front();
                let usage = Arc::new(Usage::new());
                state.running.push(Running {
                    ticket,
                    need,
                    usage: usage.clone(),
                });
                self.changed.notify_all();
                return Some(Slot {
                    gate: self,
                    ticket,
                    usage,
                });
            }
            state = self
                .changed
                .wait_timeout(state, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// The gate for one key, which lets one caller in at a time.
pub(crate) fn turn(key: &Path) -> Arc<ProcessGate> {
    static TURNS: Mutex<BTreeMap<PathBuf, Arc<ProcessGate>>> = Mutex::new(BTreeMap::new());
    lock(&TURNS)
        .entry(key.to_path_buf())
        .or_insert_with(|| Arc::new(ProcessGate::new(1, || None)))
        .clone()
}

#[derive(Debug)]
enum FlightState<T> {
    Running,
    Done(WbResult<T>),
    /// The caller that ran it was cancelled, which says nothing to the others.
    Abandoned,
}

#[derive(Debug)]
struct Flight<T> {
    state: Mutex<FlightState<T>>,
    changed: Condvar,
}

/// Computations going on now, by what they compute.
#[derive(Debug)]
pub(crate) struct Flights<K, T>(Mutex<BTreeMap<K, Arc<Flight<T>>>>);

/// Ends a computation for those waiting, also when it panics.
struct Lead<'a, K: Ord, T> {
    flights: &'a Flights<K, T>,
    key: K,
    flight: Arc<Flight<T>>,
    end: FlightState<T>,
}

impl<K: Ord, T> Drop for Lead<'_, K, T> {
    fn drop(&mut self) {
        lock(&self.flights.0).remove(&self.key);
        *lock(&self.flight.state) = std::mem::replace(&mut self.end, FlightState::Abandoned);
        self.flight.changed.notify_all();
    }
}

impl<K: Ord + Clone, T: Clone> Flights<K, T> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }

    /// The result of `compute`, or of the computation with this key that is already going
    /// on, whether it succeeds or fails. The flag tells whether it was another caller's.
    /// `cancelled` is the answer when this caller is cancelled while it waits.
    pub(crate) fn run(
        &self,
        key: K,
        cancel: &dyn Fn() -> bool,
        cancelled: impl FnOnce() -> WbResult<T>,
        compute: impl FnOnce() -> WbResult<T>,
    ) -> (WbResult<T>, bool) {
        loop {
            let mut flights = lock(&self.0);
            let Some(flight) = flights.get(&key).cloned() else {
                let flight = Arc::new(Flight {
                    state: Mutex::new(FlightState::Running),
                    changed: Condvar::new(),
                });
                flights.insert(key.clone(), flight.clone());
                drop(flights);
                let mut lead = Lead {
                    flights: self,
                    key,
                    flight,
                    end: FlightState::Abandoned,
                };
                let result = compute();
                if result.is_ok() || !cancel() {
                    lead.end = FlightState::Done(result.clone());
                }
                return (result, false);
            };
            drop(flights);
            let mut state = lock(&flight.state);
            loop {
                match &*state {
                    FlightState::Done(result) => return (result.clone(), true),
                    FlightState::Abandoned => break,
                    FlightState::Running if cancel() => return (cancelled(), false),
                    FlightState::Running => {}
                }
                state = flight
                    .changed
                    .wait_timeout(state, POLL)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }

    /// How many callers wait for the computation with this key.
    #[cfg(test)]
    pub(crate) fn waiting(&self, key: &K) -> usize {
        // The map and the caller that computes hold one each.
        lock(&self.0)
            .get(key)
            .map_or(0, |flight| Arc::strong_count(flight) - 2)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use makingrest_wbcore::TypedFailure;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    const GIB: u64 = 1 << 30;

    fn failure(message: &str) -> TypedFailure {
        TypedFailure::new("Test", message, "")
    }

    pub(crate) fn wait_until(done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(20), "waited too long");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_gate_never_lets_more_than_its_limit_run() {
        let gate = ProcessGate::new(2, || None);
        let (running, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let _slot = gate.enter(GIB, &|| false).unwrap();
                    peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    running.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(peak.into_inner(), 2);
        assert!(lock(&gate.state).running.is_empty());
    }

    #[test]
    fn a_second_process_needs_memory_for_both() {
        let gate = ProcessGate::new(3, || Some(8 * GIB));
        assert!(gate.has_room(1, 2 * GIB, 6 * GIB));
        assert!(!gate.has_room(1, 2 * GIB, 7 * GIB));
        assert!(gate.has_room(2, 4 * GIB, 2 * GIB));
        assert!(!gate.has_room(3, 3 * GIB, GIB), "the limit counts as well");
        // One always may, or it would wait forever.
        assert!(gate.has_room(0, 0, 100 * GIB));
        let unknown = ProcessGate::new(2, || None);
        assert!(unknown.has_room(1, GIB, GIB) && !unknown.has_room(2, GIB, GIB));

        // A large one waits for the small ones to end, and small ones run together.
        let small = [gate.enter(GIB, &|| false), gate.enter(GIB, &|| false)];
        assert!(small.iter().all(Option::is_some));
        assert_eq!(lock(&gate.state).reserved(), 2 * GIB);
        std::thread::scope(|scope| {
            let large = scope.spawn(|| gate.enter(7 * GIB, &|| false).is_some());
            wait_until(|| lock(&gate.state).waiting.len() == 1);
            std::thread::sleep(POLL * 3);
            assert!(!large.is_finished());
            drop(small);
            assert!(large.join().unwrap());
        });
        assert_eq!(lock(&gate.state).reserved(), 0);
        assert_eq!(ProcessGate::new(0, || None).most, 1);
        #[cfg(windows)]
        assert!(available_memory().unwrap() > 0);
    }

    #[cfg(windows)]
    #[test]
    fn memory_a_process_has_taken_is_not_reserved_again() {
        use std::process::{Command, Stdio};
        let gate = ProcessGate::new(2, || None);
        let slot = gate.enter(GIB, &|| false).unwrap();
        assert_eq!(lock(&gate.state).reserved(), GIB);
        // Through cmd.exe, as Ghidra is.
        let script = "$held = New-Object byte[] 300MB; [Console]::ReadLine()";
        let mut child = Command::new("cmd.exe")
            .args(["/D", "/C", "powershell", "-NoProfile", "-Command", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        slot.watch(&child);
        wait_until(|| lock(&gate.state).reserved() <= GIB - (300 << 20));
        drop(child.stdin.take());
        child.wait().unwrap();
        drop(slot);
        assert_eq!(lock(&gate.state).reserved(), 0);
    }

    #[test]
    fn a_cancelled_wait_leaves_the_queue_to_the_next() {
        let gate = ProcessGate::new(1, || None);
        let first = gate.enter(GIB, &|| false).unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let cancelled =
                scope.spawn(|| gate.enter(GIB, &|| stop.load(Ordering::SeqCst)).is_none());
            wait_until(|| lock(&gate.state).waiting.len() == 1);
            let next = scope.spawn(|| gate.enter(GIB, &|| false).is_some());
            wait_until(|| lock(&gate.state).waiting.len() == 2);
            stop.store(true, Ordering::SeqCst);
            assert!(cancelled.join().unwrap());
            drop(first);
            assert!(next.join().unwrap());
        });
    }

    #[test]
    fn equal_requests_share_one_run_and_its_failure() {
        for answer in [Ok(7), Err(failure("no"))] {
            let flights = Flights::<u32, i32>::new();
            let runs = AtomicUsize::new(0);
            let request = || {
                flights.run(
                    1,
                    &|| false,
                    || unreachable!(),
                    || {
                        runs.fetch_add(1, Ordering::SeqCst);
                        wait_until(|| flights.waiting(&1) == 3);
                        answer.clone()
                    },
                )
            };
            let results: Vec<_> = std::thread::scope(|scope| {
                let threads: Vec<_> = (0..4).map(|_| scope.spawn(request)).collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert_eq!(runs.load(Ordering::SeqCst), 1);
            assert!(results.iter().all(|(result, _)| *result == answer));
            assert_eq!(results.iter().filter(|(_, shared)| *shared).count(), 3);
            assert!(lock(&flights.0).is_empty(), "a later request runs anew");
        }
    }

    #[test]
    fn a_cancelled_or_panicked_run_is_taken_over_by_a_waiting_caller() {
        for panics in [false, true] {
            let flights = Flights::<u32, i32>::new();
            let stop = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    flights.run(
                        1,
                        &|| stop.load(Ordering::SeqCst),
                        || unreachable!(),
                        || {
                            wait_until(|| flights.waiting(&1) == 1);
                            assert!(!panics, "expected by the test");
                            stop.store(true, Ordering::SeqCst);
                            Err(failure("cancelled"))
                        },
                    )
                });
                wait_until(|| lock(&flights.0).contains_key(&1));
                let second = flights.run(1, &|| false, || unreachable!(), || Ok(5));
                assert_eq!(second, (Ok(5), false));
                assert_eq!(first.join().is_err(), panics);
            });
        }
    }

    #[test]
    fn a_waiting_caller_can_be_cancelled_alone() {
        let flights = Flights::<u32, i32>::new();
        let release = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                flights.run(
                    1,
                    &|| false,
                    || unreachable!(),
                    || {
                        wait_until(|| release.load(Ordering::SeqCst));
                        Ok(1)
                    },
                )
            });
            wait_until(|| lock(&flights.0).contains_key(&1));
            let second = flights.run(1, &|| true, || Err(failure("cancelled")), || unreachable!());
            assert_eq!(second.0.unwrap_err().message, "cancelled");
            release.store(true, Ordering::SeqCst);
            assert_eq!(first.join().unwrap(), (Ok(1), false));
        });
    }
}
