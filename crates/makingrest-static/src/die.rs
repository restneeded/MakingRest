//! Detect It Easy console wrapper (`diec.exe <file> -j`) and a tolerant JSON parser.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DieReport {
    pub file: String,
    pub format: Option<String>,
    pub packer: Option<String>,
    pub compiler: Option<String>,
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

/// Parses `diec -j` output. The command prints a JSON array of per-file objects with a
/// `detects` array; a plain object with `format`/`packer`/`compiler` is also accepted.
pub fn parse_die_json(text: &str) -> WbResult<DieReport> {
    let value: Value = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "DieFailed",
            format!("Detect It Easy output is not valid JSON: {e}"),
            "run `diec.exe <file> -j` and pass its output to `static inspect`",
        )
    })?;
    let root = match &value {
        Value::Array(items) => items.first().cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    let mut report = DieReport {
        file: root
            .get("file")
            .or_else(|| root.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        format: root
            .get("format")
            .or_else(|| root.get("filetype"))
            .and_then(Value::as_str)
            .map(str::to_string),
        packer: root
            .get("packer")
            .and_then(Value::as_str)
            .map(str::to_string),
        compiler: root
            .get("compiler")
            .and_then(Value::as_str)
            .map(str::to_string),
        labels: Vec::new(),
        raw: Some(root.clone()),
    };
    let detects = root
        .get("detects")
        .or_else(|| root.get("Detects"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for detect in detects {
        let kind = detect
            .get("type")
            .or_else(|| detect.get("Type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let name = detect
            .get("name")
            .or_else(|| detect.get("Name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        report.labels.push(name.clone());
        match kind.as_str() {
            "format" | "filetype" if report.format.is_none() => report.format = Some(name),
            "packer" | "protector" if report.packer.is_none() => report.packer = Some(name),
            "compiler" | "linker" | "language" if report.compiler.is_none() => {
                report.compiler = Some(name)
            }
            _ => {}
        }
    }
    Ok(report)
}

/// Runs `diec.exe <file> -j` using an absolute path.
pub fn run_die(diec: &Path, file: &Path) -> WbResult<DieReport> {
    if !diec.is_file() {
        return Err(TypedFailure::new(
            "StaticUnavailable",
            format!("Detect It Easy console was not found at {}", diec.display()),
            "run `makingrest-wb payload verify detect-it-easy`, or reinstall MakingRest",
        ));
    }
    let output = Command::new(diec)
        .arg(file)
        .arg("-j")
        .output()
        .map_err(|e| {
            TypedFailure::new(
                "DieFailed",
                format!("could not run {}: {e}", diec.display()),
                "check the bundled Detect It Easy build",
            )
        })?;
    if !output.status.success() {
        return Err(TypedFailure::new(
            "DieFailed",
            format!(
                "diec exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            "check the binary is a readable PE",
        ));
    }
    parse_die_json(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_detect_shapes_are_parsed() {
        let plain =
            parse_die_json(r#"{"file":"a.exe","format":"PE32+","compiler":"MSVC","packer":"UPX"}"#)
                .unwrap();
        assert_eq!(plain.format.as_deref(), Some("PE32+"));
        assert_eq!(plain.compiler.as_deref(), Some("MSVC"));
        assert_eq!(plain.packer.as_deref(), Some("UPX"));

        let nested = parse_die_json(
            r#"[{"file":"a.exe","detects":[{"type":"format","name":"PE32+"},{"type":"compiler","name":"Microsoft Visual C++"}]}]"#,
        )
        .unwrap();
        assert_eq!(nested.format.as_deref(), Some("PE32+"));
        assert_eq!(nested.compiler.as_deref(), Some("Microsoft Visual C++"));
        assert_eq!(nested.labels.len(), 2);
        assert!(parse_die_json("not json").is_err());
    }
}
