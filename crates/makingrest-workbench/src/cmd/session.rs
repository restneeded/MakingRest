//! `makingrest-wb session init|attach|show`

use crate::cmd::backend;
use crate::common;
use crate::remote_target::{LocalCopy, RemoteGame, local_copy};
use clap::Subcommand;
use makingrest_bindb::BinaryRow;
use makingrest_target::{find_target, probe_admin, probe_anti_cheat, probe_process};
use makingrest_wbcore::runtime_driver::RUNTIME_DRIVER_ENV;
use makingrest_wbcore::taxonomy::{
    AdminStatus, AntiCheatClass, Confidence, EngineFamily, Fact, FactStatus,
};
use makingrest_wbcore::{
    BinaryInfo, Mode, ProcessInfo, ProviderId, TypedFailure, WbResult, WorkbenchSession, now_ms,
};
use serde_json::json;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum SessionCmd {
    /// Create or update the session for a target pid, image name, or binary path.
    Init {
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        binary: Option<PathBuf>,
        #[arg(long)]
        mode: Option<String>,
    },
    /// Attach the session to a new pid (relaunch/attach) and verify the binary hash.
    Attach {
        #[arg(long)]
        pid: u32,
    },
    /// Print the current session.
    Show,
}

pub fn run(cmd: SessionCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        SessionCmd::Init {
            pid,
            name,
            binary,
            mode,
        } => {
            let mut session =
                common::load_session()?.unwrap_or_else(|| WorkbenchSession::new(Mode::External));
            let mode_text = mode
                .or_else(|| std::env::var("MAKINGREST_MODE").ok())
                .or_else(|| (session.mode != Mode::External).then(|| session.mode.to_string()));
            if let Some(text) = mode_text {
                session.mode = text.parse().map_err(|e| {
                    TypedFailure::invalid_argument(e, "use external, internal, or dma")
                })?;
            }

            // A DMA pid is not one of this machine's, so the file identifies the process and
            // the DMA root confirms it.
            let dma_pid = pid.filter(|_| session.mode == Mode::Dma);
            let mut binary = binary;
            if session.mode == Mode::Dma {
                if pid.is_none() && name.is_some() {
                    return Err(backend::dma_needs_pid());
                }
                if pid.is_some() && binary.is_none() {
                    binary = RemoteGame::declared("")
                        .map(|game| game.exe().into())
                        .or_else(|| session.binary.as_ref().map(|b| b.path.clone().into()));
                }
            }

            if pid.is_none() && name.is_none() && binary.is_some() {
                // Switching from a live target to a file target must not retain its PID.
                session.process = None;
                session.root_kind = "file".into();
            }

            let mut target_proc_pid = pid.filter(|_| dma_pid.is_none());
            let mut image_path: Option<String> = None;
            let mut arch: Option<String> = None;
            let mut image_base: Option<u64> = None;
            let mut pe_timestamp: Option<u32> = None;
            let mut size = 0u64;
            let mut binary_id: Option<String> = None;
            let mut copy = None;

            if let Some(pid) = target_proc_pid {
                let target = probe_process(pid)?;
                session.set_process(ProcessInfo {
                    pid: target.pid,
                    name: target.name.clone(),
                    start_time: target.start_time,
                    arch: Some(target.arch.clone()),
                });
                image_path = Some(target.image_path);
                arch = Some(target.arch);
                image_base = target.image_base;
                pe_timestamp = target.pe_timestamp;
                size = target.size;
                binary_id = Some(target.binary_id);
            } else if let Some(name) = &name {
                let target = find_target(name)?;
                target_proc_pid = Some(target.pid);
                session.set_process(ProcessInfo {
                    pid: target.pid,
                    name: target.name.clone(),
                    start_time: target.start_time,
                    arch: Some(target.arch.clone()),
                });
                image_path = Some(target.image_path);
                arch = Some(target.arch);
                image_base = target.image_base;
                pe_timestamp = target.pe_timestamp;
                size = target.size;
                binary_id = Some(target.binary_id);
            } else if let Some(path) = &binary {
                let source = local_copy(path)?;
                let path = &source.file;
                if !path.is_file() {
                    return Err(TypedFailure::new(
                        "FileReadFailed",
                        format!("binary {} does not exist", path.display()),
                        "pass a readable game executable or DLL",
                    ));
                }
                let id = makingrest_wbcore::BinaryId::of_file(path).map_err(|e| {
                    TypedFailure::new(
                        "HashFailed",
                        format!("could not hash {}: {e}", path.display()),
                        "check file permissions",
                    )
                })?;
                binary_id = Some(id.0);
                // The copy is only read: the session is on the file it was made from.
                image_path = Some(source.origin.to_string_lossy().into_owned());
                copy = source.is_copy().then(|| source.file.clone());
                size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                if let Ok(report) = makingrest_static::inspect(path) {
                    arch = Some(report.arch);
                    image_base = Some(report.image_base);
                    pe_timestamp = Some(report.timestamp);
                }
            } else if session.binary.is_none() && dma_pid.is_none() {
                return Err(TypedFailure::invalid_argument(
                    "no target was given",
                    "pass --pid <pid>, --name <exe>, or --binary <path>",
                ));
            }

            if let Some(pid) = dma_pid {
                let binary = binary_id.as_ref().map(|sha| BinaryInfo {
                    path: image_path.clone().unwrap_or_default(),
                    sha256: sha.clone(),
                    size,
                    arch: arch.clone(),
                    image_base,
                    pe_timestamp,
                });
                session.set_process(backend::dma_process(pid, binary.as_ref())?);
                session.root_kind = "dma".into();
            }

            if let Some(sha) = binary_id.clone() {
                let parsed_arch = arch.clone();
                let row_path = if copy.is_some() {
                    // Already a full path, on the paired machine.
                    image_path.clone().unwrap_or_default()
                } else {
                    common::stored_path(image_path.as_deref().unwrap_or_default())
                };
                // Before the rows below register this binary at the path of the older one.
                let mut source = LocalCopy::local(std::path::Path::new(&row_path));
                if let Some(copy) = copy {
                    source.file = copy;
                }
                common::relocate_signatures(&source, &sha);
                if session.binary.as_ref().is_some_and(|b| b.sha256 != sha) {
                    // What was learned about the previous binary says nothing about this one.
                    session.engine = Fact::inferred(EngineFamily::Unknown);
                    session.anti_cheat = Fact::inferred(AntiCheatClass::Unknown);
                }
                session.set_binary(BinaryInfo {
                    path: image_path.clone().unwrap_or_default(),
                    sha256: sha.clone(),
                    size,
                    arch: arch.clone(),
                    image_base,
                    pe_timestamp,
                });
                session.root_kind = if dma_pid.is_some() {
                    "dma".into()
                } else if session.process.is_some() {
                    "process".into()
                } else {
                    "file".into()
                };

                // Anti-cheat probe (only when a process is attached).
                if let Some(pid) = target_proc_pid {
                    match probe_anti_cheat(pid) {
                        Ok(obs) => {
                            session.anti_cheat = Fact {
                                value: obs.class,
                                status: FactStatus::Observed,
                                confidence: Confidence::Low,
                                evidence: obs.evidence.clone(),
                                source: Some("target-probe".into()),
                                updated_at: now_ms(),
                            };
                            let mut db = common::open_db()?;
                            db.upsert_binary(&BinaryRow {
                                binary_id: sha.clone(),
                                path: row_path.clone(),
                                size,
                                arch: parsed_arch.clone(),
                                image_base,
                                pe_timestamp,
                                engine: None,
                                anti_cheat: Some(obs.class.as_str().to_string()),
                                first_seen: now_ms(),
                                updated_at: now_ms(),
                            })?;
                            let _ = common::record_fact(
                                &mut db,
                                &sha,
                                "anti_cheat",
                                "class",
                                json!({
                                    "class": obs.class.as_str(),
                                    "labels": obs.labels,
                                    "protected": obs.protected,
                                    "evidence": obs.evidence,
                                }),
                                FactStatus::Observed,
                                Confidence::Low,
                                Some("target probe".into()),
                            )?;
                        }
                        Err(e) => {
                            // An anti-cheat probe failure never fails session init.
                            let _ = e;
                        }
                    }
                }
                if session.process.is_some()
                    && let Ok(admin) = probe_admin()
                {
                    session.admin = Fact {
                        value: if admin.elevated {
                            AdminStatus::Elevated
                        } else {
                            AdminStatus::Standard
                        },
                        status: FactStatus::Observed,
                        confidence: Confidence::High,
                        evidence: vec![format!("integrity {}", admin.integrity)],
                        source: Some("target-probe".into()),
                        updated_at: now_ms(),
                    };
                }

                // Engine family comes from the binary DB, keyed by hash; Unknown is normal.
                let db = common::open_db()?;
                if let Some(fact) = db.find_fact(&sha, "engine", "family")? {
                    let family = fact
                        .value
                        .get("family")
                        .and_then(|v| v.as_str())
                        .map(EngineFamily::parse)
                        .unwrap_or(EngineFamily::Unknown);
                    session.engine = Fact {
                        value: family,
                        status: fact.status,
                        confidence: fact.confidence,
                        evidence: vec![format!("binary DB fact {}", fact.id)],
                        source: fact
                            .sources
                            .first()
                            .map(|s| format!("{}@{}", s.tool, s.version)),
                        updated_at: fact.updated_at,
                    };
                }
                if session.anti_cheat.value == AntiCheatClass::Unknown {
                    // leave Unknown: it is the normal default, not an error
                }
                let engine_str = match session.engine.value {
                    EngineFamily::Unknown => None,
                    ref other => Some(other.as_str().to_string()),
                };
                db.upsert_binary(&BinaryRow {
                    binary_id: sha,
                    path: row_path,
                    size,
                    arch,
                    image_base,
                    pe_timestamp,
                    engine: engine_str,
                    anti_cheat: None,
                    first_seen: now_ms(),
                    updated_at: now_ms(),
                })?;
            }
            select_runtime_driver_bridge(&mut session)?;
            session.touch();
            common::save_session(&mut session)?;
            common::print_json(&session)?;
            Ok(ExitCode::SUCCESS)
        }
        SessionCmd::Attach { pid } => {
            let mut session = common::require_session()?;
            if session.mode == Mode::Dma {
                session.set_process(backend::dma_process(pid, session.binary.as_ref())?);
                session.root_kind = "dma".into();
                session.touch();
                common::save_session(&mut session)?;
                common::print_json(&session)?;
                return Ok(ExitCode::SUCCESS);
            }
            let target = probe_process(pid)?;
            if let Some(binary) = &session.binary
                && binary.sha256 != target.binary_id
            {
                return Err(TypedFailure::binary_changed(
                    &binary.sha256,
                    &target.binary_id,
                ));
            }
            session.set_process(ProcessInfo {
                pid: target.pid,
                name: target.name,
                start_time: target.start_time,
                arch: Some(target.arch),
            });
            session.root_kind = "process".into();
            select_runtime_driver_bridge(&mut session)?;
            session.touch();
            common::save_session(&mut session)?;
            common::print_json(&session)?;
            Ok(ExitCode::SUCCESS)
        }
        SessionCmd::Show => {
            let session = common::require_session()?;
            common::print_json(&session)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The streamed external scaffold reads through the workbench rather than the generated EXE.
/// Ironshield therefore selects the run's bridge as part of attaching, with no process fallback.
fn select_runtime_driver_bridge(session: &mut WorkbenchSession) -> WbResult<()> {
    if session.mode == Mode::External
        && session.process.is_some()
        && std::env::var(RUNTIME_DRIVER_ENV).as_deref() == Ok("ironshield")
    {
        session.select_provider(ProviderId::ConfiguredBridge)?;
    }
    Ok(())
}
