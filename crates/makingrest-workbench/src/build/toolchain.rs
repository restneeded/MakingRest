//! Resolving and invoking the bundled clang/lld with absolute paths (no PATH lookup).

use crate::common;
use makingrest_wbcore::{TypedFailure, WbResult};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LLVM_ID: &str = "llvm";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub clang: PathBuf,
    pub lld_link: Option<PathBuf>,
    pub sysroot: Option<PathBuf>,
    pub payload_dir: Option<PathBuf>,
}

impl Toolchain {
    pub fn info(&self) -> crate::build::manifest::ToolchainInfo {
        crate::build::manifest::ToolchainInfo {
            clang: self.clang.to_string_lossy().into_owned(),
            lld_link: self
                .lld_link
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            sysroot: self
                .sysroot
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        }
    }
}

/// Resolves clang from the payload manifest (`llvm`), with `MAKINGREST_CLANG` as a
/// development override. There is no PATH search.
pub fn resolve() -> WbResult<Toolchain> {
    let mut payload_error: Option<TypedFailure> = None;
    if let Ok(payload) = common::payload() {
        match payload.resolve(LLVM_ID) {
            Ok(resolved) => {
                let payload_dir = payload.payload_dir().to_path_buf();
                let lld = payload_dir
                    .join("toolchains")
                    .join("llvm")
                    .join("bin")
                    .join("lld-link.exe");
                let sysroot_dir = payload_dir.join("sysroot").join("win-x64");
                let sysroot = if sysroot_dir.is_dir() {
                    Some(sysroot_dir)
                } else {
                    std::env::var_os("MAKINGREST_SYSROOT").map(PathBuf::from)
                };
                return Ok(Toolchain {
                    clang: resolved.path,
                    lld_link: lld.is_file().then_some(lld),
                    sysroot,
                    payload_dir: Some(payload_dir),
                });
            }
            Err(e) => payload_error = Some(common::payload_error(e)),
        }
    }
    if let Some(clang) = std::env::var_os("MAKINGREST_CLANG").filter(|v| !v.is_empty()) {
        let sysroot = std::env::var_os("MAKINGREST_SYSROOT").map(PathBuf::from);
        return Ok(Toolchain {
            clang: PathBuf::from(clang),
            lld_link: None,
            sysroot,
            payload_dir: std::env::var_os("MAKINGREST_ROOT")
                .map(PathBuf::from)
                .map(|r| r.join("payload")),
        });
    }
    Err(TypedFailure::new(
        "BuildToolMissing",
        format!(
            "bundled clang was not found: {}",
            payload_error
                .map(|e| e.message)
                .unwrap_or_else(|| "no payload is installed".into())
        ),
        "run `makingrest-wb payload verify llvm`, or set MAKINGREST_CLANG for a development build",
    ))
}

/// The compiler's own header folder, `<llvm>/lib/clang/<version>/include`.
pub fn clang_headers(clang: &Path) -> Option<PathBuf> {
    let versions = clang.parent()?.parent()?.join("lib").join("clang");
    std::fs::read_dir(versions)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("include"))
        .find(|dir| dir.join("xmmintrin.h").is_file())
}

/// Builds a `Command` for a tool path, wrapping `.cmd`/`.bat` through absolute cmd.exe.
pub fn command(program: &Path, args: &[String]) -> Command {
    #[cfg(windows)]
    let is_script = program
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    #[cfg(windows)]
    if is_script {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let mut cmd = Command::new(root.join("System32").join("cmd.exe"));
        cmd.arg("/C").arg(program).args(args);
        return cmd;
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    cmd
}

/// Runs a tool, returning stdout+stderr capped, and a typed failure on non-zero exit.
pub fn run_tool(program: &Path, args: &[String]) -> Result<(i32, String), TypedFailure> {
    if !program.is_file() {
        return Err(TypedFailure::new(
            "BuildToolMissing",
            format!("build tool {} does not exist", program.display()),
            "run `makingrest-wb payload verify llvm` or reinstall MakingRest",
        ));
    }
    let output = command(program, args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            TypedFailure::new(
                "BuildFailed",
                format!("could not start {}: {e}", program.display()),
                "check the bundled tool is executable and its DLLs are beside it",
            )
        })?;
    let exit = output.status.code().unwrap_or(-1);
    let mut log = String::from_utf8_lossy(&output.stdout).into_owned();
    log.push_str(&String::from_utf8_lossy(&output.stderr));
    if log.len() > 8000 {
        let mut cut = 8000;
        while cut > 0 && !log.is_char_boundary(cut) {
            cut -= 1;
        }
        log.truncate(cut);
        log.push_str("\n... (truncated)");
    }
    if exit != 0 {
        return Err(TypedFailure::new(
            "BuildFailed",
            format!("{} exited with {exit}:\n{log}", program.display()),
            "check the build spec sources/includes and that the bundled sysroot has the needed headers and import libs",
        ));
    }
    Ok((exit, log))
}
