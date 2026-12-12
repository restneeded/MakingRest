//! Checks the toolpack against the real REA in the managed install. Skipped unless asked
//! for, since it needs `makingrest re install` first:
//!
//! ```text
//! cargo test -p makingrest-re --test live_rea -- --ignored --nocapture
//! ```

use makingrest_re::{
    Catalog, McpClient, Overrides, ReConfig, ReToolkit, ServerCommand, backends,
    default_install_dir,
};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

fn never() -> bool {
    false
}

/// The REA tools the router reaches for by name, first choice of each group.
const EXPECTED: [&str; 11] = [
    "open_binary",
    "inspect_artifact",
    "binary_session",
    "search_procedures",
    "procedure_pseudo_code",
    "procedure_assembly",
    "procedure_callers",
    "procedure_callees",
    "procedure_address",
    "get_evidence_bundle",
    "inspect_analysis_view",
];

#[test]
#[ignore = "needs the managed REA install"]
fn the_installed_rea_answers_and_has_the_tools_the_router_uses() {
    let cfg = ReConfig::new(std::env::temp_dir().join("makingrest-live-rea"));
    let script = cfg.rea_script();
    assert!(
        script.is_file(),
        "REA is not installed in {}",
        default_install_dir().display()
    );
    let found = backends::detect(&Overrides::default());
    let node = found.node.clone().expect("Node.js");

    let start = Instant::now();
    let mut client = McpClient::spawn(&ServerCommand {
        program: node,
        args: vec![script.display().to_string(), "mcp".into()],
        env: found.rea_env(),
        cwd: Some(cfg.install_dir.clone()),
        stderr_log: Some(cfg.scratch_dir.join("rea-server.log")),
    })
    .unwrap();
    client.initialize(Duration::from_secs(90), &never).unwrap();
    let started_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let raw = client.list_tools(Duration::from_secs(90), &never).unwrap();
    let listed_ms = start.elapsed().as_millis();
    let catalog = Catalog::from_tools("live", &raw);
    let missing: Vec<&str> = EXPECTED
        .iter()
        .copied()
        .filter(|n| catalog.get(n).is_none())
        .collect();
    client.shutdown();
    println!(
        "live REA: {} tools, {} bytes listed, start {started_ms} ms, list {listed_ms} ms, missing {missing:?}",
        catalog.tools.len(),
        catalog.raw_bytes
    );
    assert!(catalog.tools.len() > 50);
    assert!(missing.is_empty(), "the router expects {missing:?}");
}

#[test]
#[ignore = "needs the managed REA install"]
fn the_toolkit_drives_the_installed_rea() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ReConfig::new(dir.path().join("scratch"));
    cfg.memory_db = Some(dir.path().join("memory.db"));
    let kit = ReToolkit::new(cfg);
    let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/re-toolpack/bin/game.dll");
    let run = |name: &str, args: Value| {
        let start = Instant::now();
        let out = kit.call(name, &args, dir.path(), &never);
        println!(
            "{name} ok={} {} ms: {}",
            out.ok,
            start.elapsed().as_millis(),
            makingrest_re::clip(&out.content, 600)
        );
        out
    };
    let discovered = run("re_discover_tools", json!({"family": "native", "limit": 8}));
    assert!(discovered.ok, "{}", discovered.content);
    run("re_inspect", json!({"path": binary, "view": "rea"}));
    run(
        "re_decompile",
        json!({"path": binary, "address": "0x140001010"}),
    );
    println!("stats {:?}", kit.stats());
    assert!(kit.stats().server_starts == 1);
}
