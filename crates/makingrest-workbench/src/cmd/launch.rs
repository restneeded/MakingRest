//! `makingrest-wb launch`
//!
//! The output names the exact binary that was started: its path, SHA-256, and pid. On this machine
//! a build that is already running is reported instead of started again, so a screenshot or a log
//! can only belong to one instance.
//!
//! The paired agent cannot list processes, so none of that holds with `--remote`. The output then
//! names the file that was staged and the pid the agent got for it, and says that which copies are
//! running there is unknown.

use super::instances::{self, Instance};
use crate::build::{
    self,
    manifest::{Artifact, BuildManifest},
};
use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Args;
use makingrest_remote::RemoteDesktop;
use makingrest_wbcore::{BinaryId, TypedFailure};
use serde_json::json;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct LaunchArgs {
    /// EXE (or loader) to start.
    #[arg(long)]
    pub exe: Option<PathBuf>,
    /// Build spec whose `build/build-manifest.json` names the artifact.
    #[arg(long)]
    pub spec: Option<PathBuf>,
    /// Build manifest path directly.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// Start the overlay's self-test that `build --self-test` made. It draws a fixed scene for 10
    /// seconds; `--args --seconds <1-600>` changes that.
    #[arg(long, conflicts_with_all = ["exe", "spec", "manifest"])]
    pub self_test: bool,
    /// Arguments passed to the produced cheat.
    #[arg(long, num_args = 0.., allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// Working directory for the produced cheat.
    #[arg(long)]
    pub workdir: Option<PathBuf>,
    /// Stage and launch on the paired game machine through the agent.
    #[arg(long)]
    pub remote: bool,
    /// Approve this window on the agent before launching (remote).
    #[arg(long)]
    pub approve_window: Option<u64>,
    /// Capture-card fallback: launch is unsupported and must be done by hand.
    #[arg(long)]
    pub capture_card: bool,
}

pub fn run(args: LaunchArgs) -> Result<ExitCode, TypedFailure> {
    if args.capture_card {
        return Err(makingrest_dma::launch_unsupported());
    }
    let (exe, built) = resolve_exe(&args)?;
    if !exe.is_file() {
        return Err(TypedFailure::new(
            "FileNotFound",
            format!("launch target {} does not exist", exe.display()),
            "build the cheat first (`makingrest-wb build --spec cheat.toml`)",
        ));
    }
    if args.remote {
        let desktop = RemoteDesktop::connect_stored(None)?;
        if let Some(window) = args.approve_window {
            desktop.approve_window(window)?;
        }
        let stamp = makingrest_wbcore::error::now_ms();
        let exe_name = exe
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "cheat.exe".into());
        let rel_exe = format!("run-{stamp}/{exe_name}");
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let exe_bytes = std::fs::read(&exe).map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", exe.display()),
                "check the build output",
            )
        })?;
        let sha256 = makingrest_wbcore::menu::sha256_hex(&exe_bytes);
        files.push((rel_exe.clone(), exe_bytes));
        if let Some(parent) = exe.parent()
            && let Ok(entries) = std::fs::read_dir(parent)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if path == exe {
                    continue;
                }
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                    && let Ok(bytes) = std::fs::read(&path)
                    && let Some(name) = path.file_name()
                {
                    files.push((format!("run-{stamp}/{}", name.to_string_lossy()), bytes));
                }
            }
        }
        let staged = desktop.stage_files(&files)?;
        let pid = desktop.launch(&rel_exe, &args.args, None)?;
        common::print_json(&json!({
            "ok": true,
            "remote": true,
            "pid": pid,
            "endpoint": desktop.endpoint(),
            "staged": staged,
            "exe": rel_exe,
            "sha256": sha256,
            "build_sha256": built.as_ref().map(|artifact| &artifact.sha256),
            "matches_build": matches_build(built.as_ref(), &sha256),
            // `sha256` is the staged file. Nothing on the agent says what is running: it has no
            // process list, and its window list shows neither hidden copies nor image paths.
            "running_sha256": null,
            "remote_instance_state": "unknown",
            "duplicate_check": "unavailable",
        }))?;
        return Ok(ExitCode::SUCCESS);
    }
    // A bare name would be looked up on PATH, which could start another file than the one hashed.
    let exe = std::path::absolute(&exe).unwrap_or(exe);
    let already_running = instances::running(&exe)?;
    // Only a build is refused. Any other program, such as a shell, may well run more than once.
    if built.is_some() && already_running.iter().any(|found| found.exe.is_some()) {
        return report_already_running(&exe, &already_running);
    }
    let unchanged = hold_unchanged(&exe).map_err(|e| hash_failed(&exe, &e))?;
    let sha256 = BinaryId::of_file(&exe)
        .map_err(|e| hash_failed(&exe, &e))?
        .0;
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(&args.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(workdir) = &args.workdir {
        cmd.current_dir(workdir);
    } else if let Some(parent) = exe.parent()
        && !parent.as_os_str().is_empty()
    {
        cmd.current_dir(parent);
    }
    keep_output_from_children();
    let mut child = cmd.spawn().map_err(|e| {
        TypedFailure::new(
            "LaunchFailed",
            format!("could not start {}: {e}", exe.display()),
            "check the executable architecture and any required DLLs beside it",
        )
    })?;
    drop(unchanged);
    let relaunched = instances::relaunched(&exe, &mut child, &already_running);
    common::print_json(&json!({
        "ok": true,
        "remote": false,
        "pid": child.id(),
        "exe": exe,
        "sha256": sha256,
        "build_sha256": built.as_ref().map(|artifact| &artifact.sha256),
        "matches_build": matches_build(built.as_ref(), &sha256),
        "relaunched": relaunched,
        "already_running": already_running,
        "args": args.args,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// Whether the file is still what the build wrote, or None when it is not from a known build.
fn matches_build(built: Option<&Artifact>, sha256: &str) -> Option<bool> {
    built.map(|artifact| artifact.sha256.eq_ignore_ascii_case(sha256))
}

fn report_already_running(exe: &Path, found: &[Instance]) -> Result<ExitCode, TypedFailure> {
    let list = found
        .iter()
        .map(|instance| {
            let sha256 = instance.sha256.as_deref().unwrap_or("unknown");
            format!("pid {} (sha256 {sha256})", instance.pid)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let failure = ErrorEnvelope::from(TypedFailure::new(
        "AlreadyRunning",
        format!(
            "{} is already running as {list}; no second instance was started",
            exe.display()
        ),
        "use the running instance if its sha256 is the build you want, or close it and launch again",
    ));
    common::print_json(&failure.with_result(json!({
        "exe": exe,
        "sha256": BinaryId::of_file(exe).ok().map(|id| id.0),
        "already_running": found,
    })))?;
    Ok(ExitCode::from(1))
}

fn hash_failed(exe: &Path, error: &std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "HashFailed",
        format!("could not hash {}: {error}", exe.display()),
        "wait for whatever is writing the file, such as a build, and launch again",
    )
}

/// Keeps the file from being written or replaced until the returned handle is dropped, so the
/// binary that starts is the one that was hashed. Other systems have no such lock.
fn hold_unchanged(exe: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(exe)
}

/// Stops programs started after this from inheriting this process's output. A launched program
/// that holds a pipe open would keep whoever reads `launch`'s output waiting until it closes.
#[cfg(windows)]
fn keep_output_from_children() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{
        HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
    };
    for handle in [
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: this only changes a flag on a handle this process owns. It fails harmlessly when
        // there is no such output.
        unsafe {
            let _ = SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
        }
    }
}

/// Elsewhere the program's own null output takes the place of these.
#[cfg(not(windows))]
fn keep_output_from_children() {}

/// The EXE to start, and what its build recorded about it.
fn resolve_exe(args: &LaunchArgs) -> Result<(PathBuf, Option<Artifact>), TypedFailure> {
    if let Some(exe) = &args.exe {
        return Ok((exe.clone(), built_beside(exe)));
    }
    let manifest_path = if args.self_test {
        let path = BuildManifest::path_in(&build::self_test_dir());
        if !path.is_file() {
            return Err(TypedFailure::new(
                "BuildManifestMissing",
                format!("the self-test is not built: {} is missing", path.display()),
                "run `makingrest-wb build --self-test` first, or pass --manifest for one built with --out",
            ));
        }
        path
    } else if let Some(manifest) = &args.manifest {
        manifest.clone()
    } else if let Some(spec) = &args.spec {
        let spec_dir = spec
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        BuildManifest::path_in(&spec_dir.join("build"))
    } else {
        return Err(TypedFailure::invalid_argument(
            "no launch target was given",
            "pass --exe <path>, --spec <cheat.toml>, --manifest <build-manifest.json>, or --self-test",
        ));
    };
    let manifest = BuildManifest::load(&manifest_path)?;
    let artifact = manifest.launch_artifact().ok_or_else(|| {
        TypedFailure::new(
            "BuildManifestMissing",
            format!("{} lists no artifacts", manifest_path.display()),
            "rebuild with `makingrest-wb build --spec <cheat.toml>`",
        )
    })?;
    Ok((PathBuf::from(&artifact.path), Some(artifact.clone())))
}

/// What the manifest in the EXE's own folder says about it, when a build wrote it there.
fn built_beside(exe: &Path) -> Option<Artifact> {
    let manifest = BuildManifest::load(&BuildManifest::path_in(exe.parent()?)).ok()?;
    let name = exe.file_name()?;
    manifest.artifacts.into_iter().find(|artifact| {
        Path::new(&artifact.path)
            .file_name()
            .is_some_and(|built| built.eq_ignore_ascii_case(name))
    })
}
