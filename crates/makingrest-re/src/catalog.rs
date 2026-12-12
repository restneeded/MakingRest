//! REA's tool list, kept out of the model's context.
//!
//! The full list is several megabytes of JSON, so the model never sees it. It is fetched
//! once per REA version, cached on disk, and each tool is put in a family (native, .NET,
//! JavaScript, web, Android, evidence, core). The router picks tools from it by name, and
//! `re_discover_tools` shows the model one short line per tool, only for the families
//! the probed target needs.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

/// Where REA puts a tool's family in its `_meta`.
pub const REA_META_KEY: &str = "io.github.morluto/rea";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Core,
    Evidence,
    Native,
    Dotnet,
    Javascript,
    Web,
    Android,
}

impl Family {
    pub const ALL: [Family; 7] = [
        Family::Core,
        Family::Evidence,
        Family::Native,
        Family::Dotnet,
        Family::Javascript,
        Family::Web,
        Family::Android,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Family::Core => "core",
            Family::Evidence => "evidence",
            Family::Native => "native",
            Family::Dotnet => "dotnet",
            Family::Javascript => "javascript",
            Family::Web => "web",
            Family::Android => "android",
        }
    }

    pub fn parse(text: &str) -> Option<Family> {
        let t = text.trim().to_ascii_lowercase();
        Some(match t.as_str() {
            "core" | "general" | "session" => Family::Core,
            "evidence" | "analysis" => Family::Evidence,
            "native" | "binary" | "pe" | "elf" | "macho" | "mach-o" | "firmware" => Family::Native,
            "dotnet" | ".net" | "managed" | "unity" | "il" => Family::Dotnet,
            "javascript" | "js" | "electron" | "node" => Family::Javascript,
            "web" | "browser" | "website" => Family::Web,
            "android" | "apk" | "dex" => Family::Android,
            _ => return None,
        })
    }

    /// The family a tool belongs to: REA's own metadata when it gives one, otherwise a
    /// guess from the name.
    pub fn of_tool(tool: &Value) -> Family {
        if let Some(f) = tool
            .get("_meta")
            .and_then(|m| m.get(REA_META_KEY))
            .and_then(|m| m.get("family"))
            .and_then(Value::as_str)
            .and_then(Family::parse)
        {
            return f;
        }
        Self::from_name(tool.get("name").and_then(Value::as_str).unwrap_or(""))
    }

    pub fn from_name(name: &str) -> Family {
        let n = name.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
        if has(&["javascript", "electron", "asar", "source_to_bundle", "_js_"]) {
            Family::Javascript
        } else if has(&["managed", "dotnet", "assembly", "il2cpp", "unity", "cil"]) {
            Family::Dotnet
        } else if has(&["android", "apk", "adb", "jadx", "dex", "smali"]) {
            Family::Android
        } else if has(&["web", "browser", "capture", "har_", "api_contract"]) {
            Family::Web
        } else if has(&["evidence", "analysis_view", "unknowns"]) {
            Family::Evidence
        } else if has(&[
            "binary",
            "procedure",
            "function",
            "segment",
            "bytes",
            "instruction",
            "rizin",
            "xref",
            "call_graph",
            "call_path",
            "disassem",
            "decompil",
            "symbol",
            "native",
        ]) {
            Family::Native
        } else {
            Family::Core
        }
    }
}

/// One tool, as much as the router needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub family: Family,
}

impl ToolInfo {
    pub fn from_value(tool: &Value) -> Option<Self> {
        let name = tool.get("name")?.as_str()?.to_string();
        Some(Self {
            description: tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            input_schema: tool.get("inputSchema").cloned().unwrap_or(json!({})),
            family: Family::of_tool(tool),
            name,
        })
    }

    /// The names of the tool's arguments.
    pub fn properties(&self) -> Vec<&str> {
        self.input_schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    pub fn required(&self) -> Vec<&str> {
        self.input_schema
            .get("required")
            .and_then(Value::as_array)
            .map(|r| r.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    /// One line for the model: the name, the first sentence of the description, and the
    /// argument names, required ones marked.
    pub fn line(&self, max_desc: usize) -> String {
        let first = self
            .description
            .split_terminator(['.', '\n'])
            .next()
            .unwrap_or("")
            .trim();
        let required = self.required();
        let args: Vec<String> = self
            .properties()
            .into_iter()
            .take(8)
            .map(|p| {
                if required.contains(&p) {
                    format!("{p}*")
                } else {
                    p.to_string()
                }
            })
            .collect();
        format!(
            "{} [{}] {} ({})",
            self.name,
            self.family.as_str(),
            crate::clip(first, max_desc),
            args.join(", ")
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    /// The REA version the list came from, used as the cache key.
    pub version: String,
    pub tools: Vec<ToolInfo>,
    /// Size of the raw list as the server sent it, in bytes.
    pub raw_bytes: usize,
}

impl Catalog {
    pub fn from_tools(version: &str, raw: &[Value]) -> Self {
        Self {
            version: version.to_string(),
            tools: raw.iter().filter_map(ToolInfo::from_value).collect(),
            raw_bytes: raw.iter().map(|t| t.to_string().len()).sum(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&ToolInfo> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// The first of `names` that the server offers.
    pub fn first_of(&self, names: &[&str]) -> Option<&ToolInfo> {
        names.iter().find_map(|n| self.get(n))
    }

    /// The tools in `families`. Core and evidence tools are always in scope.
    pub fn in_scope<'a>(&'a self, families: &BTreeSet<Family>) -> Vec<&'a ToolInfo> {
        self.tools
            .iter()
            .filter(|t| {
                matches!(t.family, Family::Core | Family::Evidence) || families.contains(&t.family)
            })
            .collect()
    }

    /// The tools matching a search: names or descriptions containing every word.
    pub fn search<'a>(&'a self, tools: Vec<&'a ToolInfo>, query: &str) -> Vec<&'a ToolInfo> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(|w| w.to_ascii_lowercase())
            .collect();
        if words.is_empty() {
            return tools;
        }
        tools
            .into_iter()
            .filter(|t| {
                let hay = format!("{} {}", t.name, t.description).to_ascii_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect()
    }

    /// Bytes the model would read for these tools as one line each.
    pub fn compact_bytes(tools: &[&ToolInfo]) -> usize {
        tools.iter().map(|t| t.line(100).len() + 1).sum()
    }

    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string(self).map_err(std::io::Error::other)?;
        // Written whole and renamed, so a parallel executor never reads half a file.
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    /// The cache file for a REA version.
    pub fn cache_file(dir: &Path, version: &str) -> std::path::PathBuf {
        let safe: String = version
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        dir.join(format!("rea-tools-{safe}.json"))
    }
}

/// Argument names REA tools use for the same idea. The router fills whichever name the
/// tool's schema has.
pub const ALIASES: &[(&str, &[&str])] = &[
    (
        "path",
        &[
            "path",
            "executable",
            "artifact_path",
            "binary_path",
            "file",
            "target",
            "input",
        ],
    ),
    (
        "address",
        &[
            "address",
            "procedure_address",
            "function_address",
            "addr",
            "start_address",
            // REA's procedure tools take an address or a name as `procedure`.
            "procedure",
        ],
    ),
    (
        "function",
        &["name", "function", "procedure", "procedure_name", "symbol"],
    ),
    ("query", &["query", "pattern", "text", "needle", "search"]),
    ("limit", &["limit", "max_results", "count"]),
    ("offset", &["offset"]),
    ("evidence_id", &["evidence_id", "id", "evidence"]),
    ("detail", &["detail", "mode"]),
    ("provider", &["provider_id", "provider"]),
];

/// Builds a tool's arguments from canonical ones, using the names in its schema. A tool
/// with no listed properties gets the canonical names. Canonical values with no place in
/// the schema are left out and named in the second value.
pub fn map_args(tool: &ToolInfo, canonical: &[(&str, Value)]) -> (Value, Vec<String>) {
    let props = tool.properties();
    let mut out = serde_json::Map::new();
    let mut dropped = Vec::new();
    for (key, value) in canonical {
        if value.is_null() {
            continue;
        }
        if props.is_empty() {
            out.insert((*key).to_string(), value.clone());
            continue;
        }
        let names: &[&str] = ALIASES
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, names)| *names)
            .unwrap_or(&[]);
        let target = std::iter::once(*key)
            .chain(names.iter().copied())
            .find(|n| props.contains(n) && !out.contains_key(*n));
        match target {
            Some(name) => {
                out.insert(name.to_string(), value.clone());
            }
            None => dropped.push((*key).to_string()),
        }
    }
    (Value::Object(out), dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockServer;

    #[test]
    fn tools_get_families_from_metadata_or_names() {
        let catalog = Catalog::from_tools("7", &MockServer::sample_tools());
        let fam = |n: &str| catalog.get(n).unwrap().family;
        assert_eq!(fam("open_binary"), Family::Native);
        assert_eq!(
            fam("procedure_pseudo_code"),
            Family::Native,
            "from the name"
        );
        assert_eq!(fam("compare_managed_members"), Family::Dotnet);
        assert_eq!(fam("analyze_javascript_application"), Family::Javascript);
        assert_eq!(fam("project_android_application_graph"), Family::Android);
        assert_eq!(fam("analyze_web_bundle"), Family::Web);
        assert_eq!(fam("get_evidence_bundle"), Family::Evidence);
        assert_eq!(fam("echo"), Family::Core);
    }

    #[test]
    fn scope_keeps_core_evidence_and_the_asked_families() {
        let catalog = Catalog::from_tools("7", &MockServer::sample_tools());
        let native: BTreeSet<_> = [Family::Native].into();
        let names: Vec<&str> = catalog
            .in_scope(&native)
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert!(names.contains(&"procedure_pseudo_code"));
        assert!(names.contains(&"get_evidence_bundle"));
        assert!(!names.contains(&"analyze_javascript_application"));
        assert!(!names.contains(&"compare_managed_members"));
        let found = catalog.search(catalog.in_scope(&native), "pseudo");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn arguments_follow_the_tools_own_names() {
        let catalog = Catalog::from_tools("7", &MockServer::sample_tools());
        let tool = catalog.get("procedure_pseudo_code").unwrap();
        let (args, dropped) = map_args(
            tool,
            &[
                ("address", json!("0x1400")),
                ("path", json!("a.exe")),
                ("limit", Value::Null),
            ],
        );
        assert_eq!(args, json!({"procedure": "0x1400"}));
        assert_eq!(dropped, vec!["path"]);
        // Other spellings of the same argument, as older or other servers name them.
        let other = Catalog::from_tools(
            "6",
            &[
                json!({"name": "inspect", "inputSchema": {"type": "object", "properties": {
                "artifact_path": {"type": "string"}, "procedure_address": {"type": "string"}}}}),
            ],
        );
        let (args, _) = map_args(
            other.get("inspect").unwrap(),
            &[("path", json!("a.exe")), ("address", json!("0x1400"))],
        );
        assert_eq!(
            args,
            json!({"artifact_path": "a.exe", "procedure_address": "0x1400"})
        );
    }

    #[test]
    fn the_cache_round_trips_and_one_line_per_tool_is_small() {
        let dir = tempfile::tempdir().unwrap();
        let raw = MockServer::large_catalog(220);
        let catalog = Catalog::from_tools("7.1.0", &raw);
        assert!(catalog.raw_bytes > 3_000_000, "{}", catalog.raw_bytes);
        let file = Catalog::cache_file(dir.path(), "7.1.0");
        catalog.save(&file).unwrap();
        assert_eq!(Catalog::load(&file).unwrap(), catalog);
        let native: BTreeSet<_> = [Family::Native].into();
        let scoped = catalog.in_scope(&native);
        let bytes = Catalog::compact_bytes(&scoped);
        assert!(bytes < 16_000, "{bytes}");
    }
}
