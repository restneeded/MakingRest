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
        } else if out.is_envelope() {
            ToolResult::error(out.content)
        } else {
            failure(out.content).into()
        }
    }
}

/// A toolpack error as the envelope every tool answers its errors with.
fn failure(message: String) -> ToolFailure {
    let class = classify(&message);
    ToolFailure::new(class.code, message, class.fix).retryable(class.retryable)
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
    fn every_profile_selects_all_re_tools() {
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
            TOOL_NAMES.len()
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
            TOOL_NAMES.len()
        );
    }
}
