//! File tools. All paths are relative to the working directory and checked with
//! `resolve_in_workdir`.

use crate::{Tool, ToolContext, ToolResult, object_schema, resolve_in_workdir, string_arg};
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

/// A UTF-16 file read whole and decoded, refused when it is too large for that.
fn read_utf16(
    path: &std::path::Path,
    requested: &str,
    order: Utf16,
) -> Result<(String, bool), String> {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > UTF16_MAX_BYTES {
        return Err(format!(
            "`{requested}` is UTF-16 text of {size} bytes, more than the {} MB the file tools decode. Read part of it with a command, such as Get-Content {requested} -TotalCount 200",
            UTF16_MAX_BYTES / (1024 * 1024)
        ));
    }
    let bytes = fs::read(path).map_err(|e| format!("could not read `{requested}`: {e}"))?;
    Ok(decode_utf16(&bytes, order))
}

/// The names in a folder, folders first and marked with `/`, one per line. Reading a
/// folder as a file fails on Windows with "Access is denied", which models took to mean
/// the folder was off limits, and a shell listing costs many more tokens than this.
fn list_folder(requested: &str, path: &std::path::Path) -> Result<String, String> {
    let entries =
        fs::read_dir(path).map_err(|e| format!("could not list the folder `{requested}`: {e}"))?;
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

pub struct ReadFile;

impl ReadFile {
    /// Reads a window of lines: from `offset` (1 based, default 1), at most `limit` lines
    /// (default and most `READ_LINES`) and `READ_CHARS` characters. The file is streamed,
    /// so a large one is never held in memory whole. When the window does not reach the
    /// end, a last line says which lines were shown and where to go on.
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, String> {
        use std::io::{BufRead, BufReader, Read};
        let requested = string_arg(args, "path")?;
        let path = resolve_in_workdir(&ctx.workdir, requested)?;
        let number = |key: &str| {
            args.get(key)
                .and_then(Value::as_u64)
                .map(|n| n.max(1) as usize)
        };
        if path.is_dir() {
            return list_folder(requested, &path);
        }
        let offset = number("offset").unwrap_or(1);
        let limit = number("limit").unwrap_or(READ_LINES).min(READ_LINES);
        let open =
            || fs::File::open(&path).map_err(|e| format!("could not read `{requested}`: {e}"));
        let mut probe = [0u8; 8192];
        let probed = open()?
            .read(&mut probe)
            .map_err(|e| format!("could not read `{requested}`: {e}"))?;
        let utf16 = utf16_order(&probe[..probed]);
        if utf16.is_none() && probe[..probed].contains(&0) {
            let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            return Err(format!(
                "`{requested}` is a binary file ({size} bytes), not text, so read_file cannot show it. To see what it is, use re_probe if you have it, or look at its first bytes with a command such as Format-Hex {requested} | Select-Object -First 16"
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
                .map_err(|e| format!("could not read `{requested}`: {e}"))?;
            if n == 0 {
                break;
            }
            total += 1;
            if total < offset || total >= offset + limit || cut_chars {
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
            return Err(format!(
                "`{requested}` has {total} lines, so there is nothing from line {offset}"
            ));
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
        Ok(text)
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
                "Read a text file from the working directory, at most {READ_LINES} lines at a time. A longer file ends with a line that says where to go on. Use offset and limit to read just the part you need. Given a folder, it lists the names in it."
            ),
            parameters: object_schema(
                json!({
                    "path": path_property(),
                    "offset": { "type": "integer", "description": "First line to read, counted from 1. Default 1." },
                    "limit": { "type": "integer", "description": format!("Most lines to read, at most {READ_LINES}.") }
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
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, String> {
        let requested = string_arg(args, "path")?;
        let content = string_arg(args, "content")?;
        let path = resolve_in_workdir(&ctx.workdir, requested)?;
        ctx.check_keep_out(&path, requested)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create folders for `{requested}`: {e}"))?;
        }
        fs::write(&path, content).map_err(|e| format!("could not write `{requested}`: {e}"))?;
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
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, String> {
        let requested = string_arg(args, "path")?;
        let old = string_arg(args, "old_text")?;
        let new = string_arg(args, "new_text")?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if old.is_empty() {
            return Err("`old_text` must not be empty".into());
        }
        let path = resolve_in_workdir(&ctx.workdir, requested)?;
        ctx.check_keep_out(&path, requested)?;
        // UTF-16 text is decoded, and written back as it was found.
        let mut head = [0u8; 8192];
        let probed = {
            use std::io::Read;
            fs::File::open(&path)
                .and_then(|mut f| f.read(&mut head))
                .map_err(|e| format!("could not read `{requested}`: {e}"))?
        };
        let utf16 = utf16_order(&head[..probed]);
        let (text, bom) = match utf16 {
            Some(order) => read_utf16(&path, requested, order)?,
            None => (
                fs::read_to_string(&path)
                    .map_err(|e| format!("could not read `{requested}` as text: {e}"))?,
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
            return Err(format!("`old_text` was not found in {requested}"));
        }
        if count > 1 && !replace_all {
            return Err(format!(
                "`old_text` appears {count} times in {requested}. Include more surrounding text so it matches once, or set replace_all to true."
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
        fs::write(&path, bytes).map_err(|e| format!("could not write `{requested}`: {e}"))?;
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
