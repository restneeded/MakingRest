//! Live test of the metadata of IL2CPP games in Ghidra. Skipped unless asked for, since it
//! needs the bundled Ghidra, JDK, and clang:
//!
//! ```text
//! cargo test -p makingrest-re --test live_il2cpp -- --ignored --nocapture
//! ```
//!
//! The test of a real game also needs `MAKINGREST_IL2CPP_MODULE`, the path of its
//! `GameAssembly.dll`, `MAKINGREST_IL2CPP_DUMP`, the folder Il2CppDumper wrote to, and
//! `MAKINGREST_IL2CPP_CACHE`, where its analysis stays for the next time.

use makingrest_dump::il2cpp::plan::ghidra_plan;
use makingrest_re::backends::AnalysisTools;
use makingrest_re::{Analysis, DecompileRequest, DirectAnalysis, DotnetAnalysis, GhidraAnalysis};
use makingrest_static::PeFile;
use makingrest_static::ghidra::{GhidraSession, il2cpp_metadata_path};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn tools() -> Option<(AnalysisTools, PathBuf)> {
    let payload = makingrest_payload::Payload::discover().ok()?;
    let mut tools = AnalysisTools::detect(None);
    let scripts =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../payload/ghidra_scripts/makingrest");
    tools.script_dir = Some(scripts);
    tools.ghidra.as_ref()?;
    Some((tools, payload.payload_dir().to_path_buf()))
}

fn session(tools: &AnalysisTools, cache: &Path, open: Duration) -> Arc<GhidraSession> {
    let call = Duration::from_secs(1800);
    let tool = tools.ghidra_tool().expect("ghidra tool");
    Arc::new(GhidraSession::new(tool, cache, open, call, call))
}

fn engine(tools: &AnalysisTools, session: &Arc<GhidraSession>, dir: &Path) -> DirectAnalysis {
    DirectAnalysis::with_parts(
        tools.clone(),
        Some(GhidraAnalysis::new(session.clone())),
        DotnetAnalysis::new(None, dir, Duration::from_secs(1)),
    )
}

fn decompile(engine: &DirectAnalysis, binary: &Path, function: &str) -> Value {
    let request = DecompileRequest {
        path: binary.to_path_buf(),
        address: None,
        function: Some(function.into()),
        view: "pseudocode".into(),
        limit: None,
    };
    let out = engine
        .decompile(&request, &|| false)
        .unwrap_or_else(|e| panic!("{function}: {e}"));
    eprintln!("{}", out["pseudocode"].as_str().unwrap());
    out
}

fn install(dump: &Path, binary: &Path, cache: &Path) {
    let model = makingrest_dump::import_file(dump).unwrap();
    let sha = makingrest_wbcore::BinaryId::of_file(binary).unwrap().0;
    let path = il2cpp_metadata_path(cache, &sha);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, ghidra_plan(&model).unwrap()).unwrap();
}

fn build(payload: &Path, out: &Path) {
    let clang = payload.join("toolchains/llvm/bin/clang++.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/il2cpp.cpp");
    let built = std::process::Command::new(&clang)
        .args(["--target=x86_64-pc-windows-msvc", "-O2", "-fno-exceptions"])
        .args(["-nostdlib", "-shared", "-fuse-ld=lld"])
        .args(["-Xlinker", "/entry:_DllMainCRTStartup"])
        .args(["-Xlinker", "/opt:noicf", "-o"])
        .arg(out)
        .arg(&source)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", clang.display()));
    let log = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{log}");
}

const HEADER: &str = "struct Il2CppClass_1\n{\n    void* image;\n    void* gc_desc;\n    \
    const char* name;\n    const char* namespaze;\n    Il2CppType byval_arg;\n    \
    Il2CppType this_arg;\n    Il2CppClass* a;\n    Il2CppClass* b;\n    Il2CppClass* c;\n    \
    Il2CppClass* d;\n    void *e;\n    void* f;\n    void* g;\n    Il2CppClass* h;\n    void* i;\n    \
    void* j;\n    void* k;\n    void* l;\n    Il2CppClass** m;\n    Il2CppClass** n;\n    \
    Il2CppRuntimeInterfaceOffsetPair* o;\n};\n";

/// Writes what Il2CppDumper would for `fixtures/il2cpp.cpp`, and returns `dump.cs`.
fn write_dump(dir: &Path, binary: &Path) -> PathBuf {
    let pe = PeFile::open(binary).unwrap();
    let export = |name: &str| {
        let all = pe.export_details();
        u64::from(all.into_iter().find(|e| e.name == name).unwrap().rva)
    };
    let table = pe.rva_to_offset(export("il2cpp_methods")).unwrap() as usize;
    let image = std::fs::read(binary).unwrap();
    let rvas: Vec<u64> = image[table..table + 64]
        .chunks(8)
        .map(|at| u64::from_le_bytes(at.try_into().unwrap()) - pe.image_base)
        .collect();
    let mut text = include_str!("fixtures/il2cpp-dump.cs").to_string();
    for (index, rva) in rvas.iter().enumerate() {
        let line = format!(
            "RVA: 0x{rva:X} Offset: 0x{rva:X} VA: 0x{:X}",
            pe.image_base + rva
        );
        text = text.replace(&format!("RVA: ${index}"), &line);
    }
    let methods: Vec<Value> = rvas
        .iter()
        .map(|rva| serde_json::json!({"Address": rva, "Name": "", "Signature": ""}))
        .collect();
    let script = serde_json::json!({
        "ScriptMethod": methods,
        "ScriptString": [{"Address": export("greeting"), "Value": "game over"}],
        "ScriptMetadata": [
            {"Address": export("player_class"), "Name": "Game.Player_TypeInfo", "Signature": ""}
        ],
    });
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    std::fs::write(dir.join("il2cpp.h"), HEADER).unwrap();
    std::fs::write(dir.join("dump.cs"), text).unwrap();
    dir.join("dump.cs")
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn metadata_gives_methods_fields_and_statics_their_names_in_pseudocode() {
    let Some((tools, payload)) = tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let dir = tempfile::Builder::new()
        .prefix("makingrest-il2cpp-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("GameAssembly.dll");
    build(&payload, &binary);
    let cache = dir.path().join("cache");
    let session = session(&tools, &cache, Duration::from_secs(600));
    let engine = engine(&tools, &session, dir.path());

    // Without the metadata there are no names, and the analysis is kept when it comes.
    let index = session.ensure_index(&binary).expect("index");
    assert!(!index.functions.iter().any(|f| f.name.contains("Player")));
    install(&write_dump(dir.path(), &binary), &binary, &cache);
    assert!(session.cached_index(&binary).is_none(), "it is out of date");
    let index = session.ensure_index(&binary).expect("index with names");
    let result = session.il2cpp_result(&binary).unwrap();
    assert_eq!(result["status"], "applied", "{result}");
    assert_eq!(result["failed"], 0, "{result}");
    assert_eq!(session.counters().analysis_runs, 2);
    let names: Vec<&str> = index.functions.iter().map(|f| f.name.as_str()).collect();
    for name in [
        "Game::Entity::TakeDamage",
        "Game::Player::TakeDamage",
        "Game::Pool<T>::Return",
        "UI::Slot::Refresh",
        "Audio::Slot::Refresh",
    ] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }

    let code = |name: &str| {
        let out = decompile(&engine, &binary, name);
        out["pseudocode"].as_str().unwrap().to_string()
    };
    let damage = code("Game.Player.TakeDamage");
    for part in [
        "Game::Player::TakeDamage(Player *this,float amount,void *method)",
        "Game::Entity::TakeDamage((Entity *)this,",
        // Inherited, of an enum, and of the class object.
        "this->health",
        "this->state = Dead",
        "this->lives",
        "Game::Pool<T>::Return(",
        "Game_Player_TypeInfo->static_fields->alive",
        "str_game_over",
    ] {
        assert!(damage.contains(part), "{part} in {damage}");
    }
    // Where the fields of a generic class are is worked out, and says so.
    let pool = code("Game::Pool<T>::Return");
    assert!(pool.contains("this->count__inferred"), "{pool}");
    assert!(
        pool.contains("this->items__inferred->m_Items[this->count__inferred] = item"),
        "{pool}"
    );
    // The two classes named Slot stay apart.
    let ui = code("UI.Slot.Refresh");
    assert!(
        ui.contains("UI_Slot *this") && ui.contains("this->index"),
        "{ui}"
    );
    let audio = code("Audio.Slot.Refresh");
    assert!(
        audio.contains("Audio_Slot *this") && audio.contains("this->volume"),
        "{audio}"
    );
    let instance = code("Player.get_Instance");
    assert!(
        instance.contains("Player * Game::Player::get_Instance"),
        "{instance}"
    );
    // One function for two methods takes the name of neither, but is found by both.
    for name in ["Game.Entity.OnEnable", "Game.Player.OnDisable"] {
        let out = decompile(&engine, &binary, name);
        let code = out["pseudocode"].as_str().unwrap();
        assert!(
            out["function"].as_str().unwrap().starts_with("FUN_"),
            "{out}"
        );
        assert!(
            code.contains("same code for 2 methods") && code.contains(name),
            "{code}"
        );
    }

    // A dump of another build has addresses inside functions, and changes nothing.
    let text = std::fs::read_to_string(dir.path().join("dump.cs")).unwrap();
    let moved = text.lines().map(|line| match line.split_once("RVA: 0x") {
        Some((before, rest)) => {
            let (rva, rest) = rest.split_once(' ').unwrap();
            let rva = u64::from_str_radix(rva, 16).unwrap() + 5;
            format!("{before}RVA: 0x{rva:X} {rest}\n")
        }
        None => format!("{line}\n"),
    });
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("dump.cs"), moved.collect::<String>()).unwrap();
    install(&other.join("dump.cs"), &binary, &cache);
    session.ensure_index(&binary).expect("index");
    let result = session.il2cpp_result(&binary).unwrap();
    assert_eq!(result["status"], "rejected", "{result}");
}

#[test]
#[ignore = "needs a real IL2CPP game and a long time"]
fn a_real_game_gets_the_names_of_its_metadata() {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let (Some(binary), Some(dump), Some(cache), Some((tools, _))) = (
        var("MAKINGREST_IL2CPP_MODULE"),
        var("MAKINGREST_IL2CPP_DUMP"),
        var("MAKINGREST_IL2CPP_CACHE"),
        tools(),
    ) else {
        eprintln!("no real game was given; skipping");
        return;
    };
    let start = Instant::now();
    install(&dump.join("dump.cs"), &binary, &cache);
    eprintln!("metadata written after {:?}", start.elapsed());
    let session = session(&tools, &cache, Duration::from_secs(4 * 3600));
    let index = session.ensure_index(&binary).expect("index");
    let result = session.il2cpp_result(&binary).unwrap();
    eprintln!("{result} after {:?}", start.elapsed());
    assert_eq!(result["status"], "applied", "{result}");
    let unnamed = index.functions.iter();
    let unnamed = unnamed.filter(|f| f.name.starts_with("FUN_")).count();
    eprintln!(
        "{} functions, {unnamed} without a name",
        index.functions.len()
    );
    let engine = engine(&tools, &session, &cache);
    let names = std::env::var("MAKINGREST_IL2CPP_FUNCTIONS").unwrap_or_default();
    for name in names.split(';').filter(|name| !name.is_empty()) {
        decompile(&engine, &binary, name);
    }
}
