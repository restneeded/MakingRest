//! Uninstall: stop the background agent, remove the firewall rule it added, shortcuts,
//! uninstall record, pairing, logs, and the exe. Idempotent.

use crate::control_pipe;
use crate::firewall;
use crate::install::{self, InstallOptions, InstallRecord};
use crate::protocol::AGENT_EXE;
use makingrest_wbcore::WbResult;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct UninstallOptions {
    pub local_app_data: std::path::PathBuf,
    pub startup_dir: Option<std::path::PathBuf>,
    pub start_menu_dir: Option<std::path::PathBuf>,
    pub no_elevate: bool,
    pub current_exe: std::path::PathBuf,
    pub uninstall_key: Option<String>,
}

impl UninstallOptions {
    pub fn from_install(opts: &InstallOptions, current_exe: std::path::PathBuf) -> Self {
        Self {
            local_app_data: opts.local_app_data.clone(),
            startup_dir: Some(opts.startup_dir.clone()),
            start_menu_dir: opts.start_menu_dir.clone(),
            no_elevate: opts.no_elevate,
            current_exe,
            uninstall_key: opts.uninstall_key.clone(),
        }
    }

    pub fn agent_dir(&self) -> std::path::PathBuf {
        self.local_app_data.join("MakingRest").join("Agent")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UninstallReport {
    pub removed: Vec<String>,
    pub firewall_rule_removed: bool,
    pub scheduled_self_delete: bool,
}

pub fn uninstall(opts: &UninstallOptions) -> WbResult<UninstallReport> {
    let agent_dir = opts.agent_dir();
    let record = InstallRecord::load(&agent_dir);
    let installed_exe = record
        .as_ref()
        .map(|r| std::path::PathBuf::from(&r.installed_exe))
        .unwrap_or_else(|| agent_dir.join(AGENT_EXE));
    let mut report = UninstallReport::default();

    // Ask the hidden background instance to stop; ignore if it is not running.
    if control_pipe::send_stop() {
        std::thread::sleep(Duration::from_millis(200));
    }

    if note_removed(&mut report, &agent_dir.join(install::INSTALL_RECORD)) {
        // record was read already
    }

    // Firewall rule: remove only the one this install added.
    if let Some(r) = &record
        && r.firewall_rule
        && !opts.no_elevate
    {
        report.firewall_rule_removed =
            firewall::remove_rule(&installed_exe, false).unwrap_or(false);
    }

    // Shortcuts.
    if let Some(startup) = &opts.startup_dir {
        note_removed(&mut report, &startup.join("MakingRest Agent.lnk"));
    }
    if let Some(menu) = &opts.start_menu_dir {
        note_removed(&mut report, &menu.join("MakingRest Agent.lnk"));
        note_removed(&mut report, &menu.join("Uninstall MakingRest Agent.lnk"));
    }
    if let Some(r) = &record {
        if !r.startup_shortcut.is_empty() {
            note_removed(&mut report, Path::new(&r.startup_shortcut));
        }
        if !r.uninstall_shortcut.is_empty() {
            note_removed(&mut report, Path::new(&r.uninstall_shortcut));
        }
    }

    // Pairing, logs, staging.
    note_removed(&mut report, &agent_dir.join("pairing.json"));
    note_removed(&mut report, &agent_dir.join("agent.log"));
    for i in 1..=3 {
        note_removed(
            &mut report,
            &std::path::PathBuf::from(format!("{}.{i}", agent_dir.join("agent.log").display())),
        );
    }
    let staging = agent_dir.join("staging");
    if staging.exists() && std::fs::remove_dir_all(&staging).is_ok() {
        report.removed.push(staging.to_string_lossy().into_owned());
    }

    // Uninstall registry key.
    let key = opts
        .uninstall_key
        .clone()
        .or_else(|| record.as_ref().map(|r| r.uninstall_key.clone()))
        .unwrap_or_else(|| install::DEFAULT_UNINSTALL_KEY.to_string());
    install::delete_uninstall_registry(&key)?;

    // The exe: if this process is the installed copy, schedule deletion after it exits.
    if installed_exe.exists() {
        let same = std::fs::canonicalize(&installed_exe).ok()
            == std::fs::canonicalize(&opts.current_exe).ok()
            && std::fs::canonicalize(&opts.current_exe).is_ok();
        if same {
            schedule_self_delete(&installed_exe);
            report.scheduled_self_delete = true;
            report
                .removed
                .push(installed_exe.to_string_lossy().into_owned());
        } else if std::fs::remove_file(&installed_exe).is_ok() {
            report
                .removed
                .push(installed_exe.to_string_lossy().into_owned());
        }
    }

    let _ = std::fs::remove_dir(&agent_dir);
    let _ = std::fs::remove_dir(agent_dir.parent().unwrap_or(&agent_dir));
    inst::unused();
    Ok(report)
}

fn note_removed(report: &mut UninstallReport, path: &Path) -> bool {
    if std::fs::remove_file(path).is_ok() {
        report.removed.push(path.to_string_lossy().into_owned());
        true
    } else {
        false
    }
}

/// Schedules deletion of the running exe through the absolute cmd.exe.
fn schedule_self_delete(exe: &Path) {
    let cmd = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("cmd.exe");
    let command = format!("ping -n 2 127.0.0.1 >nul & del /f /q \"{}\"", exe.display());
    let _ = std::process::Command::new(cmd)
        .args(["/c", &command])
        .spawn();
}

mod inst {
    pub fn unused() {}
}
