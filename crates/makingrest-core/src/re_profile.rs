//! Binary analysis guidance for every run.
//!
//! The text is short on purpose. It goes in the system message once and stays byte
//! identical for the whole run, so it costs a few hundred tokens once and keeps the
//! provider's prompt cache warm. Analysis is always on; every tool and both
//! native/managed schemas stay offered while profiles narrow target-specific guidance.

/// Lines carried across a compaction from the evidence store.
pub const DIGEST_LINES: usize = 24;

/// The guidance for a run. `planner` adds how to split the work when the run hands it to
/// executors, and `parallel` whether they can run side by side.
pub fn prompt(planner: bool, parallel: bool) -> String {
    let mut text = String::from(
        "Binary analysis tools. The re_* tools are always available, on built-in PE and crash readers, capstone, and bundled dnSpyEx and Detect It Easy.\n\
         - If the source code is in the working directory, read it for behavior; use the re_* tools for binaries, managed assemblies, and dumps.\n\
         - Start with re_probe on the target. It is free and local, and shows ready analysis tools and what earlier runs learned about this exact binary.\n\
         - Prefer local views first: re_inspect for PE views (summary, sections, imports, exports, strings, load_config, resources, entropy) and .NET views (types, native), re_search for strings, symbols, instructions, and byte patterns, plus .NET procedures.\n\
         - For native code use re_decompile: if re_probe lists Zword, native pseudocode, procedures, and full callers/callees; else view=assembly (capstone) and direct callers/callees. For .NET use Type.Method with re_decompile for dnSpyEx C# and IL.\n\
         - For a crash, find it with re_crash_logs when no dump is given, run re_crash_analyze on the dump, then re_crash_correlate on its faulting module and RVA before guessing at a cause. Correlate by module and RVA, never by a function name you assume.\n\
         - Keep three things apart in what you write: observations (seen in tool output, cite a handle rs_... or saved fact), inferences (your reasoning, say so), and unknowns (say what would settle them).\n\
         - Save what you confirm with re_evidence {path, record: [...]}: symbols, struct layouts, offsets, findings, and crash root causes. Saved findings survive compaction and reach other runs.\n\
         - For multi-stage work keep a re_analysis_case with candidates, evidence, completed stages, and next_action; list and show recover it after a reset.\n\
         - Large results return an outline and handle rs_...; filter it with re_evidence_query or read lines with re_evidence {handle, grep} instead of asking again.\n\
         - Batch independent calls in one reply; chain dependent ones with re_analysis_compose (re_analysis_start if long).",
    );
    if planner {
        text.push_str(
            "\n- As planner: use the re_* tools yourself for the short look that shapes the plan, and hand longer analysis to executors. Write each task with its target path, the re_* steps in order (re_probe first; for a crash re_crash_logs, re_crash_analyze, then re_crash_correlate; otherwise re_inspect or re_search, then re_decompile), and ask it to save findings with re_evidence. Split independent functions or subsystems into separate tasks. Executors share one evidence store, so later tasks see earlier findings.",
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
            "rs_...",
            "module and RVA",
            "view=assembly",
            "if re_probe lists Zword",
            "native pseudocode",
            "capstone",
            "dnSpyEx",
            "Batch",
            "re_analysis_case",
            "next_action",
        ] {
            assert!(solo.contains(needle), "{needle}");
        }
        assert!(!solo.contains("planner"));
        assert!(!solo.contains("REA"), "{solo}");
        assert!(
            crate::tokens::estimate_request(&[makingrest_models::Message::system(&solo)], &[])
                < 500
        );
        let planner = prompt(true, true);
        assert!(planner.contains("delegate_parallel"));
        assert!(planner.contains("use the re_* tools yourself"), "{planner}");
        assert!(!prompt(true, false).contains("delegate_parallel"));
    }
}
