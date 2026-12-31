//! `makingrest-wb target probe`

use crate::cmd::backend;
use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_access::roots::process::{is_alive, list_processes, process_image_path};
use makingrest_target::ProbeField;
use makingrest_wbcore::runtime_driver::{self, RUNTIME_DRIVER_ENV};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

#[derive(Subcommand)]
pub enum TargetCmd {
    /// Start the selected game through its store launcher, preserving sign-in and anti-cheat context.
    Start,
    /// Run every target probe and return a report (exit 0 even with unknowns/failures).
    Probe {
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        name: Option<String>,
        /// Accepted for compatibility; the report is always JSON.
        #[arg(long)]
        json: bool,
    },
}

pub fn run(cmd: TargetCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        TargetCmd::Start => start(),
        TargetCmd::Probe { pid, name, json: _ } => {
            let report = if (pid.is_some() || name.is_some()) && common::is_dma_run()? {
                dma_report(pid)
            } else {
                json!(makingrest_target::probe_environment(pid, name.as_deref()))
            };
            common::print_json(&with_envelopes(report))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Starts the selected game in the same store context as a person launching it. In particular,
/// Steam must start the protected launcher: starting either game EXE directly loses its sign-in.
fn start() -> Result<ExitCode, TypedFailure> {
    let game_dir = selected_game_dir()?;
    let ironshield = uses_ironshield()?;
    let running = game_processes(&game_dir)?;
    if ironshield {
        close_game_processes(&running)?;
        prepare_ironshield()?;
    } else if let Some(process) = running.first() {
        common::print_json(&json!({
            "ok": true,
            "status": "already_running",
            "pid": process.pid,
            "name": process.name,
            "game_dir": game_dir,
        }))?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut launched = launch_selected_game(&game_dir)?;
    if ironshield {
        let process = wait_for_game(&game_dir, Duration::from_secs(120))?;
        launched["pid"] = json!(process.pid);
        launched["name"] = json!(process.name);
        launched["driver"] = json!("ironshield");
        launched["status"] = json!("started");
    }
    common::print_json(&launched)?;
    Ok(ExitCode::SUCCESS)
}

fn launch_selected_game(game_dir: &Path) -> Result<Value, TypedFailure> {
    if let Some(appid) = steam_app_id(game_dir)? {
        let explorer = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("explorer.exe");
        let uri = format!("steam://rungameid/{appid}");
        std::process::Command::new(explorer)
            .arg(&uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                TypedFailure::new(
                    "GameLaunchFailed",
                    format!("could not open Steam for {}: {e}", game_dir.display()),
                    "start Steam, sign in, then run `makingrest-wb target start` again",
                )
            })?;
        return Ok(json!({
            "ok": true,
            "provider": "steam",
            "appid": appid,
            "uri": uri,
            "game_dir": game_dir,
        }));
    }

    // Non-Steam EAC games use their own bootstrapper. Steam installations never reach this
    // fallback, because the store launch above supplies the login and overlay context.
    let protected = game_dir.join("start_protected_game.exe");
    if protected.is_file() {
        let child = std::process::Command::new(&protected)
            .current_dir(game_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                TypedFailure::new(
                    "GameLaunchFailed",
                    format!("could not start {}: {e}", protected.display()),
                    "start the game from its own launcher, then attach to its process",
                )
            })?;
        return Ok(json!({
            "ok": true,
            "provider": "protected_launcher",
            "pid": child.id(),
            "exe": protected,
        }));
    }
    Err(TypedFailure::new(
        "GameLaunchUnavailable",
        format!(
            "no Steam or protected-launcher route was found for {}",
            game_dir.display()
        ),
        "start the game through its usual store or launcher, then attach to its process",
    ))
}

#[derive(Debug)]
struct GameProcess {
    pid: u32,
    name: String,
}

fn game_processes(game_dir: &Path) -> WbResult<Vec<GameProcess>> {
    let game_dir = std::fs::canonicalize(game_dir).unwrap_or_else(|_| game_dir.to_path_buf());
    let mut found = Vec::new();
    for process in list_processes()? {
        let Ok(image) = process_image_path(process.pid) else {
            continue;
        };
        let image = std::fs::canonicalize(&image).unwrap_or_else(|_| PathBuf::from(&image));
        if image.starts_with(&game_dir) && is_alive(process.pid) {
            found.push(GameProcess {
                pid: process.pid,
                name: process.name,
            });
        }
    }
    Ok(found)
}

fn close_game_processes(processes: &[GameProcess]) -> WbResult<()> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        for process in processes {
            let handle =
                unsafe { OpenProcess(PROCESS_TERMINATE, false, process.pid) }.map_err(|e| {
                    TypedFailure::new(
                        "GameCloseFailed",
                        format!(
                            "could not open {} ({}) to close it: {e}",
                            process.name, process.pid
                        ),
                        "close the game and its launcher, then run `target start` again",
                    )
                })?;
            unsafe {
                let _ = TerminateProcess(handle, 0);
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while processes.iter().any(|process| is_alive(process.pid)) {
        if Instant::now() >= deadline {
            return Err(TypedFailure::new(
                "GameCloseFailed",
                "the selected game did not close",
                "close the game and its anti-cheat launcher, then run `target start` again",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn wait_for_game(game_dir: &Path, timeout: Duration) -> WbResult<GameProcess> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(process) = game_processes(game_dir)?.into_iter().find(|process| {
            !process
                .name
                .eq_ignore_ascii_case("start_protected_game.exe")
        }) {
            return Ok(process);
        }
        if Instant::now() >= deadline {
            return Err(TypedFailure::new(
                "GameStartTimedOut",
                "Ironshield started, but the selected game did not reappear",
                "check Steam and the game's launcher, then run `target start` again",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn uses_ironshield() -> WbResult<bool> {
    let Ok(driver) = std::env::var(RUNTIME_DRIVER_ENV) else {
        return Ok(false);
    };
    Ok(runtime_driver::resolve(&makingrest_wbcore::state_dir(), &driver)?.adapter == "ironshield")
}

#[cfg(windows)]
fn prepare_ironshield() -> WbResult<()> {
    let source = common::payload()?
        .payload_dir()
        .join("templates/external/ironshield/tvk.sys");
    let local = std::env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            TypedFailure::new(
                "DriverStageFailed",
                "LOCALAPPDATA is not set",
                "sign in to a normal Windows user account and try again",
            )
        })?;
    let destination = local
        .join("MakingRest")
        .join("drivers")
        .join("ironshield")
        .join("tvk.sys");
    // Stop and remove the old registration before replacing its file. The game may have
    // installed a newer, incompatible tvk.sys since the previous run.
    let _ = driver_command("sc.exe", &["stop", "TVK_1_1"]);
    let _ = driver_command("sc.exe", &["delete", "TVK_1_1"]);
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            TypedFailure::new(
                "DriverStageFailed",
                format!("could not create {}: {e}", parent.display()),
                "run MakingRest elevated so it can install Ironshield",
            )
        })?;
    }
    std::fs::copy(&source, &destination).map_err(|e| {
        TypedFailure::new(
            "DriverStageFailed",
            format!(
                "could not stage {} as {}: {e}",
                source.display(),
                destination.display()
            ),
            "reinstall MakingRest to restore its packaged Ironshield driver",
        )
    })?;
    let service_path = format!(r"\??\{}", destination.display());
    driver_command(
        "sc.exe",
        &[
            "create",
            "TVK_1_1",
            "type=",
            "kernel",
            "start=",
            "demand",
            "binPath=",
            &service_path,
        ],
    )?;
    driver_command(
        "reg.exe",
        &[
            "add",
            r"HKLM\SYSTEM\CurrentControlSet\Services\TVK_1_1",
            "/v",
            "Platform",
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ],
    )?;
    driver_command(
        "reg.exe",
        &[
            "add",
            r"HKLM\SYSTEM\CurrentControlSet\Services\TVK_1_1",
            "/v",
            "App",
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ],
    )?;
    driver_command("sc.exe", &["start", "TVK_1_1"])?;
    Ok(())
}

#[cfg(not(windows))]
fn prepare_ironshield() -> WbResult<()> {
    Err(TypedFailure::unsupported(
        "Ironshield startup is only available on Windows",
        "run the external cheat on Windows",
    ))
}

#[cfg(windows)]
fn driver_command(program: &str, args: &[&str]) -> WbResult<()> {
    let output = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            TypedFailure::new(
                "DriverStartFailed",
                format!("could not run {program}: {e}"),
                "run MakingRest elevated so it can install and start Ironshield",
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Err(TypedFailure::new(
        "DriverStartFailed",
        format!("{program} {:?} failed: {detail}", args),
        "run MakingRest elevated and close the game's anti-cheat before trying again",
    ))
}

fn selected_game_dir() -> Result<PathBuf, TypedFailure> {
    if let Some(dir) = std::env::var_os("MAKINGREST_GAME_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    common::load_session()?
        .and_then(|session| session.binary)
        .and_then(|binary| PathBuf::from(binary.path).parent().map(Path::to_path_buf))
        .ok_or_else(|| {
            TypedFailure::invalid_argument(
                "the run has no selected game folder",
                "start the run with --game-dir, or initialize the target session first",
            )
        })
}

/// Finds the Steam app whose manifest names this direct child of `steamapps/common`.
fn steam_app_id(game_dir: &Path) -> Result<Option<String>, TypedFailure> {
    let Some(common) = game_dir.parent() else {
        return Ok(None);
    };
    if !common
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("common"))
    {
        return Ok(None);
    }
    let Some(steamapps) = common.parent() else {
        return Ok(None);
    };
    let Some(installdir) = game_dir.file_name().map(|name| name.to_string_lossy()) else {
        return Ok(None);
    };
    let entries = std::fs::read_dir(steamapps).map_err(|e| {
        TypedFailure::new(
            "GameLaunchFailed",
            format!(
                "could not read Steam manifests in {}: {e}",
                steamapps.display()
            ),
            "check the selected Steam installation",
        )
    })?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(appid) = name
            .strip_prefix("appmanifest_")
            .and_then(|name| name.strip_suffix(".acf"))
            .filter(|appid| !appid.is_empty() && appid.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if vdf_value(&text, "installdir")
            .is_some_and(|dir| dir.eq_ignore_ascii_case(installdir.as_ref()))
        {
            matches.push(appid.to_string());
        }
    }
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        count => Err(TypedFailure::new(
            "GameLaunchAmbiguous",
            format!("{count} Steam apps use {}", game_dir.display()),
            "start the intended app through Steam, then attach to its process",
        )),
    }
}

fn vdf_value(text: &str, key: &str) -> Option<String> {
    let quoted_key = format!("\"{key}\"");
    for line in text.lines() {
        let line = line.trim();
        if line
            .get(..quoted_key.len())
            .is_some_and(|found| found.eq_ignore_ascii_case(&quoted_key))
        {
            let value = line[quoted_key.len()..].trim();
            if let Ok(value) = serde_json::from_str::<String>(value) {
                return Some(value);
            }
        }
    }
    None
}

/// The report for a process of the DMA target. The other probes are about this machine, and
/// the ones that open the process are left out.
fn dma_report(pid: Option<u32>) -> Value {
    let skipped = ProbeField::<()>::skipped("not available for a process of the DMA target");
    let mut report = json!(makingrest_target::probe_environment(None, None));
    report["target"] = json!(ProbeField::from_result(dma_target(pid)));
    report["arch"] = json!(skipped);
    report["anti_cheat"] = json!(skipped);
    report
}

fn dma_target(pid: Option<u32>) -> WbResult<Value> {
    let pid = pid.ok_or_else(backend::dma_needs_pid)?;
    let program = backend::dma_program(pid)?;
    Ok(json!({
        "pid": pid,
        "provider": "dma",
        "name": program.as_ref().map(|m| &m.name),
        "image_path": program.as_ref().map(|m| &m.path),
        "image_base": program.as_ref().map(|m| m.base),
    }))
}

/// Puts each probe's `failure` in the error envelope.
fn with_envelopes(mut report: Value) -> Value {
    for probe in report
        .as_object_mut()
        .into_iter()
        .flat_map(|r| r.values_mut())
    {
        if let Some(failure) = probe.get_mut("failure")
            && let Ok(typed) = serde_json::from_value::<TypedFailure>(failure.clone())
        {
            *failure = json!(ErrorEnvelope::from(typed));
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_start_uses_the_manifest_for_the_selected_install() {
        let dir = tempfile::tempdir().unwrap();
        let steamapps = dir.path().join("steamapps");
        let game = steamapps.join("common").join("Rob Run");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_4262460.acf"),
            "\"AppState\"\n{\n\t\"appid\" \"4262460\"\n\t\"installdir\" \"Rob Run\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            steamapps.join("appmanifest_730.acf"),
            "\"AppState\" { \"installdir\" \"Other Game\" }",
        )
        .unwrap();
        assert_eq!(steam_app_id(&game).unwrap(), Some("4262460".into()));
        assert_eq!(
            steam_app_id(&steamapps.join("common").join("Other Game")).unwrap(),
            None
        );
    }
}
