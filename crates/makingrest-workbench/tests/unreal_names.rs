//! Names from an imported Zircon dump in the pseudocode of a built RestDecomp, without Ghidra:
//!
//! ```text
//! MAKINGREST_RESTDECOMP=target/restdecomp/restdecomp.exe \
//!   cargo test -p makingrest-workbench --test unreal_names -- --ignored
//! ```
#![cfg(windows)]

use makingrest_re::AnalysisCounters;
use makingrest_re::analysis::{Analysis, DecompileRequest, DirectAnalysis};
use makingrest_re::backends::AnalysisTools;
use makingrest_re::dotnet::DotnetAnalysis;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[test]
#[ignore = "needs a built RestDecomp"]
fn a_zircon_import_names_only_functions_with_their_own_address() {
    let restdecomp = std::env::var_os("MAKINGREST_RESTDECOMP").expect("set MAKINGREST_RESTDECOMP");
    let restdecomp = std::path::absolute(restdecomp).unwrap();
    assert!(restdecomp.is_file(), "{}", restdecomp.display());
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Game.exe");
    let system = std::env::var_os("SystemRoot").unwrap();
    std::fs::copy(Path::new(&system).join("System32/ucrtbase.dll"), &game).unwrap();

    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let engine = || {
        let tools = AnalysisTools {
            restdecomp: Some(restdecomp.clone()),
            ..AnalysisTools::default()
        };
        let dotnet = DotnetAnalysis::new(None, home.join("cache"), Duration::from_secs(1));
        let engine = DirectAnalysis::with_parts(tools, None, dotnet);
        assert!(engine.ghidra().is_none());
        engine
    };
    let ask = |function: &str, view: &str| -> Value {
        let req = DecompileRequest {
            path: game.clone(),
            address: None,
            function: Some(function.into()),
            view: view.into(),
            limit: None,
        };
        let engine = engine();
        let out = engine.decompile(&req, &|| false).unwrap();
        assert_eq!(engine.counters(), AnalysisCounters::default());
        out
    };
    let code = |function: &str| {
        let out = ask(function, "pseudocode");
        assert_eq!(out["source"], "restdecomp");
        out["pseudocode"].as_str().unwrap().to_string()
    };

    // An export that calls at least two functions without a name.
    let call = |rva: &str| format!("sub_{}(", rva.trim_start_matches("0x"));
    let (caller, unique, shared, before) = ["fopen", "setlocale", "printf", "strtod", "system"]
        .into_iter()
        .find_map(|caller| {
            let before = code(caller);
            let callees = ask(caller, "callees");
            let mut calls = callees["callees"].as_array().unwrap().iter();
            let mut next = || {
                let rva = calls.find_map(|row| {
                    let rva = row["rva"].as_str().unwrap();
                    before.contains(&call(rva)).then_some(rva)
                });
                rva.map(str::to_string)
            };
            let (unique, shared) = (next()?, next()?);
            Some((caller, unique, shared, before))
        })
        .expect("an export that calls two functions without a name");

    let dump = dir.path().join("zircon-1.json");
    let classes = json!([
        { "name": "Actor", "path": "/Script/Engine.Actor", "size": 680, "functions": [
            { "name": "SetOwner", "native_rva": unique },
            { "name": "ReceiveTick" },
        ]},
        { "name": "Hero", "path": "/Script/Game.Hero", "size": 720, "functions": [
            { "name": "Jump", "native_rva": shared, "shared_body": true },
            { "name": "Crouch", "native_rva": shared, "shared_body": true },
        ]},
    ]);
    let text = json!({
        "schema_version": 4,
        "header": { "tool_version": "0.10.0" },
        "packages": [{ "name": "/Script/Game", "classes": classes }],
    });
    std::fs::write(&dump, text.to_string()).unwrap();
    let imported = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .args(["dump", "import", "--file"])
        .arg(&dump)
        .arg("--binary")
        .arg(&game)
        .env("MAKINGREST_HOME", &home)
        .env("MAKINGREST_WORKBENCH_DIR", dir.path().join("wb"))
        .env("MAKINGREST_DB", home.join("binary.db"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&imported.stdout);
    assert!(imported.status.success(), "{said}");

    // Only the call to the function with its own address differs.
    let after = code(caller);
    assert_eq!(after, before.replace(&call(&unique), "Actor::SetOwner("));
    assert!(after.contains("Actor::SetOwner("), "{after}");
    assert!(after.contains(&call(&shared)), "{after}");

    let named = ask(&unique, "pseudocode");
    assert_eq!(named["function"], "Actor::SetOwner");
    // It comes from the metadata, which RestDecomp read with the function, and not from the list.
    let note = named["note"].as_str().unwrap();
    assert!(note.starts_with("names of script functions"), "{note}");
    let signature = named["signature"].as_str().unwrap();
    assert!(signature.contains(" Actor::SetOwner("), "{signature}");
    let unnamed = ask(&shared, "pseudocode");
    let own = call(&shared);
    assert_eq!(unnamed["function"], own.trim_end_matches('('));
}
