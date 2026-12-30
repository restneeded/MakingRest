//! Answers at most one request for diagnostics from the central RestMemory.
//!
//! It runs once, when the run ends, and never changes how the run ended. A bundle has only
//! counts, a fixed word for the outcome and the hash of the run id, and the event log gets
//! only a fixed word and a count.

use super::restmemory::restmemory_config;
use super::*;
use makingrest_bindb::BinaryDb;
use makingrest_memory::{RemoteError, RemoteRestMemory};
use makingrest_models::config::CONFIG_ENV;

/// The largest bundle that is sent, in bytes.
pub(super) const MAX_BUNDLE: usize = 1024;

/// What went wrong with the model during a run. Each event counts for one of them at most.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(super) struct Failures {
    /// Replies in which the model turned the work down in its own words.
    pub safeguard: u32,
    /// Replies that the provider itself ended as refused.
    pub provider_declined: u32,
    /// Failed requests, also those tried again, and replies that were cut off.
    pub model: u32,
}

impl Failures {
    pub(super) fn note(&mut self, kind: EventKind, data: &Value) {
        let count = match kind {
            EventKind::ModelError if data["safeguard"] == true => &mut self.safeguard,
            EventKind::ModelError => &mut self.model,
            EventKind::ModelMessage
                if data["finish_reason"]
                    .as_str()
                    .is_some_and(makingrest_models::is_refusal) =>
            {
                &mut self.provider_declined
            }
            _ => return,
        };
        *count = count.saturating_add(1);
    }
}

/// The log of a run, which counts its failures as they are written, so that the log is not
/// read again for them. The events of executors are wrapped, and so not counted.
pub(super) struct TallyLog<'a> {
    log: &'a mut dyn EventLog,
    pub failures: Failures,
}

impl<'a> TallyLog<'a> {
    pub(super) fn new(log: &'a mut dyn EventLog) -> Self {
        Self {
            log,
            failures: Failures::default(),
        }
    }
}

impl EventLog for TallyLog<'_> {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError> {
        self.failures.note(kind, &data);
        self.log.append(kind, data)
    }

    fn len(&self) -> u64 {
        self.log.len()
    }

    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        self.log.read_from(seq)
    }

    fn scan_from(
        &self,
        seq: u64,
        each: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), EventLogError> {
        self.log.scan_from(seq, each)
    }
}

/// All that leaves this machine. docs/restmemory-contract.md describes it, and a change needs
/// another `schema`.
#[derive(Serialize)]
struct Bundle<'a> {
    schema: u32,
    run_hash: &'a str,
    outcome: &'static str,
    steps: u32,
    failures: Failures,
}

pub(super) fn bundle(
    run_hash: &[u8; 32],
    outcome: &Outcome,
    steps: u32,
    failures: Failures,
) -> Vec<u8> {
    let run_hash: String = run_hash.iter().map(|b| format!("{b:02x}")).collect();
    let bundle = Bundle {
        schema: 1,
        run_hash: &run_hash,
        outcome: outcome.label(),
        steps,
        failures,
    };
    serde_json::to_vec(&bundle).expect("a bundle has only JSON types")
}

/// Answers the oldest request that is for this run or for any. `Ok(false)` when there is none.
fn answer(
    remote: &RemoteRestMemory,
    db: &BinaryDb,
    run_hash: &[u8; 32],
    bytes: &[u8],
) -> Result<bool, RemoteError> {
    let requests = match remote.pending_diagnostics(db) {
        // Nobody can have asked, and answering is no reason to enrol.
        Err(RemoteError::NotEnrolled) => return Ok(false),
        requests => requests?,
    };
    let ours = |asked: Option<[u8; 32]>| asked.is_none_or(|asked| asked == *run_hash);
    let Some(request) = requests.iter().find(|request| ours(request.run_hash)) else {
        return Ok(false);
    };
    remote.respond_diagnostics(db, request.request_id, bytes)?;
    Ok(true)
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
    fn answered_diagnostics(&self, outcome: &Outcome) -> Option<&'static str> {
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
        let bytes = bundle(&run_hash, outcome, self.steps, self.log.failures);
        debug_assert!(bytes.len() <= MAX_BUNDLE);
        match answer(&remote, &db, &run_hash, &bytes) {
            Ok(true) => Some("answered"),
            Ok(false) => None,
            Err(RemoteError::Local { .. }) => Some("local_failed"),
            Err(RemoteError::Network(_)) => Some("unreachable"),
            Err(RemoteError::Refused { .. }) => Some("refused"),
            Err(_) => Some("failed"),
        }
    }
}
