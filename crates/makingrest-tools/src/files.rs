//! File tools. All paths are relative to the working directory and checked with
//! `resolve_in_workdir`.

use crate::{Tool, ToolContext, ToolResult, object_schema, resolve_in_workdir, string_arg};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::fs;

/// Files longer than this are cut off when read.
const READ_CAP: usize = 256 * 1024;

fn path_property() -> Value {
    json!({ "type": "string", "description": "Path relative to the working directory." })
}

pub struct ReadFile;

impl ReadFile {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, String> {
        let requested = string_arg(args, "path")?;
        let path = resolve_in_workdir(&ctx.workdir, requested)?;
        let bytes = fs::read(&path).map_err(|e| format!("could not read `{requested}`: {e}"))?;
        if bytes.iter().take(8192).any(|b| *b == 0) {
            return Err(format!(
                "`{requested}` looks like a binary file ({} bytes)",
                bytes.len()
            ));
        }
        if bytes.len() > READ_CAP {
            let mut text = String::from_utf8_lossy(&bytes[..READ_CAP]).into_owned();
            text.push_str(&format!(
                "\n[cut off: showed {READ_CAP} of {} bytes]",
                bytes.len()
            ));
            return Ok(text);
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description:
                "Read a text file from the working directory. Files over 256 KiB are cut off."
                    .into(),
            parameters: object_schema(json!({ "path": path_property() }), &["path"]),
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
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("could not read `{requested}` as text: {e}"))?;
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
        fs::write(&path, updated).map_err(|e| format!("could not write `{requested}`: {e}"))?;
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
