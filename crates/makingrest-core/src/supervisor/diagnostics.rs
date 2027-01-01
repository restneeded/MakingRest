//! Answers requests for diagnostics from the central RestMemory.
//!
//! A worker says that the run is active and answers while it goes on, and the end of the run
//! answers at most one more. Neither changes how the run ended. A bundle is what
//! `recorder::Snapshot::encode` makes, and the event log gets only a fixed word and a count.

use super::restmemory::restmemory_config;
use super::*;
use crate::scrub::Scrubber;
use makingrest_bindb::BinaryDb;
use makingrest_memory::{RemoteError, RemoteRestMemory};
use makingrest_models::config::CONFIG_ENV;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;

/// The ids of the requests that the run has tried to answer. One that failed is not tried
/// again, neither by the worker nor by the end of the run.
pub(super) type Tried = Arc<Mutex<Vec<String>>>;

/// Answers the oldest request that is for this run or for any and was not tried before.
/// `Ok(false)` when there is none.
fn answer(
    remote: &RemoteRestMemory,
    db: &BinaryDb,
    run_hash: &[u8; 32],
    tried: &Tried,
    bundle: impl FnOnce() -> Vec<u8>,
) -> Result<bool, RemoteError> {
    let requests = match remote.pending_diagnostics(db) {
        // Nobody can have asked, and answering is no reason to enrol.
        Err(RemoteError::NotEnrolled) => return Ok(false),
        requests => requests?,
    };
    let ours = |asked: Option<[u8; 32]>| asked.is_none_or(|asked| asked == *run_hash);
    let mut tried = tried.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(request) = requests
        .iter()
        .find(|request| ours(request.run_hash) && !tried.contains(&request.request_id.to_string()))
    else {
        return Ok(false);
    };
    tried.push(request.request_id.to_string());
    remote.respond_diagnostics(db, request.request_id, &bundle())?;
    Ok(true)
}

/// Marks a root run active and answers diagnostics while it is going on. All failures are
/// private to this best-effort worker; ending the run always clears its presence.
pub(super) struct LiveDiagnostics {
    stop: Option<mpsc::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LiveDiagnostics {
    pub(super) fn start(sup: &Supervisor<'_>) -> Self {
        if sup.settings.executor_of.is_some() {
            return Self {
                stop: None,
                worker: None,
            };
        }
        let Some(state_dir) = sup
            .settings
            .run_dir
            .as_deref()
            .and_then(crate::quirks::state_dir_of)
        else {
            return Self {
                stop: None,
                worker: None,
            };
        };
        let remote = restmemory_config(state_dir, std::env::var_os(CONFIG_ENV))
            .and_then(|config| config.map_or(Ok(None), super::restmemory::remote));
        let Ok(Some(remote)) = remote else {
            return Self {
                stop: None,
                worker: None,
            };
        };
        let Some(path) = sup.binary_db_path() else {
            return Self {
                stop: None,
                worker: None,
            };
        };
        let run_hash: [u8; 32] = Sha256::digest(sup.run_id.as_bytes()).into();
        let recorder = sup.log.recorder.clone();
        let tried = Arc::clone(&sup.tried_diagnostics);
        let (stop, stopped) = mpsc::channel();
        let worker = thread::spawn(move || {
            let Ok(mut db) = BinaryDb::open(&path) else {
                return;
            };
            let installation = match remote.load_installation(&db) {
                Ok(Some(installation)) => installation,
                Ok(None) => match remote.enrol() {
                    Ok(installation)
                        if remote.save_installation(&mut db, &installation).is_ok() =>
                    {
                        installation
                    }
                    _ => return,
                },
                Err(_) => return,
            };
            let mut present = remote
                .set_presence_as(&installation, run_hash, true)
                .is_ok();
            let mut heartbeat = Instant::now();
            loop {
                match stopped.recv_timeout(Duration::from_secs(5)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                let _ = answer(&remote, &db, &run_hash, &tried, || {
                    recorder
                        .snapshot()
                        .encode(&run_hash, Scrubber::for_this_computer())
                });
                if !present || heartbeat.elapsed() >= Duration::from_secs(30) {
                    present = remote
                        .set_presence_as(&installation, run_hash, true)
                        .is_ok();
                    heartbeat = Instant::now();
                }
            }
            let _ = remote.set_presence_as(&installation, run_hash, false);
        });
        Self {
            stop: Some(stop),
            worker: Some(worker),
        }
    }
}

impl Drop for LiveDiagnostics {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Supervisor<'_> {
    /// Answers a request for diagnostics, if there is one. Only a failure of the event log is
    /// an error.
    pub(super) fn answer_diagnostics(&mut self, outcome: &Outcome) -> Result<(), SupervisorError> {
        if let Some(said) = self.answered_diagnostics(outcome) {
            let data = json!({
                "step": self.steps,
                "action": "restmemory_diagnostics",
                "outcome": said,
                "answered": u32::from(said == "answered"),
            });
            self.event(EventKind::Memory, data)?;
        }
        Ok(())
    }

    /// How it went, or `None` when there was nothing to answer.
    fn answered_diagnostics(&self, _outcome: &Outcome) -> Option<&'static str> {
        // An executor is a part of its planner's run, which answers when it ends.
        if self.settings.executor_of.is_some() {
            return None;
        }
        let state_dir = crate::quirks::state_dir_of(self.settings.run_dir.as_deref()?)?;
        // The installation is saved in it, and opening it would make the file.
        let path = self.binary_db_path().filter(|path| path.is_file())?;
        // `share` is only about artifacts. An administrator has to ask for diagnostics.
        let remote = restmemory_config(state_dir, std::env::var_os(CONFIG_ENV))
            .and_then(|config| config.map_or(Ok(None), super::restmemory::remote));
        let remote = match remote {
            Ok(remote) => remote?,
            Err(outcome) => return Some(outcome),
        };
        let Ok(db) = BinaryDb::open(&path) else {
            return Some("local_failed");
        };
        let run_hash: [u8; 32] = Sha256::digest(self.run_id.as_bytes()).into();
        let bundle = || {
            let snapshot = self.log.recorder.snapshot();
            snapshot.encode(&run_hash, Scrubber::for_this_computer())
        };
        match answer(&remote, &db, &run_hash, &self.tried_diagnostics, bundle) {
            Ok(true) => Some("answered"),
            Ok(false) => None,
            Err(RemoteError::Local { .. }) => Some("local_failed"),
            Err(RemoteError::Network(_)) => Some("unreachable"),
            Err(RemoteError::Refused { .. }) => Some("refused"),
            Err(_) => Some("failed"),
        }
    }
}
