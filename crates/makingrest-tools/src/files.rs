//! File tools. Relative paths start at the working directory. Writes and edits stay in it
//! (`guard::writable`); reads also reach a few folders outside it (`guard::readable`).
//! Results name the file really used, which for an absolute path into the main working tree
//! is the copy in the run's own worktree.

use crate::failure::ToolFailure;
use crate::guard::{io_failure, needed_text, owned, readable, writable};
use crate::paths::{rewrite_note, shown};
use crate::search::count_arg;
use crate::{Tool, ToolContext, ToolResult, object_schema};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::fs;

/// The most lines one `read_file` call returns.
const READ_LINES: usize = 800;
/// The most characters one `read_file` call returns, however few the lines.
const READ_CHARS: usize = 40_000;
/// The most names `read_file` lists for a folder.
const LIST_ENTRIES: usize = 200;
/// The largest UTF-16 file the file tools decode. It is read whole to be decoded.
const UTF16_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// The byte order of UTF-16 text, which Windows PowerShell 5.1 writes for `>` and
/// `Out-File`. Its zero bytes made such files look binary.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Utf16 {
    Le,
    Be,
}

/// Whether `head`, the first bytes of a file, is UTF-16 text: by its byte order mark, or
/// without one when every other byte is zero and the rest are mostly printable.
fn utf16_order(head: &[u8]) -> Option<Utf16> {
    match head {
        [0xFF, 0xFE, ..] => return Some(Utf16::Le),
        [0xFE, 0xFF, ..] => return Some(Utf16::Be),
        _ => {}
    }
    let pairs = head.len() / 2;
    if pairs < 2 {
        return None;
    }
    let printable = |b: u8| b == b'\t' || b == b'\n' || b == b'\r' || (0x20..0x7F).contains(&b);
    let looks = |zero: usize| {
        let zeros = head
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|p| p[zero] == 0)
            .count();
        let text = head
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|p| printable(p[1 - zero]))
            .count();
        zeros * 10 >= pairs * 9 && text * 10 >= pairs * 9
    };
    if looks(1) {
        Some(Utf16::Le)
    } else if looks(0) {
        Some(Utf16::Be)
    } else {
        None
    }
}

/// UTF-16 bytes as text, without the byte order mark. Whether it had one comes back too.
fn decode_utf16(bytes: &[u8], order: Utf16) -> (String, bool) {
    let bom = matches!(
        (order, bytes),
        (Utf16::Le, [0xFF, 0xFE, ..]) | (Utf16::Be, [0xFE, 0xFF, ..])
    );
    let units: Vec<u16> = bytes[if bom { 2 } else { 0 }..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| match order {
            Utf16::Le => u16::from_le_bytes([p[0], p[1]]),
            Utf16::Be => u16::from_be_bytes([p[0], p[1]]),
        })
        .collect();
    (String::from_utf16_lossy(&units), bom)
}

fn encode_utf16(text: &str, order: Utf16, bom: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    if bom {
        out.extend_from_slice(match order {
            Utf16::Le => &[0xFF, 0xFE],
            Utf16::Be => &[0xFE, 0xFF],
        });
    }
    for unit in text.encode_utf16() {
        out.extend_from_slice(&match order {
            Utf16::Le => unit.to_le_bytes(),
            Utf16::Be => unit.to_be_bytes(),
        });
    }
    out
}

/// Why a file could not be read.
fn read_failure(requested: &str, error: &std::io::Error) -> ToolFailure {
    io_failure(
        "ReadFailed",
        format!("could not read `{requested}`: {error}"),
        error,
        "check that the path names a file that can be read",
    )
}

/// Why a file or the folders for it could not be written. `what` says which.
fn write_failure(what: String, error: &std::io::Error) -> ToolFailure {
    io_failure(
        "WriteFailed",
        format!("could not {what}: {error}"),
        error,
        "check that the path is a valid file name and that the disk has room",
    )
}

/// A UTF-16 file read whole and decoded, refused when it is too large for that.
fn read_utf16(
    path: &std::path::Path,
    requested: &str,
    order: Utf16,
) -> Result<(String, bool), ToolFailure> {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > UTF16_MAX_BYTES {
        return Err(ToolFailure::new(
            "FileTooLarge",
            format!(
                "`{requested}` is UTF-16 text of {size} bytes, more than the {} MB the file tools decode",
                UTF16_MAX_BYTES / (1024 * 1024)
            ),
            format!(
                "work on part of it with a command, such as Get-Content {requested} -TotalCount 200"
            ),
        ));
    }
    let bytes = fs::read(path).map_err(|e| read_failure(requested, &e))?;
    Ok(decode_utf16(&bytes, order))
}

/// A file read whole as text, or why it was not.
pub(crate) enum Loaded {
    Text(String),
    Binary,
    TooLarge,
}

/// Reads a file of at most `max` bytes as text, with the same idea of what is text as
/// `read_file`: UTF-16 is decoded, a byte order mark is dropped, and zeros mean binary.
pub(crate) fn load_text(path: &std::path::Path, max: u64) -> std::io::Result<Loaded> {
    if fs::metadata(path)?.len() > max {
        return Ok(Loaded::TooLarge);
    }
    let bytes = fs::read(path)?;
    let head = &bytes[..bytes.len().min(8192)];
    if let Some(order) = utf16_order(head) {
        return Ok(Loaded::Text(decode_utf16(&bytes, order).0));
    }
    if head.contains(&0) {
        return Ok(Loaded::Binary);
    }
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    Ok(Loaded::Text(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    }))
}

/// The first and last line of a `lines` argument: `120-180`, or one line, `120`.
fn line_range(args: &Value) -> Result<Option<(usize, usize)>, ToolFailure> {
    let bad = |given: &str| {
        ToolFailure::invalid_argument(
            format!("`lines` must be a range such as 120-180, counted from 1, not {given}"),
            "give the first and the last line, such as 120-180, or one line, such as 120",
        )
    };
    let text = match args.get("lines") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(line)) => line.to_string(),
        Some(other) => return Err(bad(&other.to_string())),
    };
    let (first, last) = text.split_once('-').unwrap_or((&text, &text));
    let line = |part: &str| part.trim().parse::<usize>().ok().filter(|n| *n >= 1);
    match (line(first), line(last)) {
        (Some(first), Some(last)) if first <= last => Ok(Some((first, last))),
        _ => Err(bad(&format!("`{text}`"))),
    }
}

/// Why a folder could not be listed.
pub(crate) fn list_failure(requested: &str, error: &std::io::Error) -> ToolFailure {
    io_failure(
        "ReadFailed",
        format!("could not list the folder `{requested}`: {error}"),
        error,
        "check that the path names a folder that can be opened",
    )
}

/// The names in a folder, folders first and marked with `/`, one per line. Reading a
/// folder as a file fails on Windows with "Access is denied", which models took to mean
/// the folder was off limits, and a shell listing costs many more tokens than this.
fn list_folder(requested: &str, path: &std::path::Path) -> Result<String, ToolFailure> {
    let entries = fs::read_dir(path).map_err(|e| list_failure(requested, &e))?;
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            folders.push(format!("{name}/"));
        } else {
            files.push(name);
        }
    }
    folders.sort();
    files.sort();
    let total = folders.len() + files.len();
    if total == 0 {
        return Ok(format!("`{requested}` is an empty folder."));
    }
    let names: Vec<String> = folders
        .into_iter()
        .chain(files)
        .take(LIST_ENTRIES)
        .collect();
    let mut text = format!("`{requested}` is a folder. It holds:\n{}", names.join("\n"));
    if total > LIST_ENTRIES {
        text.push_str(&format!("\n[and {} more]", total - LIST_ENTRIES));
    }
    Ok(text)
}

fn path_property() -> Value {
    json!({ "type": "string", "description": "Path relative to the working directory." })
}

fn read_path_property() -> Value {
    json!({ "type": "string", "description": "Path relative to the working directory, or an absolute path into the selected game's folder, this run's folder, or MakingRest's payload." })
}

pub struct ReadFile;

impl ReadFile {
    /// Reads a window of lines: from `offset` (1 based, default 1), at most `limit` lines
    /// (default and most `READ_LINES`) and `READ_CHARS` characters. The file is streamed,
    /// so a large one is never held in memory whole. When the window does not reach the
    /// end, a last line says which lines were shown and where to go on. `lines` names the
    /// window by its first and last line, and `since` gives what changed instead.
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        use std::io::{BufRead, BufReader, Read};
        let requested = needed_text(args, "path")?;
        let path = readable(ctx, requested)?;
        // The text read does not name its file, so a rewritten path is told apart here.
        let note = rewrite_note(&ctx.workdir, requested, &path).unwrap_or_default();
        let requested = &*shown(requested, &path);
        let number = |key: &str| {
            args.get(key)
                .and_then(Value::as_u64)
                .map(|n| n.max(1) as usize)
        };
        let range = line_range(args)?;
        let since = count_arg(args, "since")?;
        let windowed = ["offset", "limit"]
            .iter()
            .any(|key| args.get(key).is_some_and(|v| !v.is_null()));
        if range.is_some() && windowed {
            return Err(ToolFailure::invalid_argument(
                "use `lines`, or `offset` and `limit`, not both",
                "leave out `offset` and `limit` to read exactly `lines`",
            ));
        }
        if since.is_some() && (range.is_some() || windowed) {
            return Err(ToolFailure::invalid_argument(
                "use `since` on its own: it shows what changed in the whole file",
                "leave out `lines`, `offset`, and `limit`, or leave out `since`",
            ));
        }
        if path.is_dir() {
            if range.is_some() || since.is_some() {
                return Err(ToolFailure::new(
                    "IsDirectory",
                    format!("`{requested}` is a folder, and `lines` and `since` are for files"),
                    "use list_dir for its names, or diff_since for what changed in the working directory",
                ));
            }
            return list_folder(requested, &path).map(|text| note + &text);
        }
        if let Some(since) = since {
            return ctx
                .steps
                .file_since(ctx, &path, requested, since, READ_CHARS)
                .map(|text| note + &text);
        }
        let (offset, limit) = match range {
            Some((first, last)) => (first, (last - first).saturating_add(1).min(READ_LINES)),
            None => (
                number("offset").unwrap_or(1),
                number("limit").unwrap_or(READ_LINES).min(READ_LINES),
            ),
        };
        let open = || fs::File::open(&path).map_err(|e| read_failure(requested, &e));
        let mut probe = [0u8; 8192];
        let probed = open()?
            .read(&mut probe)
            .map_err(|e| read_failure(requested, &e))?;
        let utf16 = utf16_order(&probe[..probed]);
        if utf16.is_none() && probe[..probed].contains(&0) {
            let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            return Err(ToolFailure::new(
                "BinaryFile",
                format!(
                    "`{requested}` is a binary file ({size} bytes), not text, so read_file cannot show it"
                ),
                format!(
                    "to see what it is, use re_probe if you have it, or look at its first bytes with a command such as Format-Hex {requested} | Select-Object -First 16"
                ),
            ));
        }
        let mut reader: Box<dyn BufRead> = match utf16 {
            Some(order) => {
                let (text, _) = read_utf16(&path, requested, order)?;
                Box::new(std::io::Cursor::new(text.into_bytes()))
            }
            None => Box::new(BufReader::new(open()?)),
        };
        let mut text = String::new();
        let mut line = Vec::new();
        let mut total = 0usize;
        let mut last_shown = 0usize;
        let mut cut_chars = false;
        loop {
            line.clear();
            let n = reader
                .read_until(b'\n', &mut line)
                .map_err(|e| read_failure(requested, &e))?;
            if n == 0 {
                break;
            }
            total += 1;
            if total < offset || total >= offset.saturating_add(limit) || cut_chars {
                continue;
            }
            let mut piece = String::from_utf8_lossy(&line);
            // The byte order mark Windows PowerShell puts before UTF-8 is not text.
            if total == 1
                && let Some(rest) = piece.strip_prefix('\u{feff}')
            {
                piece = rest.to_string().into();
            }
            if text.len() + piece.len() > READ_CHARS {
                cut_chars = true;
                if last_shown < offset {
                    // One line longer than the whole window, such as minified code.
                    let head: String = piece.chars().take(READ_CHARS).collect();
                    text.push_str(&head);
                    text.push_str(&format!(
                        "\n[line {total} is cut off at {READ_CHARS} characters]\n"
                    ));
                    last_shown = total;
                }
                continue;
            }
            text.push_str(&piece);
            last_shown = total;
        }
        if total > 0 && offset > total {
            return Err(ToolFailure::new(
                "LineOutOfRange",
                format!("`{requested}` has {total} lines, so there is nothing from line {offset}"),
                format!("read lines from 1 to {total}"),
            ));
        }
        ctx.steps.note_read(ctx, &path);
        if let Some((first, last)) = range
            && last_shown >= last.min(total)
        {
            // All there is of the range was shown, so there is nothing to read on for.
            if total == 0 {
                return Err(ToolFailure::new(
                    "LineOutOfRange",
                    format!("`{requested}` is empty, so it has no line {first}"),
                    "there is nothing in it to read; go on without it, or write it first",
                ));
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("[lines {first}-{last_shown} of {total}]"));
            return Ok(note + &text);
        }
        if last_shown < total {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!(
                "[showed lines {offset}-{last_shown} of {total}. Read on with offset {}.]",
                last_shown + 1
            ));
        }
        Ok(note + &text)
    }
}

impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: format!(
                "Read a text file, at most {READ_LINES} lines at a time; a longer one ends with where to go on. Read just the part you need with `lines` (grep finds it), and use `since` instead of reading a file again. Given a folder, lists its names."
            ),
            parameters: object_schema(
                json!({
                    "path": read_path_property(),
                    "offset": { "type": "integer", "description": "First line to read, counted from 1. Default 1." },
                    "limit": { "type": "integer", "description": format!("Most lines to read, at most {READ_LINES}.") },
                    "lines": { "type": "string", "description": "Exactly these lines, such as 120-180." },
                    "since": { "type": "integer", "description": "Only what changed since this step of the run." }
                }),
                &["path"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(Self::run(ctx, args))
    }
}

pub struct WriteFile;

impl WriteFile {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        let requested = needed_text(args, "path")?;
        let content = needed_text(args, "content")?;
        let path = writable(ctx, requested)?;
        let requested = &*shown(requested, &path);
        owned(ctx, &path, requested)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| write_failure(format!("create folders for `{requested}`"), &e))?;
        }
        fs::write(&path, content).map_err(|e| write_failure(format!("write `{requested}`"), &e))?;
        Ok(format!("wrote {} bytes to {requested}", content.len()))
    }
}

impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Create or overwrite a file in the working directory with the given text. Missing folders are created.".into(),
            parameters: object_schema(
                json!({
                    "path": path_property(),
                    "content": { "type": "string", "description": "The full new contents of the file." }
                }),
                &["path", "content"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(Self::run(ctx, args))
    }
}

pub struct EditFile;

/// `text` with every line break as \r\n.
fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

impl EditFile {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        let requested = needed_text(args, "path")?;
        let old = needed_text(args, "old_text")?;
        let new = needed_text(args, "new_text")?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if old.is_empty() {
            return Err(ToolFailure::invalid_argument(
                "`old_text` must not be empty",
                "set `old_text` to the text to replace, or use write_file to write the whole file",
            ));
        }
        let path = writable(ctx, requested)?;
        let requested = &*shown(requested, &path);
        owned(ctx, &path, requested)?;
        // UTF-16 text is decoded, and written back as it was found.
        let mut head = [0u8; 8192];
        let probed = {
            use std::io::Read;
            fs::File::open(&path)
                .and_then(|mut f| f.read(&mut head))
                .map_err(|e| read_failure(requested, &e))?
        };
        let utf16 = utf16_order(&head[..probed]);
        let (text, bom) = match utf16 {
            Some(order) => read_utf16(&path, requested, order)?,
            None => (
                fs::read_to_string(&path).map_err(|e| {
                    let message = format!("could not read `{requested}` as text: {e}");
                    if e.kind() == std::io::ErrorKind::InvalidData {
                        ToolFailure::new(
                            "NotText",
                            message,
                            "edit_file changes UTF-8 and UTF-16 text; change this file with a command that knows its encoding",
                        )
                    } else {
                        read_failure(requested, &e).with_message(message)
                    }
                })?,
                false,
            ),
        };
        // Models write line breaks as \n. In a file with Windows line breaks (\r\n), the
        // text is matched and replaced with those instead, so the file keeps its style.
        let (old_crlf, new_crlf);
        let (old, new) = if !text.contains(old) && text.contains("\r\n") && old.contains('\n') {
            old_crlf = to_crlf(old);
            new_crlf = to_crlf(new);
            (old_crlf.as_str(), new_crlf.as_str())
        } else {
            (old, new)
        };
        let count = text.matches(old).count();
        if count == 0 {
            return Err(ToolFailure::new(
                "TextNotFound",
                format!("`old_text` was not found in {requested}"),
                "read that part of the file again and copy the text exactly, with its spaces and line breaks",
            ));
        }
        if count > 1 && !replace_all {
            return Err(ToolFailure::new(
                "TextNotUnique",
                format!("`old_text` appears {count} times in {requested}"),
                "include more surrounding text so it matches once, or set replace_all to true",
            ));
        }
        let updated = if replace_all {
            text.replace(old, new)
        } else {
            text.replacen(old, new, 1)
        };
        let bytes = match utf16 {
            Some(order) => encode_utf16(&updated, order, bom),
            None => updated.into_bytes(),
        };
        fs::write(&path, bytes).map_err(|e| write_failure(format!("write `{requested}`"), &e))?;
        Ok(if count == 1 {
            format!("replaced 1 match in {requested}")
        } else {
            format!("replaced {count} matches in {requested}")
        })
    }
}

impl Tool for EditFile {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Replace exact text in a file. `old_text` must match exactly once unless replace_all is true.".into(),
            parameters: object_schema(
                json!({
                    "path": path_property(),
                    "old_text": { "type": "string", "description": "Exact text to find." },
                    "new_text": { "type": "string", "description": "Text to put in its place." },
                    "replace_all": { "type": "boolean", "description": "Replace every match instead of requiring exactly one." }
                }),
                &["path", "old_text", "new_text"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(Self::run(ctx, args))
    }
}

#[cfg(test)]
mod tests {
    use crate::{ToolContext, Toolbox};
    use serde_json::json;
    use std::fs;

    #[test]
    fn reading_a_folder_lists_it() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let tools = Toolbox::standard();
        fs::create_dir_all(dir.path().join("tests/fixtures")).unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join("tests/test_b.py"), "b").unwrap();
        fs::write(dir.path().join("tests/test_a.py"), "a").unwrap();
        let listed = tools.call(&ctx, "read_file", r#"{"path": "tests/"}"#);
        assert!(listed.ok, "{}", listed.content);
        assert_eq!(
            listed.content,
            "`tests/` is a folder. It holds:\nfixtures/\ntest_a.py\ntest_b.py"
        );
        let root = tools.call(&ctx, "read_file", r#"{"path": "."}"#);
        assert!(
            root.content.contains("tests/") && !root.content.contains(".git"),
            "{}",
            root.content
        );
        fs::create_dir_all(dir.path().join("empty")).unwrap();
        let empty = tools.call(&ctx, "read_file", r#"{"path": "empty"}"#);
        assert_eq!(empty.content, "`empty` is an empty folder.");
    }

    #[test]
    fn a_long_file_is_read_a_window_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let tools = Toolbox::standard();
        let text: String = (1..=2000).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.txt"), &text).unwrap();
        let first = tools.call(&ctx, "read_file", r#"{"path": "long.txt"}"#);
        assert!(first.ok);
        assert!(first.content.starts_with("line 1\n"));
        assert!(first.content.contains("line 800\n"));
        assert!(!first.content.contains("line 801\n"));
        assert!(
            first
                .content
                .ends_with("[showed lines 1-800 of 2000. Read on with offset 801.]")
        );
        let part = tools.call(
            &ctx,
            "read_file",
            r#"{"path": "long.txt", "offset": 1995, "limit": 10}"#,
        );
        assert_eq!(
            part.content,
            "line 1995\nline 1996\nline 1997\nline 1998\nline 1999\nline 2000\n"
        );
        let past = tools.call(&ctx, "read_file", r#"{"path": "long.txt", "offset": 3000}"#);
        assert!(!past.ok);
        assert!(past.content.contains("has 2000 lines"));
        // One huge line is cut, not sent whole.
        fs::write(dir.path().join("min.js"), "x".repeat(200_000)).unwrap();
        let min = tools.call(&ctx, "read_file", r#"{"path": "min.js"}"#);
        assert!(min.ok);
        assert!(min.content.len() < 41_000);
        assert!(min.content.contains("line 1 is cut off"));
    }

    #[test]
    fn a_line_range_is_read_exactly() {
        let (dir, ctx, tools) = setup();
        let text: String = (1..=2000).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.txt"), &text).unwrap();
        fs::write(dir.path().join("short.txt"), "one\ntwo").unwrap();
        fs::write(dir.path().join("empty.txt"), "").unwrap();
        let read = |args: serde_json::Value| tools.call(&ctx, "read_file", &args.to_string());
        let lines = |path: &str, lines: &str| read(json!({"path": path, "lines": lines}));
        for (path, range, expected) in [
            (
                "long.txt",
                "120-122",
                "line 120\nline 121\nline 122\n[lines 120-122 of 2000]",
            ),
            ("long.txt", "7", "line 7\n[lines 7-7 of 2000]"),
            ("long.txt", " 1 - 1 ", "line 1\n[lines 1-1 of 2000]"),
            // Past the end, what there is.
            (
                "long.txt",
                "1999-5000",
                "line 1999\nline 2000\n[lines 1999-2000 of 2000]",
            ),
            ("short.txt", "2-2", "two\n[lines 2-2 of 2]"),
        ] {
            let out = lines(path, range);
            assert!(out.ok, "{}", out.content);
            assert_eq!(out.content, expected);
        }
        assert!(read(json!({"path": "long.txt", "lines": 7})).ok);
        // A range longer than one read says where to go on.
        let long = lines("long.txt", "101-1500").content;
        assert!(
            long.ends_with("line 900\n[showed lines 101-900 of 2000. Read on with offset 901.]")
        );
        for bad in ["", "0-5", "9-3", "a-b", "5-", "-5", "1-2-3", "1.5"] {
            let out = lines("long.txt", bad);
            assert!(!out.ok && out.content.contains("`lines` must be"), "{bad}");
        }
        assert!(lines("long.txt", "2001-2002").content.contains("has 2000"));
        assert!(!lines("empty.txt", "1-2").ok);
        assert!(!lines("nope.txt", "1-2").ok);
        assert!(lines(".", "1-2").content.contains("list_dir"));
        let both = read(json!({"path": "long.txt", "lines": "1-2", "offset": 4}));
        assert!(!both.ok && both.content.contains("not both"));
    }

    fn setup() -> (tempfile::TempDir, ToolContext, Toolbox) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        (dir, ctx, Toolbox::standard())
    }

    #[test]
    fn write_then_read_round_trips_and_makes_folders() {
        let (dir, ctx, tools) = setup();
        let wrote = tools.call(
            &ctx,
            "write_file",
            r#"{"path": "notes/a.txt", "content": "line one\n"}"#,
        );
        assert!(wrote.ok, "{}", wrote.content);
        assert_eq!(
            fs::read_to_string(dir.path().join("notes/a.txt")).unwrap(),
            "line one\n"
        );
        let read = tools.call(&ctx, "read_file", r#"{"path": "notes/a.txt"}"#);
        assert!(read.ok);
        assert_eq!(read.content, "line one\n");
    }

    #[test]
    fn write_outside_the_workdir_is_refused() {
        let (dir, ctx, tools) = setup();
        let result = tools.call(
            &ctx,
            "write_file",
            r#"{"path": "../escape.txt", "content": "x"}"#,
        );
        assert!(!result.ok);
        assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    }

    #[test]
    fn reading_a_missing_or_binary_file_is_an_error() {
        let (dir, ctx, tools) = setup();
        assert!(!tools.call(&ctx, "read_file", r#"{"path": "nope.txt"}"#).ok);
        fs::write(dir.path().join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        let result = tools.call(&ctx, "read_file", r#"{"path": "bin.dat"}"#);
        assert!(!result.ok);
        assert!(result.content.contains("binary"));
    }

    #[test]
    fn utf16_text_from_windows_powershell_is_read_and_edited_as_text() {
        let (dir, ctx, tools) = setup();
        let utf16 = |text: &str, bom: bool| {
            let mut out = if bom { vec![0xFF, 0xFE] } else { Vec::new() };
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        };
        // What `python check.py > out.txt` writes in Windows PowerShell 5.1.
        fs::write(
            dir.path().join("out.txt"),
            utf16("Ran 3 tests\r\nOK\r\n", true),
        )
        .unwrap();
        let read = tools.call(&ctx, "read_file", r#"{"path": "out.txt"}"#);
        assert!(read.ok, "{}", read.content);
        assert!(
            read.content.contains("Ran 3 tests") && read.content.contains("OK"),
            "{}",
            read.content
        );
        assert!(!read.content.contains('\u{feff}'));
        fs::write(
            dir.path().join("plain.log"),
            utf16("no mark here\nsecond line\n", false),
        )
        .unwrap();
        let read = tools.call(&ctx, "read_file", r#"{"path": "plain.log", "offset": 2}"#);
        assert!(
            read.ok && read.content.contains("second line"),
            "{}",
            read.content
        );

        // An edit keeps the file UTF-16, with its mark.
        let edit = tools.call(
            &ctx,
            "edit_file",
            r#"{"path": "out.txt", "old_text": "OK", "new_text": "FAILED (errors=1)"}"#,
        );
        assert!(edit.ok, "{}", edit.content);
        assert_eq!(
            fs::read(dir.path().join("out.txt")).unwrap(),
            utf16("Ran 3 tests\r\nFAILED (errors=1)\r\n", true)
        );

        // A real binary is still refused, with what to do instead.
        fs::write(
            dir.path().join("tool.exe"),
            b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xff\xff\0\0",
        )
        .unwrap();
        let read = tools.call(&ctx, "read_file", r#"{"path": "tool.exe"}"#);
        assert!(!read.ok);
        assert!(
            read.content.contains("binary") && read.content.contains("Format-Hex"),
            "{}",
            read.content
        );
    }

    #[test]
    fn an_edit_with_unix_line_breaks_matches_a_windows_file() {
        let (dir, ctx, tools) = setup();
        let file = dir.path().join("m.py");
        fs::write(&file, "def f():\r\n    raise NotImplementedError\r\n").unwrap();
        let edit = tools.call(
            &ctx,
            "edit_file",
            r#"{"path": "m.py", "old_text": "def f():\n    raise NotImplementedError", "new_text": "def f():\n    return 1"}"#,
        );
        assert!(edit.ok, "{}", edit.content);
        // The file keeps its own line breaks, new lines included.
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "def f():\r\n    return 1\r\n"
        );
    }

    #[test]
    fn edit_requires_a_single_match_unless_told_otherwise() {
        let (dir, ctx, tools) = setup();
        let file = dir.path().join("a.txt");
        fs::write(&file, "red green red").unwrap();

        let missing = tools.call(
            &ctx,
            "edit_file",
            r#"{"path": "a.txt", "old_text": "blue", "new_text": "x"}"#,
        );
        assert!(!missing.ok);

        let ambiguous = tools.call(
            &ctx,
            "edit_file",
            r#"{"path": "a.txt", "old_text": "red", "new_text": "x"}"#,
        );
        assert!(!ambiguous.ok);
        assert!(ambiguous.content.contains("2 times"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "red green red");

        let single = tools.call(
            &ctx,
            "edit_file",
            r#"{"path": "a.txt", "old_text": "green", "new_text": "blue"}"#,
        );
        assert!(single.ok, "{}", single.content);
        assert_eq!(fs::read_to_string(&file).unwrap(), "red blue red");

        let all = tools.call(
            &ctx,
            "edit_file",
            r#"{"path": "a.txt", "old_text": "red", "new_text": "pink", "replace_all": true}"#,
        );
        assert!(all.ok);
        assert_eq!(all.content, "replaced 2 matches in a.txt");
        assert_eq!(fs::read_to_string(&file).unwrap(), "pink blue pink");

        assert!(
            !tools
                .call(
                    &ctx,
                    "edit_file",
                    r#"{"path": "a.txt", "old_text": "", "new_text": "x"}"#
                )
                .ok
        );
    }
}
