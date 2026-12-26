//! `makingrest-wb dump import|show|run|<target>`

use crate::common;
use clap::Subcommand;
use makingrest_bindb::{BinaryDb, BinaryRow};
use makingrest_wbcore::taxonomy::{Confidence, EngineFamily, FactStatus};
use makingrest_wbcore::{TypedFailure, now_ms};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum DumpCmd {
    /// Import a dump file, store its fields with source, and record the engine family. A Unity
    /// Mono game's Assembly-CSharp.dll is its own dump, read from its Managed folder.
    Import {
        #[arg(long)]
        file: PathBuf,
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
            binary,
            engine,
        } => import(&file, binary.as_deref(), engine.as_deref()),
        DumpCmd::Show { binary, file } => show(binary.as_deref(), file.as_deref()),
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
    let mut model = makingrest_dump::import_file(file)?;
    if let Some(engine) = engine {
        model.engine = EngineFamily::parse(engine);
    }
    let session = common::load_session().ok().flatten();
    let binary_id = common::binary_arg(binary, session.as_ref())?.ok_or_else(|| {
        TypedFailure::new(
            "SessionMissing",
            "no target binary is selected for this dump",
            "pass --binary <hash|path> or run `makingrest-wb session init` first",
        )
    })?;
    model.binary_id = Some(binary_id.clone());
    let mut db = common::open_db()?;
    let facts = makingrest_dump::apply_to_db(&mut db, &binary_id, &model, None)?;
    save_unreal_names(&model, &binary_id)?;
    let engine_str =
        (model.engine != EngineFamily::Unknown).then(|| model.engine.as_str().to_string());
    db.upsert_binary(&BinaryRow {
        binary_id: binary_id.clone(),
        path: String::new(),
        size: 0,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: engine_str,
        anti_cheat: None,
        first_seen: now_ms(),
        updated_at: now_ms(),
    })?;
    if model.engine != EngineFamily::Unknown {
        common::record_fact(
            &mut db,
            &binary_id,
            "engine",
            "family",
            json!({"family": model.engine.as_str(), "source": model.source}),
            FactStatus::Observed,
            Confidence::Medium,
            Some(format!("dump import {}", file.display())),
        )?;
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
        "facts_written": facts,
    });
    if model.il2cpp.is_some() {
        let path = binary.map(PathBuf::from).filter(|path| path.is_file());
        let path = path.or_else(|| {
            let known = session.as_ref()?.binary.as_ref()?;
            (known.sha256 == binary_id).then(|| PathBuf::from(&known.path))
        });
        out["pseudocode_metadata"] = save_il2cpp_metadata(&model, path.as_deref())?;
    }
    common::print_json(&out)?;
    Ok(ExitCode::SUCCESS)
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

/// Keeps the names of an Unreal game's native functions, which its pseudocode then has.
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
    makingrest_static::unreal::save_unreal_names(&cache, binary_id, functions).map_err(|e| {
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
        "facts_written": facts,
        "zircon": zircon.path,
    }))?;
    Ok(ExitCode::SUCCESS)
}
