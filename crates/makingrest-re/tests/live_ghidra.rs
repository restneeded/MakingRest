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
