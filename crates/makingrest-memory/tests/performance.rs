//! Memory v2 phase 7: the performance target the other phases did not already test. The
//! scan of this repository finishes inside its time budget without being cut short. See
//! "Metrics and evals" in docs/memory-v2.md. Tier 0 and tier 1 have their own tests in
//! makingrest-core's memory_glue.rs and tests/curation.rs.

use makingrest_memory::{SCAN_MAX_MILLIS, scan_project};
use std::path::Path;
use std::time::Instant;

#[test]
fn scanning_this_repository_takes_under_300_ms() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let start = Instant::now();
    let report = scan_project(&root);
    let elapsed = start.elapsed().as_millis();
    println!(
        "scan of this repository: {elapsed} ms, {} files, {} facts",
        report.files_visited,
        report.facts.len()
    );
    // The walk stops itself at the budget, so finishing is the real test: a truncated
    // walk means it ran out of time or files.
    assert!(!report.truncated, "the scan was cut short");
    assert!(elapsed < SCAN_MAX_MILLIS, "{elapsed} ms");
    assert!(!report.facts.is_empty());
}
