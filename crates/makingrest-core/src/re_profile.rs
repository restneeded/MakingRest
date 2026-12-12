//! RE mode: what the system prompt adds when a run has the reverse engineering tools.
//!
//! The text is short on purpose. It goes in the system message once and stays byte
//! identical for the whole run, so it costs a few hundred tokens once and keeps the
//! provider's prompt cache warm. Normal runs never see it.

/// Lines carried across a compaction from the evidence store.
pub const DIGEST_LINES: usize = 24;

/// The guidance for a run in RE mode. `planner` adds how to split the work when the run
/// hands it to executors, and `parallel` whether they can run side by side.
pub fn prompt(planner: bool, parallel: bool) -> String {
    let mut text = String::from(
        "Reverse engineering mode. The re_* tools inspect binaries, decompile functions, and diagnose crash dumps.\n\
         - If the source code is in the working directory, read it instead: use the re_* tools only for what has no source.\n\
         - Start with re_probe on the target. It is free, reads the file locally, and shows what earlier runs already learned about this exact binary.\n\
         - Prefer the local views (re_inspect for sections, imports, exports, strings; re_search for strings and symbols) before REA calls, which are slower.\n\
         - For a crash, find it with re_crash_logs when no dump is given, run re_crash_analyze on the dump, then re_crash_correlate on its faulting module and RVA, before guessing at a cause. Correlate by module and RVA, never by a function name you assume.\n\
         - Keep three things apart in what you write: observations (seen in tool output, cite the Evidence ID ev_... or handle rs_...), inferences (your reasoning, say so), and unknowns (say what would settle them).\n\
         - Save what you confirm with re_evidence {path, record: [...]}: symbols, struct layouts, offsets, findings, and crash root causes. Saved findings survive compaction and are shared with other runs; unsaved ones may be lost.\n\
         - Large results come back as an outline with a handle; read more with re_evidence {handle, grep} instead of asking again.\n\
         - Batch independent questions: several tool calls in one reply rather than one per turn.",
    );
    if planner {
        text.push_str(
            "\n- As planner: executors run the re_* tools; you plan which ones. Write each task with its target path, the re_* steps in order (re_probe first; for a crash re_crash_logs, re_crash_analyze, then re_crash_correlate; otherwise re_inspect or re_search, then re_decompile on named addresses or functions), and ask it to save findings with re_evidence. Split independent functions or subsystems into separate tasks. Use the re_* tools yourself only to unblock an executor that is stuck. Executors share one evidence store, so later tasks see earlier findings.",
        );
        if parallel {
            text.push_str(" Independent pieces can go out together in one delegate_parallel call.");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guidance_is_short_and_covers_the_rules() {
        let solo = prompt(false, false);
        for needle in [
            "source code",
            "observations",
            "inferences",
            "unknowns",
            "Evidence ID",
            "module and RVA",
            "Batch",
        ] {
            assert!(solo.contains(needle), "{needle}");
        }
        assert!(!solo.contains("planner"));
        assert!(
            crate::tokens::estimate_request(&[makingrest_models::Message::system(&solo)], &[])
                < 450
        );
        let planner = prompt(true, true);
        assert!(planner.contains("delegate_parallel"));
        assert!(!prompt(true, false).contains("delegate_parallel"));
    }
}
