//! `makingrest-wb db ...`: brief, find, explain, export/import, stats, carry, stale.

use crate::common;
use clap::Subcommand;
use makingrest_bindb::carry_from_signatures;
use makingrest_static::PeFile;
use makingrest_static::signature::find_all;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Source, TypedFailure};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::ExitCode;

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
    /// List facts carried only by inference.
    Stale {
        #[arg(long)]
        binary: Option<String>,
    },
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
        DbCmd::Find { kind, query } => {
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
                } else if std::path::Path::new(t).is_file() {
                    makingrest_wbcore::BinaryId::of_file(std::path::Path::new(t))
                        .map_err(|e| {
                            TypedFailure::new(
                                "HashFailed",
                                format!("could not hash {t}: {e}"),
                                "check permissions",
                            )
                        })?
                        .0
                } else {
                    return Err(TypedFailure::invalid_argument(
                        format!("--from `{t}` is neither a hash nor a file"),
                        "pass the old binary path or its SHA-256",
                    ));
                }
            };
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
            let to_id = makingrest_wbcore::BinaryId::of_file(&to)
                .map_err(|e| TypedFailure::new("HashFailed", e.to_string(), "check permissions"))?
                .0;
            let new_len = new_bytes.len() as u64;
            let pe = PeFile::parse(new_bytes)?;
            let scan = move |bytes: &[u8], mask: &[u8]| -> Vec<u64> {
                let sig = makingrest_static::Signature {
                    bytes: bytes.to_vec(),
                    mask: mask.to_vec(),
                };
                let mut matches = Vec::new();
                for section in pe.sections.iter().filter(|s| s.executable) {
                    if let Some(raw) = pe.bytes_at_rva(section.rva, section.raw_size as usize) {
                        for pos in find_all(raw, &sig) {
                            let rva = section.rva + pos as u64;
                            if !matches.contains(&rva) {
                                matches.push(rva);
                            }
                        }
                    }
                }
                matches.sort_unstable();
                matches
            };
            let mut db = common::open_db()?;
            let source = Source::new(
                "makingrest-wb",
                common::workbench_version(),
                Provenance::Derived,
            )
            .with_command(common::command_line());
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
                dump_facts = makingrest_dump::apply_to_db(&mut db, &to_id, &new_model, None)?;
                let mut new_model = new_model;
                new_model.binary_id = Some(to_id.clone());
                db.upsert_binary(&makingrest_bindb::BinaryRow {
                    binary_id: to_id.clone(),
                    path: to.to_string_lossy().into_owned(),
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
    }
}
