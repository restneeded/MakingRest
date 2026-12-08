//! The project scan, from docs/memory-v2.md (capture, project knowledge).
//!
//! Deterministic and without a model. It reads manifests, lockfiles, toolchain files,
//! test folders, and the headings of README, AGENTS.md, and CLAUDE.md, and turns them
//! into facts: commands by slot, one layout line per workspace member or top level
//! folder, conventions, and pointers to instruction files. It visits at most
//! `SCAN_MAX_FILES` files and stops at `SCAN_MAX_MILLIS`.
//!
//! Instruction files are read only. Their text never becomes a record; the scan writes
//! a pointer with the file's headings and a hash, so a change can be noticed.

use crate::sqlite::backend;
use crate::{CheckKind, MemoryError, Topic};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Most files the scan visits. From docs/memory-v2.md.
pub const SCAN_MAX_FILES: usize = 2_000;
/// Time budget for one scan. From docs/memory-v2.md.
pub const SCAN_MAX_MILLIS: u128 = 300;
/// Deepest folder level the walk goes to.
const SCAN_MAX_DEPTH: usize = 4;
/// Most layout lines one scan writes.
const MAX_LAYOUT_LINES: usize = 20;
/// Longest purpose kept for a layout line.
const PURPOSE_CHARS: usize = 100;

/// Folders the walk never enters.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    ".venv",
    "venv",
    "__pycache__",
    "vendor",
    ".next",
    ".cache",
    ".idea",
    ".vscode",
    "coverage",
    ".tox",
    ".mypy_cache",
];

/// One fact the scan found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFact {
    pub topic: Topic,
    pub slot: Option<String>,
    pub trigger: String,
    pub action: String,
    pub check: Option<(CheckKind, String)>,
}

/// What a scan found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub facts: Vec<ScanFact>,
    /// Hash of every manifest and instruction file read. A change means rescan.
    pub manifest_hash: String,
    pub files_visited: usize,
    /// True when the file or time budget ran out before the walk finished.
    pub truncated: bool,
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn short(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= PURPOSE_CHARS {
        flat
    } else {
        let cut: String = flat.chars().take(PURPOSE_CHARS).collect();
        format!("{}...", cut.trim_end())
    }
}

/// The value of `key = "value"` in a TOML table, without a TOML parser. Good enough
/// for names, descriptions, and editions, which are always simple strings.
fn toml_string(text: &str, table: &str, key: &str) -> Option<String> {
    let mut in_table = table.is_empty();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_table = line == format!("[{table}]");
            continue;
        }
        if !in_table {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() == key {
            let v = v.trim();
            if let Some(inner) = v.strip_prefix('"').and_then(|v| v.split('"').next()) {
                return Some(inner.to_string());
            }
            if v.contains(".workspace") || v.starts_with('{') {
                return None;
            }
        }
    }
    None
}

/// The strings in a TOML array such as `members = ["crates/a", "crates/b"]`, which may
/// run over several lines.
fn toml_array(text: &str, table: &str, key: &str) -> Vec<String> {
    let mut in_table = table.is_empty();
    let mut collecting = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !collecting && trimmed.starts_with('[') && !trimmed.starts_with("[[") {
            in_table = trimmed == format!("[{table}]");
            continue;
        }
        if !in_table {
            continue;
        }
        let rest = if collecting {
            trimmed
        } else if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() != key {
                continue;
            }
            collecting = true;
            v
        } else {
            continue;
        };
        for part in rest.split('"').skip(1).step_by(2) {
            out.push(part.to_string());
        }
        if rest.contains(']') {
            break;
        }
    }
    out
}

fn first_paragraph(readme: &str) -> Option<String> {
    readme
        .lines()
        .map(str::trim)
        .skip_while(|l| {
            l.is_empty()
                || l.starts_with('#')
                || l.starts_with('[')
                || l.starts_with('<')
                || l.starts_with('!')
        })
        .take_while(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .split(". ")
        .next()
        .map(short)
        .filter(|s| !s.is_empty())
}

fn headings(text: &str, max: usize) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("## ").or_else(|| l.strip_prefix("# ")))
        .map(|h| short(h.trim()))
        .filter(|h| !h.is_empty())
        .take(max)
        .collect()
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Walk {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    visited: usize,
    truncated: bool,
}

/// Lists files and folders breadth first, skipping build and dependency folders, within
/// the file and time budgets.
fn walk(root: &Path, start: Instant) -> Walk {
    let mut out = Walk {
        files: Vec::new(),
        dirs: Vec::new(),
        visited: 0,
        truncated: false,
    };
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if out.visited >= SCAN_MAX_FILES || start.elapsed().as_millis() >= SCAN_MAX_MILLIS {
                out.truncated = true;
                return out;
            }
            out.visited += 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let hidden = name.starts_with('.') && name != ".github";
                if hidden || SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                out.dirs.push(path.clone());
                if depth + 1 < SCAN_MAX_DEPTH {
                    queue.push_back((path, depth + 1));
                }
            } else if kind.is_file() {
                out.files.push(path);
            }
        }
    }
    out
}

/// Scans a project folder. Never fails: a file it cannot read is skipped.
pub fn scan(root: &Path) -> ScanReport {
    let start = Instant::now();
    let walked = walk(root, start);
    let mut facts: Vec<ScanFact> = Vec::new();
    let mut hashed: Vec<(String, String)> = Vec::new();
    let read = |path: &Path| fs::read_to_string(path).ok();
    let exists = |name: &str| root.join(name).is_file();
    let mut command = |slot: &str, cmd: String, from: &str, check: (CheckKind, String)| {
        if facts.iter().any(|f| f.slot.as_deref() == Some(slot)) {
            return;
        }
        facts.push(ScanFact {
            topic: Topic::Command,
            slot: Some(slot.to_string()),
            trigger: slot.to_string(),
            action: format!("{cmd} (from {from})"),
            check: Some(check),
        });
    };
    let mut layout: Vec<ScanFact> = Vec::new();
    let mut conventions: Vec<ScanFact> = Vec::new();

    // Rust.
    if let Some(cargo) = read(&root.join("Cargo.toml")) {
        hashed.push(("Cargo.toml".into(), sha(cargo.as_bytes())));
        let members = toml_array(&cargo, "workspace", "members");
        let workspace = cargo.contains("[workspace]");
        let check = (CheckKind::PathExists, "Cargo.toml".to_string());
        command(
            "cmd.build",
            "cargo build".into(),
            "Cargo.toml",
            check.clone(),
        );
        let test = if workspace {
            "cargo test --workspace"
        } else {
            "cargo test"
        };
        command("cmd.test", test.into(), "Cargo.toml", check.clone());
        command(
            "cmd.lint",
            "cargo clippy".into(),
            "Cargo.toml",
            check.clone(),
        );
        command("cmd.fmt", "cargo fmt".into(), "Cargo.toml", check.clone());
        let edition = toml_string(&cargo, "workspace.package", "edition")
            .or_else(|| toml_string(&cargo, "package", "edition"));
        if let Some(edition) = edition {
            conventions.push(ScanFact {
                topic: Topic::Convention,
                slot: Some("rust.edition".into()),
                trigger: "writing Rust".into(),
                action: format!("Rust edition {edition} (from Cargo.toml)"),
                check: Some((
                    CheckKind::FileHash,
                    format!("Cargo.toml:{}", sha(cargo.as_bytes())),
                )),
            });
        }
        for member in members.iter().filter(|m| !m.contains('*')) {
            let manifest = root.join(member).join("Cargo.toml");
            let purpose = read(&manifest).and_then(|m| toml_string(&m, "package", "description"));
            layout.push(ScanFact {
                topic: Topic::Layout,
                slot: Some(format!("layout.{member}")),
                trigger: format!("working in {member}"),
                action: match purpose {
                    Some(p) => format!("{member}: {}", short(&p)),
                    None => format!("{member}: a workspace member"),
                },
                check: Some((CheckKind::PathExists, format!("{member}/Cargo.toml"))),
            });
        }
    }
    for name in [
        "rustfmt.toml",
        ".rustfmt.toml",
        "clippy.toml",
        "rust-toolchain.toml",
        "rust-toolchain",
    ] {
        if exists(name) {
            conventions.push(ScanFact {
                topic: Topic::Convention,
                slot: Some(format!("config.{name}")),
                trigger: "formatting, linting, or building Rust".into(),
                action: format!("the project configures this in {name}"),
                check: Some((CheckKind::PathExists, name.into())),
            });
        }
    }

    // JavaScript and TypeScript, at the root and in any package.json the walk found.
    let mut packages: Vec<&PathBuf> = walked
        .files
        .iter()
        .filter(|p| p.file_name().is_some_and(|n| n == "package.json"))
        .collect();
    packages.sort_by_key(|p| p.components().count());
    for package in packages {
        let Some(text) = read(package) else {
            continue;
        };
        let folder = package.parent().unwrap_or(root);
        let at = rel(root, folder);
        let manifest = rel(root, package);
        hashed.push((manifest.clone(), sha(text.as_bytes())));
        let manager =
            if folder.join("pnpm-lock.yaml").is_file() || root.join("pnpm-lock.yaml").is_file() {
                "pnpm"
            } else if folder.join("yarn.lock").is_file() || root.join("yarn.lock").is_file() {
                "yarn"
            } else if folder.join("bun.lockb").is_file() {
                "bun"
            } else {
                "npm"
            };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let place = if at.is_empty() {
            String::new()
        } else {
            format!(" in {at}")
        };
        if let Some(scripts) = json["scripts"].as_object() {
            for (script, slot) in [
                ("build", "cmd.build"),
                ("test", "cmd.test"),
                ("lint", "cmd.lint"),
                ("format", "cmd.fmt"),
                ("fmt", "cmd.fmt"),
                ("dev", "cmd.run"),
                ("start", "cmd.run"),
            ] {
                if scripts.contains_key(script) {
                    let slot = if at.is_empty() {
                        slot.to_string()
                    } else {
                        format!("{slot}.{at}")
                    };
                    command(
                        &slot,
                        format!("{manager} run {script}{place}"),
                        &manifest,
                        (CheckKind::CmdInManifest, format!("{manifest}:{script}")),
                    );
                }
            }
        }
        if !at.is_empty()
            && let Some(desc) = json["description"].as_str()
        {
            layout.push(ScanFact {
                topic: Topic::Layout,
                slot: Some(format!("layout.{at}")),
                trigger: format!("working in {at}"),
                action: format!("{at}: {}", short(desc)),
                check: Some((CheckKind::PathExists, manifest.clone())),
            });
        }
    }

    // Python.
    if let Some(py) = read(&root.join("pyproject.toml")) {
        hashed.push(("pyproject.toml".into(), sha(py.as_bytes())));
        let check = (CheckKind::PathExists, "pyproject.toml".to_string());
        if py.contains("[tool.pytest") || root.join("tests").is_dir() {
            command("cmd.test", "pytest".into(), "pyproject.toml", check.clone());
        }
        if py.contains("[tool.ruff") {
            command(
                "cmd.lint",
                "ruff check .".into(),
                "pyproject.toml",
                check.clone(),
            );
        }
        if py.contains("[tool.black") {
            command("cmd.fmt", "black .".into(), "pyproject.toml", check);
        } else if py.contains("[tool.ruff") {
            command(
                "cmd.fmt",
                "ruff format .".into(),
                "pyproject.toml",
                (CheckKind::PathExists, "pyproject.toml".into()),
            );
        }
    }

    // Go.
    if let Some(gomod) = read(&root.join("go.mod")) {
        hashed.push(("go.mod".into(), sha(gomod.as_bytes())));
        let check = (CheckKind::PathExists, "go.mod".to_string());
        command(
            "cmd.build",
            "go build ./...".into(),
            "go.mod",
            check.clone(),
        );
        command("cmd.test", "go test ./...".into(), "go.mod", check.clone());
        command("cmd.lint", "go vet ./...".into(), "go.mod", check.clone());
        command("cmd.fmt", "gofmt -l .".into(), "go.mod", check);
    }

    // Make, only for slots nothing else filled.
    if let Some(make) = read(&root.join("Makefile")) {
        hashed.push(("Makefile".into(), sha(make.as_bytes())));
        for (target, slot) in [
            ("build", "cmd.build"),
            ("test", "cmd.test"),
            ("lint", "cmd.lint"),
            ("fmt", "cmd.fmt"),
            ("format", "cmd.fmt"),
            ("run", "cmd.run"),
        ] {
            if make.lines().any(|l| l.starts_with(&format!("{target}:"))) {
                command(
                    slot,
                    format!("make {target}"),
                    "Makefile",
                    (CheckKind::CmdInManifest, format!("Makefile:{target}")),
                );
            }
        }
    }

    // CI files and test folders.
    let workflows = root.join(".github").join("workflows");
    if let Ok(entries) = fs::read_dir(&workflows) {
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".yml") || n.ends_with(".yaml"))
            .collect();
        names.sort();
        if !names.is_empty() {
            conventions.push(ScanFact {
                topic: Topic::Process,
                slot: Some("ci.workflows".into()),
                trigger: "changing what CI checks".into(),
                action: format!("CI runs .github/workflows: {}", names.join(", ")),
                check: Some((CheckKind::PathExists, ".github/workflows".into())),
            });
        }
    }
    for name in ["tests", "test", "__tests__", "spec"] {
        if root.join(name).is_dir() {
            layout.push(ScanFact {
                topic: Topic::Layout,
                slot: Some(format!("layout.{name}")),
                trigger: "adding or finding tests".into(),
                action: format!("{name}/: tests at the project root"),
                check: Some((CheckKind::PathExists, name.into())),
            });
        }
    }

    // Top level folders not already described.
    for dir in walked.dirs.iter().filter(|d| d.parent() == Some(root)) {
        let at = rel(root, dir);
        if layout
            .iter()
            .any(|l| l.slot.as_deref() == Some(&format!("layout.{at}")))
            || at == ".github"
        {
            continue;
        }
        let purpose = ["README.md", "readme.md", "README"]
            .iter()
            .find_map(|n| read(&dir.join(n)))
            .and_then(|r| first_paragraph(&r));
        layout.push(ScanFact {
            topic: Topic::Layout,
            slot: Some(format!("layout.{at}")),
            trigger: format!("working in {at}"),
            action: match purpose {
                Some(p) => format!("{at}/: {p}"),
                None => format!("{at}/: a top level folder"),
            },
            check: Some((CheckKind::PathExists, at.clone())),
        });
    }

    // Instruction files: pointers, never their text.
    for name in ["AGENTS.md", "CLAUDE.md", "README.md"] {
        if let Some(text) = read(&root.join(name)) {
            let hash = sha(text.as_bytes());
            hashed.push((name.into(), hash.clone()));
            let heads = headings(&text, 6);
            let what = if heads.is_empty() {
                String::new()
            } else {
                format!(", sections: {}", heads.join("; "))
            };
            conventions.push(ScanFact {
                topic: Topic::Convention,
                slot: Some(format!("import.{name}")),
                trigger: "project conventions and instructions".into(),
                action: format!("see {name}{what}"),
                check: Some((CheckKind::FileHash, format!("{name}:{hash}"))),
            });
        }
    }

    layout.truncate(MAX_LAYOUT_LINES);
    facts.extend(layout);
    facts.extend(conventions);
    hashed.sort();
    let joined = hashed
        .iter()
        .map(|(n, h)| format!("{n}={h}"))
        .collect::<Vec<_>>()
        .join("\n");
    ScanReport {
        facts,
        manifest_hash: sha(joined.as_bytes()),
        files_visited: walked.visited,
        truncated: walked.truncated,
    }
}

impl crate::SqliteStore {
    /// Notes that a project was scanned and the manifests' hash at the time.
    pub fn mark_scanned(
        &mut self,
        project_id: &str,
        manifest_hash: &str,
    ) -> Result<(), MemoryError> {
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "UPDATE projects SET scanned_at = ?1, manifest_hash = ?2 WHERE id = ?3",
                params![now, manifest_hash, project_id],
            )
            .map_err(backend)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn a_small_workspace_gives_commands_layout_and_pointers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\n  \"crates/core\",\n  \"crates/cli\",\n]\n\n[workspace.package]\nedition = \"2024\"\n",
        );
        write(
            root,
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\ndescription = \"The engine\"\n",
        );
        write(root, "crates/cli/Cargo.toml", "[package]\nname = \"cli\"\n");
        write(
            root,
            "ui/package.json",
            r#"{"description": "The web UI", "scripts": {"build": "vite build", "test": "vitest"}}"#,
        );
        write(root, "ui/pnpm-lock.yaml", "");
        write(root, "AGENTS.md", "# Agents\n\n## Style\n\nNo dashes.\n");
        write(
            root,
            "docs/README.md",
            "# Docs\n\nDesign notes and plans. More here.\n",
        );
        write(root, "target/debug/junk.rs", "");
        let report = scan(root);
        let find = |slot: &str| {
            report
                .facts
                .iter()
                .find(|f| f.slot.as_deref() == Some(slot))
                .map(|f| f.action.clone())
                .unwrap_or_else(|| panic!("no {slot} in {:#?}", report.facts))
        };
        assert_eq!(find("cmd.test"), "cargo test --workspace (from Cargo.toml)");
        assert_eq!(
            find("cmd.build.ui"),
            "pnpm run build in ui (from ui/package.json)"
        );
        assert_eq!(find("layout.crates/core"), "crates/core: The engine");
        assert_eq!(find("layout.ui"), "ui: The web UI");
        assert_eq!(find("layout.docs"), "docs/: Design notes and plans");
        assert_eq!(find("rust.edition"), "Rust edition 2024 (from Cargo.toml)");
        assert_eq!(
            find("import.AGENTS.md"),
            "see AGENTS.md, sections: Agents; Style"
        );
        assert!(!report.facts.iter().any(|f| f.action.contains("No dashes")));
        assert!(!report.facts.iter().any(|f| f.action.contains("target")));
        assert!(!report.truncated);

        // Same files, same hash. A changed manifest changes it.
        assert_eq!(scan(root).manifest_hash, report.manifest_hash);
        write(
            root,
            "ui/package.json",
            r#"{"scripts": {"build": "vite build"}}"#,
        );
        assert_ne!(scan(root).manifest_hash, report.manifest_hash);
    }
}
