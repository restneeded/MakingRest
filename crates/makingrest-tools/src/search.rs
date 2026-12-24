//! `grep` and `list_dir`: finding the lines and files worth reading, so a whole file is
//! not read to find one of its lines. Both run in process and need no `rg`. They reach
//! what `read_file` reaches, and do not follow symbolic links they come across.

use crate::failure::ToolFailure;
use crate::files::{Loaded, list_failure, load_text};
use crate::guard::{io_failure, needed_text, readable};
use crate::paths::{rewrite_note, shown};
use crate::{Tool, ToolContext, ToolResult, object_schema};
use makingrest_models::ToolSpec;
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::Instant;

const GREP_DEFAULT: usize = 100;
const GREP_MAX: usize = 500;
/// The most characters of one matching line shown.
const GREP_LINE_CHARS: usize = 300;
/// Files over this size are not searched.
const GREP_FILE_MAX: u64 = 32 * 1024 * 1024;
const DEPTH_DEFAULT: usize = 1;
const DEPTH_MAX: usize = 8;
/// The most names one `list_dir` call returns.
const DIR_ENTRIES: usize = 400;

/// Folders of build output, packages, and tool state, which are not walked into. The
/// supervisor's working folder fingerprint leaves out the same ones.
const SKIP_DIRS: [&str; 8] = [
    ".git",
    ".makingrest",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    "dist",
    "build",
];

pub(crate) fn skipped_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

/// Calls `each` with every file under `dir`, in name order, until it answers false.
/// Skipped folders and symbolic links are passed over. False when it was stopped.
pub(crate) fn walk_files(
    dir: &Path,
    each: &mut dyn FnMut(&Path, &fs::DirEntry) -> bool,
) -> std::io::Result<bool> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)?.filter_map(Result::ok).collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            // A folder inside that cannot be opened is passed over.
            if !skipped_dir(&entry.file_name().to_string_lossy())
                && matches!(walk_files(&path, each), Ok(false))
            {
                return Ok(false);
            }
        } else if kind.is_file() && !each(&path, &entry) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `path` as the model would give it: relative to the working directory when inside it.
pub(crate) fn shown_path(workdir: &Path, path: &Path) -> String {
    path.strip_prefix(crate::normalize_path(workdir))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// A whole number of 1 or more, or None when the argument is absent.
pub(crate) fn count_arg(args: &Value, key: &str) -> Result<Option<usize>, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|n| *n >= 1)
            .map(|n| Some(usize::try_from(n).unwrap_or(usize::MAX)))
            .ok_or_else(|| {
                ToolFailure::invalid_argument(
                    format!("`{key}` must be a whole number of 1 or more, not {value}"),
                    format!("set `{key}` to a number such as 1"),
                )
            }),
    }
}

fn optional_text<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.trim()).filter(|t| !t.is_empty())),
        Some(other) => Err(ToolFailure::invalid_argument(
            format!("`{key}` must be a string, not {other}"),
            format!("set `{key}` to text, or leave it out"),
        )),
    }
}

/// A file name pattern: `*`, `?`, `[ab]`, `{a,b}`, and `**` across folders. Without a `/`
/// it is matched with the file's name, and a leading `!` turns it around.
struct Glob {
    pattern: Regex,
    whole_path: bool,
    inverted: bool,
}

impl Glob {
    fn new(text: &str) -> Result<Self, ToolFailure> {
        let bad = |why: &str| {
            ToolFailure::invalid_argument(
                format!("`{text}` is not a glob this understands: {why}"),
                "write `glob` like *.{h,cpp} or src/**/*.rs, with every [ and { closed",
            )
        };
        let (inverted, body) = match text.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let body = body.replace('\\', "/");
        let body = body.trim_start_matches("./").trim_start_matches('/');
        if body.is_empty() {
            return Err(bad("it names nothing"));
        }
        let mut out = String::from("^");
        let mut depth = 0;
        let mut chars = body.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' if chars.peek() == Some(&'*') => {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                        out.push_str("(?:.*/)?");
                    } else {
                        out.push_str(".*");
                    }
                }
                '*' => out.push_str("[^/]*"),
                '?' => out.push_str("[^/]"),
                '[' => {
                    let mut class = String::new();
                    loop {
                        match chars.next() {
                            Some(']') if !class.is_empty() => break,
                            Some(c) => class.push(c),
                            None => return Err(bad("a [ is not closed")),
                        }
                    }
                    let (not, set) = match class.strip_prefix(['!', '^']) {
                        Some(rest) => ("^", rest),
                        None => ("", class.as_str()),
                    };
                    out.push_str(&format!("[{not}"));
                    for c in set.chars() {
                        // These mean something of their own inside a regex class.
                        if matches!(c, '[' | ']' | '^' | '&' | '~') {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                    out.push(']');
                }
                '{' => {
                    depth += 1;
                    out.push_str("(?:");
                }
                '}' if depth > 0 => {
                    depth -= 1;
                    out.push(')');
                }
                ',' if depth > 0 => out.push('|'),
                c => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
            }
        }
        if depth > 0 {
            return Err(bad("a { is not closed"));
        }
        out.push('$');
        Ok(Self {
            pattern: RegexBuilder::new(&out)
                .case_insensitive(cfg!(windows))
                .build()
                .map_err(|e| bad(&e.to_string()))?,
            whole_path: body.contains('/'),
            inverted,
        })
    }

    /// Whether a file is wanted, by its path from the searched folder or from the working
    /// directory, whichever the model had in mind.
    fn matches(&self, from_root: &str, from_workdir: &str) -> bool {
        let hit = if self.whole_path {
            self.pattern.is_match(from_root) || self.pattern.is_match(from_workdir)
        } else {
            let name = from_workdir.rsplit('/').next().unwrap_or(from_workdir);
            self.pattern.is_match(name)
        };
        hit != self.inverted
    }
}

pub struct Grep;

impl Grep {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        let pattern = needed_text(args, "pattern")?;
        if pattern.is_empty() {
            return Err(ToolFailure::invalid_argument(
                "`pattern` must not be empty",
                "set `pattern` to the text or regular expression to find; list_dir lists files",
            ));
        }
        let regex = Regex::new(pattern).map_err(|e| {
            ToolFailure::invalid_argument(
                format!("`pattern` is not a valid regular expression: {e}"),
                "put a backslash before characters such as ( [ { . * + ? | to match them as they are",
            )
        })?;
        let requested = optional_text(args, "path")?.unwrap_or(".");
        let glob = optional_text(args, "glob")?.map(Glob::new).transpose()?;
        let max = count_arg(args, "max")?
            .unwrap_or(GREP_DEFAULT)
            .min(GREP_MAX);
        let root = readable(ctx, requested)?;
        let note = rewrite_note(&ctx.workdir, requested, &root).unwrap_or_default();
        let requested = &*shown(requested, &root);
        let failed = |e: std::io::Error| {
            io_failure(
                "ReadFailed",
                format!("could not search `{requested}`: {e}"),
                &e,
                "check that the path names a file or folder that can be opened",
            )
        };
        let meta = fs::metadata(&root).map_err(failed)?;

        let started = Instant::now();
        let mut lines: Vec<String> = Vec::new();
        let mut chars = 0;
        let (mut searched, mut too_big) = (0usize, 0usize);
        // Why the search ended before every file was read.
        let mut ended: Option<String> = None;
        let mut search = |path: &Path, size: u64| -> bool {
            if ctx.cancel.as_ref().is_some_and(|c| c.is_set()) {
                ended = Some("the run is stopping".into());
                return false;
            }
            if started.elapsed() >= ctx.shell_timeout {
                ended = Some(format!(
                    "{} seconds had passed",
                    ctx.shell_timeout.as_secs()
                ));
                return false;
            }
            let name = shown_path(&ctx.workdir, path);
            if let Some(glob) = &glob {
                let from_root = path.strip_prefix(&root).unwrap_or(path);
                let from_root = from_root.to_string_lossy().replace('\\', "/");
                if !glob.matches(&from_root, &name) {
                    return true;
                }
            }
            if size > GREP_FILE_MAX {
                too_big += 1;
                return true;
            }
            let Ok(Loaded::Text(text)) = load_text(path, GREP_FILE_MAX) else {
                return true;
            };
            searched += 1;
            for (index, line) in text.lines().enumerate() {
                let Some(hit) = regex.find(line) else {
                    continue;
                };
                if lines.len() >= max {
                    ended = Some(format!("there are more than {max} matching lines"));
                    return false;
                }
                let found = format!("{name}:{}: {}", index + 1, clip(line, hit.start()));
                if !lines.is_empty() && chars + found.len() > ctx.output_cap {
                    ended = Some("the output is full".into());
                    return false;
                }
                chars += found.len() + 1;
                lines.push(found);
            }
            true
        };
        if meta.is_dir() {
            walk_files(&root, &mut |path, entry| {
                search(path, entry.metadata().map(|m| m.len()).unwrap_or(0))
            })
            .map_err(failed)?;
        } else {
            search(&root, meta.len());
        }

        let mut text = if lines.is_empty() {
            format!("no matches in the {searched} text files searched under `{requested}`")
        } else {
            lines.join("\n")
        };
        if let Some(why) = ended {
            text.push_str(&format!(
                "\n[stopped after {} matching lines: {why}. Narrow `pattern`, `path`, or `glob` to see the rest.]",
                lines.len()
            ));
        }
        if too_big > 0 {
            text.push_str(&format!(
                "\n[{too_big} files over {} MB were not searched]",
                GREP_FILE_MAX / (1024 * 1024)
            ));
        }
        Ok(note + &text)
    }
}

/// `line` cut to `GREP_LINE_CHARS` characters around the match at byte `at`.
fn clip(line: &str, at: usize) -> String {
    let line = line.trim_end();
    if line.chars().count() <= GREP_LINE_CHARS {
        return line.to_string();
    }
    let before = line.get(..at).map_or(0, |s| s.chars().count());
    let skip = before.saturating_sub(GREP_LINE_CHARS / 3);
    let kept: String = line.chars().skip(skip).take(GREP_LINE_CHARS).collect();
    let start = if skip > 0 { "..." } else { "" };
    format!("{start}{kept}...")
}

impl Tool for Grep {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Search text files for a regular expression. Returns path:line: text. Build and package folders are skipped unless `path` names one.".into(),
            parameters: object_schema(
                json!({
                    "pattern": { "type": "string", "description": "Matched line by line; (?i) ignores case." },
                    "path": { "type": "string", "description": "File or folder." },
                    "glob": { "type": "string", "description": "Such as *.{h,cpp} or src/**/*.rs; a leading ! excludes." },
                    "max": { "type": "integer", "description": format!("Most lines returned. Default {GREP_DEFAULT}, at most {GREP_MAX}.") }
                }),
                &["pattern"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(Self::run(ctx, args))
    }
}

pub struct ListDir;

impl ListDir {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        let requested = optional_text(args, "path")?.unwrap_or(".");
        let depth = count_arg(args, "depth")?
            .unwrap_or(DEPTH_DEFAULT)
            .min(DEPTH_MAX);
        let path = readable(ctx, requested)?;
        let note = rewrite_note(&ctx.workdir, requested, &path).unwrap_or_default();
        let requested = &*shown(requested, &path);
        let meta = fs::metadata(&path).map_err(|e| list_failure(requested, &e))?;
        if !meta.is_dir() {
            return Err(ToolFailure::new(
                "NotADirectory",
                format!("`{requested}` is a file, not a folder"),
                "read it with read_file",
            ));
        }
        let mut names = Vec::new();
        let whole = list(&path, depth, 0, &mut names).map_err(|e| list_failure(requested, &e))?;
        if names.is_empty() {
            return Ok(format!("{note}`{requested}` is an empty folder."));
        }
        let mut text = names.join("\n");
        if !whole {
            text.push_str(&format!(
                "\n[stopped at {DIR_ENTRIES} names. List a folder inside it, or use a smaller depth.]"
            ));
        }
        Ok(note + &text)
    }
}

/// Adds the names in `dir`, folders first, each folder's own names indented under it.
/// False when `DIR_ENTRIES` cut it short.
fn list(dir: &Path, depth: usize, level: usize, names: &mut Vec<String>) -> std::io::Result<bool> {
    let mut entries: Vec<(bool, String, fs::DirEntry)> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| {
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            (!is_dir, e.file_name().to_string_lossy().into_owned(), e)
        })
        .filter(|(_, name, _)| name != ".git")
        .collect();
    entries.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    for (is_file, name, entry) in entries {
        if names.len() >= DIR_ENTRIES {
            return Ok(false);
        }
        let indent = "  ".repeat(level);
        if is_file {
            let link = entry.file_type().is_ok_and(|t| t.is_symlink());
            names.push(format!(
                "{indent}{name}{}",
                if link { " (link)" } else { "" }
            ));
            continue;
        }
        let deeper = level + 1 < depth;
        if deeper && skipped_dir(&name) {
            names.push(format!("{indent}{name}/ (not opened)"));
            continue;
        }
        names.push(format!("{indent}{name}/"));
        if deeper {
            match list(&entry.path(), depth, level + 1, names) {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(e) => names.push(format!("{indent}  (could not be opened: {e})")),
            }
        }
    }
    Ok(true)
}

impl Tool for ListDir {
    fn name(&self) -> &'static str {
        "list_dir"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "List a folder, folders first.".into(),
            parameters: object_schema(
                json!({
                    "path": { "type": "string" },
                    "depth": { "type": "integer", "description": format!("Levels to list. Default {DEPTH_DEFAULT}, at most {DEPTH_MAX}.") }
                }),
                &[],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(Self::run(ctx, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cancel, Toolbox};

    fn project() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in [
            (
                "src/main.cpp",
                "int main() {\r\n  return needle();\r\n}\r\n",
            ),
            ("src/deep/a.hpp", "// Needle\nint needle();\n"),
            ("src/deep/more/b.rs", "fn needle() {}\n"),
            ("notes.txt", "needle one\nneedle two\nneedle three\n"),
            ("target/out.txt", "needle in build output\n"),
            (".git/config", "needle in git\n"),
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::write(dir.path().join("tool.bin"), b"\0\x01needle\n").unwrap();
        let ctx = ToolContext::new(dir.path());
        (dir, ctx)
    }

    fn call(ctx: &ToolContext, tool: &str, args: Value) -> ToolResult {
        Toolbox::standard().call(ctx, tool, &args.to_string())
    }

    fn found(ctx: &ToolContext, args: Value) -> String {
        let out = call(ctx, "grep", args);
        assert!(out.ok, "{}", out.content);
        out.content
    }

    #[test]
    fn grep_names_the_file_and_line_and_skips_binaries_and_build_output() {
        let (_dir, ctx) = project();
        assert_eq!(
            found(&ctx, json!({"pattern": r"needle\("})),
            "src/deep/a.hpp:2: int needle();\nsrc/deep/more/b.rs:1: fn needle() {}\nsrc/main.cpp:2:   return needle();"
        );
        // A build folder is searched when it is asked for.
        assert_eq!(
            found(&ctx, json!({"pattern": "needle", "path": "target"})),
            "target/out.txt:1: needle in build output"
        );
        assert!(
            found(&ctx, json!({"pattern": "(?i)^// needle$"})).starts_with("src/deep/a.hpp:1:")
        );
        let none = found(&ctx, json!({"pattern": "haystack"}));
        assert!(none.contains("no matches in the 4 text files"), "{none}");
    }

    #[test]
    fn grep_keeps_to_its_path_and_glob() {
        let (_dir, ctx) = project();
        let files = |args: Value| -> Vec<String> {
            found(&ctx, args)
                .lines()
                .filter_map(|l| l.split_once(':').map(|(f, _)| f.to_string()))
                .collect()
        };
        let grep = |path: &str, glob: &str| {
            files(json!({"pattern": "needle", "path": path, "glob": glob, "max": 50}))
        };
        assert_eq!(grep(".", "*.rs"), ["src/deep/more/b.rs"]);
        assert_eq!(
            grep("src", "*.{hpp,cpp}"),
            ["src/deep/a.hpp", "src/main.cpp"]
        );
        // A glob with folders counts from the searched folder or the working directory.
        assert_eq!(grep("src", "deep/*"), ["src/deep/a.hpp"]);
        assert_eq!(grep("src", "src/deep/*"), ["src/deep/a.hpp"]);
        assert_eq!(
            grep(".", "src/**/*.[hr]*"),
            ["src/deep/a.hpp", "src/deep/more/b.rs"]
        );
        assert_eq!(grep("src", "!*.rs"), ["src/deep/a.hpp", "src/main.cpp"]);
        assert_eq!(
            files(json!({"pattern": "one", "path": "notes.txt"})),
            ["notes.txt"]
        );
    }

    #[test]
    fn grep_stops_at_max_and_says_so() {
        let (dir, mut ctx) = project();
        let two = found(
            &ctx,
            json!({"pattern": "needle", "path": "notes.txt", "max": 2}),
        );
        assert!(two.starts_with("notes.txt:1: needle one\nnotes.txt:2: needle two\n["));
        assert!(two.contains("more than 2 matching lines"), "{two}");
        // Exactly `max` matches are the whole answer.
        let all = found(
            &ctx,
            json!({"pattern": "needle", "path": "notes.txt", "max": 3}),
        );
        assert!(all.lines().count() == 3 && !all.contains('['), "{all}");

        let many: String = (0..2000).map(|i| format!("hit {i}\n")).collect();
        fs::write(dir.path().join("many.txt"), many).unwrap();
        let most = found(&ctx, json!({"pattern": "^hit", "max": 100_000}));
        assert_eq!(most.lines().count(), GREP_MAX + 1);
        // A long line is cut around the match.
        let long = format!("{}middle{}", "x".repeat(5000), "y".repeat(5000));
        fs::write(dir.path().join("min.js"), long).unwrap();
        let cut = found(&ctx, json!({"pattern": "middle"}));
        assert!(cut.contains("middle") && cut.len() < 400, "{cut}");

        ctx.cancel = Some(Cancel::new(|| true));
        assert!(found(&ctx, json!({"pattern": "hit"})).contains("the run is stopping"));
    }

    #[test]
    fn grep_refuses_bad_arguments() {
        let (_dir, ctx) = project();
        for (args, why) in [
            (json!({}), "`pattern`"),
            (json!({"pattern": ""}), "empty"),
            (json!({"pattern": "needle("}), "regular expression"),
            (json!({"pattern": "x", "max": 0}), "`max`"),
            (json!({"pattern": "x", "max": "ten"}), "`max`"),
            (json!({"pattern": "x", "glob": "*.{rs"}), "not closed"),
            (json!({"pattern": "x", "glob": "[ab"}), "not closed"),
            (json!({"pattern": "x", "path": "nope"}), "nope"),
            (json!({"pattern": "x", "path": "../"}), "outside"),
        ] {
            let out = call(&ctx, "grep", args.clone());
            assert!(!out.ok && out.content.contains(why), "{args}: {out:?}");
        }
    }

    #[test]
    fn grep_reads_utf16_text() {
        let (dir, ctx) = project();
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "first\r\nwide needle\r\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(dir.path().join("out.log"), bytes).unwrap();
        assert_eq!(
            found(&ctx, json!({"pattern": "wide"})),
            "out.log:2: wide needle"
        );
    }

    #[test]
    fn list_dir_goes_as_deep_as_asked() {
        let (dir, ctx) = project();
        fs::create_dir(dir.path().join("empty")).unwrap();
        let list = |args: Value| {
            let out = call(&ctx, "list_dir", args);
            assert!(out.ok, "{}", out.content);
            out.content
        };
        assert_eq!(
            list(json!({})),
            "empty/\nsrc/\ntarget/\nnotes.txt\ntool.bin"
        );
        assert_eq!(
            list(json!({"depth": 2})),
            "empty/\nsrc/\n  deep/\n  main.cpp\ntarget/ (not opened)\nnotes.txt\ntool.bin"
        );
        assert_eq!(
            list(json!({"path": "src", "depth": 50})),
            "deep/\n  more/\n    b.rs\n  a.hpp\nmain.cpp"
        );
        assert_eq!(list(json!({"path": "target", "depth": 3})), "out.txt");
        assert_eq!(
            list(json!({"path": "empty"})),
            "`empty` is an empty folder."
        );
        for i in 0..DIR_ENTRIES + 5 {
            fs::write(dir.path().join(format!("empty/{i}.txt")), "").unwrap();
        }
        let full = list(json!({"path": "empty"}));
        assert_eq!(full.lines().count(), DIR_ENTRIES + 1);
        assert!(full.contains("stopped at"));
    }

    #[test]
    fn list_dir_refuses_bad_arguments() {
        let (_dir, ctx) = project();
        for (args, why) in [
            (json!({"depth": 0}), "`depth`"),
            (json!({"depth": -1}), "`depth`"),
            (json!({"depth": 1.5}), "`depth`"),
            (json!({"path": "nope"}), "nope"),
            (json!({"path": "notes.txt"}), "is a file"),
            (json!({"path": ".."}), "outside"),
        ] {
            let out = call(&ctx, "list_dir", args.clone());
            assert!(!out.ok && out.content.contains(why), "{args}: {out:?}");
        }
    }

    #[test]
    fn links_found_on_the_way_are_not_followed() {
        let (dir, ctx) = project();
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("secret.txt"), "needle outside\n").unwrap();
        let link = dir.path().join("linked");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(other.path())
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(other.path(), &link).is_ok();
        assert!(made, "could not make a link to test with");
        assert!(found(&ctx, json!({"pattern": "needle outside"})).contains("no matches"));
        let listed = call(&ctx, "list_dir", json!({"depth": 3})).content;
        assert!(
            listed.contains("linked (link)") && !listed.contains("secret"),
            "{listed}"
        );
    }
}
