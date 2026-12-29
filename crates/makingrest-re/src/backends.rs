//! Locating the direct-analysis tools: dnSpyEx console, Detect It Easy, and the zword MCP
//! server from the installed payload. For development, `MAKINGREST_ZWORD_MCP` can name an
//! existing zword executable, which wins over the payload's copy.

use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::PathBuf;

/// Names a zword MCP executable to use instead of the payload's.
const ZWORD_MCP_ENV: &str = "MAKINGREST_ZWORD_MCP";

/// The tools found for direct binary analysis.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalysisTools {
    pub payload_dir: Option<PathBuf>,
    pub dnspy: Option<PathBuf>,
    pub die: Option<PathBuf>,
    pub zword_mcp: Option<PathBuf>,
}

/// The override when it names an existing file, otherwise the payload's copy.
fn zword_path(named: Option<OsString>, bundled: Option<PathBuf>) -> Option<PathBuf> {
    named
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or(bundled)
}

fn payload_entry(payload: &makingrest_payload::Payload, id: &str) -> Option<PathBuf> {
    let entry = payload.manifest().entries.get(id)?;
    let file = if entry.entry.is_empty() {
        &entry.path
    } else {
        &entry.entry
    };
    let path = payload.payload_dir().join(file);
    path.exists().then_some(path)
}

impl AnalysisTools {
    /// Detects the bundled tools.
    pub fn detect() -> Self {
        let payload = makingrest_payload::Payload::discover().ok();
        let entry = |id: &str| payload.as_ref().and_then(|p| payload_entry(p, id));
        Self {
            payload_dir: payload.as_ref().map(|p| p.payload_dir().to_path_buf()),
            dnspy: entry("dnspyex"),
            die: entry("detect-it-easy"),
            zword_mcp: zword_path(std::env::var_os(ZWORD_MCP_ENV), entry("zword")),
        }
    }

    /// Presence summary reported by `re_probe`.
    pub fn summary(&self) -> Value {
        let path = |p: &Option<PathBuf>| -> Value {
            p.as_ref()
                .map(|p| json!(p.display().to_string()))
                .unwrap_or(Value::Null)
        };
        json!({
            "dnspy": path(&self.dnspy),
            "die": path(&self.die),
            "zword": path(&self.zword_mcp),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zword_override_wins_only_when_it_names_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let named = dir.path().join("zword-mcp.exe");
        std::fs::write(&named, "").unwrap();
        let bundled = Some(PathBuf::from("payload/zword-mcp.exe"));

        assert_eq!(
            zword_path(Some(named.clone().into()), bundled.clone()),
            Some(named.clone())
        );
        assert_eq!(zword_path(Some(named.clone().into()), None), Some(named));
        // A missing file or a folder is ignored rather than hiding the payload's copy.
        for bad in [dir.path().join("nope.exe"), dir.path().to_path_buf()] {
            assert_eq!(zword_path(Some(bad.into()), bundled.clone()), bundled);
        }
        assert_eq!(zword_path(None, bundled.clone()), bundled);
        assert_eq!(zword_path(None, None), None);
    }

    #[test]
    fn summary_names_every_direct_tool() {
        let tools = AnalysisTools::default();
        let v = tools.summary();
        for key in ["dnspy", "die", "zword"] {
            assert!(v.get(key).is_some(), "{key}: {v}");
        }
        // Retired from the payload, so it must not be advertised as a missing backend.
        assert!(v.get("x64dbg").is_none(), "{v}");
        assert!(!v.to_string().contains("rea"));
        assert!(!v.to_string().contains("node"));
    }
}
