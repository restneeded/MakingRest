//! The analysis engine on a built RestDecomp, with no Ghidra at all. Reads DLLs that every
//! Windows has:
//!
//! ```text
//! MAKINGREST_RESTDECOMP=target/restdecomp/restdecomp.exe \
//!   cargo test -p makingrest-re --test live_restdecomp -- --ignored
//! ```
#![cfg(windows)]

use makingrest_re::analysis::{Analysis, DecompileRequest, DirectAnalysis, TraceRequest};
use makingrest_re::backends::AnalysisTools;
use makingrest_re::dotnet::DotnetAnalysis;
use makingrest_re::{AnalysisCounters, GhidraAnalysis};
use makingrest_static::ghidra::{GhidraSession, GhidraTool, il2cpp_metadata_path};
use makingrest_static::unreal::unreal_metadata_path;
use makingrest_static::{PeFile, RestDecomp, direct_call_xrefs};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn never() -> bool {
    false
}

/// An engine that has RestDecomp and nothing else.
fn engine() -> DirectAnalysis {
    let restdecomp = std::env::var_os("MAKINGREST_RESTDECOMP").expect("set MAKINGREST_RESTDECOMP");
    let restdecomp = std::path::absolute(restdecomp).unwrap();
    assert!(restdecomp.is_file(), "{}", restdecomp.display());
    let tools = AnalysisTools {
        restdecomp: Some(restdecomp),
        ..AnalysisTools::default()
    };
    let dotnet = DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1));
    DirectAnalysis::with_parts(tools, None, dotnet)
}

fn system(name: &str) -> PathBuf {
    Path::new(&std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join(name)
}

fn view(path: &Path, function: &str, view: &str, limit: Option<usize>) -> Value {
    let req = DecompileRequest {
        path: path.to_path_buf(),
        address: None,
        function: Some(function.into()),
        view: view.into(),
        limit,
    };
    engine().decompile(&req, &never).unwrap()
}

fn rows<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key}: {value}"))
}

fn number(value: &Value) -> u64 {
    u64::from_str_radix(value.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn tables_and_strings_match_the_local_parser() {
    let path = system("ucrtbase.dll");
    let with = engine();
    let without = DirectAnalysis::with_parts(
        AnalysisTools::default(),
        None,
        DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1)),
    );
    for (name, filter) in [
        ("exports", None),
        ("exports", Some("printf")),
        ("imports", None),
        ("imports", Some("heap")),
    ] {
        let read = |engine: &DirectAnalysis| engine.inspect(&path, name, filter, None, &never);
        assert_eq!(read(&with), read(&without), "{name} {filter:?}");
    }
    let strings = with
        .inspect(&path, "strings", Some("COMSPEC"), None, &never)
        .unwrap();
    assert!(strings["count"].as_u64().unwrap() > 0, "{strings}");
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn the_listing_covers_the_function_and_always_the_address() {
    let path = system("ucrtbase.dll");
    let whole = view(&path, "qsort", "assembly", Some(2000));
    let lines = rows(&whole, "instructions");
    let start = number(&whole["start_rva"]);
    assert_eq!(whole["function"], "qsort");
    assert_eq!(number(&lines[0]["rva"]), start);
    assert!(lines.len() > 30, "{}", lines.len());

    // The last instruction, with room for ten.
    let last = lines.last().unwrap()["rva"].as_str().unwrap();
    let part = view(&path, last, "assembly", Some(10));
    assert_eq!(part["function"], "qsort");
    assert_eq!(part["truncated"], true);
    assert!(rows(&part, "instructions").len() <= 10);
    assert!(rows(&part, "instructions").iter().any(|i| i["rva"] == last));

    // An address in the middle of an instruction gives the instruction around it.
    let inside = format!("{:#x}", start + 1);
    let part = view(&path, &inside, "assembly", Some(5));
    assert_eq!(number(&rows(&part, "instructions")[0]["rva"]), start);
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn callers_hold_every_direct_call_the_byte_scan_finds_in_a_listing() {
    let path = system("ucrtbase.dll");
    let pe = PeFile::open(&path).unwrap();
    for name in ["malloc", "free", "_errno"] {
        let callers = view(&path, name, "callers", Some(2000));
        let entry = number(&callers["rva"]);
        let found: Vec<u64> = rows(&callers, "callers")
            .iter()
            .map(|r| number(&r["from_rva"]))
            .collect();
        assert!(!found.is_empty(), "{name}");
        assert!(found.is_sorted(), "{name}");
        // The byte scan knows no instruction boundaries, so check its extra hits in a listing.
        for x in direct_call_xrefs(&pe, entry) {
            if found.contains(&x.from_rva) {
                continue;
            }
            let at = format!("{:#x}", x.from_rva);
            let listing = view(&path, &at, "assembly", Some(2000));
            assert!(
                !rows(&listing, "instructions")
                    .iter()
                    .any(|i| i["rva"] == at),
                "{name}: the call at {at} is missing"
            );
        }
        // Each caller lists the function among its callees.
        let first = &rows(&callers, "callers")
            .iter()
            .find(|r| r["kind"] == "call");
        if let Some(first) = first {
            let caller = first["function_rva"].as_str().unwrap();
            let callees = view(&path, caller, "callees", None);
            let row = rows(&callees, "callees")
                .iter()
                .find(|r| number(&r["rva"]) == entry)
                .unwrap_or_else(|| panic!("{callees}"));
            assert!(rows(row, "sites").contains(&first["from_rva"]), "{row}");
        }
    }
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn an_address_inside_a_function_has_that_functions_callers() {
    let path = system("ucrtbase.dll");
    let entry = view(&path, "malloc", "callers", Some(50));
    let inside = format!("{:#x}", number(&entry["rva"]) + 4);
    let within = view(&path, &inside, "callers", Some(50));
    assert_eq!(within["function"], "malloc");
    assert_eq!(within["start_rva"], entry["rva"]);
    let to_entry: Vec<&Value> = rows(&within, "callers")
        .iter()
        .filter(|r| r["to_rva"] == entry["rva"])
        .map(|r| &r["from_rva"])
        .collect();
    let all: Vec<&Value> = rows(&entry, "callers")
        .iter()
        .map(|r| &r["from_rva"])
        .collect();
    assert_eq!(to_entry, all);
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn imports_and_strings_have_callers() {
    let path = system("ucrtbase.dll");
    let imports = engine()
        .inspect(&path, "imports", None, None, &never)
        .unwrap();
    let name = rows(&imports, "imports")
        .iter()
        .flat_map(|dll| rows(dll, "functions"))
        .filter_map(Value::as_str)
        .find(|name| *name == "HeapAlloc" || *name == "RtlAllocateHeap")
        .expect("a heap import");
    let callers = view(&path, name, "callers", None);
    assert!(callers["function"].as_str().unwrap().contains(name));
    assert!(
        rows(&callers, "callers")
            .iter()
            .any(|r| r["kind"] == "call"),
        "{callers}"
    );

    let trace = TraceRequest {
        path,
        mode: "feature".into(),
        query: Some("COMSPEC".into()),
        ..TraceRequest::default()
    };
    let found = engine().trace(&trace, &never).unwrap();
    assert!(!rows(&found, "matches").is_empty(), "{found}");
    let used = rows(&found, "references");
    assert!(used.iter().any(|r| r["caller"].is_string()), "{found}");
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn a_path_agrees_with_the_graph_and_needs_no_index() {
    let path = system("ucrtbase.dll");
    let graph = |start: &str, direction: &str, depth| {
        let req = TraceRequest {
            path: path.clone(),
            mode: "call_graph".into(),
            start: Some(start.into()),
            direction: Some(direction.into()),
            depth: Some(depth),
            limit: Some(2000),
            ..TraceRequest::default()
        };
        engine().trace(&req, &never).unwrap()
    };
    let down = graph("fopen", "callees", 3);
    assert_eq!(down["start"]["name"], "fopen");
    let far = rows(&down, "nodes")
        .iter()
        .rev()
        .find(|n| n["depth"] == 3 && n.get("import").is_none())
        .expect("a function three calls away");
    let goal = far["rva"].as_str().unwrap();
    let req = TraceRequest {
        path: path.clone(),
        mode: "path".into(),
        start: Some("fopen".into()),
        goal: Some(goal.into()),
        ..TraceRequest::default()
    };
    let found = engine().trace(&req, &never).unwrap();
    assert_eq!(found["found"], true, "{found}");
    assert_eq!(found["length"], 3, "{found}");
    let steps = rows(&found, "path");
    assert_eq!(steps[0]["name"], "fopen");
    assert_eq!(steps[3]["rva"], goal);
    // Each step is a call, seen from the other side as well.
    for pair in steps.windows(2) {
        let up = graph(pair[1]["rva"].as_str().unwrap(), "callers", 1);
        assert!(
            rows(&up, "edges")
                .iter()
                .any(|e| e["from_rva"] == pair[0]["rva"]),
            "{} calls {}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn pseudocode_and_procedures_work_without_ghidra() {
    let path = system("ucrtbase.dll");
    let code = view(&path, "qsort", "pseudocode", None);
    assert_eq!(code["function"], "qsort");
    assert!(code["pseudocode"].as_str().unwrap().len() > 200);
    let found = engine()
        .search(&path, "procedures", "COMSPEC", None, &never)
        .unwrap();
    assert!(
        rows(&found, "procedures")
            .iter()
            .any(|r| r["uses"].as_str().is_some_and(|u| u.contains("COMSPEC"))),
        "{found}"
    );
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn pseudocode_is_structured_c_and_does_not_start_ghidra() {
    let dir = tempfile::tempdir().unwrap();
    let limit = Duration::from_secs(5);
    let tool = GhidraTool {
        headless: dir.path().join("none.bat"),
        java_home: None,
        script_dir: dir.path().to_path_buf(),
    };
    let session = GhidraSession::new(tool, dir.path().join("cache"), limit, limit, limit);
    let engine = DirectAnalysis::with_parts(
        engine().tools().clone(),
        Some(GhidraAnalysis::new(Arc::new(session))),
        DotnetAnalysis::new(None, dir.path().to_path_buf(), limit),
    );
    let req = DecompileRequest {
        path: system("ucrtbase.dll"),
        address: None,
        function: Some("qsort".into()),
        view: "pseudocode".into(),
        limit: None,
    };
    let out = engine.decompile(&req, &never).unwrap();
    let code = out["pseudocode"].as_str().unwrap();
    println!("{}\n{code}", out["signature"]);
    assert_eq!(out["source"], "restdecomp");
    let signature = out["signature"].as_str().unwrap();
    assert!(signature.contains(" qsort(u64 param_1, "), "{signature}");
    for part in ["if (", "while (", "return "] {
        assert!(code.contains(part), "no `{part}` in {code}");
    }
    assert_eq!(engine.counters(), AnalysisCounters::default());
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn il2cpp_metadata_names_functions_and_calls_in_pseudocode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("GameAssembly.dll");
    std::fs::copy(system("ucrtbase.dll"), &path).unwrap();

    // A function without a name that calls at least two others without one.
    let unnamed = |function: &str| -> Vec<u64> {
        let callees = view(&path, function, "callees", None);
        rows(&callees, "callees")
            .iter()
            .filter(|r| r["name"].as_str().unwrap().starts_with("sub_"))
            .map(|r| number(&r["rva"]))
            .collect()
    };
    let plain = |rva: u64| -> String {
        let code = view(&path, &format!("{rva:#x}"), "pseudocode", None);
        code["pseudocode"].as_str().unwrap().to_string()
    };
    let call = |rva: u64| format!("sub_{rva:x}(");
    let (caller, called, shared, before) = ["fopen", "setlocale", "printf", "strtod", "system"]
        .iter()
        .flat_map(|name| unnamed(name))
        .find_map(|caller| {
            let before = plain(caller);
            let mut calls = unnamed(&format!("{caller:#x}"));
            calls.retain(|rva| *rva != caller && before.contains(&call(*rva)));
            (before.contains(&call(caller)) && calls.len() > 1)
                .then(|| (caller, calls[0], calls[1], before))
        })
        .expect("a function that calls two others");

    let cache = dir.path().join("cache");
    let sha = makingrest_wbcore::BinaryId::of_file(&path).unwrap().0;
    let metadata = il2cpp_metadata_path(&cache, &sha);
    std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    let text = format!(
        "MakingRest-il2cpp 1 0123456789abcdef\n\
         M\t{caller:x}\tGame\u{1f}Player\tTakeDamage\tv\tp\tthis\tf4\tamount\tp\tmethod\n\
         N\t{called:x}\tGame\u{1f}Pool<T>\tReturn\n\
         D\t{shared:x}\tGame.Player.OnDisable()\n\
         D\t{shared:x}\tGame.Entity.OnEnable()\n\
         X\t{shared:x}\t2\n"
    );
    std::fs::write(metadata, text).unwrap();

    let limit = Duration::from_secs(5);
    let tool = GhidraTool {
        headless: dir.path().join("none.bat"),
        java_home: None,
        script_dir: dir.path().to_path_buf(),
    };
    let session = GhidraSession::new(tool, &cache, limit, limit, limit);
    let engine = DirectAnalysis::with_parts(
        engine().tools().clone(),
        Some(GhidraAnalysis::new(Arc::new(session))),
        DotnetAnalysis::new(None, dir.path().to_path_buf(), limit),
    );
    let ask = |view: &str| {
        let req = DecompileRequest {
            path: path.clone(),
            address: Some(caller),
            function: None,
            view: view.into(),
            limit: None,
        };
        engine.decompile(&req, &never).unwrap()
    };
    let out = ask("pseudocode");
    let code = out["pseudocode"].as_str().unwrap();
    println!("{code}");
    assert_eq!(out["source"], "restdecomp");
    assert_eq!(out["function"], "Game::Player::TakeDamage");
    let signature = out["signature"].as_str().unwrap();
    assert!(
        signature.contains(" Game::Player::TakeDamage("),
        "{signature}"
    );
    // Only the names differ. Nothing says which method the shared function is.
    let expected = before
        .replace(&call(caller), "Game::Player::TakeDamage(")
        .replace(&call(called), "Game::Pool<T>::Return(");
    assert_eq!(code, expected);
    assert!(code.contains(&call(shared)), "{code}");

    let callees = ask("callees");
    let name = |rva: u64| {
        let found = rows(&callees, "callees");
        let row = found.iter().find(|r| number(&r["rva"]) == rva).unwrap();
        row["name"].as_str().unwrap().to_string()
    };
    assert_eq!(name(called), "Game::Pool<T>::Return");
    assert_eq!(name(shared), format!("sub_{shared:x}"));
    assert_eq!(engine.counters(), AnalysisCounters::default());
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn il2cpp_metadata_names_pseudocode_without_ghidra() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("GameAssembly.dll");
    std::fs::copy(system("ucrtbase.dll"), &path).unwrap();
    let cache = dir.path().join("cache");
    let engine = DirectAnalysis::with_parts(
        engine().tools().clone(),
        None,
        DotnetAnalysis::new(None, &cache, Duration::from_secs(1)),
    );
    assert!(engine.ghidra().is_none());
    let ask = |function: &str, view: &str| {
        let req = DecompileRequest {
            path: path.clone(),
            address: None,
            function: Some(function.into()),
            view: view.into(),
            limit: None,
        };
        engine.decompile(&req, &never).unwrap()
    };
    let code = |function: &str| {
        let out = ask(function, "pseudocode");
        out["pseudocode"].as_str().unwrap().to_string()
    };

    // An export that calls at least two functions without a name.
    let call = |rva: u64| format!("sub_{rva:x}(");
    let (caller, called, shared, before) = ["fopen", "setlocale", "printf", "strtod", "system"]
        .into_iter()
        .find_map(|caller| {
            let before = code(caller);
            let callees = ask(caller, "callees");
            let mut calls: Vec<u64> = rows(&callees, "callees")
                .iter()
                .map(|row| number(&row["rva"]))
                .collect();
            calls.retain(|rva| before.contains(&call(*rva)));
            (calls.len() > 1).then(|| (caller, calls[0], calls[1], before))
        })
        .expect("an export that calls two functions without a name");

    let sha = makingrest_wbcore::BinaryId::of_file(&path).unwrap().0;
    let metadata = il2cpp_metadata_path(&cache, &sha);
    std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    let text = format!(
        "MakingRest-il2cpp 1 0123456789abcdef\n\
         M\t{called:x}\tGame\u{1f}Player\tTakeDamage\tv\tp\tthis\tf4\tamount\tp\tmethod\n\
         D\t{shared:x}\tGame.Player.OnDisable()\n\
         D\t{shared:x}\tGame.Entity.OnEnable()\n\
         X\t{shared:x}\t2\n"
    );
    std::fs::write(metadata, text).unwrap();

    // Only the method's name differs. Nothing says which method the shared function is.
    let after = code(caller);
    let expected = before.replace(&call(called), "Game::Player::TakeDamage(");
    assert_eq!(after, expected);
    assert!(after.contains("Game::Player::TakeDamage("), "{after}");
    assert!(after.contains(&call(shared)), "{after}");
    assert_eq!(engine.counters(), AnalysisCounters::default());
}

/// Two methods of an IL2CPP game. `Hit` has unwind data, since it calls another function.
const IL2CPP_MODULE: &str = r#"
#define EXPORT extern "C" __declspec(dllexport)
struct Player { void *klass, *monitor; int id; float health; int lives; };
volatile int g_state;
__attribute__((noinline, weak)) void Heal(Player *player, float amount) {
    g_state = 1;
    player->health += amount;
}
__attribute__((noinline, weak)) void Hit(Player *player, float amount) {
    Heal(player, amount * 0.5f);
    player->health -= amount;
    player->lives -= 1;
}
EXPORT void Start(Player *player, float amount) { Hit(player, amount); g_state = 2; }
extern "C" { int _fltused; int _DllMainCRTStartup(void *, unsigned, void *) { return 1; } }
"#;

#[test]
#[ignore = "needs a built RestDecomp and an installed payload"]
fn il2cpp_metadata_names_fields_and_bad_metadata_does_not_fail_the_query() {
    let dir = tempfile::tempdir().unwrap();
    let path = build_dll(dir.path(), "GameAssembly", IL2CPP_MODULE);
    let cache = dir.path().join("cache");
    let engine = DirectAnalysis::with_parts(
        engine().tools().clone(),
        None,
        DotnetAnalysis::new(None, &cache, Duration::from_secs(1)),
    );
    let ask = |function: &str, view: &str| {
        let req = DecompileRequest {
            path: path.clone(),
            address: None,
            function: Some(function.into()),
            view: view.into(),
            limit: None,
        };
        engine.decompile(&req, &never).unwrap()
    };
    let only_callee = |function: &str| {
        let callees = ask(function, "callees");
        number(&rows(&callees, "callees")[0]["rva"])
    };
    let hit = only_callee("Start");
    let heal = only_callee(&format!("{hit:#x}"));
    let at = format!("{hit:#x}");
    let before = ask(&at, "pseudocode");

    let sha = makingrest_wbcore::BinaryId::of_file(&path).unwrap().0;
    let metadata = il2cpp_metadata_path(&cache, &sha);
    std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    let layout = "S\t0\tPlayer\t32\n\
        F\t0\tp\tklass\nF\t8\tp\tmonitor\nF\t10\ti4\tid\nF\t14\tf4\thealth\nF\t18\ti4\tlives\n";
    let text = |hit: u64, heal: u64| {
        format!(
            "MakingRest-il2cpp 1 0123456789abcdef\n\
             M\t{hit:x}\tGame\u{1f}Player\tHit\tv\t&=0\tthis\tf4\tamount\tp\tmethod\n\
             M\t{heal:x}\tGame\u{1f}Player\tHeal\tv\t&=0\tthis\tf4\tamount\tp\tmethod\n{layout}"
        )
    };
    std::fs::write(&metadata, text(hit, heal)).unwrap();
    let out = ask("Game::Player::Hit", "pseudocode");
    let code = out["pseudocode"].as_str().unwrap();
    println!("{code}");
    assert_eq!(out["function"], "Game::Player::Hit");
    for part in [
        "Game::Player::Hit(Player* param_1",
        "Game::Player::Heal(",
        "param_1->health",
        "param_1->lives",
    ] {
        assert!(code.contains(part), "no `{part}` in {code}");
    }
    assert_eq!(ask(&at, "callers")["callers"][0]["function"], "Start");
    let found = engine
        .search(&path, "procedures", "player::he", None, &never)
        .unwrap();
    assert_eq!(found["procedures"][0]["name"], "Game::Player::Heal");
    assert_eq!(found["procedures"][0]["source"], "il2cpp", "{found}");

    // Methods of another build, and a file that is no metadata at all.
    for bad in [text(hit + 1, heal + 1), "not metadata".into()] {
        std::fs::write(&metadata, bad).unwrap();
        assert_eq!(ask(&at, "pseudocode"), before);
    }
    assert_eq!(engine.counters(), AnalysisCounters::default());
}

/// What Zircon writes for the module that `fixtures/unreal_engine.cpp` makes, whose functions are
/// where `rva` says. Slot is left out, as two structures have that name.
fn unreal_dump(rva: impl Fn(&str) -> u64) -> Value {
    let of =
        |kind: &str, name: &str, size: u64| json!({ "kind": kind, "name": name, "size": size });
    let field = |name: &str, offset: u64, size: u64, ty: Value| json!({ "name": name, "offset": offset, "size": size, "array_dim": 1, "type": ty });
    let float = |name: &str, offset: u64| field(name, offset, 4, of("float", "", 4));
    let int = |name: &str, offset: u64| field(name, offset, 4, of("int32", "", 4));
    let mut ammo = int("Ammo", 0x40);
    ammo["array_dim"] = json!(4);
    let mut hidden = field("bHidden", 0x28, 1, of("bool", "", 1));
    hidden["is_bitfield"] = json!(true);
    hidden["field_mask"] = json!(1);
    let list = json!({ "kind": "array", "size": 16, "params": [of("objectptr", "Actor", 8)] });
    let function = |name: &str, code: &str, flags: u64| json!({ "name": name, "flags": flags, "native_rva": format!("{:#x}", rva(code)) });
    json!({
        "schema_version": 4,
        "header": { "tool_version": "0.10.0" },
        "packages": [
            { "name": "/Script/CoreUObject",
              "classes": [{ "name": "Object", "path": "/Script/CoreUObject.Object", "size": 0x28 }],
              "structs": [{ "name": "Vector", "path": "/Script/CoreUObject.Vector", "size": 12,
                "properties": [float("X", 0), float("Y", 4), float("Z", 8)] }] },
            { "name": "/Script/Engine",
              "structs": [
                { "name": "Damage", "path": "/Script/Engine.Damage", "size": 8,
                  "properties": [float("Amount", 0), int("Hits", 4)] },
                { "name": "HeavyDamage", "path": "/Script/Engine.HeavyDamage", "size": 20,
                  "super": "/Script/Engine.Damage",
                  "properties": [field("Push", 8, 12, of("struct", "Vector", 12))] },
              ],
              "classes": [
                { "name": "Actor", "path": "/Script/Engine.Actor", "size": 0x78,
                  "super": "/Script/CoreUObject.Object",
                  "properties": [
                    hidden,
                    field("bAlive", 0x29, 1, of("bool", "", 1)),
                    field("Team", 0x2a, 1, of("enum", "ETeam", 1)),
                    float("Health", 0x2c),
                    field("Location", 0x34, 12, of("struct", "Vector", 12)),
                    ammo,
                    field("Owner", 0x50, 8, of("objectptr", "Actor", 8)),
                    field("Children", 0x58, 16, list),
                    field("Title", 0x68, 16, of("string", "", 16)),
                  ],
                  "functions": [
                    function("SetHealth", "execSetHealth", 0x400),
                    function("GetTeam", "execGetTeam", 0x400),
                    function("FindActor", "execFindActor", 0x2400),
                    function("Reload", "execReload", 0x400),
                  ] },
                { "name": "Pawn", "path": "/Script/Engine.Pawn", "size": 0xa0,
                  "super": "/Script/Engine.Actor",
                  "properties": [
                    float("MaxSpeed", 0x78),
                    field("LastDamage", 0x7c, 20, of("struct", "HeavyDamage", 20)),
                  ],
                  "functions": [
                    function("GetSpeed", "execGetSpeed", 0x400),
                    function("Refill", "execReload", 0x400),
                  ] },
              ] },
        ],
    })
}

/// The dump of an Unreal game, as the importer writes it, on a module with the tables that each
/// layout of the engine had.
#[test]
#[ignore = "needs a built RestDecomp and an installed payload"]
fn unreal_metadata_names_script_functions_and_fields() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/unreal_engine.cpp");
    for layout in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let map = dir.path().join("game.map");
        let map_flag = format!("/map:{}", map.display());
        let flags = ["-fno-rtti", "-std=c++17", "-Xlinker", &map_flag];
        let code = format!("#define UE_LAYOUT {layout}\n#include {fixture:?}\n");
        let path = build_dll_with(dir.path(), "game", &code, &flags);
        let map = std::fs::read_to_string(map).unwrap();
        let rva = |name: &str| {
            let line = map
                .lines()
                .find(|line| line.contains(&format!("?{name}@@")));
            let line = line.unwrap_or_else(|| panic!("{name} in {map}"));
            let mut words = line.split_whitespace().filter(|word| word.len() == 16);
            let va = words.find_map(|word| u64::from_str_radix(word, 16).ok());
            va.unwrap() - 0x1_8000_0000
        };
        let cache = dir.path().join("cache");
        let engine = DirectAnalysis::with_parts(
            engine().tools().clone(),
            None,
            DotnetAnalysis::new(None, &cache, Duration::from_secs(1)),
        );
        let ask = |function: &str| {
            let req = DecompileRequest {
                path: path.clone(),
                address: None,
                function: Some(function.into()),
                view: "pseudocode".into(),
                limit: None,
            };
            engine.decompile(&req, &never).unwrap()
        };
        let health = format!("{:#x}", rva("execSetHealth"));
        let before = ask(&health);

        let sha = makingrest_wbcore::BinaryId::of_file(&path).unwrap().0;
        let metadata = unreal_metadata_path(&cache, &sha);
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        let import = |shift: u64| {
            let dump = unreal_dump(|name| rva(name) + shift).to_string();
            let model = makingrest_dump::adapters::zircon::parse(&dump).unwrap();
            let text = makingrest_dump::unreal_metadata::unreal_metadata(&model).unwrap();
            std::fs::write(&metadata, &text).unwrap();
            text
        };
        println!("--- layout {layout}\n{}", import(0));
        let shows = |function: &str, parts: &[&str]| {
            let out = ask(function);
            let code = out["pseudocode"].as_str().unwrap().to_string();
            println!("{code}");
            for part in parts {
                assert!(
                    code.contains(part),
                    "layout {layout}: no `{part}` in {code}"
                );
            }
            code
        };
        shows(
            "Actor::SetHealth",
            &[
                " Actor::SetHealth(Actor* param_1, FFrame* param_2",
                "param_1->Health",
                "param_2->Locals",
                "param_2->Code",
            ],
        );
        // A name for one bit of a byte is not one for the byte.
        let team = shows("Actor::GetTeam", &["param_1->Team"]);
        assert!(!team.contains("bHidden"), "{team}");
        // Any object can be given to a static one.
        let find = shows("Actor::FindActor", &["param_2->Locals"]);
        assert!(!find.contains("Actor*"), "{find}");
        shows(
            "Pawn::GetSpeed",
            &["Pawn* param_1", "param_1->MaxSpeed", "param_1->Health"],
        );
        // The linker made one function of two, so neither name is right.
        let reload = shows(&format!("{:#x}", rva("execReload")), &["sub_"]);
        assert!(!reload.contains("Reload") && !reload.contains("Refill"));
        let found = engine
            .search(&path, "procedures", "actor::seth", None, &never)
            .unwrap();
        assert_eq!(found["procedures"][0]["name"], "Actor::SetHealth");
        assert_eq!(found["procedures"][0]["source"], "unreal", "{found}");

        // The dump of another build of the game, and a file that is no metadata at all.
        import(3);
        assert_eq!(ask(&health), before);
        std::fs::write(&metadata, "not metadata").unwrap();
        assert_eq!(ask(&health), before);
        assert_eq!(engine.counters(), AnalysisCounters::default());
    }
}

#[test]
#[ignore = "needs a built RestDecomp"]
fn a_path_with_other_letters_and_a_wrong_address_are_handled() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("jeu été 東京.dll");
    std::fs::copy(system("ucrtbase.dll"), &copy).unwrap();
    for path in [copy.clone(), copy.canonicalize().unwrap()] {
        assert_eq!(
            view(&path, "qsort", "assembly", Some(5))["function"],
            "qsort"
        );
    }
    let miss = |address| {
        let req = DecompileRequest {
            path: copy.clone(),
            address: Some(address),
            function: None,
            view: "assembly".into(),
            limit: None,
        };
        engine().decompile(&req, &never).unwrap_err()
    };
    assert!(miss(0x7ff6_1234_1000).contains("outside this module"));
    assert!(miss(0x500).contains("unmapped but in the module"));
}

/// Builds `code` into a DLL with the payload's clang.
fn build_dll(dir: &Path, name: &str, code: &str) -> PathBuf {
    build_dll_with(dir, name, code, &[])
}

fn build_dll_with(dir: &Path, name: &str, code: &str, flags: &[&str]) -> PathBuf {
    let payload = makingrest_payload::Payload::discover().expect("an installed or staged payload");
    let clang = payload
        .payload_dir()
        .join("toolchains/llvm/bin/clang++.exe");
    let source = dir.join(format!("{name}.cpp"));
    std::fs::write(&source, code).unwrap();
    let out = dir.join(format!("{name}.dll"));
    let built = std::process::Command::new(&clang)
        .args(["--target=x86_64-pc-windows-msvc", "-O2", "-frtti"])
        .args(["-fno-exceptions", "-nostdlib", "-shared", "-fuse-ld=lld"])
        .args(flags)
        .args(["-Xlinker", "/entry:_DllMainCRTStartup", "-o"])
        .arg(&out)
        .arg(&source)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", clang.display()));
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{errors}");
    out
}

/// The RTTI fixture, and a function that constructs a `Player`.
fn build_rtti_fixture(dir: &Path) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rtti.cpp");
    let code = r#"
inline void *operator new(unsigned long long, void *at) noexcept { return at; }
extern "C" __declspec(dllexport) void Construct(void *at) { new (at) Player; }
"#;
    build_dll(dir, "rtti", &format!("#include {fixture:?}\n{code}"))
}

/// A module that registers an `IDataCache` as Source does. Slots 1 and 3 have the same function.
const SOURCE_MODULE: &str = r#"
#define EXPORT extern "C" __declspec(dllexport)
// Called as if it were in another file.
#define HELPER __attribute__((noinline, weak))
struct InterfaceReg {
    void *(*create)();
    const char *name;
    InterfaceReg *next;
};
InterfaceReg *g_first;
// Stands for the constructor. One from clang returns the record, and stores through that copy.
HELPER void Link(InterfaceReg *reg, void *(*create)(), const char *name) {
    reg->create = create;
    reg->name = name;
    reg->next = g_first;
    g_first = reg;
}

volatile int g_state;
// With a call each method has unwind data, which says where it starts.
HELPER void Touch() { g_state = 1; }
HELPER int First(void *, int by) { Touch(); return g_state += by; }
HELPER int Shared(void *, int by) { Touch(); return g_state ^= by; }
HELPER int Third(void *, int by) { Touch(); return g_state -= by; }
typedef int (*Method)(void *, int);
extern const Method g_methods[] = {First, Shared, Third, Shared, 0};
struct Object { const Method *methods; } g_cache = {g_methods};
void *CreateCache() { return &g_cache; }

InterfaceReg g_reg;
EXPORT void Register() { Link(&g_reg, CreateCache, "VDataCache003"); }
EXPORT void *CreateInterface(const char *) { return g_first->create(); }
EXPORT int Use(void *at) { return First(at, 3) * Shared(at, 5); }
extern "C" int __stdcall _DllMainCRTStartup(void *, unsigned long, void *) { return 1; }
"#;

#[test]
#[ignore = "needs a built RestDecomp, and clang in the payload"]
fn source_interfaces_name_methods_and_calls_without_ghidra() {
    let dir = tempfile::tempdir().unwrap();
    let path = build_dll(dir.path(), "source", SOURCE_MODULE);
    let engine = engine();
    assert!(engine.ghidra().is_none());
    let exe = engine.tools().restdecomp.clone().unwrap();
    let tool = RestDecomp::new(exe, Duration::from_secs(5));
    let interfaces = tool.interfaces(&path, &never).unwrap();
    assert_eq!(interfaces.len(), 1, "{interfaces:?}");
    let methods = &interfaces[0].methods;
    assert_eq!(methods.len(), 4, "{interfaces:?}");
    let (unique, shared) = (methods[0].rva, methods[1].rva);
    assert_eq!(methods[3].rva, shared);
    assert_eq!(methods[1].name.as_deref(), Some("IDataCache::Disconnect"));
    assert_eq!(methods[3].name.as_deref(), Some("IDataCache::Init"));

    // Only the name of the method with its own function differs from what RestDecomp prints.
    let call = |rva: u64| format!("sub_{rva:x}(");
    let caller = tool.locate(&path, "Use", &never).unwrap().rva;
    let before = tool.function(&path, caller, &never).unwrap().pseudo_c;
    let ask = |function: &str| {
        let req = DecompileRequest {
            path: path.clone(),
            address: None,
            function: Some(function.into()),
            view: "pseudocode".into(),
            limit: None,
        };
        engine.decompile(&req, &never).unwrap()
    };
    let out = ask("Use");
    let after = out["pseudocode"].as_str().unwrap();
    println!("{after}");
    assert_eq!(out["source"], "restdecomp");
    assert_eq!(after, before.replace(&call(unique), "IDataCache::Connect("));
    assert!(after.contains("IDataCache::Connect("), "{after}");
    assert!(after.contains(&call(shared)), "{after}");

    let named = ask(&format!("{unique:#x}"));
    assert_eq!(named["function"], "IDataCache::Connect");
    let signature = named["signature"].as_str().unwrap();
    assert!(signature.contains(" IDataCache::Connect("), "{signature}");
    let unnamed = ask(&format!("{shared:#x}"));
    assert_eq!(unnamed["function"], format!("sub_{shared:x}"));
    assert_eq!(engine.counters(), AnalysisCounters::default());
}

#[test]
#[ignore = "needs a built RestDecomp, and clang in the payload"]
fn source_console_variables_and_commands_have_names_without_ghidra() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source_engine.cpp");
    let path = build_dll(dir.path(), "console", &format!("#include {fixture:?}\n"));
    let code = |function: &str| {
        let out = view(&path, function, "pseudocode", None);
        let code = out["pseudocode"].as_str().unwrap().to_string();
        println!("{code}");
        code
    };
    let variables = code("ReadVariables");
    for name in ["&cl_drawhud.m_pParent", "&cl_scale.m_pParent"] {
        assert!(variables.contains(name), "no `{name}` in {variables}");
    }
    let twins = code("ReadTwins");
    assert_eq!(twins.matches("&sv_twin_").count(), 2, "{twins}");
    let commands = code("ReadCommands");
    for name in [
        "&plus_attack_command.m_fnCommandCallback",
        "&plus_attack_command.m_bRegistered",
        "&reload_command.m_fnCommandCallback",
    ] {
        assert!(commands.contains(name), "no `{name}` in {commands}");
    }
    // Two names for one address, and an address that is passed in.
    let either = code("ReadEither");
    assert!(either.contains("data_"), "{either}");
    for unclear in [either, code("NameAt")] {
        for name in [
            "cl_one.",
            "cl_other.",
            "&cl_one",
            "&cl_other",
            "&cl_somewhere",
        ] {
            assert!(!unclear.contains(name), "`{name}` in {unclear}");
        }
    }
}

#[test]
#[ignore = "needs a built RestDecomp, and clang in the payload"]
fn source_interfaces_name_globals_and_calls_without_ghidra() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source_engine.cpp");
    let path = build_dll(dir.path(), "interfaces", &format!("#include {fixture:?}\n"));
    let code = |function: &str| {
        let out = view(&path, function, "pseudocode", None);
        let code = out["pseudocode"].as_str().unwrap().to_string();
        println!("{code}");
        code
    };
    let shows = |code: &str, names: &[&str]| {
        for name in names {
            assert!(code.contains(name), "no `{name}` in {code}");
        }
    };
    shows(
        &code("AskEngine"),
        &[
            "&g_VEngineClient015;",
            "&g_EngineTraceClient003;",
            "/* IVEngineClient::GetScreenSize */",
            "/* IVEngineClient::Con_IsVisible */",
            "/* IVEngineClient::ClientCmd */",
            "/* IVEngineClient::GetPlayerForUserID */",
            "/* IEngineTrace::GetPointContents */",
        ],
    );
    // The second vtable of the object is that of another base, so its methods are not those of the first.
    let files = code("AskFiles");
    shows(
        &files,
        &["&g_VFileSystem022;", "/* IFileSystem::Connect */"],
    );
    assert_eq!(files.matches("/* IFileSystem::").count(), 1, "{files}");
    // Two globals hold this one. Branches of the engine do not agree on its later methods.
    let input = code("AskInput");
    assert_eq!(
        input.matches("&g_InputSystemVersion001_").count(),
        2,
        "{input}"
    );
    assert!(!input.contains("/* "), "{input}");
    let surface = code("AskSurface");
    shows(&surface, &["&g_VGUI_Surface030;", "/* ISurface::Init */"]);
    assert_eq!(surface.matches("/* ").count(), 1, "{surface}");
    // One global can hold something else, and a virtual method filled another. The third only has a name.
    let others = code("AskOthers");
    shows(&others, &["&g_VMadeUpByThisMod003;"]);
    assert_eq!(others.matches("data_").count(), 2, "{others}");
    for wrong in ["VModelInfoClient006", "VDebugOverlay003", "/* "] {
        assert!(!others.contains(wrong), "`{wrong}` in {others}");
    }
}
#[test]
#[ignore = "needs a built RestDecomp, and clang in the payload"]
fn source2_schema_names_fields_without_ghidra() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source2.cpp");
    let source = std::fs::read_to_string(&fixture).unwrap();
    // The last has the same schema, but no name of an interface that only Source 2 has.
    let other_engine = source
        .replace("SchemaSystem_001", "VSchemaSystem001")
        .replace("Source2Client002", "VClient002");
    let layouts = [
        ("cs2", source.clone(), true),
        ("other", format!("#define OTHER_LAYOUT\n{source}"), true),
        ("engine", other_engine, false),
    ];
    for (name, source, named) in layouts {
        let dir = tempfile::tempdir().unwrap();
        let map = dir.path().join("module.map");
        let map_flag = format!("/map:{}", map.display());
        let path = build_dll_with(dir.path(), name, &source, &["-Xlinker", &map_flag]);
        let map = std::fs::read_to_string(map).unwrap();
        let method = |symbol: &str| {
            let line = map.lines().find(|line| line.contains(symbol));
            let line = line.unwrap_or_else(|| panic!("{symbol} in {map}"));
            let mut words = line.split_whitespace().filter(|word| word.len() == 16);
            let va = words.find_map(|word| u64::from_str_radix(word, 16).ok());
            va.unwrap() - 0x1_8000_0000
        };
        let engine = engine();
        let exe = engine.tools().restdecomp.clone().unwrap();
        let tool = RestDecomp::new(exe, Duration::from_secs(5));
        let code = |symbol: &str| {
            let rva = method(symbol);
            let out = view(&path, &format!("{rva:#x}"), "pseudocode", None);
            let code = out["pseudocode"].as_str().unwrap().to_string();
            println!("--- {name}\n{code}");
            assert_eq!(out["source"], "restdecomp");
            assert_eq!(code, tool.function(&path, rva, &never).unwrap().pseudo_c);
            code
        };
        let classes: [(&str, &[&str]); 4] = [
            (
                "?Damage@C_BaseEntity@@",
                &[
                    "C_BaseEntity* param_1",
                    "param_1->m_bAlive",
                    "param_1->m_iHealth",
                ],
            ),
            (
                "?Think@C_BaseEntity@@",
                // The last is the `z` of `m_vecOrigin`, which has no name of its own.
                &["param_1->m_flSpeed", "param_1->field_20"],
            ),
            (
                "?Damage@C_BasePlayer@@",
                &[
                    "C_BasePlayer* param_1",
                    "param_1->m_iTeam",
                    "param_1->m_iAmmo",
                    "param_1->m_steamID",
                    // One of its base class.
                    "param_1->m_iHealth",
                ],
            ),
            (
                "?Fire@C_Weapon@@",
                &[
                    "C_Weapon* param_1",
                    "param_1->m_iClip",
                    "param_1->m_flNextAttack",
                    "C_Weapon::m_flNextAttack; // 0xc",
                ],
            ),
        ];
        for (symbol, parts) in classes {
            let code = code(symbol);
            if !named {
                // The class can still be known, as that of a method that overrides another.
                assert!(!code.contains("->m_"), "{name}: {code}");
                continue;
            }
            for part in parts {
                assert!(code.contains(part), "{name}: no `{part}` in {code}");
            }
        }
        // Two records with one name, and a class that has none.
        for symbol in ["?Count@C_Twin@@", "?Count@C_Hidden@@"] {
            let code = code(symbol);
            assert!(!code.contains("->"), "{name}: {code}");
        }
        assert_eq!(engine.counters(), AnalysisCounters::default());
    }
}

#[test]
#[ignore = "needs a built RestDecomp, and clang in the payload"]
fn rtti_names_vtables_in_search_callers_and_pseudocode() {
    let dir = tempfile::tempdir().unwrap();
    let path = build_rtti_fixture(dir.path());
    let trace = TraceRequest {
        path: path.clone(),
        mode: "feature".into(),
        query: Some("Player::vftable".into()),
        ..TraceRequest::default()
    };
    let found = engine().trace(&trace, &never).unwrap();
    let tables = rows(&found, "matches");
    let names: Vec<&str> = tables.iter().filter_map(|m| m["text"].as_str()).collect();
    assert_eq!(names, ["Player::vftable", "Player::vftable_18"], "{found}");
    assert!(tables.iter().all(|m| m["kind"] == "vtable"), "{found}");

    let at = tables[0]["rva"].as_str().unwrap();
    let callers = view(&path, at, "callers", None);
    assert_eq!(callers["function"], "Player::vftable");
    assert!(
        rows(&callers, "callers")
            .iter()
            .any(|r| r["function"] == "Construct"),
        "{callers}"
    );

    let code = view(&path, "Construct", "pseudocode", None);
    let code = code["pseudocode"].as_str().unwrap();
    println!("{code}");
    for name in ["&Player::vftable;", "&Player::vftable_18;"] {
        assert!(code.contains(name), "no `{name}` in {code}");
    }
}
