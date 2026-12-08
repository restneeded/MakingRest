//! Memory v2 phase 2: the self admission detector against its labeled corpus
//! (`fixtures/memory/self-admission`). Targets from docs/memory-v2.md: recall 0.8 and
//! precision 0.9.

use makingrest_memory::find_admissions;
use serde_json::Value;
use std::path::Path;

const RECALL_TARGET: f64 = 0.8;
const PRECISION_TARGET: f64 = 0.9;

#[test]
fn the_detector_meets_its_corpus_targets() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/memory/self-admission/corpus.json");
    let corpus: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(corpus.len() >= 60, "the corpus needs at least 60 sentences");
    let (mut tp, mut fp, mut fn_) = (0u32, 0u32, 0u32);
    let mut misses = Vec::new();
    for item in &corpus {
        let text = item["text"].as_str().unwrap();
        let previous_failed = item["previous_failed"].as_bool().unwrap();
        let want = item["admission"].as_bool().unwrap();
        let got = !find_admissions(text, previous_failed).is_empty();
        match (want, got) {
            (true, true) => tp += 1,
            (false, true) => {
                fp += 1;
                misses.push(format!("false positive: {text}"));
            }
            (true, false) => {
                fn_ += 1;
                misses.push(format!("missed: {text}"));
            }
            (false, false) => {}
        }
    }
    let recall = f64::from(tp) / f64::from(tp + fn_);
    let precision = f64::from(tp) / f64::from(tp + fp);
    println!(
        "self admission corpus: {} sentences, recall {recall:.3}, precision {precision:.3}",
        corpus.len()
    );
    for miss in &misses {
        println!("  {miss}");
    }
    assert!(
        recall >= RECALL_TARGET,
        "recall {recall:.3}\n{}",
        misses.join("\n")
    );
    assert!(
        precision >= PRECISION_TARGET,
        "precision {precision:.3}\n{}",
        misses.join("\n")
    );
}
