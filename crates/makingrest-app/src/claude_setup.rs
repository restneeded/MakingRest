//! The "Claude Code (local)" card in Settings: whether Claude Code is installed and signed
//! in, with any kind of account, and opening a terminal that installs it or signs in.
//!
//! The window asks for one of two steps by name. What each one runs is fixed here, and the
//! person sees and answers it in the terminal: MakingRest does not read what is typed or
//! printed there. Signing in is Claude Code's own command and its own page in the browser.

use makingrest_models::claude_cli::{self, ClaudeStatus};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStep {
    /// Installs or updates Claude Code, then signs in when nobody is.
    Install,
    SignIn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeSetup {
    #[serde(flatten)]
    pub status: ClaudeStatus,
    /// Whether the terminal that was opened is still there.
    pub working: bool,
}

#[derive(Default)]
pub struct ClaudeSetupState {
    terminal: Mutex<Option<Child>>,
    /// Whether it was ready when last asked.
    ready: Mutex<Option<bool>>,
}

impl ClaudeSetupState {
    /// Where setup stands, and whether that changed which models can be used.
    pub fn status(&self) -> (ClaudeSetup, bool) {
        self.with(claude_cli::status())
    }

    fn with(&self, status: ClaudeStatus) -> (ClaudeSetup, bool) {
        let now = Some(status.ready());
        let before = std::mem::replace(
            &mut *self.ready.lock().unwrap_or_else(|e| e.into_inner()),
            now,
        );
        let working = running(&mut self.terminal.lock().unwrap_or_else(|e| e.into_inner()));
        (ClaudeSetup { status, working }, before != now)
    }

    pub fn open(&self, step: SetupStep) -> Result<(), String> {
        let mut terminal = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
        if running(&mut terminal) {
            return Err("The setup terminal is already open. Finish there first.".into());
        }
        let program = claude_cli::find();
        if step == SetupStep::SignIn && program.is_none() {
            return Err("Claude Code is not installed yet.".into());
        }
        *terminal = Some(open_terminal(step, program.as_deref())?);
        Ok(())
    }
}

fn running(terminal: &mut Option<Child>) -> bool {
    let open = terminal
        .as_mut()
        .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
    if !open {
        *terminal = None;
    }
    open
}

/// Models to offer once Claude Code is ready, and `None` before that.
pub fn models(status: &ClaudeStatus) -> Option<&'static [(&'static str, &'static str)]> {
    status.ready().then_some(makingrest_models::CLAUDE_ALIASES)
}

/// The variable the terminal reads the program's path from, so that no path is ever part
/// of a command line.
#[cfg(windows)]
const PROGRAM_VAR: &str = "MAKINGREST_CLAUDE_PROGRAM";

#[cfg(windows)]
fn script(step: SetupStep) -> String {
    const WAIT: &str = "Write-Host ''; Read-Host 'Press Enter to close this window'";
    match step {
        SetupStep::SignIn => format!(
            "Write-Host 'Signing in to Claude Code'; \
             & $env:{PROGRAM_VAR} auth login; \
             if ($LASTEXITCODE -eq 0) {{ exit }}; {WAIT}"
        ),
        SetupStep::Install => format!(
            "Write-Host 'Installing Claude Code from https://claude.ai/install.ps1'; \
             {}; \
             $claude = Join-Path $env:USERPROFILE '.local\\bin\\claude.exe'; \
             if (Test-Path $claude) {{ \
             & $claude auth status | Out-Null; \
             if ($LASTEXITCODE -ne 0) {{ & $claude auth login }}; \
             if ($LASTEXITCODE -eq 0) {{ exit }} }}; {WAIT}",
            claude_cli::INSTALL_COMMAND_WINDOWS
        ),
    }
}

#[cfg(windows)]
fn open_terminal(step: SetupStep, program: Option<&Path>) -> Result<Child, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let shell = Path::new(&system).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let mut command = Command::new(shell);
    command
        .args(["-NoLogo", "-NoProfile", "-Command", &script(step)])
        .creation_flags(CREATE_NEW_CONSOLE);
    if let Some(program) = program {
        command.env(PROGRAM_VAR, program);
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        command.current_dir(home);
    }
    claude_cli::without_session_marks(&mut command);
    command
        .spawn()
        .map_err(|e| format!("Could not open a terminal: {e}."))
}

#[cfg(not(windows))]
fn script(step: SetupStep, program: Option<&Path>) -> String {
    const WAIT: &str = "echo; printf 'Press Enter to close'; read -r _";
    match step {
        SetupStep::SignIn => {
            let program = program.unwrap_or(Path::new("claude")).to_string_lossy();
            let quoted = format!("'{}'", program.replace('\'', r"'\''"));
            format!("{quoted} auth login || {{ {WAIT}; }}")
        }
        SetupStep::Install => format!(
            "{}; claude=\"$HOME/.local/bin/claude\"; \
             \"$claude\" auth status >/dev/null 2>&1 || \"$claude\" auth login || {{ {WAIT}; }}",
            claude_cli::INSTALL_COMMAND_UNIX
        ),
    }
}

#[cfg(target_os = "macos")]
fn open_terminal(step: SetupStep, program: Option<&Path>) -> Result<Child, String> {
    // The script is an argument and not part of the AppleScript.
    Command::new("/usr/bin/osascript")
        .args(["-e", "on run argv"])
        .args([
            "-e",
            "tell application \"Terminal\" to do script (item 1 of argv)",
        ])
        .args(["-e", "tell application \"Terminal\" to activate"])
        .args(["-e", "end run"])
        .arg(script(step, program))
        .spawn()
        .map_err(|e| format!("Could not open a terminal: {e}."))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_terminal(step: SetupStep, program: Option<&Path>) -> Result<Child, String> {
    let script = script(step, program);
    for (terminal, flag) in [
        ("x-terminal-emulator", "-e"),
        ("gnome-terminal", "--"),
        ("konsole", "-e"),
        ("xterm", "-e"),
    ] {
        let mut command = Command::new(terminal);
        command.args([flag, "sh", "-c", &script]);
        claude_cli::without_session_marks(&mut command);
        if let Ok(child) = command.spawn() {
            return Ok(child);
        }
    }
    let by_hand = match step {
        SetupStep::Install => claude_cli::INSTALL_COMMAND_UNIX,
        SetupStep::SignIn => "claude auth login",
    };
    Err(format!(
        "No terminal could be opened. Run this in one: {by_hand}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_models::claude_cli::{ClaudeAccount, ClaudeState};

    fn status(state: ClaudeState) -> ClaudeStatus {
        ClaudeStatus {
            state,
            version: Some("2.1.358".into()),
            plan: None,
            account: (state == ClaudeState::Ready).then_some(ClaudeAccount::ApiKey),
        }
    }

    #[test]
    fn models_are_offered_only_once_it_is_ready() {
        for state in [
            ClaudeState::NotInstalled,
            ClaudeState::NotSignedIn,
            ClaudeState::Unknown,
        ] {
            assert!(models(&status(state)).is_none(), "{state:?}");
        }
        for account in [
            ClaudeAccount::Plan,
            ClaudeAccount::ApiKey,
            ClaudeAccount::Bedrock,
            ClaudeAccount::Vertex,
            ClaudeAccount::Foundry,
            ClaudeAccount::Other,
        ] {
            let ready = ClaudeStatus {
                account: Some(account),
                ..status(ClaudeState::Ready)
            };
            let ready = models(&ready).unwrap();
            assert_eq!(ready[0].0, "opus", "{account:?}");
            assert!(ready.iter().any(|(id, _)| *id == "sonnet"));
        }
    }

    #[test]
    fn a_change_in_readiness_is_said_once() {
        let state = ClaudeSetupState::default();
        assert!(state.with(status(ClaudeState::NotSignedIn)).1);
        assert!(!state.with(status(ClaudeState::NotSignedIn)).1);
        let (setup, changed) = state.with(status(ClaudeState::Ready));
        assert!(changed && !setup.working);
        assert!(!state.with(status(ClaudeState::Ready)).1);
        assert_eq!(
            serde_json::to_value(&setup).unwrap(),
            serde_json::json!({"state": "ready", "version": "2.1.358", "plan": null, "account": "api_key", "working": false})
        );
    }

    #[test]
    fn only_the_two_steps_can_be_asked_for() {
        let step = |text: &str| serde_json::from_str::<SetupStep>(text);
        assert_eq!(step("\"install\"").unwrap(), SetupStep::Install);
        assert_eq!(step("\"sign_in\"").unwrap(), SetupStep::SignIn);
        assert!(step("\"calc.exe\"").is_err());
    }

    /// PowerShell reads both scripts without a mistake, and runs neither.
    #[cfg(windows)]
    #[test]
    fn the_terminal_scripts_are_well_formed() {
        for step in [SetupStep::Install, SetupStep::SignIn] {
            let done = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-Command",
                    "$null = [scriptblock]::Create($env:MAKINGREST_TEST_SCRIPT)",
                ])
                .env("MAKINGREST_TEST_SCRIPT", script(step))
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stderr);
            assert!(done.status.success() && said.is_empty(), "{said}");
        }
        assert!(script(SetupStep::Install).contains(claude_cli::INSTALL_COMMAND_WINDOWS));
    }
}
