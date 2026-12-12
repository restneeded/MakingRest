//! The reverse engineering tools, adapted from the `makingrest-re` toolpack.
//!
//! RE tools only read. They take paths anywhere on the machine, since the binaries and
//! crash dumps worth looking at rarely live in the working directory; relative paths
//! still start there.

pub use makingrest_re::*;

use crate::{Tool, ToolContext, ToolResult, Toolbox};
use makingrest_models::ToolSpec;
use serde_json::Value;
use std::sync::Arc;

/// One toolpack tool. All of them share one toolkit, and so one REA server and one
/// scratch folder.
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
        let out = self.kit.call(self.spec.name, args, &ctx.workdir, &cancel);
        if out.ok {
            ToolResult::ok(out.content)
        } else {
            ToolResult::error(out.content)
        }
    }
}

impl Toolbox {
    /// Adds the reverse engineering tools, all backed by `kit`.
    pub fn with_re(mut self, kit: Arc<ReToolkit>) -> Self {
        for spec in specs() {
            self.tools.push(Box::new(ReTool {
                spec,
                kit: kit.clone(),
            }));
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_re_tools_join_the_toolbox_and_answer() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.dmp"), b"MDMP\x93\xa7\0\0").unwrap();
        let mut cfg = ReConfig::new(dir.path().join("scratch"));
        cfg.install_dir = dir.path().join("rea");
        let tools = Toolbox::standard().with_re(Arc::new(ReToolkit::new(cfg)));
        for name in TOOL_NAMES {
            assert!(tools.names().contains(&name), "{name}");
        }
        let ctx = ToolContext::new(dir.path());
        let out = tools.call(&ctx, "re_probe", r#"{"path": "a.dmp"}"#);
        assert!(out.ok, "{}", out.content);
        assert!(out.content.contains("minidump"));
    }
}
