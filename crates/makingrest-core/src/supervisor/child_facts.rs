//! The index of what an executor run recorded in the fact stores, for its planner.
//!
//! Only store, kind, key and status are listed. The facts stay where the executor wrote
//! them, under its own run id, and the planner reads them there.

use super::*;
use makingrest_bindb::BinaryDb;
use makingrest_tools::re::spill::Spill;

/// Most bytes of index put in a report. A longer one goes behind a handle.
const INDEX_BYTES: usize = 2 * 1024;
/// Entries of a longer index that are still shown.
const SHOWN: usize = 8;
/// Most characters of a fact's kind and of its key.
const NAME_CHARS: usize = 120;

fn entry(store: &str, kind: &str, key: &str, status: &str, stale: bool, conflict: bool) -> String {
    let mut line = format!(
        "{store} | {} | {} | {status}",
        clip_line(kind, NAME_CHARS),
        clip_line(key, NAME_CHARS)
    );
    if stale {
        line.push_str(", stale");
    }
    if conflict {
        line.push_str(", in conflict");
    }
    line
}

impl Supervisor<'_> {
    /// What executor run `run_id` recorded, to go under its report. A store that cannot be
    /// read is named, so it is not taken for one with nothing in it.
    pub(super) fn child_facts(&self, run_id: &str) -> String {
        let mut entries = Vec::new();
        let mut problems = Vec::new();
        match self.memory.re_facts_for_run(run_id) {
            Ok(facts) => entries.extend(facts.iter().map(|f| {
                entry(
                    "evidence",
                    f.kind.as_str(),
                    &f.key,
                    f.status.as_str(),
                    f.stale,
                    f.conflict,
                )
            })),
            Err(e) => problems.push(format!("evidence store: {e}")),
        }
        // Opening it would make the file, so one nobody has written to is left alone.
        if let Some(path) = self.binary_db_path().filter(|p| p.exists()) {
            match BinaryDb::open(&path).and_then(|db| db.facts_for_run(run_id)) {
                Ok(facts) => entries.extend(facts.iter().map(|f| {
                    let status = serde_json::to_value(f.status).unwrap_or_default();
                    entry(
                        "binary.db",
                        &f.kind,
                        &f.key,
                        status.as_str().unwrap_or("unknown"),
                        f.stale,
                        false,
                    )
                })),
                Err(e) => problems.push(format!("binary.db: {e}")),
            }
        }
        let mut text = if !entries.is_empty() {
            self.fact_index(run_id, &entries)
        } else if problems.is_empty() {
            "Facts it recorded: none.".to_string()
        } else {
            "Facts it recorded: not known.".to_string()
        };
        for problem in problems {
            text.push_str(&format!(
                "\nCOULD NOT BE READ, so facts may be missing here: {}",
                clip_line(&problem, 300)
            ));
        }
        text
    }

    fn fact_index(&self, run_id: &str, entries: &[String]) -> String {
        let head = format!(
            "Facts it recorded ({}), already saved under run {run_id}; look them up instead of analysing again (store | kind | key | status):",
            entries.len()
        );
        let list = |entries: &[String]| -> String {
            entries.iter().map(|line| format!("\n- {line}")).collect()
        };
        let whole = list(entries);
        if whole.len() <= INDEX_BYTES {
            return head + &whole;
        }
        // Where this run's own `re_evidence` looks for handles.
        let kept = match &self.settings.run_dir {
            Some(dir) => Spill::new(dir.join("re"), INDEX_BYTES)
                .keep("child_facts", &json!(entries))
                .map(|(handle, path, _)| {
                    format!(
                        "all of them: re_evidence {{\"handle\": \"{handle}\"}}, or add \"grep\"; the file is {}",
                        path.display()
                    )
                }),
            None => Err("this run has no folder".to_string()),
        };
        let shown = entries.len().min(SHOWN);
        format!(
            "{head}{}\n- and {} more; {}",
            list(&entries[..shown]),
            entries.len() - shown,
            kept.unwrap_or_else(|e| format!("the full index could not be saved: {e}"))
        )
    }
}
