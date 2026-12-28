//! `makingrest-wb dump import|show|refs|run|<target>`

use crate::common;
use clap::Subcommand;
use makingrest_bindb::{BinaryDb, BinaryRow, FactWrite};
use makingrest_dump::il2cpp::Types;
use makingrest_dump::il2cpp::refs::RefQuery;
use makingrest_dump::{Applied, EngineModel};
use makingrest_wbcore::session::WorkbenchSession;
use makingrest_wbcore::taxonomy::{Confidence, EngineFamily, FactStatus};
use makingrest_wbcore::{Source, TypedFailure, WbResult, now_ms};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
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
    save_unreal_names(&model, &binary_id)?;
    db.upsert_binary(&binary_row(&binary_id, &model.engine))?;
    if let Some(write) = engine_write(&model, &binary_id, file) {
        db.record_fact(&write)?;
    }
    let classes: Vec<Value> = model
        .classes
        .iter()
        .map(|c| json!({"name": c.name, "parent": c.parent, "size": c.size, "fields": c.fields.len(), "methods": c.methods.len()}))
        .collect();
    let mut out = json!({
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
    });
    if model.il2cpp.is_some() {
        let path = binary_path(binary, session.as_ref(), &binary_id);
        out["pseudocode_metadata"] = save_il2cpp_metadata(&model, path.as_deref())?;
    }
    common::print_json(&out)?;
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

    let path = binary_path(binary, session.as_ref(), &binary_id);
    let mut results = Vec::with_capacity(models.len());
    for ((file, model), count) in files.iter().zip(&models).zip(&counts) {
        save_unreal_names(model, &binary_id)?;
        let mut result = json!({
            "file": file,
            "engine": model.engine,
            "source": model.source,
            "class_count": model.class_count(),
            "field_count": model.field_count(),
            "enum_count": model.enums.len(),
            "facts_written": count.total(),
            "import": count,
        });
        if model.il2cpp.is_some() {
            result["pseudocode_metadata"] = save_il2cpp_metadata(model, path.as_deref())?;
        }
        results.push(result);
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

/// The file of the binary, when the command or the session has it.
fn binary_path(
    arg: Option<&str>,
    session: Option<&WorkbenchSession>,
    binary_id: &str,
) -> Option<PathBuf> {
    let path = arg.map(PathBuf::from).filter(|path| path.is_file());
    path.or_else(|| {
        let known = session?.binary.as_ref()?;
        (known.sha256 == binary_id).then(|| PathBuf::from(&known.path))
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

/// The module that has the code of an IL2CPP game, which is next to the program.
fn il2cpp_module(binary: &Path) -> Option<PathBuf> {
    let name = binary.file_name()?.to_str()?;
    if ["GameAssembly.dll", "libil2cpp.so"]
        .iter()
        .any(|module| name.eq_ignore_ascii_case(module))
    {
        return Some(binary.to_path_buf());
    }
    let module = binary.with_file_name("GameAssembly.dll");
    module.is_file().then_some(module)
}

/// Keeps the metadata for the native module, so that its pseudocode has the names, types and
/// fields. Says why not when the dump cannot be about that module.
fn save_il2cpp_metadata(
    model: &makingrest_dump::EngineModel,
    binary: Option<&Path>,
) -> Result<Value, TypedFailure> {
    let skipped = |reason: String| Ok(json!({"saved": false, "reason": reason}));
    let Some(module) = binary.and_then(il2cpp_module) else {
        return skipped(
            "no GameAssembly.dll is known; import again with --binary <path of GameAssembly.dll>"
                .into(),
        );
    };
    let rvas: Vec<u64> = model
        .classes
        .iter()
        .flat_map(|class| &class.methods)
        .filter_map(|method| method.rva)
        .collect();
    if rvas.is_empty() {
        return skipped("the dump has no method addresses".into());
    }
    if let Ok(pe) = makingrest_static::PeFile::open(&module) {
        let base = model.il2cpp.as_ref().and_then(|meta| meta.image_base);
        let in_code = |rva: &&u64| {
            pe.section_of(**rva)
                .is_some_and(|section| section.executable)
        };
        let fit = rvas.iter().filter(in_code).count();
        if base.is_some_and(|base| base != pe.image_base) || fit * 100 < rvas.len() * 99 {
            return skipped(format!(
                "the dump is of another build: {fit} of its {} method addresses are in the code of {}",
                rvas.len(),
                module.display()
            ));
        }
    }
    let Some(plan) = makingrest_dump::il2cpp::plan::ghidra_plan(model) else {
        return skipped("the dump has no IL2CPP metadata".into());
    };
    let sha = common::binary_arg(module.to_str(), None)?.unwrap_or_default();
    let cache = makingrest_wbcore::state_dir().join("cache");
    let path = makingrest_static::ghidra::il2cpp_metadata_path(&cache, &sha);
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, plan));
    written.map_err(|e| {
        TypedFailure::new(
            "DumpWriteFailed",
            format!("could not write {}: {e}", path.display()),
            "check that the MakingRest cache folder is writable",
        )
    })?;
    Ok(json!({
        "saved": true,
        "module": module,
        "methods": rvas.len(),
        "next": "re_decompile on this module now shows C# names, fields and types; the first call takes longer, as it applies them",
    }))
}

/// Keeps the names of an Unreal game's native functions and the layouts of its classes, which its
/// pseudocode then has.
fn save_unreal_names(
    model: &makingrest_dump::EngineModel,
    binary_id: &str,
) -> Result<(), TypedFailure> {
    if model.engine != EngineFamily::Unreal {
        return Ok(());
    }
    let functions = model.classes.iter().flat_map(|class| {
        let methods = class.methods.iter();
        methods.filter_map(|method| Some((method.rva?, class.name.as_str(), method.name.as_str())))
    });
    let cache = makingrest_wbcore::state_dir().join("cache");
    let metadata = || match makingrest_dump::unreal_metadata::unreal_metadata(model) {
        Some(text) => {
            let path = makingrest_static::unreal::unreal_metadata_path(&cache, binary_id);
            std::fs::write(path, text)
        }
        None => Ok(()),
    };
    let names = makingrest_static::unreal::save_unreal_names(&cache, binary_id, functions);
    names.and_then(|()| metadata()).map_err(|e| {
        TypedFailure::new(
            "DumpWriteFailed",
            format!("could not write Unreal function names: {e}"),
            "check that the MakingRest cache folder is writable",
        )
    })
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

fn run_target(
    target: &str,
    pid_override: Option<u32>,
    engine_override: Option<&str>,
) -> Result<ExitCode, TypedFailure> {
    let session = common::load_session().ok().flatten();
    let mut pid = pid_override;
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
    let db = common::open_db()?;
    let engine = if let Some(e) = engine_override {
        EngineFamily::parse(e)
    } else if let Some(fact) = db.find_fact(&binary_id, "engine", "family")? {
        fact.value
            .get("family")
            .and_then(|v| v.as_str())
            .map(EngineFamily::parse)
            .unwrap_or(EngineFamily::Unknown)
    } else {
        session
            .as_ref()
            .map(|s| s.engine.value.clone())
            .unwrap_or(EngineFamily::Unknown)
    };
    if engine == EngineFamily::Unknown {
        common::print_json(&json!({
            "ok": true,
            "status": "engine_unknown",
            "engine": "unknown",
            "binary_id": binary_id,
            "fix": "import an engine dump with `makingrest-wb dump import <file>`; raw scans and the CE bridge still work",
        }))?;
        return Ok(ExitCode::SUCCESS);
    }
    if pid.is_none()
        && let Some(process) = saved
    {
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
    let out = dump_dir.join(format!("zircon-{pid}.json"));
    let _ = std::fs::remove_file(&out);
    let output = std::process::Command::new(&zircon.path)
        .args([
            "dump",
            "--pid",
            &pid.to_string(),
            "--script",
            "--defaults",
            "-o",
        ])
        .arg(&out)
        .output()
        .map_err(|e| {
            TypedFailure::new(
                "DumpToolFailed",
                format!("could not run {}: {e}", zircon.path.display()),
                "run `makingrest-wb payload verify zircon`; the engine dumper must be staged",
            )
        })?;
    if !output.status.success() || !out.is_file() {
        let log = dump_dir.join(format!("zircon-{pid}.log"));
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
            "the game may be protected or the metadata encrypted; use `dump import` with a dump made inside the produced cheat",
        ));
    }
    let mut model = makingrest_dump::import_file(&out)?;
    model.binary_id = Some(binary_id.clone());
    let mut db2: BinaryDb = common::open_db()?;
    let facts = makingrest_dump::apply_to_db(&mut db2, &binary_id, &model, None)?;
    save_unreal_names(&model, &binary_id)?;
    common::print_json(&json!({
        "ok": true,
        "status": "dumped",
        "engine": model.engine,
        "source": model.source,
        "output": out,
        "binary_id": binary_id,
        "facts_written": facts.total(),
        "import": facts,
        "zircon": zircon.path,
    }))?;
    Ok(ExitCode::SUCCESS)
}
