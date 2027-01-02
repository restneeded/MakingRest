//! `makingrest-wb dump import|show|refs|run|<target>`

use crate::cmd::backend;
use crate::cmd::recovery::{self, UnitySource};
use crate::common;
use crate::remote_target::{RemoteFiles, RemoteGame};
use clap::Subcommand;
use makingrest_bindb::{BinaryDb, BinaryRow, FactWrite};
use makingrest_dump::il2cpp::Types;
use makingrest_dump::il2cpp::refs::RefQuery;
use makingrest_dump::{Applied, EngineModel};
use makingrest_payload::Payload;
use makingrest_wbcore::provider::ProviderId;
use makingrest_wbcore::session::{BinaryInfo, WorkbenchSession};
use makingrest_wbcore::taxonomy::{Confidence, EngineFamily, FactStatus};
use makingrest_wbcore::{BinaryId, Mode, Source, TypedFailure, WbResult, now_ms};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum DumpCmd {
    /// Import a dump file, store its fields with source, and record the engine family. A Unity
    /// Mono game's Assembly-CSharp.dll is its own dump, read from its Managed folder.
    Import {
        #[arg(long, required_unless_present = "batch_file")]
        file: Option<PathBuf>,
        /// Several dumps of one binary, stored together or not at all: a file with a JSON array
        /// of their paths, such as `["Engine_classes.hpp", "Game_classes.hpp"]`. They are
        /// imported in that order.
        #[arg(long, value_name = "FILE", conflicts_with = "file")]
        batch_file: Option<PathBuf>,
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        engine: Option<String>,
    },
    /// Show the imported model or stored fields for a binary.
    Show {
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Say which stored IL2CPP fields lead to a class: those that hold it, the collections and
    /// dictionaries of it, and the way to it from static fields.
    Refs {
        /// Such as `hzm`, `Game.Player` or `Outer.Inner`.
        class: String,
        #[arg(long)]
        binary: Option<String>,
        /// Only holders in this namespace or inside it; `global` is for types outside any.
        #[arg(long, value_name = "NAMESPACE")]
        namespace: Vec<String>,
        /// No holders in this namespace or inside it, such as that of a plugin.
        #[arg(long, value_name = "NAMESPACE")]
        exclude_namespace: Vec<String>,
        /// Also what leads to the subclasses of the class.
        #[arg(long)]
        derived: bool,
        /// Most fields on the way from an owner.
        #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u8).range(1..=8))]
        depth: u8,
        /// Most entries of each list. The counts are of all of them.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u8).range(1..=100))]
        limit: u8,
    },
    /// Run the external engine dumper for a target (returns engine_unknown exit 0 if unknown).
    Run {
        target: String,
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        engine: Option<String>,
    },
    /// Bare `dump <target>` is treated as `run <target>`.
    #[command(external_subcommand)]
    Bare(Vec<String>),
}

pub fn run(cmd: DumpCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        DumpCmd::Import {
            file,
            batch_file,
            binary,
            engine,
        } => match batch_file {
            Some(batch) => import_batch(&batch, binary.as_deref(), engine.as_deref()),
            // Clap requires the file without a batch.
            None => import(
                &file.unwrap_or_default(),
                binary.as_deref(),
                engine.as_deref(),
            ),
        },
        DumpCmd::Show { binary, file } => show(binary.as_deref(), file.as_deref()),
        DumpCmd::Refs {
            class,
            binary,
            namespace,
            exclude_namespace,
            derived,
            depth,
            limit,
        } => {
            let query = RefQuery {
                derived,
                namespaces: namespace,
                excluded: exclude_namespace,
                depth: depth.into(),
                limit: limit.into(),
            };
            refs(&class, binary.as_deref(), &query)
        }
        DumpCmd::Run {
            target,
            pid,
            engine,
        } => run_target(&target, pid, engine.as_deref()),
        DumpCmd::Bare(args) => {
            let target = args.first().cloned().unwrap_or_default();
            run_target(&target, None, None)
        }
    }
}

fn import(
    file: &std::path::Path,
    binary: Option<&str>,
    engine: Option<&str>,
) -> Result<ExitCode, TypedFailure> {
    let mut model = read_model(file, engine)?;
    let session = common::load_session().ok().flatten();
    let binary_id = target_binary(binary, session.as_ref())?;
    model.binary_id = Some(binary_id.clone());
    let mut db = common::open_db()?;
    let facts = makingrest_dump::apply_to_db(&mut db, &binary_id, &model, None)?;
    db.upsert_binary(&binary_row(&binary_id, &model.engine))?;
    if let Some(write) = engine_write(&model, &binary_id, file) {
        db.record_fact(&write)?;
    }
    let classes: Vec<Value> = model
        .classes
        .iter()
        .map(|c| json!({"name": c.name, "parent": c.parent, "size": c.size, "fields": c.fields.len(), "methods": c.methods.len()}))
        .collect();
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "engine": model.engine,
        "source": model.source,
        "classes": classes,
        "class_count": model.class_count(),
        "field_count": model.field_count(),
        "enum_count": model.enums.len(),
        "facts_written": facts.total(),
        "import": facts,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// Imports several dumps of one binary. Every dump is read before the DB is opened, and their
/// facts are stored in one transaction, as importing them one by one would have done.
fn import_batch(batch: &Path, binary: Option<&str>, engine: Option<&str>) -> WbResult<ExitCode> {
    let text = std::fs::read_to_string(batch).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", batch.display()),
            "pass a UTF-8 file with a JSON array of dump file paths",
        )
    })?;
    let files = parse_batch(&text)?;
    let mut models = Vec::with_capacity(files.len());
    for (at, file) in files.iter().enumerate() {
        let model = read_model(file, engine).map_err(|e| TypedFailure {
            message: format!("batch entry {at} ({}): {}", file.display(), e.message),
            ..e
        })?;
        models.push(model);
    }
    let session = common::load_session().ok().flatten();
    let binary_id = target_binary(binary, session.as_ref())?;
    let mut writes = Vec::new();
    let mut counts = Vec::with_capacity(models.len());
    for (file, model) in files.iter().zip(&mut models) {
        model.binary_id = Some(binary_id.clone());
        let (facts, count) = model_writes(model, &binary_id)?;
        writes.extend(facts);
        writes.extend(engine_write(model, &binary_id, file));
        counts.push(count);
    }

    let mut db = common::open_db()?;
    db.record_facts(&writes)?;
    // Only now, so that a refused batch leaves the row as it was. A dump that does not know the
    // engine keeps the one from before it.
    let mut engines = models.iter().rev().map(|model| &model.engine);
    let engine = engines.find(|engine| **engine != EngineFamily::Unknown);
    let engine = engine.unwrap_or(&EngineFamily::Unknown);
    db.upsert_binary(&binary_row(&binary_id, engine))?;

    let mut results = Vec::with_capacity(models.len());
    for ((file, model), count) in files.iter().zip(&models).zip(&counts) {
        results.push(json!({
            "file": file,
            "engine": model.engine,
            "source": model.source,
            "class_count": model.class_count(),
            "field_count": model.field_count(),
            "enum_count": model.enums.len(),
            "facts_written": count.total(),
            "import": count,
        }));
    }
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "count": results.len(),
        "facts_written": counts.iter().map(Applied::total).sum::<usize>(),
        "results": results,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn parse_batch(text: &str) -> WbResult<Vec<PathBuf>> {
    let invalid = |message: String| {
        TypedFailure::invalid_argument(
            message,
            "write a JSON array of dump file paths, such as [\"Engine_classes.hpp\", \"Game_classes.hpp\"]",
        )
    };
    // Windows PowerShell starts its UTF-8 files with a byte order mark.
    let files: Vec<PathBuf> = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| invalid(format!("the batch is not a JSON array of paths: {e}")))?;
    if files.is_empty() {
        return Err(invalid("the batch has no dump files".into()));
    }
    Ok(files)
}

fn read_model(file: &Path, engine: Option<&str>) -> WbResult<EngineModel> {
    let mut model = makingrest_dump::import_file(file)?;
    if let Some(engine) = engine {
        model.engine = EngineFamily::parse(engine);
    }
    Ok(model)
}

fn target_binary(arg: Option<&str>, session: Option<&WorkbenchSession>) -> WbResult<String> {
    common::binary_arg(arg, session)?.ok_or_else(|| {
        TypedFailure::new(
            "SessionMissing",
            "no target binary is selected for this dump",
            "pass --binary <hash|path> or run `makingrest-wb session init` first",
        )
    })
}

fn binary_row(binary_id: &str, engine: &EngineFamily) -> BinaryRow {
    BinaryRow {
        binary_id: binary_id.to_string(),
        path: String::new(),
        size: 0,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: (*engine != EngineFamily::Unknown).then(|| engine.as_str().to_string()),
        anti_cheat: None,
        first_seen: now_ms(),
        updated_at: now_ms(),
    }
}

/// The fact about the engine of the binary, when the dump knows it.
fn engine_write(model: &EngineModel, binary_id: &str, file: &Path) -> Option<FactWrite> {
    (model.engine != EngineFamily::Unknown).then(|| FactWrite {
        binary_id: binary_id.to_string(),
        kind: "engine".into(),
        key: "family".into(),
        value: json!({"family": model.engine.as_str(), "source": model.source}),
        status: FactStatus::Observed,
        confidence: Confidence::Medium,
        source: common::source(&common::command_line()),
        evidence: Some(format!("dump import {}", file.display())),
        carried_from: None,
    })
}

/// What `apply_to_db` writes for a model, in its order, and what it returns. It only
/// writes to a DB, one transaction for each fact, so it gets an empty one in memory.
fn model_writes(model: &EngineModel, binary_id: &str) -> WbResult<(Vec<FactWrite>, Applied)> {
    fn failed(e: impl std::fmt::Display) -> TypedFailure {
        TypedFailure::new(
            "DbError",
            format!("could not prepare the facts of a dump: {e}"),
            "report this as a bug",
        )
    }
    fn word<T: DeserializeOwned>(text: String) -> WbResult<T> {
        serde_json::from_value(Value::String(text)).map_err(failed)
    }
    let mut db = BinaryDb::open_in_memory()?;
    let count = makingrest_dump::apply_to_db(&mut db, binary_id, model, None)?;
    let mut query = db
        .conn()
        .prepare(
            "SELECT f.kind, f.key, r.value_json, r.status, r.confidence, r.carried_from,
                    s.tool, s.version, s.command, s.run_id, s.session_id, s.provenance, s.at,
                    s.evidence
             FROM fact_revisions r
             JOIN facts f ON f.id = r.fact_id
             JOIN fact_sources s ON s.fact_id = r.fact_id AND s.revision = r.revision
             ORDER BY r.id",
        )
        .map_err(failed)?;
    let mut rows = query.query([]).map_err(failed)?;
    let mut writes = Vec::new();
    while let Some(row) = rows.next().map_err(failed)? {
        let text = |at: usize| row.get::<_, String>(at).map_err(failed);
        let maybe = |at: usize| row.get::<_, Option<String>>(at).map_err(failed);
        writes.push(FactWrite {
            binary_id: binary_id.to_string(),
            kind: text(0)?,
            key: text(1)?,
            value: serde_json::from_str(&text(2)?).map_err(failed)?,
            status: word(text(3)?)?,
            confidence: word(text(4)?)?,
            carried_from: maybe(5)?,
            source: Source {
                tool: text(6)?,
                version: text(7)?,
                command: maybe(8)?,
                run_id: maybe(9)?,
                session_id: maybe(10)?,
                provenance: word(text(11)?)?,
                at: row.get::<_, i64>(12).map_err(failed)? as u64,
            },
            evidence: maybe(13)?,
        });
    }
    Ok((writes, count))
}

fn show(binary: Option<&str>, file: Option<&std::path::Path>) -> Result<ExitCode, TypedFailure> {
    if let Some(file) = file {
        let model = makingrest_dump::import_file(file)?;
        common::print_json(&model)?;
        return Ok(ExitCode::SUCCESS);
    }
    let session = common::load_session().ok().flatten();
    let binary_id = common::binary_arg(binary, session.as_ref())?.ok_or_else(|| {
        TypedFailure::new(
            "SessionMissing",
            "no binary was given and the session has none",
            "pass --binary <hash|path> or run `session init`",
        )
    })?;
    let db = common::open_db()?;
    let fields = db.facts_of_kind(&binary_id, "field")?;
    let classes = db.facts_of_kind(&binary_id, "class")?;
    let enums = db.facts_of_kind(&binary_id, "enum")?;
    let engine = db
        .find_fact(&binary_id, "engine", "family")?
        .map(|f| f.value)
        .unwrap_or(json!({"family": "unknown"}));
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "engine": engine,
        "fields": fields,
        "count": fields.len(),
        "classes": classes,
        "enums": enums,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn refs(class: &str, binary: Option<&str>, query: &RefQuery) -> WbResult<ExitCode> {
    let session = common::load_session().ok().flatten();
    let binary_id = target_binary(binary, session.as_ref())?;
    let db = common::open_db()?;
    let classes = db.facts_of_kind(&binary_id, "class")?;
    let fields = db.facts_of_kind(&binary_id, "field")?;
    let types = Types::of_facts(
        classes.iter().map(|fact| (fact.key.as_str(), &fact.value)),
        fields
            .iter()
            .map(|fact| (&fact.value, fact.status == FactStatus::Inferred)),
    )
    .ok_or_else(|| {
        TypedFailure::new(
            "DumpUnavailable",
            "no IL2CPP dump is stored for this binary",
            "import the dump.cs of the game with `makingrest-wb dump import --file <dump.cs>`",
        )
    })?;
    let (at, _) = types.find(class).map_err(|several| {
        if several.is_empty() {
            return TypedFailure::new(
                "StructNotFound",
                format!("the stored dump has no type {class}"),
                "look the name up with `makingrest-wb db find --kind class`",
            );
        }
        let shown = several.iter().take(query.limit).map(String::as_str);
        let shown = shown.collect::<Vec<_>>().join(", ");
        TypedFailure::new(
            "StructAmbiguous",
            format!("{} types are named {class}: {shown}", several.len()),
            "pass one of these names",
        )
    })?;
    let mut out = json!({"ok": true, "binary_id": binary_id});
    let report = serde_json::to_value(types.references(at, query)).map_err(|e| {
        TypedFailure::new(
            "EncodeFailed",
            format!("could not encode output: {e}"),
            "report this as a bug",
        )
    })?;
    if let (Value::Object(out), Value::Object(report)) = (&mut out, report) {
        out.extend(report);
    }
    common::print_json(&out)?;
    Ok(ExitCode::SUCCESS)
}

/// The dumpers open a process on this machine, where a DMA target's pid means nothing.
fn dma_game_not_declared() -> TypedFailure {
    TypedFailure::new(
        "DumpUnavailable",
        "the process is on the DMA target, and the run did not declare the game's program there",
        "set the game's program on the paired machine for this run, or import a dump file",
    )
}

fn run_target(
    target: &str,
    pid_override: Option<u32>,
    engine_override: Option<&str>,
) -> Result<ExitCode, TypedFailure> {
    let session = common::load_session().ok().flatten();
    if let Some(game) = RemoteGame::declared(target) {
        let pid = pid_override.or_else(|| target.trim().parse().ok());
        return run_remote(&game, pid, engine_override, session.as_ref());
    }
    let is_dma = common::is_dma_run()?;
    let mut pid = pid_override;
    if is_dma && (pid.is_some() || target.trim().parse::<u32>().is_ok()) {
        return Err(dma_game_not_declared());
    }
    // The session's pid is only checked if the dumper is going to use it.
    let mut saved = None;
    let binary_id: Option<String>;
    if let Some(pid_value) = pid {
        let t = makingrest_target::probe_process(pid_value)?;
        binary_id = Some(t.binary_id);
        let _ = t.pid;
    } else if target.trim().parse::<u32>().is_ok() {
        let pid_value: u32 = target.trim().parse().unwrap();
        let t = makingrest_target::probe_process(pid_value)?;
        pid = Some(pid_value);
        binary_id = Some(t.binary_id);
    } else if std::path::Path::new(target).is_file() {
        binary_id = common::binary_arg(Some(target), None)?;
    } else {
        binary_id = common::binary_arg(None, session.as_ref())?;
        saved = session.as_ref().and_then(|s| s.process.as_ref());
    }
    let Some(binary_id) = binary_id.or_else(|| {
        session
            .as_ref()
            .and_then(|s| s.binary.as_ref().map(|b| b.sha256.clone()))
    }) else {
        return Err(TypedFailure::new(
            "EngineUnknown",
            "no binary is known for this dump target",
            "pass a pid, a binary path, or run `session init` first",
        ));
    };
    let engine = target_engine(&binary_id, engine_override, session.as_ref())?;
    if engine == EngineFamily::Unknown {
        return engine_unknown(&binary_id);
    }
    if pid.is_none()
        && let Some(process) = saved
    {
        if is_dma {
            return Err(dma_game_not_declared());
        }
        pid = Some(common::verify_session_process(process)?);
    }
    let Some(pid) = pid else {
        return Err(TypedFailure::new(
            "DumpUnavailable",
            format!("engine {engine} is known but no target pid was given"),
            "pass --pid <pid> with a running game, or import a dump file",
        ));
    };
    let payload = common::payload()?;
    let zircon = payload.resolve("zircon").map_err(common::payload_error)?;
    let dump_dir = common::workbench_dir().join("dumps");
    std::fs::create_dir_all(&dump_dir).map_err(|e| {
        TypedFailure::new(
            "DumpWriteFailed",
            format!("could not create {}: {e}", dump_dir.display()),
            "check the workbench folder is writable",
        )
    })?;
    // A protected target's local files are still available even when Zircon sees no modules
    // through the selected bridge. Use the bundled offline IL2CPP dumper in that configuration;
    // never fall back to opening the protected process directly.
    if engine == EngineFamily::UnityIl2Cpp
        && session
            .as_ref()
            .and_then(WorkbenchSession::selected_provider)
            == Some(ProviderId::ConfiguredBridge)
    {
        let image = PathBuf::from(makingrest_access::roots::process::process_image_path(pid)?);
        let root = image.parent().ok_or_else(|| {
            TypedFailure::new(
                "DumpUnavailable",
                format!("{} has no game folder", image.display()),
                "pass a running Unity game process",
            )
        })?;
        let assembly = root.join("GameAssembly.dll");
        let exe = image
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let metadata = root
            .join(format!("{exe}_Data"))
            .join("il2cpp_data")
            .join("Metadata")
            .join("global-metadata.dat");
        if !assembly.is_file() || !metadata.is_file() {
            return Err(TypedFailure::new(
                "DumpUnavailable",
                format!(
                    "Unity IL2CPP files are missing: {} and {}",
                    assembly.display(),
                    metadata.display()
                ),
                "keep GameAssembly.dll and global-metadata.dat in the Unity game folder",
            ));
        }
        return run_il2cpp(
            &payload,
            &assembly,
            &metadata,
            &UnitySource::Game {
                dir: root.to_path_buf(),
                exe: exe.to_string(),
            },
            &dump_dir.join(format!("il2cpp-{pid}")),
            &binary_id,
        );
    }
    run_zircon(
        &zircon.path,
        &["--pid".into(), pid.to_string().into()],
        &dump_dir,
        &pid.to_string(),
        &binary_id,
        "the game may be protected or the metadata encrypted; use `dump import` with a dump made inside the produced cheat",
    )
}

/// Runs Zircon on `target`, its arguments for a process or a minidump, and stores what it
/// finds. The dump and the log of a failure are named after `name`, and `fix` says what to do
/// about one.
fn run_zircon(
    zircon: &Path,
    target: &[OsString],
    dump_dir: &Path,
    name: &str,
    binary_id: &str,
    fix: &str,
) -> Result<ExitCode, TypedFailure> {
    let out = dump_dir.join(format!("zircon-{name}.json"));
    let _ = std::fs::remove_file(&out);
    let output = std::process::Command::new(zircon)
        .arg("dump")
        .args(target)
        .args(["--script", "--defaults", "-o"])
        .arg(&out)
        .output()
        .map_err(|e| {
            TypedFailure::new(
                "DumpToolFailed",
                format!("could not run {}: {e}", zircon.display()),
                "run `makingrest-wb payload verify zircon`; the engine dumper must be staged",
            )
        })?;
    if !output.status.success() || !out.is_file() {
        let log = dump_dir.join(format!("zircon-{name}.log"));
        let _ = std::fs::write(
            &log,
            format!(
                "exit {:?}\nstdout:\n{}\nstderr:\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        return Err(TypedFailure::new(
            "DumpToolFailed",
            format!(
                "zircon dump exited with {:?}; log: {}",
                output.status.code(),
                log.display()
            ),
            fix,
        ));
    }
    let mut model = makingrest_dump::import_file(&out)?;
    model.binary_id = Some(binary_id.to_string());
    let mut db: BinaryDb = common::open_db()?;
    let facts = makingrest_dump::apply_to_db(&mut db, binary_id, &model, None)?;
    common::print_json(&json!({
        "ok": true,
        "status": "dumped",
        "engine": model.engine,
        "source": model.source,
        "output": out,
        "binary_id": binary_id,
        "facts_written": facts.total(),
        "import": facts,
        "zircon": zircon,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// The engine to dump `binary_id` as: the caller's choice, else the stored fact, else the
/// session's.
fn target_engine(
    binary_id: &str,
    engine_override: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> WbResult<EngineFamily> {
    let db = common::open_db()?;
    Ok(if let Some(e) = engine_override {
        EngineFamily::parse(e)
    } else if let Some(fact) = db.find_fact(binary_id, "engine", "family")? {
        fact.value
            .get("family")
            .and_then(|v| v.as_str())
            .map(EngineFamily::parse)
            .unwrap_or(EngineFamily::Unknown)
    } else {
        session
            .map(|s| s.engine.value.clone())
            .unwrap_or(EngineFamily::Unknown)
    })
}

fn engine_unknown(binary_id: &str) -> Result<ExitCode, TypedFailure> {
    common::print_json(&json!({
        "ok": true,
        "status": "engine_unknown",
        "engine": "unknown",
        "binary_id": binary_id,
        "fix": "import an engine dump with `makingrest-wb dump import <file>`; raw scans still work",
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// The assemblies that mark a Managed folder as a Unity game's. Newer versions of Unity have
/// both, and older ones only the first.
const UNITY_ASSEMBLIES: [&str; 2] = ["UnityEngine.dll", "UnityEngine.CoreModule.dll"];

/// Other assemblies whose base classes and structs game classes often use. Without one, the
/// fields that depend on it have no known offset.
const SIBLING_ASSEMBLIES: [&str; 7] = [
    "mscorlib.dll",
    "netstandard.dll",
    "System.dll",
    "System.Core.dll",
    "Assembly-CSharp-firstpass.dll",
    "UnityEngine.PhysicsModule.dll",
    "UnityEngine.UI.dll",
];

/// Dumps the game declared on the paired machine from fresh copies of its files, or of its
/// memory for Unreal. `pid` is that machine's, and processes on this one are never looked at.
fn run_remote(
    game: &RemoteGame,
    pid: Option<u32>,
    engine_override: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> Result<ExitCode, TypedFailure> {
    let files = game.connect()?;
    let exe = files.fetch(&[game.exe_name()])?;
    let binary_id = BinaryId::of_file(&exe)
        .map_err(|e| {
            TypedFailure::new(
                "HashFailed",
                format!("could not hash {}: {e}", exe.display()),
                "check file permissions",
            )
        })?
        .0;
    let engine = target_engine(&binary_id, engine_override, session)?;
    if engine == EngineFamily::Unknown {
        return engine_unknown(&binary_id);
    }
    let stem = exe
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let data = format!("{stem}_Data");
    if engine == EngineFamily::UnityMono {
        return run_remote_mono(&files, &data, &binary_id);
    }
    if engine == EngineFamily::Unreal {
        return run_remote_unreal(game, &exe, pid, &binary_id, session);
    }
    if engine != EngineFamily::UnityIl2Cpp {
        return Err(TypedFailure::new(
            "DumpUnavailable",
            format!(
                "a game on the paired machine can only be dumped as unreal, unity_il2cpp or unity_mono, not {engine}"
            ),
            "pass --engine with one of these if the game uses it, or import a dump file",
        ));
    }
    let payload = common::payload()?;
    let assembly = files.fetch(&["GameAssembly.dll"])?;
    let metadata = files.fetch(&[&data, "il2cpp_data", "Metadata", "global-metadata.dat"])?;
    let unity = remote_unity_version(&files, &exe);
    let out_dir = common::workbench_dir()
        .join("dumps")
        .join(format!("il2cpp-{}", game.key()));
    run_il2cpp(&payload, &assembly, &metadata, &unity, &out_dir, &binary_id)
}

/// Finds the version of Unity in UnityPlayer.dll, or in the program for a game so old that it
/// has none. The files Cpp2IL would look in are not ones the agent sends. The dump does not
/// need the version, so no problem here is a failure.
fn remote_unity_version(files: &RemoteFiles, exe: &Path) -> UnitySource {
    let (player, problem) = match files.fetch_optional(&["UnityPlayer.dll"]) {
        Ok(Some(player)) => (player, "UnityPlayer.dll does not name one".to_string()),
        Ok(None) => (
            exe.to_path_buf(),
            "there is no UnityPlayer.dll, and the program does not name one".to_string(),
        ),
        Err(e) => {
            return UnitySource::Unknown(format!(
                "the version of Unity is not known: UnityPlayer.dll could not be copied: {}",
                e.message
            ));
        }
    };
    match recovery::unity_version(&player) {
        Some(version) => UnitySource::Version(version),
        None => UnitySource::Unknown(format!("the version of Unity is not known: {problem}")),
    }
}

/// Dumps an Unreal game from a copy of the full-memory minidump that MemProcFS makes of it.
/// `pid` is the one asked for; without it the session's process on the DMA target is used.
fn run_remote_unreal(
    game: &RemoteGame,
    exe: &Path,
    pid: Option<u32>,
    binary_id: &str,
    session: Option<&WorkbenchSession>,
) -> Result<ExitCode, TypedFailure> {
    let in_session = session.is_some_and(|s| s.mode == Mode::Dma);
    let (pid, _) = common::resolve_target(pid, in_session, "dma")?;
    // The facts go under the program's hash, so another process must not be dumped for it.
    let program = BinaryInfo {
        path: game.exe().to_string(),
        sha256: binary_id.to_string(),
        size: std::fs::metadata(exe).map(|m| m.len()).unwrap_or(0),
        arch: None,
        image_base: None,
        pe_timestamp: None,
    };
    backend::dma_process(pid, Some(&program))?;
    let root = common::open_dma_root(pid, None)?;
    // The copy can take many gigabytes and minutes, so a missing dumper is found first.
    let payload = common::payload()?;
    let zircon = payload.resolve("zircon").map_err(common::payload_error)?;
    let dump_dir = common::workbench_dir().join("dumps");
    let write_failed = |e: std::io::Error, path: &Path| {
        TypedFailure::new(
            "DumpWriteFailed",
            format!("could not write to {}: {e}", path.display()),
            "check the workbench folder is writable and nothing has the file open",
        )
    };
    std::fs::create_dir_all(&dump_dir).map_err(|e| write_failed(e, &dump_dir))?;
    let key = game.key();
    let minidump = dump_dir.join(format!("zircon-{key}.dmp"));
    // The disk need not have room for an earlier copy too.
    match std::fs::remove_file(&minidump) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(write_failed(e, &minidump));
        }
        _ => {}
    }
    root.copy_minidump(&minidump)?;
    run_zircon(
        &zircon.path,
        &["--dump".into(), minidump.into()],
        &dump_dir,
        &key,
        binary_id,
        "wait until the game is past its menus and dump again; if it still fails, the game may be protected, so use `dump import` with a dump made inside the produced cheat",
    )
}

/// Reads a Unity Mono game's own assembly, which needs no dumper. The copies keep the game's
/// layout, because the assemblies beside it and the program give the sizes it depends on.
fn run_remote_mono(
    files: &RemoteFiles,
    data: &str,
    binary_id: &str,
) -> Result<ExitCode, TypedFailure> {
    let assembly = files.fetch(&[data, "Managed", "Assembly-CSharp.dll"])?;
    let mut unity = false;
    for name in UNITY_ASSEMBLIES {
        unity |= files.fetch_optional(&[data, "Managed", name])?.is_some();
    }
    if !unity {
        return Err(TypedFailure::new(
            "DumpUnavailable",
            format!(
                "{data}\\Managed has neither {}, so field offsets cannot be known",
                UNITY_ASSEMBLIES.join(" nor ")
            ),
            "check the game is a Unity Mono game and its Managed folder is complete",
        ));
    }
    for name in SIBLING_ASSEMBLIES {
        files.fetch_optional(&[data, "Managed", name])?;
    }
    let mut model = makingrest_dump::import_file(&assembly)?;
    model.binary_id = Some(binary_id.to_string());
    let mut db = common::open_db()?;
    let facts = makingrest_dump::apply_to_db(&mut db, binary_id, &model, None)?;
    common::print_json(&json!({
        "ok": true,
        "status": "dumped",
        "engine": model.engine,
        "source": model.source,
        "output": assembly,
        "binary_id": binary_id,
        "facts_written": facts.total(),
        "import": facts,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// Runs the bundled offline IL2CPP dumper on local files and stores what it finds. Then the
/// method bodies are recovered too, which can fail without losing the dump.
fn run_il2cpp(
    payload: &Payload,
    assembly: &Path,
    metadata: &Path,
    unity: &UnitySource,
    out_dir: &Path,
    binary_id: &str,
) -> Result<ExitCode, TypedFailure> {
    let dumper = payload
        .resolve("il2cppdumper")
        .map_err(common::payload_error)?;
    std::fs::create_dir_all(out_dir).map_err(|e| {
        TypedFailure::new(
            "DumpWriteFailed",
            format!("could not create {}: {e}", out_dir.display()),
            "check the workbench folder is writable",
        )
    })?;
    let out = out_dir.join("dump.cs");
    let _ = std::fs::remove_file(&out);
    recovery::clear(out_dir);
    let output = std::process::Command::new(&dumper.path)
        .arg(assembly)
        .arg(metadata)
        .arg(out_dir)
        .output()
        .map_err(|e| {
            TypedFailure::new(
                "DumpToolFailed",
                format!("could not run {}: {e}", dumper.path.display()),
                "run `makingrest-wb payload verify il2cppdumper`; the engine dumper must be staged",
            )
        })?;
    if !output.status.success() || !out.is_file() {
        let log = out_dir.join("il2cppdumper.log");
        let _ = std::fs::write(
            &log,
            format!(
                "exit {:?}\nstdout:\n{}\nstderr:\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        return Err(TypedFailure::new(
            "DumpToolFailed",
            format!(
                "offline IL2CPP dump exited with {:?}; log: {}",
                output.status.code(),
                log.display()
            ),
            "the IL2CPP metadata may be encrypted; use `dump import` with a dump made inside the produced cheat",
        ));
    }
    let mut model = makingrest_dump::import_file(&out)?;
    model.binary_id = Some(binary_id.to_string());
    let mut db2: BinaryDb = common::open_db()?;
    let facts = makingrest_dump::apply_to_db(&mut db2, binary_id, &model, None)?;
    drop(db2);
    let mut report = json!({
        "ok": true,
        "status": "dumped",
        "engine": model.engine,
        "source": model.source,
        "output": out,
        "binary_id": binary_id,
        "facts_written": facts.total(),
        "import": facts,
        "il2cppdumper": dumper.path,
    });
    recovery::add_to_report(
        &mut report,
        payload,
        (assembly, metadata),
        unity,
        &model,
        out_dir,
        &common::workbench_dir()
            .join("dumps")
            .join(makingrest_dump::il2cpp::recovered::CACHE_DIR),
    );
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}
