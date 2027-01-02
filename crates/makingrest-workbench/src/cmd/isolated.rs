//! Runs a bundled tool that reads files which may not be what they say they are. It is a process of
//! its own with a working folder of its own, and its answer is a file in there.

use makingrest_wbcore::{TypedFailure, WbResult};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A new folder that is deleted again, also when the tool fails.
pub struct Work(pub PathBuf);

impl Work {
    pub fn new(what: &str) -> WbResult<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let name = format!(
            "makingrest-{what}-{}-{}",
            std::process::id(),
            now.unwrap_or_default().as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        // Fails if it is there already, so nothing else is in it.
        std::fs::create_dir(&path).map_err(|e| unusable(&path, &e))?;
        Ok(Self(path))
    }

    /// Runs the tool in this folder until it ends or `timeout` is over. `failed` makes the failure
    /// of why it did not work, with the last line of what it wrote to stderr.
    pub fn run(
        &self,
        command: &mut Command,
        timeout: Duration,
        failed: impl Fn(&str) -> TypedFailure,
    ) -> WbResult<()> {
        let log = self.0.join("stderr.txt");
        let stderr = File::create(&log).map_err(|e| unusable(&log, &e))?;
        let program = PathBuf::from(command.get_program());
        let mut child = command
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .map_err(|e| failed(&format!("could not run {}: {e}", program.display())))?;
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(failed(&match result {
                        Err(e) => format!("could not wait for it: {e}"),
                        _ => format!("it took longer than {} seconds", timeout.as_secs()),
                    }));
                }
            }
        };
        if status.success() {
            return Ok(());
        }
        let mut text = Vec::new();
        let _ = File::open(&log).and_then(|file| file.take(64 * 1024).read_to_end(&mut text));
        let text = String::from_utf8_lossy(&text);
        let last = text.lines().rfind(|line| !line.trim().is_empty());
        let last: String = last.unwrap_or_default().trim().chars().take(300).collect();
        Err(failed(&format!(
            "it exited with {:?}: {last}",
            status.code()
        )))
    }

    /// Reads a file that the tool left here, if it is not larger than `most`.
    pub fn read(
        &self,
        name: &str,
        most: u64,
        failed: impl Fn(&str) -> TypedFailure,
    ) -> WbResult<Vec<u8>> {
        let mut bytes = Vec::new();
        File::open(self.0.join(name))
            .and_then(|file| file.take(most + 1).read_to_end(&mut bytes))
            .map_err(|e| failed(&format!("it left no output that can be read: {e}")))?;
        if bytes.len() as u64 > most {
            return Err(failed("its output is too large"));
        }
        Ok(bytes)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn unusable(path: &Path, error: &std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "FileWriteFailed",
        format!("could not write {}: {error}", path.display()),
        "make sure that the temporary folder can be written to and has free space",
    )
}
