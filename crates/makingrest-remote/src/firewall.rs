//! Windows Firewall rule offer for the agent. The rule is added/removed by the absolute
//! `%SystemRoot%\System32\netsh.exe`; adding needs one elevation prompt, removing is
//! idempotent. The rule name and program are the only rule this uninstaller touches.

use makingrest_wbcore::{TypedFailure, WbResult};
use std::path::{Path, PathBuf};

pub const RULE_NAME: &str = "MakingRest Agent";

/// Runs one command (tests use a fake runner).
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &Path, args: &[String]) -> Result<bool, String>;
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &Path, args: &[String]) -> Result<bool, String> {
        let status = std::process::Command::new(program)
            .args(args)
            .status()
            .map_err(|e| format!("could not run {}: {e}", program.display()))?;
        Ok(status.success())
    }
}

/// Absolute netsh path, no PATH lookup.
pub fn netsh_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("netsh.exe")
}

/// Arguments that add the private-profile rule for `program`.
pub fn add_rule_args(program: &Path) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        format!("name={RULE_NAME}"),
        "dir=in".into(),
        "action=allow".into(),
        format!("program={}", program.display()),
        "protocol=tcp".into(),
        "profile=private".into(),
        "remoteip=localsubnet".into(),
        "enable=yes".into(),
    ]
}

/// Arguments that delete the rule by name and program.
pub fn remove_rule_args(program: &Path) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "delete".into(),
        "rule".into(),
        format!("name={RULE_NAME}"),
        format!("program={}", program.display()),
    ]
}

/// Attaches the firewall rule. When `elevate` is true on Windows, a UAC prompt is shown
/// for netsh only.
pub fn add_rule(program: &Path, elevate: bool) -> WbResult<()> {
    if elevate && cfg!(windows) && !run_elevated(&netsh_path(), &add_rule_args(program))? {
        return Err(TypedFailure::new(
            "FirewallNeedsAdmin",
            "the firewall rule was not added (UAC was cancelled or denied)",
            format!(
                "Allow MakingRest Agent through Windows Firewall (private networks) for {}; or accept the UAC prompt on the game PC",
                program.display()
            ),
        ));
    }
    let netsh = netsh_path();
    if !elevate || !cfg!(windows) {
        let ok = SystemRunner.run(&netsh, &add_rule_args(program)).map_err(|e| {
            TypedFailure::new(
                "FirewallFailed",
                e,
                "add the rule manually in Windows Defender Firewall (private profile, TCP, localsubnet)",
            )
        })?;
        if !ok {
            return Err(TypedFailure::new(
                "FirewallNeedsAdmin",
                "netsh could not add the firewall rule (it may need administrator rights)",
                "run the installer as administrator, or allow MakingRest Agent through Windows Firewall (private networks)",
            ));
        }
    }
    Ok(())
}

/// Removes the rule. A missing rule is treated as already removed.
pub fn remove_rule(program: &Path, elevate: bool) -> WbResult<bool> {
    if elevate && cfg!(windows) {
        let ok = run_elevated(&netsh_path(), &remove_rule_args(program))?;
        return Ok(ok);
    }
    let netsh = netsh_path();
    if !netsh.exists() {
        return Ok(false);
    }
    SystemRunner
        .run(&netsh, &remove_rule_args(program))
        .map_err(|e| {
            TypedFailure::new(
                "FirewallFailed",
                e,
                "remove the MakingRest Agent rule in Windows Defender Firewall",
            )
        })
}

/// Testable form: runs the given runner and returns whether netsh succeeded.
pub fn add_rule_with(
    runner: &dyn CommandRunner,
    netsh: &Path,
    program: &Path,
) -> Result<bool, String> {
    runner.run(netsh, &add_rule_args(program))
}

pub fn remove_rule_with(
    runner: &dyn CommandRunner,
    netsh: &Path,
    program: &Path,
) -> Result<bool, String> {
    runner.run(netsh, &remove_rule_args(program))
}

/// Never reached: both callers check `cfg!(windows)` first.
#[cfg(not(windows))]
fn run_elevated(_netsh: &Path, _args: &[String]) -> WbResult<bool> {
    Ok(false)
}

#[cfg(windows)]
fn run_elevated(netsh: &Path, args: &[String]) -> WbResult<bool> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};
    let file: Vec<u16> = netsh
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let params: Vec<u16> = args
        .join(" ")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = w!("runas");
    info.lpFile = PCWSTR(file.as_ptr());
    info.lpParameters = PCWSTR(params.as_ptr());
    info.nShow = SW_HIDE.0;
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok.is_err() {
        let code = (windows::core::Error::from_thread().code().0 as u32) & 0xFFFF;
        if code == 1223 {
            return Ok(false);
        }
        return Err(TypedFailure::new(
            "FirewallFailed",
            format!(
                "could not elevate netsh: {}",
                windows::core::Error::from_thread()
            ),
            "add the rule manually in Windows Defender Firewall, or run the installer elevated",
        ));
    }
    if !info.hProcess.is_invalid() {
        unsafe {
            let _ = WaitForSingleObject(info.hProcess, 120_000);
            let _ = CloseHandle(info.hProcess);
        }
    }
    Ok(true)
}
