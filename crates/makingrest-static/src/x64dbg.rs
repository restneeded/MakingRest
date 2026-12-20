//! x64dbg is the optional debugger fallback. Scripts run through the absolute exe.

use makingrest_wbcore::{TypedFailure, WbResult};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Runs `x64dbg.exe -s <script>` and returns its stdout. A missing exe is typed.
pub fn run_script(x64dbg: &Path, script: &Path) -> WbResult<String> {
    if !x64dbg.is_file() {
        return Err(TypedFailure::new(
            "StaticUnavailable",
            format!("x64dbg was not found at {}", x64dbg.display()),
            "run `makingrest-wb payload verify x64dbg` or reinstall MakingRest",
        ));
    }
    let mut child = Command::new(x64dbg)
        .arg("-s")
        .arg(script)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            TypedFailure::new(
                "X64dbgFailed",
                format!("could not start x64dbg: {e}"),
                "check the bundled x64dbg build",
            )
        })?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TypedFailure::new(
                    "X64dbgFailed",
                    "x64dbg timed out",
                    "close x64dbg and retry, or use the CE bridge",
                ));
            }
            Err(e) => {
                return Err(TypedFailure::new(
                    "X64dbgFailed",
                    format!("waiting for x64dbg failed: {e}"),
                    "close x64dbg and retry",
                ));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| TypedFailure::new("X64dbgFailed", e.to_string(), "retry the command"))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
