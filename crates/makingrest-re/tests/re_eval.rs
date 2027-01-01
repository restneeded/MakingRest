//! The offline eval in `evals/re-toolpack`: schema size, routing, crash extraction, and
//! evidence persistence, checked against the limits in its `expect.json`. No model, no
//! network, and no external agent runtime: the tools are answered by an in-process fake
//! `Analysis` engine. Run with `-- --nocapture` to see the numbers.

use makingrest_re::crash;
use makingrest_re::{
    Analysis, AnalysisCounters, AnalysisTools, DecompileRequest, DirectAnalysis, ReConfig,
    ReToolkit, specs, specs_for,
};
use makingrest_static::PeFile as Pe;
use makingrest_wbcore::{ProfileInputs, resolve as resolve_profile};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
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

#[derive(Debug)]
struct FakeAnalysis {
    calls: Mutex<Vec<String>>,
    counters: Mutex<AnalysisCounters>,
}

impl FakeAnalysis {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            counters: Mutex::new(AnalysisCounters::default()),
        }
    }
    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
    fn record(&self, label: &str) {
        self.calls.lock().unwrap().push(label.to_string());
    }
}

impl Analysis for FakeAnalysis {
    fn tools(&self) -> Value {
        json!({"dnspy":"dnspy","die":"die","zword":"zword"})
    }

    fn inspect(
        &self,
        _path: &Path,
        view: &str,
        _filter: Option<&str>,
        _limit: Option<usize>,
        _cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        self.record("inspect");
        match view {
            "summary" => Ok(json!({"machine":"x86_64","entry_rva":"0x1000"})),
            other => Ok(json!({ "view": other })),
        }
    }

    fn search(
        &self,
        _path: &Path,
        kind: &str,
        _query: &str,
        _limit: Option<usize>,
        _cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        self.record("search");
        match kind {
            "procedures" => Ok(json!({
                "procedures": (1..=5)
                    .map(|i| format!("{:x}", 0x1000 + i * 0x10))
                    .map(|rva| json!({
                        "name": format!("sub_{rva}"),
                        "rva": format!("0x{rva}"),
                        "source": "zword",
                    }))
                    .collect::<Vec<_>>(),
                "count": 5,
            })),
            other => Ok(json!({"kind": other, "results": []})),
        }
    }

    fn decompile(
        &self,
        req: &DecompileRequest,
        _cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let rva = req.address.unwrap_or(0x1010) & 0xffff;
        self.record(&format!("decompile:{}:{rva:#x}", req.view));
        let rva_s = format!("{rva:#x}");
        match req.view.as_str() {
            "pseudocode" => Ok(json!({
                "function": format!("sub_{rva:x}"),
                "rva": rva_s,
                "pseudocode": "int f(int n) { return n + 1; }",
            })),
            "assembly" => Ok(json!({
                "function": format!("sub_{rva:x}"),
                "rva": rva_s,
                "instructions": [{"rva": rva_s, "va": format!("{:#x}", 0x1_4000_0000u64 + rva), "text": "ret"}],
                "count": 1,
            })),
            "callers" => Ok(json!({
                "function": format!("sub_{rva:x}"),
                "rva": rva_s,
                "callers": [{"from_rva":"0x1020","function":"caller","kind":"call","source":"zword"}],
                "count": 1,
            })),
            "callees" => Ok(json!({
                "function": format!("sub_{rva:x}"),
                "rva": rva_s,
                "callees": [{"rva":"0x1040","name":"callee","source":"zword"}],
                "count": 1,
            })),
            other => Err(format!("unknown view `{other}`")),
        }
    }

    fn counters(&self) -> AnalysisCounters {
        *self.counters.lock().unwrap()
    }
}

fn config(dir: &Path, run: &str) -> ReConfig {
    let mut cfg = ReConfig::new(dir.join(run));
    cfg.cache_dir = dir.join("cache");
    cfg.memory_db = Some(dir.join("memory.db"));
    cfg.run_id = Some(run.to_string());
    cfg
}

fn default_engine() -> DirectAnalysis {
    let tools = AnalysisTools::default();
    let dotnet =
        makingrest_re::DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1));
    DirectAnalysis::with_parts(tools, dotnet)
}

fn kit_with_fake(cfg: ReConfig) -> (ReToolkit, std::sync::Arc<FakeAnalysis>) {
    let fake = std::sync::Arc::new(FakeAnalysis::new());
    let kit = ReToolkit::with_analysis(cfg, fake.clone());
    (kit, fake)
}

fn call(kit: &ReToolkit, name: &str, args: Value) -> Value {
    let out = kit.call(name, &args, &root(), &never);
    assert!(out.ok, "{name} failed: {}", out.content);
    serde_json::from_str(&out.content).unwrap_or(Value::String(out.content))
}

#[test]
fn schema_size() {
    let limits = &expect()["schema"];
    let full = specs();
    let definitions: usize = full
        .iter()
        .map(|s| {
            json!({"name": s.name, "description": s.description, "parameters": s.parameters})
                .to_string()
                .len()
        })
        .sum();
    let native = specs_for(&resolve_profile(&ProfileInputs::default()));
    let dotnet = specs_for(&resolve_profile(&ProfileInputs {
        engine: Some(makingrest_wbcore::EngineFamily::DotNet),
        ..ProfileInputs::default()
    }));
    report(
        "schema",
        json!({
            "tools": full.len(),
            "native_tools": native.len(),
            "dotnet_tools": dotnet.len(),
            "definition_bytes": definitions,
            "approx_tokens": definitions / 4,
        }),
    );
    assert_eq!(full.len(), limits["tools"].as_u64().unwrap() as usize);
    assert_eq!(
        native.len(),
        limits["native_tool_count"].as_u64().unwrap() as usize
    );
    assert_eq!(
        dotnet.len(),
        limits["dotnet_tool_count"].as_u64().unwrap() as usize
    );
    assert!(definitions <= limits["max_tool_definition_bytes"].as_u64().unwrap() as usize);
    let text = serde_json::to_string(
        &full
            .iter()
            .map(|s| json!({"name": s.name, "description": s.description}))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for word in limits["forbidden_words"].as_array().unwrap() {
        let word = word.as_str().unwrap();
        assert!(!text.contains(word), "specs still mention {word}");
    }
    assert_eq!(full, specs(), "byte identical across calls");
}

#[test]
fn routing_speed() {
    let e = expect();
    let limits = &e["routing"];
    let dir = tempfile::tempdir().unwrap();
    let (kit, fake) = kit_with_fake(config(dir.path(), "routing"));
    let binary = fixture(e["binary"].as_str().unwrap());

    let start = Instant::now();
    let first = call(
        &kit,
        "re_decompile",
        json!({"path": binary, "address": "0x140001010"}),
    );
    let first_ms = start.elapsed().as_secs_f64() * 1000.0;
    // The default view of native code is pseudocode.
    assert!(first["result"]["pseudocode"].is_string(), "{first}");

    let warm = limits["warm_calls"].as_u64().unwrap() as u32;
    let before = fake.calls();
    let start = Instant::now();
    for i in 0..warm {
        let view = ["pseudocode", "assembly", "callers"][i as usize % 3];
        let address = format!("{:#x}", 0x1_4000_1000u64 + u64::from(i) * 0x10);
        let out = call(
            &kit,
            "re_decompile",
            json!({"path": binary, "address": address, "view": view}),
        );
        assert!(out["result"].is_object(), "{out}");
    }
    let warm_ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(warm);
    let per_call = f64::from((fake.calls() - before) as u32) / f64::from(warm);

    // A crash diagnosis: two model calls, however many engine calls sit behind them.
    let dump = fixture("dumps/access-violation.dmp");
    let before = fake.calls();
    let start = Instant::now();
    call(&kit, "re_crash_analyze", json!({"path": dump}));
    let correlated = call(
        &kit,
        "re_crash_correlate",
        json!({"dump": dump, "binary": binary}),
    );
    let diagnosis_ms = start.elapsed().as_secs_f64() * 1000.0;
    let behind = fake.calls() - before;
    // Native code: the fault site is read as pseudocode, assembly, and callers.
    let site = &correlated["sites"][0];
    assert!(site["pseudocode"]["pseudocode"].is_string(), "{correlated}");
    assert_eq!(
        site["assembly"]["around_fault"],
        json!(["=> 0x1024 ret"]),
        "{correlated}"
    );
    assert_eq!(
        site["callers"]["callers"][0]["function"], "caller",
        "{correlated}"
    );
    // Any further frame in the module is read as pseudocode too.
    for site in &correlated["sites"].as_array().unwrap()[1..] {
        assert!(site["pseudocode"]["pseudocode"].is_string(), "{correlated}");
    }
    let model_calls = 2;

    report(
        "routing",
        json!({
            "first_call_ms": format!("{first_ms:.2}"),
            "warm_call_ms": format!("{warm_ms:.3}"),
            "engine_calls_per_warm_call": per_call,
            "crash_diagnosis_model_calls": model_calls,
            "engine_calls_behind_them": behind,
            "crash_diagnosis_ms": format!("{diagnosis_ms:.2}"),
        }),
    );
    assert!(first_ms <= limits["max_first_call_ms"].as_f64().unwrap());
    assert!(warm_ms <= limits["max_warm_call_ms"].as_f64().unwrap());
    assert!(
        per_call <= 1.0,
        "one engine call per model call, saw {per_call}"
    );
    assert!(
        model_calls
            <= limits["max_model_calls_for_a_crash_diagnosis"]
                .as_u64()
                .unwrap()
    );
    assert!(
        behind as u64
            >= limits["min_engine_calls_behind_correlation"]
                .as_u64()
                .unwrap(),
        "correlation should be handled in one model call, behind={behind}"
    );
}

/// A search and a read of each of the five procedures it found: one model call instead of
/// six, with the same engine work and the same answers.
#[test]
fn composition() {
    let e = expect();
    let limits = &e["compose"];
    let dir = tempfile::tempdir().unwrap();
    let binary = fixture(e["binary"].as_str().unwrap());
    let search = json!({"path": binary, "query": "sub", "kind": "procedures"});

    let (kit, fake) = kit_with_fake(config(dir.path(), "one-by-one"));
    let mut answers = Vec::new();
    let start = Instant::now();
    answers.push(call(&kit, "re_search", search.clone()));
    let procedures = answers[0]["result"]["procedures"].clone();
    for procedure in procedures.as_array().unwrap() {
        answers.push(call(
            &kit,
            "re_decompile",
            json!({"path": binary, "address": procedure["rva"]}),
        ));
    }
    let apart_ms = start.elapsed().as_secs_f64() * 1000.0;
    let apart_engine = fake.calls.lock().unwrap().clone();
    let apart_bytes: usize = answers.iter().map(|a| a.to_string().len()).sum();
    let apart_calls = answers.len();

    let (kit, fake) = kit_with_fake(config(dir.path(), "composed"));
    let start = Instant::now();
    let composed = [call(
        &kit,
        "re_analysis_compose",
        json!({"steps": [
            {"id": "find", "op": "re_search", "args": search},
            {"id": "read", "op": "re_decompile", "foreach": "$find.procedures",
                "args": {"path": binary, "address": "$item.rva"}},
        ]}),
    )];
    let composed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let composed_engine = fake.calls.lock().unwrap().clone();
    let bytes = composed[0].to_string().len();

    report(
        "compose",
        json!({
            "model_calls_one_by_one": apart_calls,
            "model_calls_composed": composed.len(),
            "engine_calls_one_by_one": apart_engine.len(),
            "engine_calls_composed": composed_engine.len(),
            "answer_bytes_one_by_one": apart_bytes,
            "answer_bytes_composed": bytes,
            "ms_one_by_one": format!("{apart_ms:.2}"),
            "ms_composed": format!("{composed_ms:.2}"),
        }),
    );
    let limit = |name: &str| limits[name].as_u64().unwrap() as usize;
    let results = composed[0]["result"].as_array().unwrap();
    assert_eq!(results.len(), limit("items"));
    for (one, alone) in results.iter().zip(&answers[1..]) {
        assert_eq!(one["result"], alone["result"]);
    }
    let reads: std::collections::BTreeSet<&String> = composed_engine[1..].iter().collect();
    assert_eq!(reads.len(), limit("items"), "each procedure is read once");
    assert_eq!(apart_calls, limit("model_calls_one_by_one"));
    assert!(composed.len() <= limit("max_model_calls"));
    assert_eq!(composed_engine, apart_engine, "no analysis runs twice");
    assert_eq!(composed_engine.len(), limit("engine_calls"));
    assert!(bytes <= limit("max_answer_bytes"));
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
fn stored_queries() {
    let limits = &expect()["query"];
    let count = limits["rows"].as_u64().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<Value> = (0..count)
        .map(|i| {
            json!({"id": i, "address": format!("{:#x}", 0x7ff6_0000_0000u64 + i * 7919 % count * 16),
                "class": format!("class_{}", i % 300), "hits": i * 31 % 1000})
        })
        .collect();
    let text = json!({"rows": rows}).to_string();
    let file = dir.path().join("rows.json");
    std::fs::write(&file, &text).unwrap();
    let cfg = config(dir.path(), "query");
    let db = cfg.memory_db.clone().unwrap();
    let handle = makingrest_re::spill::index_file(&db, &file, &text, "synthetic rows").unwrap();
    // One right row for each left address, in another order and as numbers.
    let symbols: Vec<Value> = (0..count)
        .map(|i| json!({"at": 0x7ff6_0000_0000u64 + i * 16, "symbol": format!("sub_{i}")}))
        .collect();
    let symbols = json!({"symbols": symbols}).to_string();
    let file = dir.path().join("symbols.json");
    std::fs::write(&file, &symbols).unwrap();
    let right =
        makingrest_re::spill::index_file(&db, &file, &symbols, "synthetic symbols").unwrap();
    // The same rows later and in reverse: the first 100 are gone, 100 are new, and every
    // tenth row that stayed has other hits. `seen` differs everywhere.
    let later: Vec<Value> = (100..count + 100)
        .rev()
        .map(|i| {
            let mut row = rows.get(i as usize).cloned().unwrap_or(json!({"id": i}));
            row["seen"] = json!(i);
            if i % 10 == 0 {
                row["hits"] = json!(5000);
            }
            row
        })
        .collect();
    let later = json!({"rows": later}).to_string();
    let file = dir.path().join("later.json");
    std::fs::write(&file, &later).unwrap();
    let after = makingrest_re::spill::index_file(&db, &file, &later, "synthetic later").unwrap();
    let (kit, _fake) = kit_with_fake(cfg);
    let mut numbers = Vec::new();
    for (name, args, total) in [
        ("plain", json!({}), count),
        (
            "diff",
            json!({"diff": {"handle": after, "path": "rows[*]", "on": "id", "ignore": ["seen"],
                "kinds": ["added", "removed", "changed"]},
                "sort": [{"path": "key", "order": "asc"}]}),
            200 + (count - 100) / 10,
        ),
        (
            "diff all",
            json!({"diff": {"handle": after, "path": "rows[*]", "on": "id"}}),
            count + 100,
        ),
        (
            "top",
            json!({"sort": [{"path": "hits", "order": "desc"}, {"path": "address", "order": "asc"}], "top": 50}),
            50,
        ),
        (
            "distinct",
            json!({"select": ["class"], "distinct": true}),
            300,
        ),
        ("group", json!({"group": "class"}), 300),
        (
            "join",
            json!({"join": {"handle": right, "path": "symbols[*]", "left_key": "address", "right_key": "at"},
                "select": ["left.id", "right.symbol"], "sort": [{"path": "right.at", "order": "asc"}]}),
            count,
        ),
    ] {
        let mut args = args;
        args["handle"] = json!(handle);
        args["path"] = json!("rows[*]");
        args["limit"] = json!(200);
        let start = Instant::now();
        let page = call(&kit, "re_evidence_query", args);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let bytes = page.to_string().len();
        assert_eq!(page["total"], total, "{name}");
        assert!(
            bytes <= limits["max_page_bytes"].as_u64().unwrap() as usize,
            "{name}"
        );
        assert!(ms <= limits["max_query_ms"].as_f64().unwrap(), "{name}");
        numbers.push(
            json!({"query": name, "page_bytes": bytes, "shown": page["shown"],
            "ms": format!("{ms:.1}")}),
        );
    }
    report(
        "query",
        json!({"rows": count, "source_bytes": text.len(), "queries": numbers}),
    );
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
    let one = ReToolkit::with_analysis(
        config(dir.path(), "run-1"),
        std::sync::Arc::new(default_engine()),
    );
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
    let two = ReToolkit::with_analysis(
        config(dir.path(), "run-2"),
        std::sync::Arc::new(default_engine()),
    );
    let again = call(&two, "re_crash_analyze", json!({"path": dump}));
    assert_eq!(again["known"]["seen"], 2);
    assert_eq!(again["known"]["root_cause"], cause);
    let probed = call(&two, "re_probe", json!({"path": binary}));
    assert!(
        probed["known"]["confirmed"].as_u64().unwrap() >= 1,
        "{probed}"
    );
    drop(two);

    // Run 3 correlates with the fake engine and gets the layout and diagnosis in one answer.
    let (three, _fake) = kit_with_fake(config(dir.path(), "run-3"));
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
