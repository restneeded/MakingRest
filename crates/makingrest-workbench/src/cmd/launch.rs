//! `makingrest-wb launch`

use crate::build::{self, manifest::BuildManifest};
use crate::common;
use clap::Args;
use makingrest_remote::RemoteDesktop;
use makingrest_wbcore::TypedFailure;
use serde_json::json;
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
    let exe = resolve_exe(&args)?;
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
        }))?;
        return Ok(ExitCode::SUCCESS);
    }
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
    let child = cmd.spawn().map_err(|e| {
        TypedFailure::new(
            "LaunchFailed",
            format!("could not start {}: {e}", exe.display()),
            "check the executable architecture and any required DLLs beside it",
        )
    })?;
    common::print_json(&json!({
        "ok": true,
        "remote": false,
        "pid": child.id(),
        "exe": exe,
        "args": args.args,
    }))?;
    Ok(ExitCode::SUCCESS)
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

fn resolve_exe(args: &LaunchArgs) -> Result<PathBuf, TypedFailure> {
    if let Some(exe) = &args.exe {
        return Ok(exe.clone());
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
    Ok(PathBuf::from(&artifact.path))
}
