//! Finds the `claude` command the person installed, says whether it is signed in, and
//! starts it so that everything it started can be ended.
//!
//! MakingRest runs the unmodified program and leaves it to the program which account is
//! used: a Claude plan, an API key, or a cloud provider. It never reads or keeps Claude
//! Code's credentials. Of what `claude auth status` prints, only whether it is signed in,
//! with what kind of account, and the name of the plan are kept: the account's email and
//! organization are dropped here.

use serde::Serialize;
use serde_json::Value;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Names the `claude` program to use instead of the one that would be found.
pub const PROGRAM_ENV: &str = "MAKINGREST_CLAUDE_CLI";

/// The official installer, as https://code.claude.com/docs/en/setup gives it.
pub const INSTALL_COMMAND_WINDOWS: &str = "irm https://claude.ai/install.ps1 | iex";
pub const INSTALL_COMMAND_UNIX: &str = "curl -fsSL https://claude.ai/install.sh | bash";

const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// The marks a Claude Code session leaves for the programs it starts. Nothing that says
/// which account to use belongs here: every way to sign in is Claude Code's to offer.
const SESSION_MARKS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
];

/// Where setup stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeState {
    NotInstalled,
    NotSignedIn,
    /// Signed in, with any kind of account.
    Ready,
    /// The program is there but did not say.
    Unknown,
}

/// What Claude Code is signed in with. It only changes what is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeAccount {
    Plan,
    ApiKey,
    Bedrock,
    Vertex,
    Foundry,
    /// Any other way, such as a token or a gateway.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeStatus {
    pub state: ClaudeState,
    /// Such as `2.1.358`.
    pub version: Option<String>,
    /// Such as `pro` or `max`.
    pub plan: Option<String>,
    /// Known once it is signed in.
    pub account: Option<ClaudeAccount>,
}

impl ClaudeStatus {
    fn of(state: ClaudeState) -> Self {
        Self {
            state,
            version: None,
            plan: None,
            account: None,
        }
    }

    pub fn ready(&self) -> bool {
        self.state == ClaudeState::Ready
    }
}

/// The installed `claude` program.
pub fn find() -> Option<PathBuf> {
    find_with(&|name| std::env::var_os(name).map(PathBuf::from))
}

/// `find`, with environment variables read through `env`.
///
/// The places the installers use come before PATH, because on Windows PATH can also lead
/// to the Claude desktop app, which answers to the same name.
pub fn find_with(env: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    if let Some(named) = env(PROGRAM_ENV).filter(|p| !p.as_os_str().is_empty()) {
        return named.is_file().then_some(named);
    }
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    if let Some(home) = &home {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".claude").join("local"));
    }
    if cfg!(windows) {
        if let Some(local) = env("LOCALAPPDATA") {
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        }
        if let Some(roaming) = env("APPDATA") {
            dirs.push(roaming.join("npm"));
        }
    } else {
        dirs.push("/usr/local/bin".into());
        dirs.push("/opt/homebrew/bin".into());
    }
    if let Some(path) = env("PATH") {
        dirs.extend(std::env::split_paths(path.as_os_str()).filter(|dir| {
            let store_alias = dir
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("WindowsApps"));
            // A relative entry would run whatever sits in the current folder.
            dir.is_absolute() && !store_alias
        }));
    }
    dirs.iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.is_file())
}

/// Whether Claude Code is installed and signed in. Takes about a second.
pub fn status() -> ClaudeStatus {
    match find() {
        Some(program) => status_of(&program),
        None => ClaudeStatus::of(ClaudeState::NotInstalled),
    }
}

pub fn status_of(program: &Path) -> ClaudeStatus {
    let version = output_of(program, &["--version"]).and_then(|text| version_in(&text));
    let mut status = output_of(program, &["auth", "status"])
        .map(|text| auth_in(&text))
        .unwrap_or_else(|| ClaudeStatus::of(ClaudeState::Unknown));
    status.version = version;
    status
}

fn version_in(text: &str) -> Option<String> {
    let first = text.split_whitespace().next()?;
    let plain = first.len() <= 32
        && first.starts_with(|c: char| c.is_ascii_digit())
        && first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    plain.then(|| first.to_string())
}

/// Reads what `claude auth status` prints, keeping nothing that says whose account it is.
fn auth_in(text: &str) -> ClaudeStatus {
    let Ok(answer) = serde_json::from_str::<Value>(text.trim()) else {
        return ClaudeStatus::of(ClaudeState::Unknown);
    };
    let state = match answer["loggedIn"].as_bool() {
        Some(true) => ClaudeState::Ready,
        Some(false) => ClaudeState::NotSignedIn,
        None => ClaudeState::Unknown,
    };
    let account = match (
        answer["apiProvider"].as_str(),
        answer["authMethod"].as_str(),
    ) {
        (Some("bedrock"), _) => ClaudeAccount::Bedrock,
        (Some("vertex"), _) => ClaudeAccount::Vertex,
        (Some("foundry"), _) => ClaudeAccount::Foundry,
        (_, Some("claude.ai")) => ClaudeAccount::Plan,
        (_, Some("api_key" | "api_key_helper")) => ClaudeAccount::ApiKey,
        _ => ClaudeAccount::Other,
    };
    let plan = answer["subscriptionType"]
        .as_str()
        .filter(|p| !p.is_empty() && p.len() <= 24)
        .filter(|p| {
            p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
        })
        .map(str::to_string);
    ClaudeStatus {
        state,
        version: None,
        plan,
        account: (state == ClaudeState::Ready).then_some(account),
    }
}

/// What the program prints for `args`, or `None` when it could not run or took too long.
fn output_of(program: &Path, args: &[&str]) -> Option<String> {
    let mut command = command(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut process = Process::start(&mut command).ok()?;
    let mut stdout = process.child.stdout.take()?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    // Dropping `process` ends whatever is still running.
    let bytes = receive.recv_timeout(STATUS_TIMEOUT).ok()?;
    process.wait_for(Duration::from_secs(2));
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// A command for `program` with no window of its own. It gets this process's environment,
/// so an account that is set up there works as it does in a terminal.
pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    without_session_marks(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group, so the whole of it can be signalled.
        command.process_group(0);
    }
    command
}

/// Makes `command` start as it would outside of any Claude Code session.
pub fn without_session_marks(command: &mut Command) {
    for name in SESSION_MARKS {
        command.env_remove(name);
    }
}

/// A running program that is ended, with everything it started, when this is dropped or
/// when this process itself is killed.
pub(crate) struct Process {
    pub child: Child,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl Process {
    pub fn start(command: &mut Command) -> std::io::Result<Self> {
        let child = command.spawn()?;
        Ok(Self {
            #[cfg(windows)]
            job: job::holding(&child),
            child,
        })
    }

    /// Waits up to `limit` for the program to end by itself.
    pub fn wait_for(&mut self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return false,
            }
        }
    }

    pub fn end(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job::end(job);
        }
        #[cfg(unix)]
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = Command::new("kill")
                .args(["-s", "KILL", "--", &format!("-{}", self.child.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end();
    }
}

/// A Windows job object: it holds a process and everything that process starts, and the
/// system ends them all when its last handle closes.
#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows::core::PCWSTR;

    pub fn holding(child: &Child) -> Option<OwnedHandle> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job handle is made here and owned from then on, `child` is open for
        // the length of the call, and `limits` is the structure the class asks for.
        unsafe {
            let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null()).ok()?.0);
            let handle = HANDLE(job.as_raw_handle());
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .ok()?;
            AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle())).ok()?;
            Some(job)
        }
    }

    pub fn end(job: &OwnedHandle) {
        // SAFETY: the handle is owned by the caller and open through the call.
        unsafe {
            let _ = TerminateJobObject(HANDLE(job.as_raw_handle()), 1);
        }
    }
}

/// `text` from the program, short enough to show and with anything that could be a
/// credential or an email address taken out.
pub(crate) fn scrub(text: &str) -> String {
    const MOST: usize = 400;
    let mut out = String::new();
    for word in text.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        let unbroken = word
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+')))
            .map(str::len)
            .max()
            .unwrap_or(0);
        let private = lower.contains("sk-ant")
            || (word.contains('@') && word.contains('.'))
            || unbroken >= 40;
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(if private { "[removed]" } else { word });
        if out.len() > MOST {
            let mut end = MOST;
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
            out.push_str("...");
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signed_in_plan_is_ready_and_the_account_is_dropped() {
        let status = auth_in(
            r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"someone@example.com","orgName":"Private Org","subscriptionType":"max"}"#,
        );
        assert_eq!(status.state, ClaudeState::Ready);
        assert_eq!(status.plan.as_deref(), Some("max"));
        assert_eq!(status.account, Some(ClaudeAccount::Plan));
        let sent = serde_json::to_string(&status).unwrap();
        assert!(
            !sent.contains("someone") && !sent.contains("Private"),
            "{sent}"
        );
    }

    /// The answers are what Claude Code 2.1.358 gives for each kind of account.
    #[test]
    fn every_way_to_sign_in_is_ready() {
        for (method, provider, account) in [
            ("claude.ai", "firstParty", ClaudeAccount::Plan),
            ("oauth_token", "firstParty", ClaudeAccount::Other),
            ("api_key", "firstParty", ClaudeAccount::ApiKey),
            ("api_key_helper", "firstParty", ClaudeAccount::ApiKey),
            ("third_party", "bedrock", ClaudeAccount::Bedrock),
            ("third_party", "vertex", ClaudeAccount::Vertex),
            ("third_party", "foundry", ClaudeAccount::Foundry),
            ("something_new", "elsewhere", ClaudeAccount::Other),
        ] {
            let answer = serde_json::json!({"loggedIn": true, "authMethod": method, "apiProvider": provider});
            let status = auth_in(&answer.to_string());
            assert!(status.ready(), "{method} {provider}");
            assert_eq!(status.account, Some(account), "{method} {provider}");
        }
    }

    #[test]
    fn only_the_marks_of_a_session_are_taken_from_the_environment() {
        let command = command("claude");
        let changed: Vec<_> = command.get_envs().collect();
        assert!(changed.iter().all(|(_, value)| value.is_none()));
        let removed: Vec<_> = changed
            .iter()
            .filter_map(|(name, _)| name.to_str())
            .collect();
        assert_eq!(removed.len(), 3, "{removed:?}");
        for mark in [
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_SESSION_ID",
        ] {
            assert!(removed.contains(&mark), "{mark}");
        }
    }

    #[test]
    fn other_answers_say_what_is_missing() {
        let state = |text: &str| auth_in(text).state;
        let nobody = auth_in(r#"{"loggedIn":false,"authMethod":"none"}"#);
        assert_eq!(nobody.state, ClaudeState::NotSignedIn);
        assert_eq!(nobody.account, None);
        assert_eq!(state("Unknown command: auth"), ClaudeState::Unknown);
        assert_eq!(state(""), ClaudeState::Unknown);
    }

    #[test]
    fn only_a_version_number_is_taken_for_one() {
        assert_eq!(
            version_in("2.1.358 (Claude Code)\n").as_deref(),
            Some("2.1.358")
        );
        assert_eq!(version_in("error: no"), None);
        assert_eq!(version_in(""), None);
    }

    #[test]
    fn the_program_is_found_where_installers_put_it_and_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let exe = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = dir.path().join("home");
        let on_path = dir.path().join("tools");
        let store = dir.path().join("WindowsApps");
        for folder in [&home.join(".local").join("bin"), &on_path, &store] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(store.join(exe), "").unwrap();
        let path = std::env::join_paths([&store, &on_path]).unwrap();
        let env = |name: &str| match name {
            "PATH" => Some(PathBuf::from(&path)),
            n if n == home_var => Some(home.clone()),
            _ => None,
        };
        if cfg!(windows) {
            // The desktop app's alias is not Claude Code.
            assert_eq!(find_with(&env), None);
        }
        std::fs::write(on_path.join(exe), "").unwrap();
        if cfg!(windows) {
            assert_eq!(find_with(&env), Some(on_path.join(exe)));
        }
        let native = home.join(".local").join("bin").join(exe);
        std::fs::write(&native, "").unwrap();
        assert_eq!(find_with(&env), Some(native));

        let named = |name: &str| (name == PROGRAM_ENV).then(|| dir.path().join("gone.exe"));
        assert_eq!(find_with(&named), None);
    }

    #[test]
    fn credentials_and_addresses_are_taken_out_of_messages() {
        let shown = scrub(
            "bad token sk-ant-oat01-abc for someone@example.com id=0123456789012345678901234567890123456789abc ok",
        );
        assert_eq!(shown, "bad token [removed] for [removed] [removed] ok");
        assert!(scrub(&"word ".repeat(500)).len() < 420);
    }
}
