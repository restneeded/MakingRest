//! Live Ghidra smoke test: persistent project reuse, the function index, batch xrefs,
//! and decompilation. Skipped unless asked for, since it needs the bundled Ghidra/JDK:
//!
//! ```text
//! cargo test -p makingrest-re --test live_ghidra -- --ignored --nocapture
//! ```

use makingrest_re::backends::AnalysisTools;
use makingrest_re::{Analysis, DecompileRequest, DirectAnalysis, DotnetAnalysis, TraceRequest};
use makingrest_static::ghidra::GhidraSession;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn never() -> bool {
    false
}

fn payload_tools() -> Option<(AnalysisTools, PathBuf)> {
    let payload = makingrest_payload::Payload::discover().ok()?;
    let mut tools = AnalysisTools::detect(None);
    let repo_scripts =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../payload/ghidra_scripts/makingrest");
    if repo_scripts.is_dir() {
        tools.script_dir = Some(repo_scripts);
    }
    tools.ghidra.as_ref()?;
    Some((tools, payload.payload_dir().to_path_buf()))
}

#[test]
#[ignore = "needs the bundled Ghidra and JDK in the installed payload"]
fn ghidra_cache_index_xrefs_and_decompile_reuse_one_project() {
    let Some((tools, _payload_dir)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let system = std::env::var_os("SystemRoot").map(PathBuf::from);
    let binary = system
        .map(|r| r.join("System32").join("version.dll"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/re-toolpack/bin/game.dll")
        });
    let cache = std::env::temp_dir().join("makingrest-live-ghidra-cache");
    let _ = std::fs::remove_dir_all(&cache);
    std::fs::create_dir_all(&cache).unwrap();
    let tool = tools.ghidra_tool().expect("ghidra tool");
    eprintln!("ghidra headless: {}", tool.headless.display());
    eprintln!("scripts: {}", tool.script_dir.display());
    eprintln!("binary: {}", binary.display());
    eprintln!("cache: {}", cache.display());
    let session = Arc::new(GhidraSession::new(
        tool,
        &cache,
        Duration::from_secs(300),
        Duration::from_secs(120),
        Duration::from_secs(180),
    ));

    let index = session.ensure_index(&binary).unwrap_or_else(|e| {
        let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
        let log = cache.join("ghidra-v2").join(sha).join("ghidra.log");
        eprintln!("{e:?}");
        if let Ok(text) = std::fs::read_to_string(&log) {
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(80);
            eprintln!("--- ghidra.log tail ---\n{}", lines[start..].join("\n"));
        }
        panic!("ensure_index failed");
    });
    assert!(!index.functions.is_empty(), "index has functions");
    let names: Vec<&str> = index
        .functions
        .iter()
        .filter(|f| !f.name.starts_with("FUN_") && !f.name.starts_with("LAB_"))
        .take(8)
        .map(|f| f.name.as_str())
        .collect();
    eprintln!(
        "index: {} functions, {} named; sample {names:?}",
        index.functions.len(),
        index
            .functions
            .iter()
            .filter(|f| !f.name.starts_with("FUN_"))
            .count()
    );
    let again = session.ensure_index(&binary).expect("index again");
    assert_eq!(again.functions.len(), index.functions.len());
    assert_eq!(session.counters().analysis_runs, 1, "one import");
    assert_eq!(session.counters().cache_hits, 1, "second index reads disk");

    // Prefer a real export so decompilation has a named target.
    let pe = makingrest_static::PeFile::open(&binary).unwrap();
    let export = pe
        .export_details()
        .into_iter()
        .find(|e| e.forwarder.is_none() && e.rva != 0)
        .expect("an export");
    eprintln!("decompiling {} at {:#x}", export.name, export.rva);
    let func = session
        .decompile(&binary, export.rva as u64)
        .expect("decompile");
    assert!(
        func.pseudo_c
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty()),
        "pseudocode non-empty for {}",
        export.name
    );
    eprintln!(
        "pseudocode bytes: {}",
        func.pseudo_c.as_ref().unwrap().len()
    );
    let mut expected_cache_hits = 1;
    if func.end_rva.is_some_and(|end| end > export.rva as u64 + 1) {
        let interior = session
            .decompile(&binary, export.rva as u64 + 1)
            .expect("interior address uses containing function cache");
        assert_eq!(interior.entry_rva, func.entry_rva);
        expected_cache_hits += 1;
        assert_eq!(
            session.counters().cache_hits,
            expected_cache_hits,
            "interior address shares the entry cache"
        );
    }
    let func2 = session
        .decompile(&binary, export.rva as u64)
        .expect("cached decompile");
    assert_eq!(func2.name, func.name);
    expected_cache_hits += 1;
    assert_eq!(
        session.counters().cache_hits,
        expected_cache_hits,
        "per-function cache"
    );

    let xrefs = session.xrefs(&binary, &[export.rva as u64]).expect("xrefs");
    eprintln!("xrefs rows: {}", xrefs.len());

    // Several targets in one run, through the real batch launcher.
    let targets: Vec<u64> = pe
        .export_details()
        .into_iter()
        .filter(|e| e.forwarder.is_none() && e.rva != 0 && e.rva != export.rva)
        .map(|e| e.rva as u64)
        .take(2)
        .collect();
    assert_eq!(targets.len(), 2);
    let batch = session.xrefs(&binary, &targets).expect("batch xrefs");
    for target in &targets {
        assert!(batch.iter().any(|r| r.to_rva == *target), "{batch:?}");
    }
    let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
    let work = cache.join("ghidra-v2").join(sha);
    assert!(!work.join(format!("{:#x}", targets[1])).exists());

    // Trace and router paths through DirectAnalysis.
    let ghidra = makingrest_re::GhidraAnalysis::new(session.clone());
    let dotnet = DotnetAnalysis::new(tools.dnspy.clone(), &cache, Duration::from_secs(60));
    let engine = DirectAnalysis::with_parts(tools.clone(), Some(ghidra), dotnet);
    let graph = engine
        .trace(
            &TraceRequest {
                path: binary.clone(),
                mode: "call_graph".into(),
                start: Some(format!("{:#x}", export.rva)),
                direction: Some("callees".into()),
                depth: Some(1),
                ..TraceRequest::default()
            },
            &never,
        )
        .expect("call graph");
    eprintln!(
        "call graph keys: {}",
        graph["nodes"].as_array().map_or(0, Vec::len)
    );
    let feature = engine
        .trace(
            &TraceRequest {
                path: binary.clone(),
                mode: "feature".into(),
                query: Some(export.name.clone()),
                ..TraceRequest::default()
            },
            &never,
        )
        .expect("feature");
    assert!(
        !feature["matches"].as_array().unwrap().is_empty(),
        "{feature}"
    );
    let pseudo = engine
        .decompile(
            &DecompileRequest {
                path: binary.clone(),
                address: Some(pe.image_base + export.rva as u64),
                function: None,
                view: "pseudocode".into(),
                limit: None,
            },
            &never,
        )
        .expect("decompile via engine");
    assert!(pseudo["pseudocode"].as_str().is_some_and(|s| !s.is_empty()));
    let callers = engine
        .decompile(
            &DecompileRequest {
                path: binary.clone(),
                address: Some(export.rva as u64),
                function: None,
                view: "callers".into(),
                limit: None,
            },
            &never,
        )
        .expect("callers");
    eprintln!("callers: {}", callers["count"]);
    let counters = engine.counters();
    eprintln!("counters: {counters:?}");
    assert!(counters.cache_hits >= 2);
    let _ = json!({});
}

/// Builds `fixtures/rtti.cpp`, a stripped C++ module, with the bundled clang.
fn build_rtti_fixture(payload: &Path, out: &Path) {
    let clang = payload.join("toolchains/llvm/bin/clang++.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rtti.cpp");
    let built = std::process::Command::new(&clang)
        .args(["--target=x86_64-pc-windows-msvc", "-O2", "-frtti"])
        .args(["-fno-exceptions", "-nostdlib", "-shared", "-fuse-ld=lld"])
        .args(["-Xlinker", "/entry:_DllMainCRTStartup"])
        .args(["-Xlinker", "/opt:noicf", "-o"])
        .arg(out)
        .arg(&source)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", clang.display()));
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn rtti_gives_virtual_methods_their_class_in_index_and_pseudocode() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    // Ghidra refuses a project under a folder whose name starts with a dot.
    let dir = tempfile::Builder::new()
        .prefix("makingrest-rtti-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("rtti.dll");
    build_rtti_fixture(&payload, &binary);
    let session = Arc::new(GhidraSession::new(
        tools.ghidra_tool().expect("ghidra tool"),
        dir.path().join("cache"),
        Duration::from_secs(300),
        Duration::from_secs(120),
        Duration::from_secs(180),
    ));
    let index = session.ensure_index(&binary).expect("index");
    let names: Vec<&str> = index.functions.iter().map(|f| f.name.as_str()).collect();
    // Without the RTTI pass every one of these is `FUN_<address>`. `Player` inherits
    // slot 1, so it stays with `Entity`, and its `Listener` table is 0x18 bytes in.
    for method in [
        "Entity::vfunc_0",
        "Entity::vfunc_1",
        "Entity::vfunc_2",
        "Listener::vfunc_0",
        "Player::vfunc_0",
        "Player::vfunc_2",
        "Player::vfunc_0_at_0x18",
    ] {
        assert!(names.contains(&method), "{method} in {names:?}");
    }
    assert!(!names.contains(&"Player::vfunc_1"), "{names:?}");
    assert!(!names.iter().any(|n| n.starts_with("FUN_")), "{names:?}");

    let engine = DirectAnalysis::with_parts(
        tools.clone(),
        Some(makingrest_re::GhidraAnalysis::new(session.clone())),
        DotnetAnalysis::new(None, dir.path(), Duration::from_secs(1)),
    );
    let pseudocode = |function: &str| {
        let out = engine
            .decompile(
                &DecompileRequest {
                    path: binary.clone(),
                    address: None,
                    function: Some(function.into()),
                    view: "pseudocode".into(),
                    limit: None,
                },
                &never,
            )
            .unwrap_or_else(|e| panic!("{function}: {e}"));
        assert_eq!(out["function"], function, "{out}");
        let code = out["pseudocode"].as_str().unwrap().to_string();
        eprintln!("{code}");
        assert!(!code.contains("FUN_"), "{code}");
        assert!(!code.contains("undefined"), "{code}");
        code
    };
    let damage = pseudocode("Player::vfunc_0");
    assert!(damage.contains("Player::vfunc_0(Player *this,"), "{damage}");
    assert!(
        damage.contains("Entity::vfunc_0((Entity *)this,"),
        "{damage}"
    );
    // `this` would be wrong here: the pointer is to the `Listener` inside a `Player`.
    let event = pseudocode("Player::vfunc_0_at_0x18");
    assert!(!event.contains("this"), "{event}");
    let frame = pseudocode("RunFrame");
    assert!(frame.contains("PTR_Player_vftable_"), "{frame}");
    assert!(frame.contains("PTR_Listener_vftable_"), "{frame}");
}
/// The index script as version 2 of the cache had it: no names from RTTI.
fn write_version_2_scripts(current: &Path, out: &Path) {
    std::fs::create_dir_all(out).unwrap();
    let text = std::fs::read_to_string(current.join("ExportFunctions.java")).unwrap();
    let version = format!(
        r#"\"cache_version\":{},"#,
        makingrest_static::ghidra::GHIDRA_CACHE_VERSION
    );
    let naming = r#"args[1].equals("name-methods")"#;
    assert!(text.contains(&version) && text.contains(naming));
    let old = text
        .replace(&version, r#"\"cache_version\":2,"#)
        .replace(naming, "false");
    std::fs::write(out.join("ExportFunctions.java"), old).unwrap();
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn an_old_project_gains_class_names_without_a_new_analysis() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let dir = tempfile::Builder::new()
        .prefix("makingrest-upgrade-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("rtti.dll");
    build_rtti_fixture(&payload, &binary);
    let current = tools.ghidra_tool().expect("ghidra tool");
    let mut old = current.clone();
    old.script_dir = dir.path().join("scripts");
    write_version_2_scripts(&current.script_dir, &old.script_dir);
    let cache = dir.path().join("cache");
    let session = |tool| {
        let timeout = Duration::from_secs(300);
        GhidraSession::new(tool, &cache, timeout, timeout, timeout)
    };
    // The import works; only its index is refused, for being version 2.
    session(old).ensure_index(&binary).unwrap_err();
    let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
    let work = cache.join("ghidra-v2").join(sha);
    let index = std::fs::read_to_string(work.join("functions.json")).unwrap();
    assert!(index.contains("FUN_1800011b0"), "{index}");
    assert!(!index.contains("vfunc_"), "{index}");
    let mut meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(work.join("meta.json")).unwrap()).unwrap();
    meta["cache_version"] = json!(2);
    std::fs::write(work.join("meta.json"), meta.to_string()).unwrap();

    let upgraded = session(current);
    let index = upgraded.ensure_index(&binary).expect("upgrade");
    let method = index.by_name("Player::vfunc_0").expect("a class name");
    let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap();
    assert!(
        log.contains("-process") && !log.contains("-import"),
        "{log}"
    );
    assert!(!log.contains("ANALYZING all memory"), "{log}");
    // A separate, read-only run sees the names, so they were saved in the project.
    let function = upgraded.decompile(&binary, method.entry_rva).unwrap();
    let code = function.pseudo_c.unwrap();
    assert!(code.contains("Player::vfunc_0(Player *this,"), "{code}");
    assert!(code.contains("Entity::vfunc_0("), "{code}");
    assert_eq!(upgraded.counters().analysis_runs, 2, "upgrade, decompile");
}

#[test]
#[ignore = "needs the bundled dnSpyEx and a .NET assembly"]
fn dnspy_cache_builds_and_serves_types_and_csharp() {
    let Some((tools, _)) = payload_tools() else {
        eprintln!("no payload; skipping");
        return;
    };
    let dnspy = tools.dnspy.clone().expect("dnspy path");
    let binary = PathBuf::from(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\mscorlib.dll");
    if !binary.is_file() {
        eprintln!("no mscorlib.dll; skipping");
        return;
    }
    let cache = tempfile::tempdir().unwrap();
    let analysis = DotnetAnalysis::new(Some(dnspy), cache.path(), Duration::from_secs(300));
    let types = analysis
        .inspect_types(&binary, Some("System.String"), 5)
        .expect("types");
    eprintln!("types: {}", types["types"].as_array().map_or(0, Vec::len));
    assert!(!types["types"].as_array().unwrap().is_empty(), "{types}");
    let pseudo = analysis
        .decompile(&binary, "System.String.Trim", "pseudocode")
        .expect("pseudocode");
    assert!(pseudo["pseudocode"].as_str().is_some());
    eprintln!(
        "pseudo sample: {}",
        pseudo["pseudocode"]
            .as_str()
            .unwrap()
            .chars()
            .take(200)
            .collect::<String>()
    );
}
