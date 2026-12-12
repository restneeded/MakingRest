//! The offline eval in `evals/re-toolpack`: schema size, routing, crash extraction, and
//! evidence persistence, checked against the limits in its `expect.json`. No model, no
//! network, and no REA install: REA is played by the in-process mock server. Run with
//! `-- --nocapture` to see the numbers.

use makingrest_re::crash;
use makingrest_re::mock::MockServer;
use makingrest_re::probe::Pe;
use makingrest_re::{Catalog, Family, ReConfig, ReToolkit, ServerCommand, specs};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/re-toolpack")
}

fn expect() -> Value {
    let text = std::fs::read_to_string(root().join("expect.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn fixture(name: &str) -> String {
    root().join(name).display().to_string()
}

fn never() -> bool {
    false
}

fn report(section: &str, numbers: Value) {
    println!("re_eval {section}: {numbers}");
}

fn config(dir: &Path, run: &str) -> ReConfig {
    let mut cfg = ReConfig::new(dir.join(run));
    cfg.install_dir = dir.join("no-rea");
    cfg.memory_db = Some(dir.join("memory.db"));
    cfg.run_id = Some(run.to_string());
    cfg
}

/// A toolkit on the mock server, as if REA were installed.
fn with_mock(mut cfg: ReConfig, tools: Vec<Value>) -> ReToolkit {
    cfg.server = Some(ServerCommand {
        program: PathBuf::from("mock"),
        ..ServerCommand::default()
    });
    let mut client = MockServer::new(tools).connect();
    client.initialize(Duration::from_secs(5), &never).unwrap();
    ReToolkit::connected(cfg, client)
}

fn call(kit: &ReToolkit, name: &str, args: Value) -> Value {
    let out = kit.call(name, &args, &root(), &never);
    assert!(out.ok, "{name} failed: {}", out.content);
    serde_json::from_str(&out.content).unwrap()
}

fn all_tools(extra: usize) -> Vec<Value> {
    let mut tools = MockServer::sample_tools();
    tools.extend(MockServer::large_catalog(extra));
    tools
}

#[test]
fn schema_size() {
    let limits = &expect()["schema"];
    let definitions: usize = specs()
        .iter()
        .map(|s| {
            json!({"name": s.name, "description": s.description, "parameters": s.parameters})
                .to_string()
                .len()
        })
        .sum();
    let catalog = Catalog::from_tools("eval", &all_tools(220));
    let native: BTreeSet<Family> = [Family::Native].into();
    let scoped = Catalog::compact_bytes(&catalog.in_scope(&native));
    let reduction = catalog.raw_bytes / definitions;
    report(
        "schema",
        json!({
            "tools": specs().len(),
            "definition_bytes": definitions,
            "approx_tokens": definitions / 4,
            "full_catalog_bytes": catalog.raw_bytes,
            "reduction": format!("{reduction}x"),
            "native_listing_bytes": scoped,
        }),
    );
    assert!(definitions <= limits["max_tool_definition_bytes"].as_u64().unwrap() as usize);
    assert!(reduction >= limits["min_reduction_vs_full_catalog"].as_u64().unwrap() as usize);
    assert!(scoped <= limits["max_scoped_listing_bytes"].as_u64().unwrap() as usize);
}

#[test]
fn routing_speed() {
    let e = expect();
    let limits = &e["routing"];
    let dir = tempfile::tempdir().unwrap();
    let tools = all_tools(limits["extra_catalog_tools"].as_u64().unwrap() as usize);
    let kit = with_mock(config(dir.path(), "routing"), tools);
    let binary = fixture(e["binary"].as_str().unwrap());

    let start = Instant::now();
    let first = call(
        &kit,
        "re_decompile",
        json!({"path": binary, "address": "0x140001010"}),
    );
    let first_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(first["via"], "procedure_pseudo_code");
    let first_requests = kit.stats().server_requests;

    let warm = limits["warm_calls"].as_u64().unwrap() as u32;
    let before = kit.stats().server_requests;
    let start = Instant::now();
    for i in 0..warm {
        let view = ["pseudocode", "assembly", "callers"][i as usize % 3];
        let address = format!("{:#x}", 0x1_4000_1000u64 + u64::from(i) * 0x10);
        call(
            &kit,
            "re_decompile",
            json!({"path": binary, "address": address, "view": view}),
        );
    }
    let warm_ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(warm);
    let per_call = f64::from(kit.stats().server_requests - before) / f64::from(warm);

    // A crash diagnosis: two model calls, however many REA requests sit behind them.
    let dump = fixture("dumps/access-violation.dmp");
    let before = kit.stats().server_requests;
    let start = Instant::now();
    call(&kit, "re_crash_analyze", json!({"path": dump}));
    let correlated = call(
        &kit,
        "re_crash_correlate",
        json!({"dump": dump, "binary": binary}),
    );
    let diagnosis_ms = start.elapsed().as_secs_f64() * 1000.0;
    let behind = kit.stats().server_requests - before;
    assert!(correlated["sites"][0]["pseudocode"]["via"].is_string());
    let model_calls = 2;

    report(
        "routing",
        json!({
            "catalog_tools": MockServer::sample_tools().len() + 220,
            "first_call_ms": format!("{first_ms:.1}"),
            "first_call_server_requests": first_requests,
            "warm_call_ms": format!("{warm_ms:.2}"),
            "server_requests_per_warm_call": per_call,
            "crash_diagnosis_model_calls": model_calls,
            "rea_requests_behind_them": behind,
            "crash_diagnosis_ms": format!("{diagnosis_ms:.1}"),
        }),
    );
    assert!(first_ms <= limits["max_first_call_ms"].as_f64().unwrap());
    assert!(warm_ms <= limits["max_warm_call_ms"].as_f64().unwrap());
    assert!(
        per_call
            <= limits["max_server_requests_per_warm_call"]
                .as_f64()
                .unwrap()
    );
    assert!(
        model_calls
            <= limits["max_model_calls_for_a_crash_diagnosis"]
                .as_u64()
                .unwrap()
    );
    assert!(
        behind >= 3,
        "one correlate call should stand for several REA requests"
    );
}

#[test]
fn crash_extraction() {
    let e = expect();
    let pe = Pe::open(Path::new(&fixture(e["binary"].as_str().unwrap()))).unwrap();
    let mut rows = Vec::new();
    for case in e["crashes"].as_array().unwrap() {
        let path = fixture(case["dump"].as_str().unwrap());
        let start = Instant::now();
        let a = crash::analyze(Path::new(&path), 12, 12).unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let s = &a.summary;
        let blamed = a.blamed.clone().unwrap();
        let rva = format!("{:#x}", blamed.rva);
        let export = pe.nearest_export(blamed.rva as u32);
        let bytes = s.to_string().len();
        assert_eq!(s["exception"]["code"], case["code"], "{path}");
        assert_eq!(a.exception_name, case["exception_name"].as_str().unwrap());
        assert!(
            s["exception"]["meaning"]
                .as_str()
                .unwrap()
                .contains(case["meaning_contains"].as_str().unwrap()),
            "{s}"
        );
        assert_eq!(
            a.faulting.as_ref().unwrap().name,
            case["faulting_module"].as_str().unwrap()
        );
        assert_eq!(blamed.name, case["blamed_module"].as_str().unwrap());
        assert_eq!(rva, case["rva"].as_str().unwrap());
        assert_eq!(export.as_deref(), case["nearest_export"].as_str());
        assert_eq!(
            a.signature.as_ref().unwrap().key(),
            case["signature"].as_str().unwrap()
        );
        assert!(bytes <= case["max_summary_bytes"].as_u64().unwrap() as usize);
        rows.push(json!({
            "dump": case["dump"],
            "signature": a.signature.as_ref().unwrap().key(),
            "export": export,
            "summary_bytes": bytes,
            "full_bytes": a.full.to_string().len(),
            "ms": format!("{ms:.1}"),
        }));
    }
    report("crashes", json!(rows));
}

#[test]
fn evidence_persists_across_runs() {
    let e = expect();
    let limits = &e["persistence"];
    let dir = tempfile::tempdir().unwrap();
    let binary = fixture(e["binary"].as_str().unwrap());
    let dump = fixture("dumps/access-violation.dmp");
    let signature = e["crashes"][0]["signature"].as_str().unwrap();
    let cause = limits["root_cause"].as_str().unwrap();
    let layout = limits["struct"].as_array().unwrap();

    // Run 1 finds the crash and saves what it learned.
    let one = ReToolkit::new(config(dir.path(), "run-1"));
    let first = call(&one, "re_crash_analyze", json!({"path": dump}));
    assert_eq!(first["saved"], "new signature, recorded");
    let saved = call(
        &one,
        "re_evidence",
        json!({"path": binary, "record": [
            {"kind": "crash", "key": signature, "value": cause, "status": "diagnosed"},
            {"kind": "struct", "key": layout[0], "value": layout[1], "status": "confirmed"}
        ]}),
    );
    assert_eq!(saved["results"][0]["status"], "diagnosed");
    drop(one);

    // Run 2, a later run or a parallel executor, sees it on the next occurrence.
    let two = ReToolkit::new(config(dir.path(), "run-2"));
    let again = call(&two, "re_crash_analyze", json!({"path": dump}));
    assert_eq!(again["known"]["seen"], 2);
    assert_eq!(again["known"]["root_cause"], cause);
    let probed = call(&two, "re_probe", json!({"path": binary}));
    assert!(
        probed["known"]["confirmed"].as_u64().unwrap() >= 1,
        "{probed}"
    );
    drop(two);

    // Run 3 correlates with REA and gets the layout and the diagnosis in the same answer.
    let three = with_mock(config(dir.path(), "run-3"), MockServer::sample_tools());
    let correlated = call(
        &three,
        "re_crash_correlate",
        json!({"dump": dump, "binary": binary}),
    );
    let known = &correlated["known"];
    assert_eq!(known["this_crash"]["root_cause"], cause);
    assert!(
        known["facts"]
            .to_string()
            .contains(layout[1].as_str().unwrap()),
        "{correlated}"
    );
    assert!(correlated.get("unknowns").is_none(), "{correlated}");
    let last = call(&three, "re_crash_analyze", json!({"path": dump}));
    let runs = limits["runs"].as_u64().unwrap();
    assert_eq!(last["known"]["seen"], runs);
    report(
        "persistence",
        json!({
            "runs": runs,
            "seen": last["known"]["seen"],
            "diagnosis_carried": true,
            "facts_in_correlation": known["facts"].as_array().map_or(0, Vec::len),
        }),
    );
}
