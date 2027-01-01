//! The reverse engineering tools, backed by the direct analysis toolpack.
//!
//! RE tools only read. They take paths anywhere on the machine, since the binaries and
//! crash dumps worth looking at rarely live in the working directory; relative paths
//! still start there.

pub use makingrest_re::*;

use crate::failure::ToolFailure;
use crate::{Tool, ToolContext, ToolResult, Toolbox};
use makingrest_models::ToolSpec;
use makingrest_wbcore::ToolProfile;
use serde_json::Value;
use std::sync::Arc;

/// One toolpack tool. All of them share one toolkit and one scratch folder.
pub struct ReTool {
    spec: ReSpec,
    kit: Arc<ReToolkit>,
}

impl Tool for ReTool {
    fn name(&self) -> &'static str {
        self.spec.name
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.spec.name.into(),
            description: self.spec.description.into(),
            parameters: self.spec.parameters.clone(),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let cancel = || ctx.cancel.as_ref().is_some_and(|c| c.is_set());
        let out = self.kit.call_for(
            ctx.run_id.as_deref(),
            self.spec.name,
            args,
            &ctx.workdir,
            &cancel,
        );
        if out.ok {
            ToolResult::ok(out.content)
        } else {
            failure(out.content).into()
        }
    }
}

/// The toolpack gives its errors as text alone, so what kind each is has to be read from
/// it. A text none of these know is an `AnalysisFailed`, which is never retryable.
fn failure(message: String) -> ToolFailure {
    let has = |marks: &[&str]| marks.iter().any(|mark| message.contains(mark));
    // The join and diff errors come first: they quote keys, which may hold any of the other marks.
    let (code, fix, retryable) = if message.starts_with("join found a duplicate right key") {
        (
            "DuplicateKey",
            "set `many` to true in `join` to get every match, or join on a key that is unique",
            false,
        )
    } else if message.starts_with("join is too large") {
        (
            "JoinTooLarge",
            "filter the left rows with `where`, join a saved, filtered right result, or select fewer fields",
            false,
        )
    } else if message.starts_with("diff found a duplicate ") {
        (
            "DuplicateKey",
            "compare on a key that is unique on both sides, or save a filtered side without the repeats and compare that",
            false,
        )
    } else if message.starts_with("diff is too large") {
        (
            "DiffTooLarge",
            "name fewer fields in `compare` and `select`, or save a filtered query of each side and compare those",
            false,
        )
    } else if has(&["was cancelled"]) {
        (
            "Cancelled",
            "make no more calls; if the run goes on, make this one again",
            false,
        )
    } else if has(&["timed out", "did not finish in"]) {
        ("Timeout", "try again, or ask for a narrower view", true)
    } else if has(&["is locked"]) {
        (
            "StoreBusy",
            "another process holds the evidence store; try again in a moment",
            true,
        )
    } else if has(&[
        "is not available in the payload",
        "was not found in the payload",
        "console was not found",
        "could not start ",
        "could not run ",
    ]) {
        (
            "AnalyzerUnavailable",
            "go on with what needs no such program: re_inspect, re_search with kind `strings` or `bytes`, and re_decompile with view `assembly`; reinstalling MakingRest restores it",
            false,
        )
    } else if has(&["no evidence store is configured"]) {
        (
            "StoreUnavailable",
            "write the findings in your report instead",
            false,
        )
    } else if has(&["(os error 2)", "(os error 3)"]) {
        (
            "NotFound",
            "check the path; relative ones start in the working directory",
            false,
        )
    } else if cfg!(windows) && has(&["(os error 32)", "(os error 33)"]) {
        (
            "FileBusy",
            "another program has the file open; try again once it lets go",
            true,
        )
    } else if has(&["(os error 5)", "(os error 13)"]) {
        (
            "AccessDenied",
            "copy the file to a place that can be read, and use the copy",
            false,
        )
    } else if message.starts_with("missing ")
        || message.starts_with("malformed ")
        || message.starts_with("unknown view ")
        || message.starts_with("unknown search kind ")
        || message.starts_with("unknown trace mode ")
        || message.starts_with("unknown direction ")
        || has(&[
            "needs `",
            "give dump, or module and rva",
            "is not a hex address",
            "is not a hex byte",
            "empty signature",
            "matches more than one",
        ])
    {
        (
            "InvalidArgument",
            "correct the argument the message names, then call again",
            false,
        )
    } else if message.starts_with("stored result ") {
        (
            "UnsupportedSource",
            "read it by line or with `grep` through re_evidence",
            false,
        )
    } else if has(&[
        "no MZ header",
        "no PE signature",
        "unknown optional header magic",
        "read past the end",
        "is not a readable",
        "is not a .NET assembly",
        "supports x86/x64 PE files",
    ]) {
        (
            "UnsupportedTarget",
            "see what the file is with re_probe, then use a view that fits it",
            false,
        )
    } else if has(&[
        "no function or export named",
        "no .NET method",
        "no stored result",
        "no stored evidence",
        "is unmapped",
        "outside the analysed range",
        "no faulting module",
    ]) {
        (
            "NotFound",
            "follow what the message says, or look for it with re_search",
            false,
        )
    } else {
        (
            "AnalysisFailed",
            "check with re_probe that this is the right file, or use another view",
            false,
        )
    };
    ToolFailure::new(code, message, fix).retryable(retryable)
}

impl Toolbox {
    /// Adds the full reverse engineering tool set, all backed by `kit`.
    pub fn with_re(mut self, kit: Arc<ReToolkit>) -> Self {
        for spec in specs() {
            self.tools.push(Box::new(ReTool {
                spec,
                kit: kit.clone(),
            }));
        }
        self
    }

    /// Adds the reverse engineering tools the run's profile allows.
    pub fn with_re_profile(mut self, kit: Arc<ReToolkit>, profile: &ToolProfile) -> Self {
        for spec in specs_for(profile) {
            self.tools.push(Box::new(ReTool {
                spec,
                kit: Arc::clone(&kit),
            }));
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure::check;
    use makingrest_wbcore::{EngineFamily, Mode, ProfileInputs, resolve};

    #[test]
    fn the_re_tools_join_the_toolbox_and_answer() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.dmp"), b"MDMP\x93\xa7\0\0").unwrap();
        let mut cfg = ReConfig::new(dir.path().join("scratch"));
        cfg.cache_dir = dir.path().join("cache");
        let tools = Toolbox::standard().with_re(Arc::new(ReToolkit::new(cfg)));
        for name in TOOL_NAMES {
            assert!(tools.names().contains(&name), "{name}");
        }
        let ctx = ToolContext::new(dir.path());
        let out = tools.call(&ctx, "re_probe", r#"{"path": "a.dmp"}"#);
        assert!(out.ok, "{}", out.content);
        assert!(out.content.contains("minidump"));
    }

    /// Texts of the toolpack that take a payload program, a store, or a real binary to get.
    #[test]
    fn toolpack_errors_get_the_code_their_text_calls_for() {
        for (text, code, retryable) in [
            ("dnSpyEx analysis was cancelled", "Cancelled", false),
            (
                "timed out waiting for the dnSpy cache lock at C:\\cache",
                "Timeout",
                true,
            ),
            ("database is locked", "StoreBusy", true),
            (
                "dnSpyEx console was not found in the payload; reinstall MakingRest",
                "AnalyzerUnavailable",
                false,
            ),
            (
                "could not start dnSpyEx: not found (os error 2) (C:\\dnSpy.exe)",
                "AnalyzerUnavailable",
                false,
            ),
            ("game.exe: denied (os error 5)", "AccessDenied", false),
            (
                "unknown direction `up`; use callers or callees",
                "InvalidArgument",
                false,
            ),
            (
                "unknown optional header magic 0x1",
                "UnsupportedTarget",
                false,
            ),
            (
                "no function or export named `Tick`. A hex address is also accepted",
                "NotFound",
                false,
            ),
            (
                "rva 0x10 is outside the analysed range: it is mapped in section .text",
                "NotFound",
                false,
            ),
            (
                "stored result `rs_000000000000` is not JSON",
                "UnsupportedSource",
                false,
            ),
            (
                "join found a duplicate right key: \"timed out\" is at both [0] and [1]",
                "DuplicateKey",
                false,
            ),
            (
                "join is too large: over 200000 joined rows",
                "JoinTooLarge",
                false,
            ),
            (
                "diff found a duplicate left key: \"is locked\" is at both [0] and [1]",
                "DuplicateKey",
                false,
            ),
            (
                "diff is too large: over 200000 left rows",
                "DiffTooLarge",
                false,
            ),
            ("dnSpyEx exited with Some(1)", "AnalysisFailed", false),
        ] {
            let value = check::error(&failure(text.into()).into(), code, retryable);
            assert_eq!(value["message"], text);
        }
    }

    #[test]
    fn every_profile_selects_the_nine_re_tools() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ReConfig::new(dir.path().join("scratch"));
        cfg.cache_dir = dir.path().join("cache");
        let kit = Arc::new(ReToolkit::new(cfg.clone()));
        let native = resolve(&ProfileInputs {
            mode: Mode::External,
            ..ProfileInputs::default()
        });
        let native_tools = Toolbox::standard().with_re_profile(kit.clone(), &native);
        assert_eq!(
            native_tools
                .names()
                .iter()
                .filter(|n| n.starts_with("re_"))
                .count(),
            9
        );
        let dotnet = resolve(&ProfileInputs {
            mode: Mode::External,
            engine: Some(EngineFamily::DotNet),
            ..ProfileInputs::default()
        });
        let dotnet_tools = Toolbox::standard().with_re_profile(kit, &dotnet);
        assert_eq!(
            dotnet_tools
                .names()
                .iter()
                .filter(|n| n.starts_with("re_"))
                .count(),
            9
        );
    }
}
