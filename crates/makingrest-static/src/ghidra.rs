//! Ghidra headless wrapper and export parsing. The Java scripts write one JSON file per
//! binary; analysis is cached by binary SHA-256.

use makingrest_wbcore::{BinaryId, TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Typed marker for an RVA with no function in the Ghidra export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoFunctionAtRva {
    pub rva: u64,
}

impl NoFunctionAtRva {
    pub fn failure(&self) -> TypedFailure {
        TypedFailure::new(
            "NoFunctionAtRva",
            format!("Ghidra has no function starting at rva 0x{:x}", self.rva),
            "check the RVA with `static xrefs` or disassemble around it first",
        )
    }
}

/// One function exported by the Ghidra scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhidraFunction {
    pub name: String,
    pub entry_rva: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pseudo_c: Option<String>,
    #[serde(default)]
    pub callees: Vec<u64>,
    #[serde(default)]
    pub xrefs: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

/// Paths for running Ghidra headless from the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhidraTool {
    pub headless: PathBuf,
    pub java_home: Option<PathBuf>,
    pub script_dir: PathBuf,
}

/// Parses an export JSON: `{ "functions": [ {name, entry_rva, body, callees, xrefs} ] }`
/// or a single function object.
pub fn export_all(text: &str) -> WbResult<Vec<GhidraFunction>> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "GhidraFailed",
            format!("Ghidra export is not valid JSON: {e}"),
            "re-run `makingrest-wb static decompile` with the bundled Ghidra scripts",
        )
    })?;
    let list = match value.get("functions") {
        Some(serde_json::Value::Array(items)) => items.clone(),
        _ if value.get("entry_rva").is_some() || value.get("address").is_some() => vec![value],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in list {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("FUN_unknown")
            .to_string();
        let entry = item
            .get("entry_rva")
            .or_else(|| item.get("rva"))
            .or_else(|| item.get("address"))
            .and_then(|v| {
                v.as_u64().or_else(|| {
                    v.as_str()
                        .and_then(|s| s.strip_prefix("0x"))
                        .and_then(|h| u64::from_str_radix(h, 16).ok())
                })
            })
            .unwrap_or(0);
        let pseudo_c = item
            .get("pseudo_c")
            .or_else(|| item.get("body"))
            .or_else(|| item.get("code"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let numbers = |key: &str| -> Vec<u64> {
            item.get(key)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_u64()).collect())
                .unwrap_or_default()
        };
        out.push(GhidraFunction {
            name,
            entry_rva: entry,
            pseudo_c,
            callees: numbers("callees"),
            xrefs: numbers("xrefs")
                .into_iter()
                .chain(numbers("callers"))
                .collect(),
            raw: Some(item),
        });
    }
    Ok(out)
}

/// Finds the function at `rva` in an export.
pub fn parse_export(text: &str, rva: u64) -> WbResult<GhidraFunction> {
    let functions = export_all(text)?;
    functions
        .into_iter()
        .find(|f| f.entry_rva == rva)
        .ok_or_else(|| NoFunctionAtRva { rva }.failure())
}

/// Xrefs to `target_rva` from a Ghidra export.
pub fn parse_xrefs(text: &str, target_rva: u64) -> WbResult<Vec<u64>> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "GhidraFailed",
            format!("Ghidra export is not valid JSON: {e}"),
            "re-run the export",
        )
    })?;
    let mut out = Vec::new();
    if let Some(items) = value.get("xrefs").and_then(|v| v.as_array()) {
        for item in items {
            if item.get("to_rva").and_then(|v| v.as_u64()) == Some(target_rva)
                && let Some(from) = item.get("from_rva").and_then(|v| v.as_u64())
            {
                out.push(from);
            }
        }
    }
    for f in export_all(text)? {
        if f.xrefs.contains(&target_rva) {
            out.push(f.entry_rva);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Runs `analyzeHeadless` to decompile the function at `rva`, caching the export under
/// `cache_dir/ghidra/<binary sha256>/export.json`.
pub fn run_decompile(
    tool: &GhidraTool,
    binary: &Path,
    cache_dir: &Path,
    rva: u64,
    timeout: Duration,
) -> WbResult<GhidraFunction> {
    if !tool.headless.is_file() {
        return Err(TypedFailure::new(
            "StaticUnavailable",
            format!(
                "Ghidra headless was not found at {}",
                tool.headless.display()
            ),
            "run `makingrest-wb payload verify ghidra`, or reinstall MakingRest",
        ));
    }
    let sha = BinaryId::of_file(binary)
        .map_err(|e| {
            TypedFailure::new(
                "HashFailed",
                format!("could not hash {}: {e}", binary.display()),
                "check file permissions",
            )
        })?
        .0;
    let work = cache_dir.join("ghidra").join(&sha);
    std::fs::create_dir_all(&work).map_err(|e| {
        TypedFailure::new(
            "GhidraFailed",
            format!("could not create cache {}: {e}", work.display()),
            "check that the cache folder is writable",
        )
    })?;
    let export = work.join("export.json");
    if export.is_file() {
        let text = std::fs::read_to_string(&export).map_err(|e| {
            TypedFailure::new(
                "GhidraFailed",
                e.to_string(),
                "delete the cached export and retry",
            )
        })?;
        if let Ok(func) = parse_export(&text, rva) {
            return Ok(func);
        }
    }
    let project = work.join("project");
    let log_path = work.join("ghidra.log");
    let mut args: Vec<String> = vec![
        project.to_string_lossy().into_owned(),
        "makingrest".into(),
        "-import".into(),
        binary.to_string_lossy().into_owned(),
        "-postScript".into(),
        "ExportFunction.java".into(),
        format!("0x{rva:x}"),
        export.to_string_lossy().into_owned(),
        "-scriptPath".into(),
        tool.script_dir.to_string_lossy().into_owned(),
        "-deleteProject".into(),
        "-readOnly".into(),
    ];
    let _ = &mut args;
    let mut cmd = if cfg!(windows)
        && tool
            .headless
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"))
    {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let mut c = Command::new(root.join("System32").join("cmd.exe"));
        c.arg("/C").arg(&tool.headless).args(&args);
        c
    } else {
        let mut c = Command::new(&tool.headless);
        c.args(&args);
        c
    };
    if let Some(java) = &tool.java_home {
        cmd.env("JAVA_HOME", java);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = std::ffi::OsString::from(java.join("bin"));
        joined.push(if cfg!(windows) { ";" } else { ":" });
        joined.push(path);
        cmd.env("PATH", joined);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        TypedFailure::new(
            "GhidraFailed",
            format!("could not start Ghidra headless: {e}"),
            "verify the bundled Ghidra and JDK with `makingrest-wb payload verify ghidra`",
        )
    })?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TypedFailure::new(
                    "GhidraFailed",
                    format!("Ghidra headless timed out after {:?}", timeout),
                    "raise [re] decompile_timeout_secs, or use `static xrefs`/`static disasm`",
                ));
            }
            Err(e) => {
                return Err(TypedFailure::new(
                    "GhidraFailed",
                    format!("waiting for Ghidra failed: {e}"),
                    "check the Ghidra log",
                ));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| TypedFailure::new("GhidraFailed", e.to_string(), "check the Ghidra log"))?;
    let log = format!(
        "exit: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::write(&log_path, &log);
    if !output.status.success() {
        return Err(TypedFailure::new(
            "GhidraFailed",
            format!(
                "Ghidra headless exited with {:?}; log: {}",
                output.status.code(),
                log_path.display()
            ),
            "inspect the log; the binary may be packed or Ghidra's JDK missing",
        ));
    }
    let text = std::fs::read_to_string(&export).map_err(|e| {
        TypedFailure::new(
            "GhidraFailed",
            format!("Ghidra did not write {}: {e}", export.display()),
            "check payload/ghidra_scripts/makingrest/ExportFunction.java and the log",
        )
    })?;
    parse_export(&text, rva)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_finds_the_function_and_xrefs() {
        let text = r#"{"functions":[
            {"name":"take_damage","entry_rva":4096,"body":"void take_damage(int n) { health -= n; }","callees":[8192],"xrefs":[4352]},
            {"name":"other","entry_rva":4352,"body":"void other() { take_damage(1); }","xrefs":[]}
        ],"xrefs":[{"from_rva":4352,"to_rva":4096,"kind":"call"}]}"#;
        let func = parse_export(text, 4096).unwrap();
        assert_eq!(func.name, "take_damage");
        assert!(func.pseudo_c.unwrap().contains("health -= n"));
        assert_eq!(func.callees, vec![8192]);
        let err = parse_export(text, 9999).unwrap_err();
        assert_eq!(err.code, "NoFunctionAtRva");
        let refs = parse_xrefs(text, 4096).unwrap();
        assert!(refs.contains(&4352));
    }
}
