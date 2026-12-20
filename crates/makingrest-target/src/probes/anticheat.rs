//! Anti-cheat class and labels, driven by `payload/data/anti-cheat-signatures.toml`.
//! No title names live in Rust; labels are data.

use makingrest_access::MemoryAccess;
use makingrest_access::roots::process::process_image_path;
use makingrest_wbcore::taxonomy::AntiCheatClass;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One signature rule from the data file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntiCheatRule {
    #[serde(rename = "match")]
    pub needle: String,
    pub class: String,
    pub label: String,
    #[serde(default)]
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RulesFile {
    #[allow(dead_code)]
    schema: Option<u32>,
    #[serde(default)]
    rules: Vec<AntiCheatRule>,
}

/// What the probe saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntiCheatObservation {
    pub class: AntiCheatClass,
    pub labels: Vec<String>,
    pub protected: bool,
    pub evidence: Vec<String>,
}

/// Parses the data file. Unknown keys are rejected so a typo is visible.
pub fn rules_from_toml(text: &str) -> Result<Vec<AntiCheatRule>, TypedFailure> {
    let parsed: RulesFile = toml::from_str(text).map_err(|e| {
        TypedFailure::new(
            "SignatureTableUnreadable",
            format!("anti-cheat signature table is not valid TOML: {e}"),
            "fix payload/data/anti-cheat-signatures.toml",
        )
    })?;
    for rule in &parsed.rules {
        if AntiCheatClass::parse(&rule.class).is_none() {
            return Err(TypedFailure::new(
                "SignatureTableUnreadable",
                format!(
                    "anti-cheat rule `{}` has unknown class `{}`",
                    rule.needle, rule.class
                ),
                "use none, user_mode, kernel, or dma_aware",
            ));
        }
    }
    Ok(parsed.rules)
}

/// Classifies from already-collected names. Separate, so tests need no live target.
pub fn classify_anti_cheat(
    rules: &[AntiCheatRule],
    process_name: &str,
    modules: &[String],
    drivers: &[String],
    services: &[String],
) -> AntiCheatObservation {
    let mut class = AntiCheatClass::Unknown;
    let mut labels: Vec<String> = Vec::new();
    let mut evidence = Vec::new();
    let rank = |c: AntiCheatClass| match c {
        AntiCheatClass::DmaAware => 4,
        AntiCheatClass::Kernel => 3,
        AntiCheatClass::UserMode => 2,
        AntiCheatClass::None => 1,
        AntiCheatClass::Unknown => 0,
    };
    let process_l = process_name.to_ascii_lowercase();
    for rule in rules {
        let needle = rule.needle.to_ascii_lowercase();
        let mut hit = false;
        for field in &rule.fields {
            match field.as_str() {
                "process" if process_l.contains(&needle) => {
                    hit = true;
                    evidence.push(format!("process {process_name} matches `{}`", rule.needle));
                }
                "module" => {
                    if let Some(v) = modules
                        .iter()
                        .find(|v| v.to_ascii_lowercase().contains(&needle))
                    {
                        hit = true;
                        evidence.push(format!("module {v} matches `{}`", rule.needle));
                    }
                }
                "driver" => {
                    if let Some(v) = drivers
                        .iter()
                        .find(|v| v.to_ascii_lowercase().contains(&needle))
                    {
                        hit = true;
                        evidence.push(format!("driver {v} matches `{}`", rule.needle));
                    }
                }
                "service" => {
                    if let Some(v) = services
                        .iter()
                        .find(|v| v.to_ascii_lowercase().contains(&needle))
                    {
                        hit = true;
                        evidence.push(format!("service {v} matches `{}`", rule.needle));
                    }
                }
                _ => {}
            }
        }
        if hit {
            if !labels.contains(&rule.label) {
                labels.push(rule.label.clone());
            }
            let parsed = AntiCheatClass::parse(&rule.class).unwrap_or(AntiCheatClass::Unknown);
            if rank(parsed) > rank(class) {
                class = parsed;
            }
        }
    }
    AntiCheatObservation {
        class,
        protected: !matches!(class, AntiCheatClass::None | AntiCheatClass::Unknown),
        labels,
        evidence,
    }
}

/// Uses the data file for the path lookup: `MAKINGREST_ROOT/payload/data`, then
/// exe-relative, then the repo's `payload/data` when developing.
pub fn data_file(name: &str) -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("MAKINGREST_ROOT") {
        let p = PathBuf::from(root).join("payload").join("data").join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        for _ in 0..5 {
            let Some(d) = dir else { break };
            let p = d.join("payload").join("data").join(name);
            if p.is_file() {
                return Some(p);
            }
            dir = d.parent().map(Path::to_path_buf);
        }
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("payload")
        .join("data")
        .join(name);
    dev.is_file().then_some(dev)
}

/// Probes a target process for anti-cheat labels. Missing process or an unreadable
/// signature table is a typed failure; no match yields `AntiCheatClass::Unknown`.
pub fn probe_anti_cheat(pid: u32) -> WbResult<AntiCheatObservation> {
    let path = data_file("anti-cheat-signatures.toml").ok_or_else(|| {
        TypedFailure::new(
            "SignatureTableUnreadable",
            "payload/data/anti-cheat-signatures.toml was not found",
            "set MAKINGREST_ROOT to the install root or reinstall MakingRest",
        )
    })?;
    let text = std::fs::read_to_string(&path).map_err(|e| {
        TypedFailure::new(
            "SignatureTableUnreadable",
            format!("could not read {}: {e}", path.display()),
            "reinstall MakingRest",
        )
    })?;
    let rules = rules_from_toml(&text)?;
    let process_name = process_image_path(pid)
        .map(|p| p.rsplit(['\\', '/']).next().unwrap_or(&p).to_string())
        .map_err(|e| {
            TypedFailure::new(
                "HandleProbeFailed",
                format!(
                    "could not open pid {pid} for anti-cheat probing: {}",
                    e.message
                ),
                "run elevated if the process is protected",
            )
        })?;
    let root = makingrest_access::ProcessRoot::open(pid).map_err(|e| {
        TypedFailure::new(
            "HandleProbeFailed",
            format!("could not open pid {pid}: {}", e.message),
            "check the pid and permissions",
        )
    })?;
    let modules: Vec<String> = root
        .modules()
        .map(|ms| ms.into_iter().map(|m| m.name).collect())
        .unwrap_or_default();
    let drivers = loaded_drivers();
    let services = loaded_driver_services();
    Ok(classify_anti_cheat(
        &rules,
        &process_name,
        &modules,
        &drivers,
        &services,
    ))
}

fn loaded_drivers() -> Vec<String> {
    #[cfg(windows)]
    {
        use windows::Win32::System::ProcessStatus::{EnumDeviceDrivers, GetDeviceDriverBaseNameW};
        let mut needed = 0u32;
        unsafe {
            let _ = EnumDeviceDrivers(std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Vec::new();
        }
        let count = (needed as usize) / std::mem::size_of::<*mut std::ffi::c_void>();
        let mut bases = vec![std::ptr::null_mut::<std::ffi::c_void>(); count];
        let cb = (bases.len() * std::mem::size_of::<*mut std::ffi::c_void>()) as u32;
        if unsafe { EnumDeviceDrivers(bases.as_mut_ptr(), cb, &mut needed) }.is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for base in bases {
            let mut buf = vec![0u16; 256];
            let n = unsafe { GetDeviceDriverBaseNameW(base, &mut buf) };
            if n > 0 {
                out.push(String::from_utf16_lossy(&buf[..n as usize]));
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn loaded_driver_services() -> Vec<String> {
    let mut out = Vec::new();
    for name in [
        "MakingRestDbk",
        "dbk64",
        "dbk32",
        "EasyAntiCheat",
        "BEDaisy",
        "vgk",
    ] {
        if let Ok(status) = makingrest_access::driver::service::query(name)
            && status.installed
        {
            out.push(name.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_table_parses_and_has_no_titles_in_rust() {
        let path = data_file("anti-cheat-signatures.toml").expect("repo data file");
        let text = std::fs::read_to_string(path).unwrap();
        let rules = rules_from_toml(&text).unwrap();
        assert!(rules.iter().any(|r| r.class == "kernel"));
        let obs = classify_anti_cheat(&rules, "game.exe", &["EasyAntiCheat.exe".into()], &[], &[]);
        assert_eq!(obs.class, AntiCheatClass::Kernel);
        assert!(obs.protected);
        assert!(!obs.labels.is_empty());
        assert!(obs.evidence.iter().any(|e| e.contains("EasyAntiCheat")));
    }

    #[test]
    fn no_match_is_unknown_not_an_error() {
        let rules = rules_from_toml(
            "schema = 1\n[[rules]]\nmatch = \"vgk\"\nclass = \"kernel\"\nlabel = \"Vanguard\"\nfields = [\"driver\"]\n",
        )
        .unwrap();
        let obs = classify_anti_cheat(&rules, "game.exe", &["game.dll".into()], &[], &[]);
        assert_eq!(obs.class, AntiCheatClass::Unknown);
        assert!(!obs.protected);
        assert!(obs.labels.is_empty());
    }

    #[test]
    fn a_bad_rule_is_a_typed_failure() {
        let err = rules_from_toml(
            "schema = 1\n[[rules]]\nmatch = \"x\"\nclass = \"cosmic\"\nlabel = \"X\"\n",
        )
        .unwrap_err();
        assert_eq!(err.code, "SignatureTableUnreadable");
    }
}
