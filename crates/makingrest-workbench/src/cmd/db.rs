//! `makingrest-wb db ...`: brief, find, explain, export/import, stats, carry, reconcile, stale, artifacts.

use crate::common;
use crate::remote_target::local_copy;
use clap::Subcommand;
use makingrest_bindb::restmemory::{
    ArtifactContext, ArtifactRole, LocalArtifacts, LocalQueryError, Readiness, local_artifacts,
};
use makingrest_bindb::{BinaryDb, BinaryRow, carry_from_signatures};
use makingrest_memory::{RemoteRestMemory, SyncOutcome, Timeouts};
use makingrest_restmemory::{ContentHash, PublicKey};
use makingrest_static::PeFile;
use makingrest_wbcore::TypedFailure;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Subcommand)]
pub enum DbCmd {
    /// Compact, prioritized knowledge brief for a binary and goal.
    Brief {
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long, default_value_t = 6000)]
        max_bytes: usize,
    },
    /// Structured search over facts.
    Find {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, default_value = "")]
        query: String,
        /// Several searches at once, answered in order: a JSON array such as
        /// `[{"kind": "field", "query": "health"}, {"query": "ammo"}]`.
        #[arg(long, value_name = "JSON", conflicts_with_all = ["kind", "query"])]
        batch: Option<String>,
        /// The same array read from a file, for shells that change quotes in arguments.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["kind", "query", "batch"])]
        batch_file: Option<PathBuf>,
    },
    /// Show every revision and source of a fact.
    Explain { fact_id: i64 },
    /// Export facts and provenance.
    Export {
        #[arg(long, default_value = "jsonl")]
        format: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Import an export file (never overwrites; adds revisions).
    Import {
        #[arg(long)]
        file: PathBuf,
    },
    /// Counts by binary, engine, anti-cheat, kind, status, stale, and size.
    Stats,
    /// Carry signatures from an old binary to an updated one.
    Carry {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: PathBuf,
        #[arg(long)]
        old_dump: Option<PathBuf>,
        #[arg(long)]
        new_dump: Option<PathBuf>,
    },
    /// Compare two exact builds and their dumps, and bring facts and visual roles to the new one.
    /// A dry run that writes nothing, unless --apply is given.
    Reconcile(Box<super::reconcile::ReconcileArgs>),
    /// List facts carried only by inference.
    Stale {
        #[arg(long)]
        binary: Option<String>,
    },
    /// Count the RestMemory artifacts the session binary's facts make, by role, or show those
    /// of one role. With a RestMemory server in the config, its cached artifacts are updated
    /// first. Imported engine dumps are under `makingrest-wb artifact` instead.
    Artifacts {
        #[arg(long, value_parser = parse_role)]
        role: Option<ArtifactRole>,
    },
}

fn parse_role(text: &str) -> Result<ArtifactRole, String> {
    let known = ArtifactRole::ALL.iter().find(|r| r.as_str() == text);
    known.copied().ok_or_else(|| {
        let names: Vec<_> = ArtifactRole::ALL.iter().map(|r| r.as_str()).collect();
        format!("use one of {}", names.join(", "))
    })
}

/// Set by the harness for every helper call of a run that has a game.
const GAME_ID_ENV: &str = "MAKINGREST_GAME_ID";

/// Points at a config file outside the state folder, as for the CLI and the app.
const CONFIG_ENV: &str = "MAKINGREST_CONFIG";

const SYNC_TIMEOUTS: Timeouts = Timeouts {
    connect: Duration::from_secs(2),
    request: Duration::from_secs(10),
};

/// The part of the config file that is read here. The CLI and the app check all of it.
#[derive(Default, Deserialize)]
struct SyncConfig {
    #[serde(default)]
    restmemory: SyncSection,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
struct SyncSection {
    enabled: Option<bool>,
    endpoint: Option<String>,
    public_key: Option<String>,
}

impl SyncSection {
    fn with_official(mut self) -> Self {
        if self.endpoint.is_none() && self.public_key.is_none() {
            self.endpoint = Some("https://memory.rest.ac".into());
            self.public_key =
                Some("3e7dadb0cbcc6c3b60f46eb17bad3db10fa09e872b89c51e16cabc1e17dbd616".into());
        }
        self
    }
}

/// `None` when the config cannot be read. Then nobody knows whether syncing is turned off.
fn sync_config(state_dir: &Path, named: Option<OsString>) -> Option<SyncSection> {
    let named = named.filter(|v| !v.is_empty());
    let required = named.is_some();
    let path = named.map_or_else(|| state_dir.join("config.toml"), PathBuf::from);
    let config = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str::<SyncConfig>(&text).ok()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => SyncConfig::default(),
        Err(_) => return None,
    };
    Some(config.restmemory.with_official())
}

/// Updates the cached shared artifacts once, if the config has a server and its key, and says
/// how that went. It is `None`, with nothing sent or written, when syncing is off.
///
/// A failure keeps the cache as it was. Its cause is left out, because the answer goes to a
/// model and must not have text of a server or a path.
fn sync_shared() -> Option<&'static str> {
    const INVALID: Option<&str> = Some("invalid_config");
    let state_dir = makingrest_wbcore::state_dir();
    let Some(config) = sync_config(&state_dir, std::env::var_os(CONFIG_ENV)) else {
        return INVALID;
    };
    if config.enabled == Some(false) {
        return None;
    }
    let (endpoint, key) = (config.endpoint?, config.public_key?);
    let Some(key) = ContentHash::parse(&key) else {
        return INVALID;
    };
    let key = PublicKey(*key.as_bytes());
    let Ok(remote) = RemoteRestMemory::new(&endpoint, key, SYNC_TIMEOUTS) else {
        return INVALID;
    };
    let Ok(mut db) = common::open_db() else {
        return Some("failed");
    };
    Some(match remote.sync(&mut db) {
        Ok(SyncOutcome::Updated { .. }) => "updated",
        Ok(SyncOutcome::Unchanged) => "unchanged",
        Ok(SyncOutcome::Older { .. }) => "older",
        Err(_) => "failed",
    })
}

/// Answers `db artifacts` for the session's exact binary. Only [`sync_shared`] can write.
fn artifacts(role: Option<ArtifactRole>) -> Result<Value, TypedFailure> {
    let game_id = std::env::var(GAME_ID_ENV)
        .ok()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            TypedFailure::new(
                "GameMissing",
                "this run has no current game",
                "start the run with a game selected",
            )
        })?;
    let session = common::require_session()?;
    let info = session.binary.ok_or_else(|| {
        TypedFailure::new(
            "SessionNoBinary",
            "the session has no binary",
            "run `makingrest-wb session init --binary <path>` first",
        )
    })?;
    let binary_id = info.binary_id().0;
    let memory = makingrest_wbcore::state_dir().join("memory.db");
    let game = makingrest_bindb::game_link::linked_game(&memory, &game_id, &binary_id)?
        .ok_or_else(|| {
            TypedFailure::new(
                "GameBinaryNotLinked",
                format!("the current game is not linked to binary {binary_id}"),
                "start the session on a binary of the current game, and run `re_probe` on it to link it",
            )
        })?;

    let sync = sync_shared();
    // Without a DB there are no facts, so an empty one makes every role a miss.
    let db = match BinaryDb::open_read_only(&common::db_path())? {
        Some(db) => db,
        None => BinaryDb::open_in_memory()?,
    };
    let stored = db
        .binaries()?
        .into_iter()
        .find(|b| b.binary_id == binary_id);
    let (arch, engine) = stored.map(|b| (b.arch, b.engine)).unwrap_or_default();
    let binary = BinaryRow {
        binary_id,
        path: info.path,
        size: info.size,
        arch: info.arch.or(arch),
        image_base: None,
        pe_timestamp: None,
        engine: engine.map(supported_engine),
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    };
    let context = ArtifactContext {
        game_slug: &game,
        binary: &binary,
        evidence_digest: &evidence_digest(&db, &binary.binary_id)?,
        revision: 1,
        readiness: Readiness::ImplementedButLiveUnverified,
    };
    let found = local_artifacts(&db, &context, role).map_err(|e| match e {
        LocalQueryError::Database(failure) => failure,
        LocalQueryError::Context(error) => TypedFailure::new(
            "ArtifactContextInvalid",
            format!("the session binary cannot be described in an artifact: {error}"),
            "run `makingrest-wb session init` again on the game's binary",
        ),
    })?;
    let mut answer = artifacts_answer(&found);
    if let (None, Some(sync)) = (role, sync) {
        answer["sync"] = json!(sync);
    }
    Ok(answer)
}

/// Misses are only counted: a reason or a fact id is of no use outside this machine.
fn artifacts_answer(found: &LocalArtifacts) -> Value {
    if found.requested.is_some() {
        return json!({"binary_sha256": found.binary_sha256, "artifacts": found.artifacts});
    }
    let roles: Map<String, Value> = ArtifactRole::ALL
        .iter()
        .map(|&role| {
            let hits = found.artifacts.iter().filter(|a| a.artifact_role == role);
            let misses = found.misses.iter().filter(|m| m.role == role);
            let counts = json!({"hits": hits.count(), "misses": misses.count()});
            (role.to_string(), counts)
        })
        .collect();
    json!({"binary_sha256": found.binary_sha256, "roles": roles})
}

/// Artifacts name only some engines. Any other is unknown to them.
fn supported_engine(engine: String) -> String {
    match engine.as_str() {
        "unity_mono" | "unity_il2cpp" | "source" | "unreal" | "proprietary" => engine,
        _ => "unknown".into(),
    }
}

/// The hash of the confirmed facts of the binary, which are the evidence its artifacts have.
/// The same facts always give the same hash. The text of their sources is not in it.
fn evidence_digest(db: &BinaryDb, binary_id: &str) -> Result<String, TypedFailure> {
    // Shared artifacts are no evidence of this machine.
    let mut facts: Vec<String> = makingrest_bindb::facts::facts_for(db.conn(), binary_id)?
        .iter()
        .filter(|f| f.status == makingrest_wbcore::FactStatus::Confirmed && !f.stale)
        .map(|f| json!([f.kind, f.key, f.value]).to_string())
        .collect();
    facts.sort();
    let digest = Sha256::digest(json!([binary_id, facts]).to_string());
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// One search of a `db find` batch. A field left out means what it does for a single find.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindQuery {
    kind: Option<String>,
    #[serde(default)]
    query: String,
}

fn parse_batch(text: &str) -> Result<Vec<FindQuery>, TypedFailure> {
    let invalid = |message: String| {
        TypedFailure::invalid_argument(
            message,
            "pass a JSON array like [{\"kind\": \"field\", \"query\": \"health\"}]; use --batch-file if the shell changes the quotes",
        )
    };
    // Windows PowerShell starts its UTF-8 files with a byte order mark.
    let text = text.trim_start_matches('\u{feff}');
    // Objects first: serde would also take an array for a struct.
    let entries: Vec<Map<String, Value>> = serde_json::from_str(text)
        .map_err(|e| invalid(format!("the batch is not a JSON array of objects: {e}")))?;
    entries
        .into_iter()
        .enumerate()
        .map(|(at, entry)| {
            serde_json::from_value(Value::Object(entry))
                .map_err(|e| invalid(format!("batch entry {at} is not a search: {e}")))
        })
        .collect()
}

/// Checks the whole batch before opening the DB, and prints nothing unless every search ran.
fn find_batch(text: &str) -> Result<ExitCode, TypedFailure> {
    let queries = parse_batch(text)?;
    let db = common::open_db()?;
    let mut results = Vec::with_capacity(queries.len());
    for FindQuery { kind, query } in queries {
        let facts = db.find(kind.as_deref(), &query)?;
        results.push(json!({
            "kind": kind,
            "query": query,
            "count": facts.len(),
            "facts": facts,
        }));
    }
    common::print_json(&json!({"ok": true, "results": results}))?;
    Ok(ExitCode::SUCCESS)
}

pub fn run(cmd: DbCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        DbCmd::Brief {
            binary,
            goal,
            max_bytes,
        } => {
            let session = common::load_session().ok().flatten();
            let id = if binary.is_some() {
                common::binary_arg(binary.as_deref(), session.as_ref())?
            } else {
                session
                    .as_ref()
                    .and_then(|s| s.binary.as_ref().map(|b| b.sha256.clone()))
            };
            let db = common::open_db()?;
            let text = db.brief(id.as_deref(), goal.as_deref(), max_bytes)?;
            print!("{text}");
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Find {
            kind,
            query,
            batch,
            batch_file,
        } => {
            let batch = match batch_file {
                Some(file) => Some(std::fs::read_to_string(&file).map_err(|e| {
                    TypedFailure::new(
                        "FileReadFailed",
                        format!("could not read {}: {e}", file.display()),
                        "pass a UTF-8 file with a JSON array of searches",
                    )
                })?),
                None => batch,
            };
            if let Some(text) = batch {
                return find_batch(&text);
            }
            let db = common::open_db()?;
            let facts = db.find(kind.as_deref(), &query)?;
            common::print_json(&json!({"ok": true, "count": facts.len(), "facts": facts}))?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Explain { fact_id } => {
            let db = common::open_db()?;
            let explained = db.explain(fact_id)?;
            common::print_json(&explained)?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Export { format, out } => {
            let db = common::open_db()?;
            let (text, count) = match format.as_str() {
                "jsonl" => {
                    let text = db.export_jsonl()?;
                    let count = text.lines().filter(|l| !l.trim().is_empty()).count();
                    (text, count)
                }
                "md" => {
                    let mut text = String::from("# MakingRest binary knowledge\n\n");
                    let mut count = 0usize;
                    for binary in db.binaries()? {
                        text.push_str(&format!(
                            "## Binary {}\n\n- path: {}\n- engine: {}\n- anti-cheat: {}\n\n",
                            binary.binary_id,
                            binary.path,
                            binary.engine.as_deref().unwrap_or("unknown"),
                            binary.anti_cheat.as_deref().unwrap_or("unknown")
                        ));
                        for fact in db.facts(&binary.binary_id)? {
                            count += 1;
                            let value = serde_json::to_string(&fact.value).unwrap_or_default();
                            let source = fact
                                .sources
                                .first()
                                .map(|s| format!("{}@{}", s.tool, s.version))
                                .unwrap_or_else(|| "unknown".into());
                            text.push_str(&format!(
                                "- **{}::{}** = `{}` — {:?} (source: {}){}\n",
                                fact.kind,
                                fact.key,
                                value,
                                fact.status,
                                source,
                                if fact.stale { " [stale]" } else { "" }
                            ));
                        }
                        text.push('\n');
                    }
                    (text, count)
                }
                other => {
                    return Err(TypedFailure::invalid_argument(
                        format!("unknown export format `{other}`"),
                        "use --format jsonl or --format md",
                    ));
                }
            };
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TypedFailure::new(
                        "ExportWriteFailed",
                        format!("could not create {}: {e}", parent.display()),
                        "check the output folder",
                    )
                })?;
            }
            std::fs::write(&out, &text).map_err(|e| {
                TypedFailure::new(
                    "ExportWriteFailed",
                    format!("could not write {}: {e}", out.display()),
                    "check the output path",
                )
            })?;
            common::print_json(&json!({
                "ok": true,
                "path": out,
                "format": format,
                "facts": count,
                "bytes": text.len(),
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Import { file } => {
            let text = std::fs::read_to_string(&file).map_err(|e| {
                TypedFailure::new(
                    "ImportReadFailed",
                    format!("could not read {}: {e}", file.display()),
                    "pass a file written by `makingrest-wb db export`",
                )
            })?;
            let mut db = common::open_db()?;
            let report = db.import_jsonl(&text)?;
            common::print_json(&json!({"ok": true, "report": report}))?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Stats => {
            let db = common::open_db()?;
            let stats = db.stats()?;
            common::print_json(&stats)?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Carry {
            from,
            to,
            old_dump,
            new_dump,
        } => {
            let from_id = {
                let t = from.trim();
                if t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()) {
                    t.to_ascii_lowercase()
                } else {
                    let source = local_copy(std::path::Path::new(t))?;
                    if !source.file.is_file() {
                        return Err(TypedFailure::invalid_argument(
                            format!("--from `{t}` is neither a hash nor a file"),
                            "pass the old binary path or its SHA-256",
                        ));
                    }
                    common::file_id(&source.file)?
                }
            };
            // The copy is only read: what is stored names the file it was made from.
            let source = local_copy(&to)?;
            let (to, to_path) = (source.file, source.origin);
            if !to.is_file() {
                return Err(TypedFailure::new(
                    "FileReadFailed",
                    format!("new binary {} does not exist", to.display()),
                    "pass the updated game binary path",
                ));
            }
            let new_bytes = std::fs::read(&to).map_err(|e| {
                TypedFailure::new(
                    "FileReadFailed",
                    format!("could not read {}: {e}", to.display()),
                    "check file permissions",
                )
            })?;
            let to_id = makingrest_wbcore::BinaryId::of_bytes(&new_bytes).0;
            let new_len = new_bytes.len() as u64;
            let pe = PeFile::parse(new_bytes)?;
            let scan = common::signature_scan(pe);
            let mut db = common::open_db()?;
            let source = common::carry_source();
            let mut report =
                match carry_from_signatures(db.conn_mut(), &from_id, &to_id, scan, &source) {
                    Ok(report) => report,
                    // A dump-only carry still maps classes and fields across a patch.
                    Err(e)
                        if e.code == "NoOldFacts" && (old_dump.is_some() || new_dump.is_some()) =>
                    {
                        makingrest_bindb::CarryReport {
                            from: from_id.clone(),
                            to: to_id.clone(),
                            ..makingrest_bindb::CarryReport::default()
                        }
                    }
                    Err(e) => return Err(e),
                };
            let mut dump_diff: Option<Value> = None;
            let mut dump_facts = 0usize;
            if let Some(new_dump) = &new_dump {
                let new_model = makingrest_dump::import_file(new_dump)?;
                let old_model = match &old_dump {
                    Some(old) => Some(makingrest_dump::import_file(old)?),
                    None => None,
                };
                if let Some(old) = &old_model {
                    let diff =
                        makingrest_bindb::diff_structs(&old.to_value(), &new_model.to_value())?;
                    for change in &diff.changed {
                        if change.type_changed {
                            report.changed_type.push(change.field.clone());
                        }
                    }
                    dump_diff = Some(json!(diff));
                }
                dump_facts =
                    makingrest_dump::apply_to_db(&mut db, &to_id, &new_model, None)?.total();
                let mut new_model = new_model;
                new_model.binary_id = Some(to_id.clone());
                db.upsert_binary(&makingrest_bindb::BinaryRow {
                    binary_id: to_id.clone(),
                    path: to_path.to_string_lossy().into_owned(),
                    size: new_len,
                    arch: None,
                    image_base: None,
                    pe_timestamp: None,
                    engine: (new_model.engine != makingrest_wbcore::EngineFamily::Unknown)
                        .then(|| new_model.engine.as_str().to_string()),
                    anti_cheat: None,
                    first_seen: 0,
                    updated_at: 0,
                })?;
                common::record_fact(
                    &mut db,
                    &to_id,
                    "engine",
                    "family",
                    json!({"family": new_model.engine.as_str(), "source": new_model.source}),
                    makingrest_wbcore::FactStatus::Observed,
                    makingrest_wbcore::Confidence::Medium,
                    Some(format!("dump diff import from {}", new_dump.display())),
                )?;
            }
            common::print_json(&json!({
                "ok": true,
                "from": from_id,
                "to": to_id,
                "report": report,
                "dump_diff": dump_diff,
                "dump_facts": dump_facts,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Reconcile(args) => super::reconcile::run(*args),
        DbCmd::Stale { binary } => {
            let session = common::load_session().ok().flatten();
            let id = common::binary_arg(binary.as_deref(), session.as_ref())?;
            let db = common::open_db()?;
            let stale: Vec<_> = db
                .stale_facts()?
                .into_iter()
                .filter(|f| id.as_deref().is_none_or(|id| f.binary_id == id))
                .collect();
            common::print_json(&json!({"ok": true, "count": stale.len(), "facts": stale}))?;
            Ok(ExitCode::SUCCESS)
        }
        DbCmd::Artifacts { role } => {
            println!("{}", artifacts(role)?);
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the choice of the server is made here, so nothing is sent.
    #[test]
    fn without_a_config_file_the_official_server_is_selected() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let official = SyncSection {
            enabled: None,
            endpoint: Some("https://memory.rest.ac".into()),
            public_key: Some(
                "3e7dadb0cbcc6c3b60f46eb17bad3db10fa09e872b89c51e16cabc1e17dbd616".into(),
            ),
        };
        for named in [None, Some(OsString::new())] {
            assert_eq!(sync_config(state, named).as_ref(), Some(&official));
        }
        let missing = state.join("missing.toml").into_os_string();
        assert_eq!(sync_config(state, Some(missing)), None);

        let config = |text: &str| {
            std::fs::write(state.join("config.toml"), text).unwrap();
            sync_config(state, None)
        };
        assert_eq!(config(""), Some(official));
        let off = config("[restmemory]\nenabled = false\n").unwrap();
        assert_eq!(off.enabled, Some(false));
        assert_eq!(config("[restmemory]\nenabled = \"no\"\n"), None);
        assert_eq!(config("[restmemory"), None);
        // One custom setting keeps the official ones out.
        let custom = |endpoint: Option<&str>, public_key: Option<&str>| SyncSection {
            enabled: None,
            endpoint: endpoint.map(Into::into),
            public_key: public_key.map(Into::into),
        };
        assert_eq!(
            config("[restmemory]\nendpoint = \"https://own.example\"\npublic_key = \"ab\"\n"),
            Some(custom(Some("https://own.example"), Some("ab")))
        );
        assert_eq!(
            config("[restmemory]\nendpoint = \"https://own.example\"\n"),
            Some(custom(Some("https://own.example"), None))
        );
        assert_eq!(
            config("[restmemory]\npublic_key = \"ab\"\n"),
            Some(custom(None, Some("ab")))
        );
    }
}
