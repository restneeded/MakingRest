//! The profile-aware `workbench` tool: one helper runner whose allowed command families
//! and guidance come from the run's `ToolProfile`.
//!
//! `shell` stays available for scripts, quoting, and raw fallback. This tool runs the
//! bundled `makingrest-wb.exe` directly (no PATH lookup), rejects command families the
//! profile does not allow, and applies the same timeout and cancel as `shell`. A body
//! over the output cap is saved whole to a file and answered with a short JSON preview.

use crate::failure::ToolFailure;
use crate::game::GameGuard;
use crate::guard::{needed_text, state_failure};
use crate::state::StateGuard;
use crate::{
    DEFAULT_OUTPUT_CAP, DEFAULT_WORKBENCH_CAP, Tool, ToolContext, ToolResult, Toolbox,
    object_schema, parse_cap, shell::run_program_with_env,
};
use makingrest_models::ToolSpec;
use makingrest_wbcore::{Mode, ToolProfile, now_ms};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Names the game a helper command is scoped to.
const GAME_ID_ENV: &str = "MAKINGREST_GAME_ID";

const PREVIEW_ENTRIES: usize = 10;
const PREVIEW_CHARS: usize = 400;

/// What the tool needs to run helper commands for one run. Filled by the CLI after the
/// workbench environment is prepared; tests inject a fake helper path.
#[derive(Debug, Clone)]
pub struct WorkbenchToolContext {
    pub helper: PathBuf,
    pub state_dir: PathBuf,
    pub workbench_dir: PathBuf,
    pub root: Option<PathBuf>,
    pub profile: ToolProfile,
    /// The memory database whose evidence index lists saved bodies, so they can be
    /// queried by handle. Without one they are still saved.
    pub memory_db: Option<PathBuf>,
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Keeps the start and the end of output, like the shell tool does.
fn cap_middle(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    if cap < 64 {
        return clip_chars(text, cap);
    }
    let head = cap / 2;
    let tail = cap.saturating_sub(head + 24);
    let head_text: String = text.chars().take(head).collect();
    let chars: Vec<char> = text.chars().collect();
    let tail_text: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!(
        "{head_text}\n... ({} bytes omitted) ...\n{tail_text}",
        text.len().saturating_sub(head + tail)
    )
}

/// Returns `text` whole when it fits in `cap`. Otherwise saves it under `dir` and returns
/// JSON with the file's path, its evidence handle when `index` is a memory database, the
/// first entries of the body's largest list, and how many entries that list has.
fn cap_body(text: &str, cap: usize, dir: &Path, family: &str, index: Option<&Path>) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let body: Option<Value> = serde_json::from_str(text).ok();
    let mut preview = Map::new();
    if let Some(Value::Object(fields)) = &body {
        for (key, value) in fields {
            if let Some(value) = preview_field(value) {
                preview.insert(key.clone(), value);
            }
        }
    }
    let mut largest = None;
    if let Some(body) = &body {
        largest_list(body, "", &mut largest);
    }
    let (key, count, mut entries) = match largest {
        Some((_, key, Value::Array(items))) => (
            key,
            items.len(),
            items.iter().take(PREVIEW_ENTRIES).cloned().collect(),
        ),
        Some((_, key, Value::String(lines))) => (key, lines.lines().count(), first_lines(lines)),
        _ => ("lines".into(), text.lines().count(), first_lines(text)),
    };
    preview.insert("overflow".into(), json!(true));
    preview.insert("body_bytes".into(), json!(text.len()));
    preview.insert("entries_key".into(), json!(key));
    preview.insert("count".into(), json!(count));
    let ext = if body.is_some() { "json" } else { "txt" };
    match save_body(text, dir, family, ext) {
        Ok(path) => {
            match index_body(index, &path, text, family) {
                Some(Ok(handle)) => preview.insert("result_handle".into(), json!(handle)),
                Some(Err(e)) => preview.insert("index_error".into(), json!(clip_chars(&e, 200))),
                None => None,
            };
            preview.insert("path".into(), json!(path))
        }
        Err(e) => {
            preview.insert("path".into(), Value::Null);
            preview.insert("path_error".into(), json!(e.to_string()))
        }
    };
    // Entries can be large themselves, so whole ones are dropped from the end if needed.
    loop {
        preview.insert("entries".into(), json!(entries));
        let out = Value::Object(preview.clone()).to_string();
        if out.len() <= cap.max(DEFAULT_OUTPUT_CAP) || entries.pop().is_none() {
            return out;
        }
    }
}

/// The body's own top-level text, numbers, and flags, which the preview keeps. That covers
/// a whole helper error: `ok`, `code`, `message`, `fix`, and `retryable`.
fn preview_field(value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => Some(json!(clip_chars(text, PREVIEW_CHARS))),
        Value::Array(_) | Value::Object(_) => None,
        other => Some(other.clone()),
    }
}

/// Finds the array or multi-line text that takes the most room, with its dotted key.
fn largest_list<'a>(value: &'a Value, key: &str, best: &mut Option<(usize, String, &'a Value)>) {
    let size = match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                let key = if key.is_empty() {
                    name.clone()
                } else {
                    format!("{key}.{name}")
                };
                largest_list(field, &key, best);
            }
            return;
        }
        Value::Array(_) => value.to_string().len(),
        Value::String(text) if text.contains('\n') => text.len(),
        _ => return,
    };
    if best.as_ref().is_none_or(|(most, _, _)| size > *most) {
        *best = Some((size, key.to_string(), value));
    }
}

fn first_lines(text: &str) -> Vec<Value> {
    text.lines()
        .take(PREVIEW_ENTRIES)
        .map(|line| json!(clip_chars(line, PREVIEW_CHARS)))
        .collect()
}

fn save_body(text: &str, dir: &Path, family: &str, ext: &str) -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!(
        "{family}-{}-{}.{ext}",
        now_ms(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Lists a saved body in the evidence index, under the handle `re_evidence_query` takes.
#[cfg(feature = "re")]
fn index_body(
    index: Option<&Path>,
    path: &Path,
    text: &str,
    family: &str,
) -> Option<Result<String, String>> {
    let made_by = format!("workbench {family}");
    index.map(|db| makingrest_re::spill::index_file(db, path, text, &made_by))
}

#[cfg(not(feature = "re"))]
fn index_body(_: Option<&Path>, _: &Path, _: &str, _: &str) -> Option<Result<String, String>> {
    None
}

/// Takes `--cap <size>` out of a helper command. It is read here, not by the helper.
fn take_cap(tokens: &mut Vec<String>) -> Result<usize, ToolFailure> {
    let bad = |message: String| {
        ToolFailure::invalid_argument(message, "give a size, such as `--cap 16K`, or leave it out")
    };
    let mut cap = DEFAULT_WORKBENCH_CAP;
    while let Some(i) = tokens
        .iter()
        .position(|t| t == "--cap" || t.starts_with("--cap="))
    {
        let flag = tokens.remove(i);
        let value = match flag.strip_prefix("--cap=") {
            Some(value) => value.to_string(),
            None if i < tokens.len() => tokens.remove(i),
            None => return Err(bad("--cap needs a size, such as `--cap 16K`".into())),
        };
        cap = parse_cap(&value).map_err(bad)?;
    }
    Ok(cap)
}

/// Options that name what the helper only reads: a file or folder, or for `--entry` a value
/// in memory, whose module may be given by its path.
pub(crate) const INPUTS: &[&str] = &[
    "--file",
    "--batch-file",
    "--entry",
    "--binary",
    "--manifest",
    "--old-dump",
    "--new-dump",
    "--layout",
    "--from-artifacts",
    "--to-artifacts",
    "--from-models",
    "--to-models",
    "--from-offsets",
    "--to-offsets",
];

/// Whether an argument other than an input file names MakingRest's state folder. What the
/// helper keeps there on its own account is not named on its command line.
fn names_state(guard: &StateGuard, tokens: &[String]) -> bool {
    let input = |text: &str| INPUTS.contains(&text);
    tokens.iter().enumerate().any(|(i, token)| {
        let read = i > 0 && input(&tokens[i - 1])
            || token.split_once('=').is_some_and(|(name, _)| input(name));
        !read && guard.is_named_in(&format!("\"{token}\""))
    })
}

const GAME_FIX: &str = "write to the working directory, as in `--out build`; `build` without `--out` writes beside its spec. Game files are only read, by options such as `--binary` and `--file`";

/// Splits a helper command into arguments with shell-like single and double quoting.
/// Windows path backslashes stay literal; inside double quotes only quotes and backslashes
/// themselves need escaping.
pub fn split_command(line: &str) -> Result<Vec<String>, String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if q == '"' && c == '\\' && matches!(chars.peek(), Some('"' | '\\')) {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if c == q {
                quote = None;
            } else {
                current.push(c);
            }
            started = true;
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                started = true;
            }
            '\\' => {
                current.push('\\');
                started = true;
            }
            c if c.is_whitespace() => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in workbench command".into());
    }
    if started {
        tokens.push(current);
    }
    Ok(tokens)
}

/// The `backend` commands: they check, configure, choose, and start the local memory
/// provider. The supervisor keeps a planner to `status` and `probe`.
const BACKEND_COMMANDS: &[&str] = &["status", "probe", "configure", "select", "start"];

/// What asks the helper itself which `backend` commands there are. Help only prints.
const HELP_FLAGS: &[&str] = &["--help", "-h", "help"];

/// The command families a profile may run. Only external mode has a local memory provider
/// to choose, so `backend` goes with the mode, also for profiles stored before it existed.
fn families(profile: &ToolProfile) -> Vec<&str> {
    let mut families: Vec<&str> = profile.helper_commands.iter().map(String::as_str).collect();
    if profile.mode == Mode::External && !families.contains(&"backend") {
        families.push("backend");
    }
    families
}

/// The tool description: the mode's allowed command families and how to use them. What is
/// learned about the target (engine, kind, anti-cheat) is left to the system prompt and
/// the profile notes, so the tool list, which comes first in the provider's prompt cache,
/// stays the same when the target is detected, on resume, and across executors.
pub fn describe(profile: &ToolProfile) -> String {
    format!(
        "Run one makingrest-wb.exe command in {} mode to inspect, build, launch, or verify the authorized local application. Do not use web research for this helper or current offsets. Allowed command families: {}. Example: `mem scan --type u32 --value 100 --root process`. To check a signature in a local binary, call `re_search` kind `bytes` directly. Use `static sig make` only to store a signature. Results over 4K go to a file; the reply has its `path`, first 10 `entries`, and total `count`. Filter it by `result_handle` with `re_evidence_query`. Add `--cap 16K` to raise the limit. Use `shell` for scripts and raw helper fallback.",
        profile.mode,
        families(profile).join(", "),
    )
}

/// A helper command that ended with a code other than 0. The helper prints its errors in
/// the envelope already, so one is passed on with its own code and fix, and what else came
/// of the command beside it. Anything else it printed is kept as text.
fn helper_failure(
    family: &str,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
) -> ToolResult {
    if let Ok(Value::Object(mut fields)) = serde_json::from_str(&stdout)
        && is_envelope(&fields)
    {
        fields.entry("exit_code").or_insert(json!(exit_code));
        if !stderr.is_empty() {
            fields.entry("stderr").or_insert(json!(stderr));
        }
        return ToolResult::error(Value::Object(fields).to_string());
    }
    ToolFailure::new(
        "HelperFailed",
        format!("workbench `{family}` exited with code {exit_code:?}"),
        format!("read `stdout` and `stderr`, correct the command, then run it again; `{family} --help` lists its options"),
    )
    .with_result("stdout", stdout)
    .with_result("stderr", stderr)
    .into()
}

fn is_envelope(fields: &Map<String, Value>) -> bool {
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    };
    fields.get("ok") == Some(&json!(false))
        && ["code", "message", "fix"].into_iter().all(text)
        && fields.get("retryable").is_some_and(Value::is_boolean)
}

/// One tool for the run's workbench helper.
pub struct WorkbenchTool {
    description: String,
}

impl WorkbenchTool {
    pub fn new(profile: &ToolProfile) -> Self {
        Self {
            description: describe(profile),
        }
    }
}

impl Tool for WorkbenchTool {
    fn name(&self) -> &'static str {
        "workbench"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: self.description.clone(),
            parameters: object_schema(
                json!({
                    "command": {
                        "type": "string",
                        "description": "Helper arguments without the program name; quote values with spaces."
                    }
                }),
                &["command"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let command = match needed_text(args, "command") {
            Ok(c) => c.trim(),
            Err(e) => return e.into(),
        };
        let Some(wb) = &ctx.workbench else {
            return ToolFailure::new(
                "WorkbenchUnavailable",
                "the workbench helper is not configured for this run (`--no-workbench` or workbench disabled)",
                "go on with the other tools",
            )
            .into();
        };
        let mut tokens = match split_command(command) {
            Ok(t) => t,
            Err(e) => {
                return ToolFailure::invalid_argument(
                    e,
                    "close every quote, and put a backslash before a \" inside double quotes",
                )
                .into();
            }
        };
        let cap = match take_cap(&mut tokens) {
            Ok(cap) => cap,
            Err(e) => return e.into(),
        };
        if tokens.is_empty() {
            return ToolFailure::invalid_argument(
                "workbench command is empty",
                "set `command` to a helper command, such as `target probe --json`",
            )
            .into();
        }
        let family = tokens[0].to_ascii_lowercase();
        let families = families(&wb.profile);
        if !families.iter().any(|c| c.eq_ignore_ascii_case(&family)) {
            let profile = &wb.profile;
            return ToolFailure::new(
                "CommandNotAllowed",
                format!(
                    "command `{family}` is not available for this profile ({} mode, {} engine, {} target)",
                    profile.mode,
                    profile.engine,
                    profile.target_kind.as_str(),
                ),
                format!(
                    "use one of the available helper commands: {}",
                    families.join(", ")
                ),
            )
            .into();
        }
        if family == "backend" {
            let command = tokens.get(1).map_or("", String::as_str);
            if !BACKEND_COMMANDS.contains(&command) && !HELP_FLAGS.contains(&command) {
                return ToolFailure::new(
                    "CommandNotAllowed",
                    format!("`backend {command}` is not a backend command"),
                    format!("use `backend` with one of: {}", BACKEND_COMMANDS.join(", ")),
                )
                .into();
            }
        }
        if let Some(guard) = StateGuard::of(ctx)
            && names_state(&guard, &tokens)
        {
            return state_failure(&guard, "the command could write to").into();
        }
        if let Some(guard) = GameGuard::of(ctx)
            && guard.helper_changes_game(&tokens)
        {
            return ToolFailure::new("GameReadOnly", guard.refusal(), GAME_FIX).into();
        }
        if !wb.helper.is_file() {
            return ToolFailure::new(
                "HelperMissing",
                format!(
                    "bundled makingrest-wb.exe was not found at {}",
                    wb.helper.display()
                ),
                "reinstall MakingRest, or use `shell` with $env:MAKINGREST_WB",
            )
            .into();
        }
        let helper = wb.helper.to_string_lossy().into_owned();
        let arg_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let mut envs: Vec<(String, String)> = vec![
            ("MAKINGREST_HOME".into(), wb.state_dir.display().to_string()),
            (
                "MAKINGREST_WORKBENCH_DIR".into(),
                wb.workbench_dir.display().to_string(),
            ),
            (
                "MAKINGREST_WORKDIR".into(),
                ctx.workdir.display().to_string(),
            ),
            (
                "MAKINGREST_MODE".into(),
                wb.profile.mode.as_str().to_string(),
            ),
            ("MAKINGREST_WB".into(), helper.clone()),
        ];
        if let Some(root) = &wb.root {
            envs.push(("MAKINGREST_ROOT".into(), root.display().to_string()));
        }
        if let Some(dir) = &ctx.game_dir {
            envs.push(("MAKINGREST_GAME_DIR".into(), dir.display().to_string()));
        }
        if let Some(run_id) = &ctx.run_id {
            envs.push((crate::shell::RUN_ID_ENV.into(), run_id.clone()));
        }
        let mut env_refs: Vec<(&str, Option<&str>)> = envs
            .iter()
            .map(|(k, v)| (k.as_str(), Some(v.as_str())))
            .collect();
        // Without a game, one this process inherited must not reach the helper.
        env_refs.push((GAME_ID_ENV, ctx.game_id.as_deref()));
        let output = match run_program_with_env(
            &helper,
            &arg_refs,
            &env_refs,
            &ctx.workdir,
            ctx.shell_timeout,
            usize::MAX,
            ctx.cancel.as_ref(),
        ) {
            Ok(out) => out,
            Err(e) => {
                return ToolFailure::new(
                    "LaunchFailed",
                    format!("could not run {}: {e}", wb.helper.display()),
                    "check that the working directory exists and that nothing blocks the helper; reinstalling MakingRest restores it",
                )
                .into();
            }
        };
        let stdout = cap_body(
            output.stdout.trim_end(),
            cap,
            &wb.workbench_dir.join("output"),
            &family,
            wb.memory_db.as_deref(),
        );
        let stderr = cap_middle(output.stderr.trim_end(), cap / 2);
        // A command cut short may have done part of its work, so neither is retryable.
        if output.cancelled || output.timed_out {
            let failure = if output.cancelled {
                ToolFailure::new(
                    "Cancelled",
                    format!("workbench `{family}` was stopped before it finished"),
                    "make no more calls; if the run goes on, check what the command did first",
                )
            } else {
                ToolFailure::new(
                    "Timeout",
                    format!(
                        "workbench `{family}` timed out after {:?}",
                        ctx.shell_timeout
                    ),
                    "check what the command did, then run it with less to do, such as a narrower scan",
                )
            };
            return failure
                .with_result("stdout", stdout)
                .with_result("stderr", stderr)
                .into();
        }
        if output.exit_code == Some(0) {
            let mut content = stdout;
            if !stderr.is_empty() {
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str("[stderr]\n");
                content.push_str(&stderr);
            }
            if content.is_empty() {
                content.push_str("(no output)");
            }
            ToolResult::ok(content)
        } else {
            helper_failure(&family, output.exit_code, stdout, stderr)
        }
    }
}

impl Toolbox {
    /// Adds the profile-aware `workbench` helper tool. Its description and allowlist come
    /// from `profile`; the helper context is supplied per call through `ToolContext`.
    pub fn with_workbench(mut self, profile: &ToolProfile) -> Self {
        self.tools.push(Box::new(WorkbenchTool::new(profile)));
        self
    }
}

/// A helper context with a profile; used by tests and the CLI.
pub fn context_for(
    helper: impl Into<PathBuf>,
    state_dir: impl Into<PathBuf>,
    workbench_dir: impl Into<PathBuf>,
    root: Option<PathBuf>,
    profile: ToolProfile,
) -> WorkbenchToolContext {
    WorkbenchToolContext {
        helper: helper.into(),
        state_dir: state_dir.into(),
        workbench_dir: workbench_dir.into(),
        root,
        profile,
        memory_db: None,
    }
}

/// The mode name used by the helper env.
pub fn env_mode(profile: &ToolProfile) -> &'static str {
    match profile.mode {
        Mode::External => "external",
        Mode::Internal => "internal",
        Mode::Dma => "dma",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_wbcore::{ProfileInputs, resolve};
    #[cfg(windows)]
    use std::time::Duration;

    fn profile(mode: Mode) -> ToolProfile {
        resolve(&ProfileInputs {
            mode,
            ..ProfileInputs::default()
        })
    }

    fn fake_helper(dir: &std::path::Path, body: &str) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join("fake-wb.bat");
            std::fs::write(&path, format!("@echo off\r\n{body}\r\n")).unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            let path = dir.join("fake-wb.sh");
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
            }
            path
        }
    }

    #[test]
    fn commands_split_with_quotes_and_reject_unterminated_quotes() {
        assert_eq!(
            split_command("mem scan --name \"hello world\" --root process").unwrap(),
            vec!["mem", "scan", "--name", "hello world", "--root", "process"]
        );
        assert_eq!(
            split_command("build --out 'my cheat.dll'").unwrap(),
            vec!["build", "--out", "my cheat.dll"]
        );
        assert_eq!(
            split_command(r#"re_evidence --grep "a \"quoted\" word""#).unwrap(),
            vec!["re_evidence", "--grep", "a \"quoted\" word"]
        );
        assert_eq!(
            split_command(r#"target probe --path C:\Games\Demo\game.exe"#).unwrap(),
            vec!["target", "probe", "--path", r#"C:\Games\Demo\game.exe"#]
        );
        assert_eq!(
            split_command(r#"target probe --path "C:\Games\Demo\game.exe""#).unwrap(),
            vec!["target", "probe", "--path", r#"C:\Games\Demo\game.exe"#]
        );
        assert_eq!(
            split_command(r#"dump import --path \\server\share\dump.json"#).unwrap(),
            vec!["dump", "import", "--path", r#"\\server\share\dump.json"#]
        );
        assert!(split_command("mem scan \"unterminated").is_err());
        assert!(split_command("   ").unwrap().is_empty());
    }

    #[test]
    fn the_description_follows_the_mode_and_not_the_target() {
        let dma = describe(&profile(Mode::Dma));
        assert!(dma.contains("dma mode"), "{dma}");
        assert!(dma.contains("agent"), "{dma}");
        assert!(dma.contains("dma"), "{dma}");
        let external = describe(&profile(Mode::External));
        assert!(external.contains("external mode"), "{external}");
        assert!(
            external.contains("authorized local application"),
            "{external}"
        );
        assert!(!external.contains("working cheat"), "{external}");
        assert!(external.contains("Do not use web research"), "{external}");
        assert!(external.contains("mem"), "{external}");
        assert!(!external.contains("agent"), "{external}");
        let mut known = resolve(&ProfileInputs {
            mode: Mode::External,
            engine: Some(makingrest_wbcore::EngineFamily::DotNet),
            anti_cheat: Some(makingrest_wbcore::AntiCheatClass::Kernel),
            menu_template: true,
            visual_goal: true,
            ..ProfileInputs::default()
        });
        assert_eq!(describe(&known), external);
        // A profile stored by an older version names fewer analysis tools.
        known.re_tools.clear();
        assert_eq!(describe(&known), external);
    }

    #[test]
    fn the_description_names_the_analysis_tool_for_signature_checks() {
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            let text = describe(&profile(mode));
            for expected in [
                "To check a signature in a local binary, call `re_search` kind `bytes` directly",
                "`static sig make` only to store a signature",
            ] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
            for removed in ["disasm", "xrefs"] {
                assert!(!text.contains(removed), "still names {removed}: {text}");
            }
        }
    }

    #[test]
    fn the_schema_stays_small_and_explains_large_results() {
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            let profile = profile(mode);
            let text = describe(&profile);
            for expected in [
                families(&profile).join(", ").as_str(),
                "over 4K go to a file",
                "`path`, first 10 `entries`, and total `count`",
                "`result_handle` with `re_evidence_query`",
                "`--cap 16K`",
                "`mem scan --type u32 --value 100 --root process`",
            ] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
            let spec = WorkbenchTool::new(&profile).spec();
            let size = spec.name.len() + spec.description.len() + spec.parameters.to_string().len();
            // About 250 tokens at four characters each.
            assert!(size <= 1000, "{mode}: {size} characters");
        }
    }

    #[test]
    fn the_tool_rejects_commands_outside_the_profile_and_missing_context() {
        let dir = tempfile::tempdir().unwrap();
        let helper = fake_helper(dir.path(), "echo ok");
        let profile = profile(Mode::External);
        let tools = Toolbox::standard().with_workbench(&profile);
        assert!(tools.names().contains(&"workbench"));
        let mut ctx = ToolContext::new(dir.path());
        // No workbench context yet.
        let out = tools.call(&ctx, "workbench", r#"{"command": "target probe --json"}"#);
        assert!(!out.ok);
        assert!(out.content.contains("not configured"), "{}", out.content);
        ctx.workbench = Some(WorkbenchToolContext {
            helper,
            state_dir: dir.path().to_path_buf(),
            workbench_dir: dir.path().join("wb"),
            root: None,
            profile,
            memory_db: None,
        });
        let out = tools.call(&ctx, "workbench", r#"{"command": "dma probe"}"#);
        assert!(!out.ok);
        assert!(out.content.contains("dma"), "{}", out.content);
        assert!(
            out.content.contains("not available for this profile"),
            "{}",
            out.content
        );
        assert!(out.content.contains("mem"), "{}", out.content);
        let out = tools.call(&ctx, "workbench", r#"{"command": "target probe --json"}"#);
        assert!(out.ok, "{}", out.content);
        assert!(out.content.contains("ok"), "{}", out.content);
    }

    #[test]
    fn backend_commands_run_in_external_mode_and_unknown_ones_are_denied() {
        let dir = tempfile::tempdir().unwrap();
        let helper = fake_helper(dir.path(), "echo ran");
        let known = [
            "backend status",
            "backend probe --provider process",
            "backend select configured_bridge",
            "backend start",
            "backend configure --executable C:\\bridge\\bridge.exe --arg --device --arg 0",
            "backend probe configured_bridge",
            "backend --help",
            "backend -h",
            "backend configure --help",
        ];
        let unknown = [
            "backend",
            "backend stop",
            "backend --version",
            "backend Select process",
            "backend \"status start\"",
        ];
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            let profile = profile(mode);
            let external = mode == Mode::External;
            assert_eq!(describe(&profile).contains("backend"), external, "{mode}");
            let tools = Toolbox::standard().with_workbench(&profile);
            let mut ctx = ToolContext::new(dir.path());
            ctx.workbench = Some(context_for(
                &helper,
                dir.path(),
                dir.path().join("wb"),
                None,
                profile,
            ));
            let run = |command: &str| {
                tools.call(&ctx, "workbench", &json!({"command": command}).to_string())
            };
            for command in known {
                let out = run(command);
                if external {
                    assert!(out.ok && out.content.contains("ran"), "{}", out.content);
                } else {
                    crate::failure::check::error(&out, "CommandNotAllowed", false);
                    assert!(
                        out.content.contains("not available for this profile"),
                        "{}",
                        out.content
                    );
                }
            }
            for command in unknown {
                crate::failure::check::error(&run(command), "CommandNotAllowed", false);
            }
        }
    }

    #[test]
    fn a_stored_profile_allows_only_the_helpers_this_version_has() {
        let dir = tempfile::tempdir().unwrap();
        let helper = fake_helper(dir.path(), "echo ok");
        let stored: Vec<ToolProfile> = serde_json::from_str(include_str!(
            "../../makingrest-wbcore/tests/fixtures/stored_profiles_2_0_7.json"
        ))
        .unwrap();
        for stored in stored {
            let current = profile(stored.mode);
            assert_eq!(describe(&stored), describe(&current));
            let tools = Toolbox::standard().with_workbench(&stored);
            let mut ctx = ToolContext::new(dir.path());
            ctx.workbench = Some(context_for(
                &helper,
                dir.path(),
                dir.path().join("wb"),
                None,
                stored,
            ));
            for (family, command) in [
                ("ce", r#"{"command": "ce status"}"#),
                ("mem", r#"{"command": "mem regions"}"#),
                ("target", r#"{"command": "target probe --json"}"#),
            ] {
                let allowed = current.helper_commands.iter().any(|c| c == family);
                let out = tools.call(&ctx, "workbench", command);
                assert_eq!(out.ok, allowed, "{family}: {}", out.content);
                assert_eq!(
                    out.content.contains("CommandNotAllowed"),
                    !allowed,
                    "{family}: {}",
                    out.content
                );
            }
        }
    }

    /// Calls the tool with a helper that prints `body` and its arguments to stderr.
    #[cfg(windows)]
    fn call_printing(dir: &Path, body: &str, command: &str) -> ToolResult {
        std::fs::write(dir.join("body.txt"), body).unwrap();
        let profile = profile(Mode::External);
        let tools = Toolbox::standard().with_workbench(&profile);
        let mut ctx = ToolContext::new(dir);
        ctx.workbench = Some(WorkbenchToolContext {
            helper: fake_helper(dir, "type body.txt\r\necho %* > args.txt"),
            state_dir: dir.to_path_buf(),
            workbench_dir: dir.join("run").join("workbench"),
            root: None,
            profile,
            memory_db: None,
        });
        tools.call(&ctx, "workbench", &json!({"command": command}).to_string())
    }

    #[test]
    fn the_helper_is_not_told_to_write_into_the_state_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let work = dir.path().join("work");
        std::fs::create_dir_all(state.join("runs/r")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(state.join("goals.db"), "keep").unwrap();
        let profile = profile(Mode::External);
        let tools = Toolbox::standard().with_workbench(&profile);
        let mut ctx = ToolContext::new(&work);
        ctx.workbench = Some(WorkbenchToolContext {
            helper: fake_helper(dir.path(), "echo ran"),
            state_dir: state.clone(),
            workbench_dir: state.join("runs/r/workbench"),
            root: None,
            profile,
            memory_db: None,
        });
        let run = |command: String| {
            tools.call(&ctx, "workbench", &json!({"command": command}).to_string())
        };
        let goals = state.join("goals.db").display().to_string();
        for command in [
            format!("db export --out '{goals}'"),
            format!("db export '--out={goals}'"),
            "db export --out ../state/goals.db".into(),
        ] {
            crate::failure::check::error(&run(command), "StateProtected", false);
        }
        // An export elsewhere, and reading a file from there, still run.
        for command in [
            "db export --out facts.jsonl".to_string(),
            format!("db import --file '{goals}'"),
        ] {
            let out = run(command);
            assert!(out.ok && out.content.contains("ran"), "{}", out.content);
        }
        assert_eq!(std::fs::read_to_string(&goals).unwrap(), "keep");
    }

    #[test]
    fn layout_and_reconcile_inputs_are_read_from_protected_folders_and_outputs_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let [state, game, work] = ["state", "game", "work"].map(|name| dir.path().join(name));
        for folder in [&state, &game, &work] {
            std::fs::create_dir_all(folder.join("data")).unwrap();
        }
        let profile = profile(Mode::External);
        let tools = Toolbox::standard().with_workbench(&profile);
        let mut ctx = ToolContext::new(&work);
        ctx.game_dir = Some(game.clone());
        ctx.workbench = Some(context_for(
            fake_helper(dir.path(), "echo ran"),
            &state,
            state.join("runs/r/workbench"),
            None,
            profile,
        ));
        let run =
            |command: &str| tools.call(&ctx, "workbench", &json!({"command": command}).to_string());
        for (folder, code) in [(&state, "StateProtected"), (&game, "GameReadOnly")] {
            let path = folder.join("data").display().to_string();
            let forms = |flag: &str| [format!("{flag} '{path}'"), format!("'{flag}={path}'")];
            for (command, flag) in [
                ("mem object", "--layout"),
                ("db reconcile", "--from-artifacts"),
                ("db reconcile", "--to-artifacts"),
                ("db reconcile", "--from-models"),
                ("db reconcile", "--to-models"),
                ("db reconcile", "--from-offsets"),
                ("db reconcile", "--to-offsets"),
            ] {
                for input in forms(flag) {
                    let read = format!("{command} {input}");
                    let out = run(&read);
                    assert!(
                        out.ok && out.content.contains("ran"),
                        "{read}: {}",
                        out.content
                    );
                    // Reading from there does not let the same command write there.
                    for output in forms("--out") {
                        let out = run(&format!("{read} {output}"));
                        crate::failure::check::error(&out, code, false);
                    }
                }
            }
            for output in forms("--out") {
                let out = run(&format!("db export {output}"));
                crate::failure::check::error(&out, code, false);
            }
        }
    }

    #[cfg(windows)]
    fn regions_body(count: usize) -> String {
        let regions: Vec<Value> = (0..count)
            .map(|i| json!({"base": i * 4096, "size": 4096, "protect": "rw"}))
            .collect();
        serde_json::to_string_pretty(&json!({
            "ok": true, "pid": 42, "root": {"kind": "process"}, "count": count, "regions": regions,
        }))
        .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_long_region_list_goes_to_a_file_with_a_parseable_preview() {
        let dir = tempfile::tempdir().unwrap();
        let body = regions_body(2000);
        let out = call_printing(dir.path(), &body, "mem regions --pid 42");
        assert!(out.ok, "{}", out.content);
        assert!(out.content.len() <= DEFAULT_WORKBENCH_CAP);
        let preview: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(preview["ok"], true);
        assert_eq!(preview["pid"], 42);
        assert_eq!(preview["overflow"], true);
        assert_eq!(preview["entries_key"], "regions");
        assert_eq!(preview["count"], 2000);
        assert_eq!(preview["body_bytes"], body.len());
        let whole: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            preview["entries"].as_array().unwrap()[..],
            whole["regions"].as_array().unwrap()[..10]
        );
        let path = PathBuf::from(preview["path"].as_str().unwrap());
        assert!(path.starts_with(dir.path().join("run").join("workbench")));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // A second overflow does not replace the first file.
        let again = call_printing(dir.path(), &body, "mem regions --pid 42");
        let again: Value = serde_json::from_str(&again.content).unwrap();
        assert_ne!(again["path"], preview["path"]);
    }

    #[cfg(windows)]
    #[test]
    fn the_workbench_cap_defaults_to_4k_and_is_not_passed_to_the_helper() {
        let dir = tempfile::tempdir().unwrap();
        let fits = "x".repeat(DEFAULT_WORKBENCH_CAP);
        assert_eq!(
            call_printing(dir.path(), &fits, "mem regions").content,
            fits
        );
        let over = "x".repeat(DEFAULT_WORKBENCH_CAP + 1);
        let out = call_printing(dir.path(), &over, "mem regions");
        assert!(out.content.contains("\"overflow\":true"), "{}", out.content);

        for command in [
            "mem regions --cap 8K --pid 1",
            "mem --cap=8192 regions --pid 1",
        ] {
            let out = call_printing(dir.path(), &over, command);
            assert_eq!(out.content, over, "{command}");
            let args = std::fs::read_to_string(dir.path().join("args.txt")).unwrap();
            assert_eq!(args.trim(), "mem regions --pid 1");
        }
        let out = call_printing(dir.path(), &regions_body(20), "mem regions --cap 512");
        assert!(out.content.contains("\"count\":20"), "{}", out.content);
        for command in ["mem regions --cap", "mem regions --cap lots"] {
            let out = call_printing(dir.path(), &fits, command);
            assert!(!out.ok, "{command}: {}", out.content);
        }
    }

    #[cfg(feature = "re")]
    #[test]
    fn a_saved_body_is_queried_by_handle() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("memory.db");
        let body = regions_body(2000);
        let out = cap_body(&body, 4096, &dir.path().join("out"), "mem", Some(&db));
        assert!(out.len() <= 4096);
        let preview: Value = serde_json::from_str(&out).unwrap();
        let handle = preview["result_handle"].as_str().unwrap();
        let mut cfg = makingrest_re::ReConfig::new(dir.path().join("re"));
        cfg.memory_db = Some(db);
        let whole: Value = serde_json::from_str(&body).unwrap();
        let wanted = &whole["regions"][1500];
        let (key, value) = wanted
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, v)| v.is_string() || v.is_number())
            .unwrap();
        let answer = makingrest_re::ReToolkit::new(cfg).call(
            "re_evidence_query",
            &json!({"handle": handle, "path": "regions[*]", "where": [{"path": key, "eq": value}]}),
            dir.path(),
            &|| false,
        );
        assert!(answer.ok, "{}", answer.content);
        let answer: Value = serde_json::from_str(&answer.content).unwrap();
        assert_eq!(answer["scanned"], 2000);
        assert_eq!(answer["source"]["tool"], "workbench mem");
        assert!(answer["total"].as_u64().unwrap() >= 1);

        // A body that cannot be listed is still saved, and the preview says why.
        let out = cap_body(
            &body,
            4096,
            &dir.path().join("out"),
            "mem",
            Some(dir.path()),
        );
        let preview: Value = serde_json::from_str(&out).unwrap();
        assert!(preview["path"].is_string() && preview["index_error"].is_string());
    }

    #[test]
    fn previews_cover_nested_lists_text_and_unsaved_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let preview = |body: &str, dir: &Path| -> Value {
            serde_json::from_str(&cap_body(body, 512, dir, "mem", None)).unwrap()
        };
        let changes: Vec<Value> = (0..300).map(|i| json!({"address": i})).collect();
        let nested = preview(
            &json!({"ok": true, "tags": ["a"], "result": {"changes": changes}}).to_string(),
            dir.path(),
        );
        assert_eq!(nested["entries_key"], "result.changes");
        assert_eq!(nested["count"], 300);
        assert_eq!(nested["entries"].as_array().unwrap().len(), 10);

        let log: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let body = json!({
            "ok": false, "code": "BuildFailed", "message": log, "fix": "check the build spec",
            "retryable": false,
        })
        .to_string();
        let failed = preview(&body, dir.path());
        assert_eq!(failed["ok"], false);
        assert_eq!(failed["code"], "BuildFailed");
        assert_eq!(failed["fix"], "check the build spec");
        assert_eq!(failed["retryable"], false);
        let message = failed["message"].as_str().unwrap();
        assert!(message.starts_with("line 0\n"), "{message}");
        assert_eq!(message.chars().count(), PREVIEW_CHARS);
        assert_eq!(failed["entries_key"], "message");
        assert_eq!(failed["count"], 500);
        assert_eq!(failed["entries"][9], "line 9");
        let saved = std::fs::read_to_string(failed["path"].as_str().unwrap()).unwrap();
        assert_eq!(saved, body);

        let text = preview(&log, dir.path());
        assert_eq!(text["entries_key"], "lines");
        assert_eq!(text["count"], 500);
        assert!(text["path"].as_str().unwrap().ends_with(".txt"));

        let huge = vec![json!("y".repeat(6000)); 12];
        let huge = preview(&json!({"items": huge}).to_string(), dir.path());
        assert_eq!(huge["count"], 12);
        assert_eq!(huge["entries"].as_array().unwrap().len(), 2);

        let blocked = dir.path().join("file");
        std::fs::write(&blocked, "").unwrap();
        let unsaved = preview(&log, &blocked);
        assert!(unsaved["path"].is_null());
        assert!(unsaved["path_error"].is_string());
        assert_eq!(unsaved["count"], 500);
    }

    #[cfg(windows)]
    #[test]
    fn the_helper_receives_env_and_arguments_and_failures_report_code() {
        let dir = tempfile::tempdir().unwrap();
        let helper = fake_helper(
            dir.path(),
            "echo mode=%MAKINGREST_MODE% args=%* & exit /b 0",
        );
        let profile = profile(Mode::Internal);
        let tools = Toolbox::standard().with_workbench(&profile);
        let mut ctx = ToolContext::new(dir.path());
        ctx.workbench = Some(WorkbenchToolContext {
            helper,
            state_dir: dir.path().join("state"),
            workbench_dir: dir.path().join("wb"),
            root: None,
            profile: profile.clone(),
            memory_db: None,
        });
        let out = tools.call(
            &ctx,
            "workbench",
            r#"{"command": "mem scan --name \"two words\" --root process"}"#,
        );
        assert!(out.ok, "{}", out.content);
        assert!(out.content.contains("mode=internal"), "{}", out.content);
        assert!(
            out.content.contains("--name \"two words\""),
            "{}",
            out.content
        );

        let failing = fake_helper(dir.path(), "echo bad thing 1>&2 & exit /b 3");
        let mut ctx2 = ToolContext::new(dir.path());
        ctx2.workbench = Some(WorkbenchToolContext {
            helper: failing,
            state_dir: dir.path().to_path_buf(),
            workbench_dir: dir.path().join("wb"),
            root: None,
            profile,
            memory_db: None,
        });
        let out = tools.call(&ctx2, "workbench", r#"{"command": "target probe"}"#);
        assert!(!out.ok, "{}", out.content);
        assert!(
            out.content.contains("exited with code Some(3)"),
            "{}",
            out.content
        );
        assert!(out.content.contains("bad thing"), "{}", out.content);
    }

    #[cfg(windows)]
    #[test]
    fn each_call_carries_its_own_game_id_and_none_clears_an_inherited_one() {
        const TEST: &str =
            "workbench::tests::each_call_carries_its_own_game_id_and_none_clears_an_inherited_one";
        // Runs again in a process that has the variable set, so there is one to inherit.
        if std::env::var(GAME_ID_ENV).as_deref() != Ok("inherited") {
            let again = std::process::Command::new(std::env::current_exe().unwrap())
                .args([TEST, "--exact", "--nocapture"])
                .env(GAME_ID_ENV, "inherited")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&again.stdout);
            assert!(again.status.success(), "{said}");
            assert!(said.contains("1 passed"), "{said}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let profile = profile(Mode::External);
        let tools = Toolbox::standard().with_workbench(&profile);
        let mut ctx = ToolContext::new(dir.path());
        ctx.workbench = Some(context_for(
            fake_helper(dir.path(), "echo game=[%MAKINGREST_GAME_ID%]"),
            dir.path().join("state"),
            dir.path().join("wb"),
            None,
            profile,
        ));
        for (game_id, expected) in [
            (Some("game-a"), "game=[game-a]"),
            (Some("game-b"), "game=[game-b]"),
            (None, "game=[]"),
        ] {
            ctx.game_id = game_id.map(str::to_string);
            let out = tools.call(&ctx, "workbench", r#"{"command": "target probe"}"#);
            assert!(out.ok, "{}", out.content);
            assert_eq!(out.content.trim(), expected);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_slow_helper_is_cut_at_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let helper = fake_helper(dir.path(), "ping -n 5 127.0.0.1 >nul");
        let profile = profile(Mode::External);
        let tools = Toolbox::standard().with_workbench(&profile);
        let mut ctx = ToolContext::new(dir.path());
        ctx.shell_timeout = Duration::from_millis(200);
        ctx.workbench = Some(WorkbenchToolContext {
            helper,
            state_dir: dir.path().to_path_buf(),
            workbench_dir: dir.path().join("wb"),
            root: None,
            profile,
            memory_db: None,
        });
        let out = tools.call(&ctx, "workbench", r#"{"command": "target probe"}"#);
        assert!(!out.ok, "{}", out.content);
        assert!(out.content.contains("timed out"), "{}", out.content);
    }
}
