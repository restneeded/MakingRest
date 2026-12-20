//! First-run agent install: copy the exe, create shortcuts, record the uninstall entry,
//! optionally add the firewall rule. No admin and no service; the agent runs from the
//! user's Startup folder.

use crate::firewall;
use crate::pin_store;
use crate::protocol::PROTOCOL;
use crate::shortcut;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\MakingRestAgent";
pub const INSTALL_RECORD: &str = "install.json";
pub const RULE_NAME: &str = firewall::RULE_NAME;

/// What the installer was told. Empty paths mean "use the platform default".
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub local_app_data: PathBuf,
    pub startup_dir: PathBuf,
    pub start_menu_dir: Option<PathBuf>,
    pub source_exe: PathBuf,
    pub no_elevate: bool,
    pub firewall: bool,
    pub uninstall_key: Option<String>,
}

impl InstallOptions {
    pub fn defaults(source_exe: PathBuf) -> Self {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(makingrest_wbcore::state_dir);
        let startup_dir = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| local_app_data.join("Roaming"))
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup");
        let start_menu_dir = std::env::var_os("APPDATA").map(|a| {
            PathBuf::from(a)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        });
        Self {
            local_app_data,
            startup_dir,
            start_menu_dir,
            source_exe,
            no_elevate: false,
            firewall: true,
            uninstall_key: None,
        }
    }

    pub fn agent_dir(&self) -> PathBuf {
        self.local_app_data.join("MakingRest").join("Agent")
    }

    pub fn installed_exe(&self) -> PathBuf {
        self.agent_dir().join(crate::protocol::AGENT_EXE)
    }

    pub fn pairing_path(&self) -> PathBuf {
        self.agent_dir().join("pairing.json")
    }

    pub fn log_path(&self) -> PathBuf {
        self.agent_dir().join("agent.log")
    }

    pub fn staging_root(&self) -> PathBuf {
        self.agent_dir().join("staging")
    }

    pub fn uninstall_key(&self) -> &str {
        self.uninstall_key
            .as_deref()
            .unwrap_or(DEFAULT_UNINSTALL_KEY)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub installed_exe: String,
    pub version: String,
    pub protocol: u32,
    pub firewall_offered: bool,
    pub firewall_rule: bool,
    pub startup_shortcut: String,
    pub uninstall_shortcut: String,
    pub uninstall_key: String,
    pub installed_at: u64,
}

impl InstallRecord {
    pub fn path(agent_dir: &Path) -> PathBuf {
        agent_dir.join(INSTALL_RECORD)
    }

    pub fn load(agent_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::path(agent_dir)).ok()?;
        serde_json::from_str(&text).ok()
    }
}

/// Installs the agent into the per-user folder. Copies itself atomically; preserves an
/// existing pairing file.
pub fn install(opts: &InstallOptions) -> WbResult<InstallRecord> {
    let agent_dir = opts.agent_dir();
    std::fs::create_dir_all(&agent_dir).map_err(|e| {
        TypedFailure::new(
            "InstallFailed",
            format!("could not create {}: {e}", agent_dir.display()),
            "check that the user's LocalAppData folder is writable",
        )
    })?;
    let dest = opts.installed_exe();
    if !same_file(&opts.source_exe, &dest) {
        let tmp = dest.with_extension("exe.new");
        std::fs::copy(&opts.source_exe, &tmp).map_err(|e| {
            TypedFailure::new(
                "InstallFailed",
                format!("could not copy the agent to {}: {e}", tmp.display()),
                "close any running installed agent and retry",
            )
        })?;
        let _ = std::fs::remove_file(&dest);
        std::fs::rename(&tmp, &dest).map_err(|e| {
            TypedFailure::new(
                "InstallFailed",
                format!("could not replace {}: {e}", dest.display()),
                "stop the running agent (`makingrest-agent --uninstall` then install again)",
            )
        })?;
    }

    let startup_link = opts.startup_dir.join("MakingRest Agent.lnk");
    shortcut::create_shortcut(&startup_link, &dest, "--serve", "MakingRest Agent")?;

    let mut uninstall_link = String::new();
    if let Some(menu) = &opts.start_menu_dir {
        let app_link = menu.join("MakingRest Agent.lnk");
        shortcut::create_shortcut(&app_link, &dest, "--serve", "MakingRest Agent")?;
        let unlink = menu.join("Uninstall MakingRest Agent.lnk");
        shortcut::create_shortcut(&unlink, &dest, "--uninstall", "Uninstall MakingRest Agent")?;
        uninstall_link = unlink.to_string_lossy().into_owned();
    }

    write_uninstall_registry(opts.uninstall_key(), &dest, opts.start_menu_dir.as_deref())?;

    let mut record = InstallRecord {
        installed_exe: dest.to_string_lossy().into_owned(),
        version: VERSION.to_string(),
        protocol: PROTOCOL,
        firewall_offered: opts.firewall,
        firewall_rule: false,
        startup_shortcut: startup_link.to_string_lossy().into_owned(),
        uninstall_shortcut: uninstall_link,
        uninstall_key: opts.uninstall_key().to_string(),
        installed_at: makingrest_wbcore::error::now_ms(),
    };
    if opts.firewall && !opts.no_elevate {
        firewall::add_rule(&dest, false)?;
        record.firewall_rule = true;
    }
    pin_store::save_json(&InstallRecord::path(&agent_dir), &record)?;
    Ok(record)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Marks the firewall rule as added in the install record (after the installer flow adds
/// it post-pairing).
pub fn mark_firewall_added(opts: &InstallOptions, elevate: bool) -> WbResult<InstallRecord> {
    let mut record = InstallRecord::load(&opts.agent_dir()).ok_or_else(|| {
        TypedFailure::new(
            "InstallRecordMissing",
            "the agent install record is missing",
            "run the installer again",
        )
    })?;
    firewall::add_rule(Path::new(&record.installed_exe), elevate)?;
    record.firewall_rule = true;
    record.firewall_offered = true;
    pin_store::save_json(&InstallRecord::path(&opts.agent_dir()), &record)?;
    Ok(record)
}

fn reg_exe() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("reg.exe")
}

/// Writes the HKCU uninstall entry through the absolute `reg.exe` (no PATH lookup).
pub fn write_uninstall_registry(key: &str, exe: &Path, _start_menu: Option<&Path>) -> WbResult<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    let reg = reg_exe();
    let full = format!("HKCU\\{key}");
    let uninstall = format!("\"{}\" --uninstall", exe.display());
    let values: [(&str, String); 6] = [
        ("DisplayName", "MakingRest Agent".into()),
        ("DisplayVersion", VERSION.into()),
        ("Publisher", "MakingRest".into()),
        (
            "InstallLocation",
            exe.parent().unwrap_or(exe).display().to_string(),
        ),
        ("UninstallString", uninstall.clone()),
        ("QuietUninstallString", uninstall),
    ];
    for (name, value) in values {
        let status = std::process::Command::new(&reg)
            .args(["add", &full, "/v", name, "/t", "REG_SZ", "/d", &value, "/f"])
            .status()
            .map_err(|e| {
                TypedFailure::new(
                    "RegistryFailed",
                    format!("could not run {}: {e}", reg.display()),
                    "run the installer as the signed-in user (HKCU must be writable)",
                )
            })?;
        if !status.success() {
            return Err(TypedFailure::new(
                "RegistryFailed",
                format!("reg.exe add failed for HKCU\\{key}\\{name}"),
                "check that HKCU is writable",
            ));
        }
    }
    Ok(())
}

/// Deletes the HKCU uninstall key. Missing key is fine.
pub fn delete_uninstall_registry(key: &str) -> WbResult<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    let reg = reg_exe();
    let full = format!("HKCU\\{key}");
    let _ = std::process::Command::new(&reg)
        .args(["delete", &full, "/f"])
        .status();
    Ok(())
}
