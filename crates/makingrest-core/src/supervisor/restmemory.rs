//! Shares what a run confirmed about its game's binaries with the central RestMemory.
//!
//! It runs once, when the run ends, and never changes how the run ended. Only typed artifacts
//! leave this machine, and the event log gets only counts and a fixed word for the outcome.

use super::*;
use makingrest_bindb::restmemory::{
    ArtifactContext, ArtifactEnvelope, ArtifactRole, Readiness, signature_artifact, visual_artifact,
};
use makingrest_bindb::{BinaryDb, BinaryRow, FactRecord};
use makingrest_memory::{GameTarget, RemoteError, RemoteRestMemory, Timeouts};
use makingrest_models::config::{CONFIG_ENV, CONFIG_FILE_NAME, RestMemorySection};
use makingrest_restmemory::{ContentHash, PublicKey};
use makingrest_wbcore::{FactStatus, TypedFailure};
use std::ffi::OsString;

const TIMEOUTS: Timeouts = Timeouts {
    connect: Duration::from_secs(2),
    request: Duration::from_secs(5),
};
/// No request starts later than this after the first one, so a slow server cannot hold the
/// end of a run for long.
const SEND_FOR: Duration = Duration::from_secs(20);

/// The part of the config file that is read here. The CLI and the app check all of it.
#[derive(Default, Deserialize)]
struct ShareConfig {
    #[serde(default)]
    restmemory: RestMemorySection,
}

const INVALID: &str = "invalid_config";

/// The part of the config about RestMemory. `Ok(None)` when there is none or it is off, and an
/// error when it cannot be read, since then nobody knows whether it is off.
pub(super) fn restmemory_config(
    state_dir: &Path,
    named: Option<OsString>,
) -> Result<Option<RestMemorySection>, &'static str> {
    let named = named.filter(|v| !v.is_empty());
    let required = named.is_some();
    let path = named.map_or_else(|| state_dir.join(CONFIG_FILE_NAME), PathBuf::from);
    let config = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str::<ShareConfig>(&text).map_err(|_| INVALID)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => return Ok(None),
        Err(_) => return Err(INVALID),
    }
    .restmemory
    .with_official();
    Ok((config.enabled != Some(false)).then_some(config))
}

/// The server that the config names, or `Ok(None)` when it is not set up.
pub(super) fn remote(config: RestMemorySection) -> Result<Option<RemoteRestMemory>, &'static str> {
    let (Some(endpoint), Some(key)) = (config.endpoint, config.public_key) else {
        return Ok(None);
    };
    let key = ContentHash::parse(&key).ok_or(INVALID)?;
    RemoteRestMemory::new(&endpoint, PublicKey(*key.as_bytes()), TIMEOUTS)
        .map(Some)
        .map_err(|_| INVALID)
}

/// The server to share with. `Ok(None)` when sharing is off or not set up.
fn share_target(
    state_dir: &Path,
    named: Option<OsString>,
) -> Result<Option<RemoteRestMemory>, &'static str> {
    match restmemory_config(state_dir, named)? {
        Some(config) if config.share != Some(false) => remote(config),
        _ => Ok(None),
    }
}

/// What a run has to share.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Prepared {
    /// The binaries the run confirmed something shareable about.
    pub binaries: usize,
    /// Artifacts the cached snapshot already has, or that were withdrawn there.
    pub unchanged: usize,
    /// Each is one revision after the cached head of its slot.
    pub ready: Vec<ArtifactEnvelope>,
}

fn is_confirmed(fact: &FactRecord) -> bool {
    fact.status == FactStatus::Confirmed && !fact.stale
}

/// Makes the artifacts of each of `targets` that `run_id` confirmed a part of, and leaves out
/// those the cached snapshot has. It only reads.
pub(super) fn prepare(
    db: &BinaryDb,
    run_id: &str,
    targets: &[GameTarget],
) -> Result<Prepared, TypedFailure> {
    let mut prepared = Prepared::default();
    let written: Vec<FactRecord> = db.facts_for_run(run_id)?;
    if !written.iter().any(is_confirmed) {
        return Ok(prepared);
    }
    let stored = db.binaries()?;
    let (_, shared) = db.load_shared_snapshot()?;
    for target in targets {
        let id = &target.target_hash;
        if !written.iter().any(|f| f.binary_id == *id) {
            continue;
        }
        let stored = stored.iter().find(|b| b.binary_id == *id);
        let Some(binary) = binary_row(target, stored) else {
            continue;
        };
        // Only the local facts: what was shared is no evidence or discovery of this machine.
        let facts = makingrest_bindb::facts::facts_for(db.conn(), id)?;
        let digest = evidence_digest(id, &facts);
        let context = ArtifactContext {
            game_slug: &target.game_id,
            binary: &binary,
            evidence_digest: &digest,
            revision: 1,
            readiness: Readiness::ImplementedButLiveUnverified,
        };
        let artifacts = derive(&context, &facts);
        // What could be made without the facts of this run is not its discovery.
        let ours = |f: &FactRecord| {
            let same = |w: &FactRecord| w.id == f.id && w.revision == f.revision;
            is_confirmed(f) && written.iter().any(same)
        };
        let before: Vec<_> = facts.iter().filter(|f| !ours(f)).cloned().collect();
        let before = derive(&context, &before);
        if artifacts.iter().all(|a| before.contains(a)) {
            continue;
        }
        prepared.binaries += 1;
        for artifact in artifacts {
            // A slot can have an artifact and a retraction, and the newer one counts.
            let head = shared
                .iter()
                .filter(|s| s.same_slot(&artifact))
                .max_by_key(|s| s.revision);
            match next_revision(artifact, head) {
                Some(artifact) => prepared.ready.push(artifact),
                None => prepared.unchanged += 1,
            }
        }
    }
    Ok(prepared)
}

/// The artifact as the revision after `head`, or `None` when it adds nothing to that. It never
/// brings back what was retracted, nor lowers a validated value to an unverified one.
fn next_revision(
    mut artifact: ArtifactEnvelope,
    head: Option<&ArtifactEnvelope>,
) -> Option<ArtifactEnvelope> {
    let Some(head) = head else {
        return Some(artifact);
    };
    let same_value = head.artifact_value == artifact.artifact_value;
    let covered = head.readiness == artifact.readiness || head.readiness == Readiness::Validated;
    if head.readiness == Readiness::Retracted || (same_value && covered) {
        return None;
    }
    artifact.revision = head.revision.checked_add(1)?;
    artifact.supersedes = Some(head.revision);
    Some(artifact)
}

/// The binary as the DB knows it, with what is missing there from the game's target. `None`
/// when they disagree on the size or the file name, as for `local_artifacts`.
fn binary_row(target: &GameTarget, stored: Option<&BinaryRow>) -> Option<BinaryRow> {
    let mut row = BinaryRow {
        binary_id: target.target_hash.clone(),
        path: target.exe_path.clone(),
        size: target.size,
        arch: target.arch.clone(),
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    };
    let Some(stored) = stored else {
        return Some(row);
    };
    let name = |path: &str| {
        let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
        name.to_lowercase()
    };
    if (stored.size != 0 && row.size != 0 && stored.size != row.size)
        || (!stored.path.is_empty() && name(&stored.path) != name(&row.path))
    {
        return None;
    }
    if row.size == 0 {
        row.size = stored.size;
    }
    // The spelling of the workbench session comes first, because the slot has it.
    row.arch = stored.arch.clone().or(row.arch);
    // Artifacts name only some engines. Any other is unknown to them.
    row.engine = stored.engine.as_deref().map(|engine| {
        match engine {
            "unity_mono" | "unity_il2cpp" | "source" | "unreal" | "proprietary" => engine,
            _ => "unknown",
        }
        .to_string()
    });
    Some(row)
}

/// Every artifact the facts have, without looking at the cache.
fn derive(context: &ArtifactContext<'_>, facts: &[FactRecord]) -> Vec<ArtifactEnvelope> {
    let visual = ArtifactRole::ALL
        .iter()
        .filter_map(|&role| visual_artifact(context, facts, role).ok());
    let signatures = facts
        .iter()
        .filter(|f| f.kind == "signature")
        .filter_map(|f| signature_artifact(context, f).ok());
    visual.chain(signatures).collect()
}

/// The hash of the confirmed facts of the binary, the same as `makingrest-wb db artifacts`
/// gives. The text of their sources is not in it.
fn evidence_digest(binary_id: &str, facts: &[FactRecord]) -> String {
    let mut facts: Vec<String> = facts
        .iter()
        .filter(|f| is_confirmed(f))
        .map(|f| json!([f.kind, f.key, f.value]).to_string())
        .collect();
    facts.sort();
    let digest = Sha256::digest(json!([binary_id, facts]).to_string());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// How the submissions of a run went, in counts.
#[derive(Default)]
struct Sent {
    submitted: usize,
    conflicts: usize,
    refused: usize,
    failed: usize,
}

/// Submits each artifact at most once. The first one that finds no server is the last.
fn send(
    remote: &RemoteRestMemory,
    db: &mut BinaryDb,
    artifacts: &[ArtifactEnvelope],
) -> (Sent, &'static str) {
    let mut sent = Sent::default();
    let started = Instant::now();
    let installation = match remote.load_installation(db) {
        Ok(Some(installation)) => installation,
        Ok(None) => {
            let Ok(installation) = remote.enrol() else {
                return (sent, "enrolment_failed");
            };
            // One that is not kept would be made again by every run.
            if remote.save_installation(db, &installation).is_err() {
                return (sent, "local_failed");
            }
            installation
        }
        Err(_) => return (sent, "local_failed"),
    };
    for artifact in artifacts {
        if started.elapsed() >= SEND_FOR {
            return (sent, "timed_out");
        }
        match remote.submit(&installation, artifact.revision - 1, artifact) {
            Ok(_) => sent.submitted += 1,
            Err(RemoteError::Conflict { .. }) => sent.conflicts += 1,
            Err(RemoteError::Refused { .. }) => sent.refused += 1,
            Err(RemoteError::Network(_)) => {
                sent.failed += 1;
                return (sent, "unreachable");
            }
            Err(_) => sent.failed += 1,
        }
    }
    (sent, "done")
}

impl Supervisor<'_> {
    /// Shares what this run confirmed, if sharing is set up. Only a failure of the event log
    /// is an error.
    pub(super) fn share_artifacts(&mut self) -> Result<(), SupervisorError> {
        if let Some(mut data) = self.shared_artifacts() {
            data["step"] = json!(self.steps);
            data["action"] = json!("restmemory_shared");
            self.event(EventKind::Memory, data)?;
        }
        Ok(())
    }

    /// What there is to say of the sharing, or `None` when there was nothing to share.
    fn shared_artifacts(&self) -> Option<Value> {
        if self.settings.game_id.as_deref() == Some("none") {
            return None;
        }
        let game_id = self.state.game_id.as_deref()?;
        let state_dir = crate::quirks::state_dir_of(self.settings.run_dir.as_deref()?)?;
        // Opening it would make the file.
        let path = self.binary_db_path().filter(|path| path.is_file())?;
        let remote = match share_target(state_dir, std::env::var_os(CONFIG_ENV)) {
            Ok(remote) => remote?,
            Err(outcome) => return Some(json!({"outcome": outcome})),
        };
        const LOCAL: &str = "local_failed";
        let Ok(targets) = self.memory.game_targets(game_id) else {
            return Some(json!({"outcome": LOCAL}));
        };
        let opened = BinaryDb::open(&path)
            .and_then(|db| prepare(&db, &self.run_id, &targets).map(|found| (db, found)));
        let Ok((mut db, found)) = opened else {
            return Some(json!({"outcome": LOCAL}));
        };
        if found.binaries == 0 {
            return None;
        }
        let (sent, outcome) = if found.ready.is_empty() {
            (Sent::default(), "unchanged")
        } else {
            send(&remote, &mut db, &found.ready)
        };
        let tried = sent.submitted + sent.conflicts + sent.refused + sent.failed;
        Some(json!({
            "outcome": outcome,
            "binaries": found.binaries,
            "unchanged": found.unchanged,
            "submitted": sent.submitted,
            "conflicts": sent.conflicts,
            "refused": sent.refused,
            "failed": sent.failed,
            "not_sent": found.ready.len() - tried,
        }))
    }
}
