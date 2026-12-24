//! The profile-aware `workbench` tool: one helper runner whose allowed command families
//! and guidance come from the run's `ToolProfile`.
//!
//! `shell` stays available for scripts, quoting, and raw fallback. This tool runs the
//! bundled `makingrest-wb.exe` directly (no PATH lookup), rejects command families the
//! profile does not allow, and applies the same timeout, cancel, and output cap as
//! `shell`.

use crate::{
    Tool, ToolContext, ToolResult, Toolbox, object_schema, shell::run_program, string_arg,
};
use makingrest_models::ToolSpec;
use makingrest_wbcore::{Mode, ToolProfile};
use serde_json::{Value, json};
use std::path::PathBuf;

/// What the tool needs to run helper commands for one run. Filled by the CLI after the
/// workbench environment is prepared; tests inject a fake helper path.
#[derive(Debug, Clone)]
pub struct WorkbenchToolContext {
    pub helper: PathBuf,
    pub state_dir: PathBuf,
    pub workbench_dir: PathBuf,
    pub root: Option<PathBuf>,
    pub profile: ToolProfile,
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

/// Splits a helper command into arguments with shell-like single and double quoting.
/// Backslash escapes the next character inside double quotes and outside quotes.
pub fn split_command(line: &str) -> Result<Vec<String>, String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if q == '"' && c == '\\' {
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
                if let Some(next) = chars.next() {
                    current.push(next);
                }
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

/// The tool description for one profile: allowed command families plus the mode and
/// engine recipes.
pub fn describe(profile: &ToolProfile) -> String {
    let mut text = format!(
        "Run one bundled workbench helper command (makingrest-wb.exe) for this run's profile: {} mode, {} engine, {} target, anti-cheat {}, {} analysis tools. Argument quoting is shell-like (`\"two words\"` or `'two words'`). Allowed command families: {}. ",
        profile.mode,
        profile.engine,
        profile.target_kind.as_str(),
        profile.anti_cheat,
        profile.re_tools.len(),
        profile.helper_commands.join(", "),
    );
    let notes = profile.notes.join(" ");
    text.push_str(&clip_chars(&notes, 900));
    text.push_str(" To read code in a local binary, drop the `static` workbench call and call the analysis tool directly: for `static disasm` use `re_decompile` with view `assembly`; for `static xrefs` use `re_decompile` with view `callers`; to check a byte signature use `re_search` with kind `bytes`. Keep `static sig make` only to store a signature in the binary database.");
    text.push_str(" Example: `mem scan --type u32 --value 100 --root process`. Use `shell` for files, scripts, and raw helper fallback.");
    text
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
                        "description": "The helper arguments without the program name, for example `target probe --json` or `mem scan --type u32 --value 100 --root process`."
                    }
                }),
                &["command"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let command = match string_arg(args, "command") {
            Ok(c) => c.trim(),
            Err(e) => return ToolResult::error(e),
        };
        let Some(wb) = &ctx.workbench else {
            return ToolResult::error(
                "the workbench helper is not configured for this run (`--no-workbench` or workbench disabled)",
            );
        };
        let tokens = match split_command(command) {
            Ok(t) if !t.is_empty() => t,
            Ok(_) => return ToolResult::error("workbench command is empty"),
            Err(e) => return ToolResult::error(e),
        };
        let family = tokens[0].to_ascii_lowercase();
        let allowed = wb
            .profile
            .helper_commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&family));
        if !allowed {
            let profile = &wb.profile;
            return ToolResult::error(format!(
                "command `{family}` is not available for this profile ({} mode, {} engine, {} target). Available helper commands: {}",
                profile.mode,
                profile.engine,
                profile.target_kind.as_str(),
                profile.helper_commands.join(", ")
            ));
        }
        if !wb.helper.is_file() {
            return ToolResult::error(format!(
                "bundled makingrest-wb.exe was not found at {}. Reinstall MakingRest, or use `shell` with $env:MAKINGREST_WB",
                wb.helper.display()
            ));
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
        let env_refs: Vec<(&str, &str)> =
            envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let output = match run_program(
            &helper,
            &arg_refs,
            &env_refs,
            &ctx.workdir,
            ctx.shell_timeout,
            ctx.output_cap,
            ctx.cancel.as_ref(),
        ) {
            Ok(out) => out,
            Err(e) => {
                return ToolResult::error(format!("could not run {}: {e}", wb.helper.display()));
            }
        };
        let cap = ctx.output_cap.max(512);
        let stdout = cap_middle(output.stdout.trim_end(), cap);
        let stderr = cap_middle(output.stderr.trim_end(), cap / 2);
        if output.cancelled {
            return ToolResult::error(format!(
                "workbench `{family}` was stopped before it finished\nstdout:\n{stdout}\nstderr:\n{stderr}"
            ));
        }
        if output.timed_out {
            return ToolResult::error(format!(
                "workbench `{family}` timed out after {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                ctx.shell_timeout
            ));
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
            ToolResult::error(format!(
                "workbench `{family}` exited with code {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                output.exit_code
            ))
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
        assert!(split_command("mem scan \"unterminated").is_err());
        assert!(split_command("   ").unwrap().is_empty());
    }

    #[test]
    fn the_description_follows_the_profile() {
        let dma = describe(&profile(Mode::Dma));
        assert!(dma.contains("dma mode"), "{dma}");
        assert!(dma.contains("agent"), "{dma}");
        assert!(dma.contains("dma"), "{dma}");
        let external = describe(&profile(Mode::External));
        assert!(external.contains("external mode"), "{external}");
        assert!(external.contains("ce"), "{external}");
        assert!(!external.contains("agent"), "{external}");
        let dotnet = describe(&resolve(&ProfileInputs {
            mode: Mode::External,
            engine: Some(makingrest_wbcore::EngineFamily::DotNet),
            ..ProfileInputs::default()
        }));
        assert!(dotnet.contains("dotnet"), "{dotnet}");
        assert!(
            dotnet.contains("dnSpyEx") || dotnet.contains("C#"),
            "{dotnet}"
        );
    }

    #[test]
    fn the_description_names_the_analysis_tool_for_each_static_command() {
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            let text = describe(&profile(mode));
            for expected in [
                "drop the `static` workbench call",
                "for `static disasm` use `re_decompile` with view `assembly`",
                "for `static xrefs` use `re_decompile` with view `callers`",
                "to check a byte signature use `re_search` with kind `bytes`",
            ] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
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
        });
        let out = tools.call(&ctx, "workbench", r#"{"command": "dma probe"}"#);
        assert!(!out.ok);
        assert!(out.content.contains("dma"), "{}", out.content);
        assert!(
            out.content.contains("not available for this profile"),
            "{}",
            out.content
        );
        assert!(out.content.contains("ce"), "{}", out.content);
        let out = tools.call(&ctx, "workbench", r#"{"command": "target probe --json"}"#);
        assert!(out.ok, "{}", out.content);
        assert!(out.content.contains("ok"), "{}", out.content);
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
        });
        let out = tools.call(&ctx, "workbench", r#"{"command": "target probe"}"#);
        assert!(!out.ok, "{}", out.content);
        assert!(out.content.contains("timed out"), "{}", out.content);
    }
}
