//! Locating the bundled direct-analysis tools: Ghidra headless, the JDK it runs on,
//! dnSpyEx console, x64dbg, and Detect It Easy. A `[re] ghidra` folder in config wins
//! over detection; everything else comes from the installed payload.

use makingrest_static::GhidraTool;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The tools found for direct binary analysis.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalysisTools {
    pub payload_dir: Option<PathBuf>,
    pub ghidra: Option<PathBuf>,
    pub java_home: Option<PathBuf>,
    pub dnspy: Option<PathBuf>,
    pub x64dbg: Option<PathBuf>,
    pub die: Option<PathBuf>,
    pub script_dir: Option<PathBuf>,
}

fn payload_entry(
    payload: &makingrest_payload::Payload,
    id: &str,
    want_dir: bool,
) -> Option<PathBuf> {
    let entry = payload.manifest().entries.get(id)?;
    let path = if want_dir {
        payload.payload_dir().join(&entry.path)
    } else if !entry.entry.is_empty() {
        payload.payload_dir().join(&entry.entry)
    } else {
        payload.payload_dir().join(&entry.path)
    };
    path.exists().then_some(path)
}

fn is_ghidra(dir: &Path) -> bool {
    let support = dir.join("support");
    support.join("analyzeHeadless.bat").is_file() || support.join("analyzeHeadless").is_file()
}

/// The Ghidra headless launcher inside an install folder.
pub fn ghidra_headless(dir: &Path) -> PathBuf {
    let support = dir.join("support");
    let bat = support.join("analyzeHeadless.bat");
    if bat.is_file() || cfg!(windows) {
        return bat;
    }
    support.join("analyzeHeadless")
}

impl AnalysisTools {
    /// Detects the bundled tools. `ghidra_override` is the `[re] ghidra` config folder.
    pub fn detect(ghidra_override: Option<&Path>) -> Self {
        let payload = makingrest_payload::Payload::discover().ok();
        let payload_dir = payload.as_ref().map(|p| p.payload_dir().to_path_buf());
        let payload_ghidra = payload
            .as_ref()
            .and_then(|p| payload_entry(p, "ghidra", true).filter(|path| is_ghidra(path)));
        let payload_jdk = payload.as_ref().and_then(|p| {
            payload_entry(p, "jdk", true).filter(|path| {
                path.join("bin")
                    .join(if cfg!(windows) { "java.exe" } else { "java" })
                    .is_file()
            })
        });
        let ghidra = ghidra_override
            .map(Path::to_path_buf)
            .filter(|dir| is_ghidra(dir))
            .or(payload_ghidra);
        let java_home = payload_jdk.or_else(|| {
            let home = PathBuf::from(std::env::var_os("JAVA_HOME")?);
            let java = if cfg!(windows) { "java.exe" } else { "java" };
            home.join("bin").join(java).is_file().then_some(home)
        });
        let script_dir = payload_dir
            .as_ref()
            .map(|p| p.join("ghidra_scripts").join("makingrest"));
        let dnspy = payload
            .as_ref()
            .and_then(|p| payload_entry(p, "dnspyex", false));
        let x64dbg = payload
            .as_ref()
            .and_then(|p| payload_entry(p, "x64dbg", false));
        let die = payload
            .as_ref()
            .and_then(|p| payload_entry(p, "detect-it-easy", false));
        Self {
            payload_dir,
            ghidra,
            java_home,
            dnspy,
            x64dbg,
            die,
            script_dir,
        }
    }

    /// A Ghidra launcher when both headless and scripts are present.
    pub fn ghidra_tool(&self) -> Option<GhidraTool> {
        let ghidra = self.ghidra.as_ref()?;
        let script_dir = self.script_dir.clone()?;
        Some(GhidraTool {
            headless: ghidra_headless(ghidra),
            java_home: self.java_home.clone(),
            script_dir,
        })
    }

    /// Presence summary reported by `re_probe`.
    pub fn summary(&self) -> Value {
        let path = |p: &Option<PathBuf>| -> Value {
            p.as_ref()
                .map(|p| json!(p.display().to_string()))
                .unwrap_or(Value::Null)
        };
        json!({
            "ghidra": path(&self.ghidra),
            "jdk": path(&self.java_home),
            "dnspy": path(&self.dnspy),
            "x64dbg": path(&self.x64dbg),
            "die": path(&self.die),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_win_when_they_point_at_a_real_ghidra() {
        let dir = tempfile::tempdir().unwrap();
        let ghidra = dir.path().join("ghidra_12.2_PUBLIC");
        std::fs::create_dir_all(ghidra.join("support")).unwrap();
        std::fs::write(ghidra.join("support").join("analyzeHeadless.bat"), "").unwrap();
        let found = AnalysisTools::detect(Some(&ghidra));
        assert_eq!(found.ghidra.as_deref(), Some(ghidra.as_path()));
        assert_eq!(
            ghidra_headless(&ghidra),
            ghidra.join("support").join("analyzeHeadless.bat")
        );
        // A bad override is ignored rather than breaking detection.
        let bad = AnalysisTools::detect(Some(&dir.path().join("nope")));
        assert_ne!(
            bad.ghidra.as_deref(),
            Some(dir.path().join("nope").as_path())
        );
    }

    #[test]
    fn summary_names_every_direct_tool() {
        let tools = AnalysisTools::default();
        let v = tools.summary();
        for key in ["ghidra", "jdk", "dnspy", "x64dbg", "die"] {
            assert!(v.get(key).is_some(), "{key}: {v}");
        }
        assert!(!v.to_string().contains("rea"));
        assert!(!v.to_string().contains("node"));
    }
}
