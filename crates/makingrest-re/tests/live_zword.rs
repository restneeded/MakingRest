//! Live bundled Zword MCP check: function discovery, pseudocode and references.

use makingrest_re::{Analysis, AnalysisTools, DecompileRequest, DirectAnalysis, ReConfig};
use std::path::Path;

fn never() -> bool {
    false
}

fn va(text: &str) -> u64 {
    u64::from_str_radix(text.trim_start_matches("0x"), 16).unwrap()
}

#[test]
#[ignore = "needs the bundled Zword MCP server"]
fn zword_discovers_decompiles_and_follows_calls() {
    let tools = AnalysisTools::detect();
    let server = tools.zword_mcp.as_ref().expect("bundled zword-mcp");
    let binary = server.with_file_name("zword.exe");
    assert!(binary.is_file(), "{}", binary.display());
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ReConfig::new(dir.path().join("scratch"));
    cfg.cache_dir = dir.path().join("cache");
    let engine = DirectAnalysis::from_config(&cfg);

    let found = engine
        .search(&binary, "procedures", "memcmp", Some(2), &never)
        .unwrap();
    assert_eq!(found["source"], "zword");
    let row = &found["procedures"][0];
    let address = va(row["va"].as_str().unwrap());
    assert_eq!(row["source"], "zword");

    for view in ["pseudocode", "callers", "callees"] {
        let result = engine
            .decompile(
                &DecompileRequest {
                    path: binary.clone(),
                    address: Some(address),
                    function: None,
                    view: view.into(),
                    limit: Some(2),
                },
                &never,
            )
            .unwrap();
        assert_eq!(result["source"], "zword", "{view}: {result}");
        if view == "pseudocode" {
            assert!(result["pseudocode"].as_str().is_some_and(|s| !s.is_empty()));
        } else {
            assert!(result[view].is_array(), "{view}: {result}");
        }
    }

    // The public analysis entry points remain ordinary borrowed paths, not MCP details.
    assert!(Path::new(&binary).is_file());
}
