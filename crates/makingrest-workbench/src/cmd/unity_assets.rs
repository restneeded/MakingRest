//! Runs the bundled Unity asset decoder, `scripts/unitypy/unity_assets.py`. It is a process of its
//! own, since UnityPy is made for files that are what they say they are.

use crate::common;
use makingrest_dump::unity_assets::{self, UnityAssets};
use makingrest_wbcore::{TypedFailure, WbResult};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TOOL: &str = "unitypy";
const SCRIPT: &str = "unity_assets.py";

/// The decoder writes no more than this.
const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

/// Its own limits end it long before this.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Decodes `bytes`, which are written to a file again, so that what is decoded is what was hashed.
pub fn decode(bytes: &[u8]) -> WbResult<UnityAssets> {
    let tool = common::payload()?
        .resolve(TOOL)
        .map_err(common::payload_error)?;
    let work = Work::new()?;
    let (input, output) = (work.0.join("input"), work.0.join("output.json"));
    std::fs::write(&input, bytes).map_err(|e| unusable(&input, &e))?;
    run(&tool.path, &tool.root.join(SCRIPT), &work.0)?;
    let mut json = Vec::new();
    File::open(&output)
        .and_then(|file| file.take(MAX_OUTPUT_BYTES + 1).read_to_end(&mut json))
        .map_err(|e| failed(&format!("it left no output that can be read: {e}")))?;
    if json.len() as u64 > MAX_OUTPUT_BYTES {
        return Err(failed("its output is too large"));
    }
    unity_assets::parse(&json)
}

fn run(python: &Path, script: &Path, work: &Path) -> WbResult<()> {
    let log = work.join("log.txt");
    let stderr = File::create(&log).map_err(|e| unusable(&log, &e))?;
    let mut child = Command::new(python)
        // No settings or packages of the user, and nothing is written next to the script.
        .args(["-I", "-B"])
        .arg(script)
        .arg(work.join("input"))
        .arg(work.join("output.json"))
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .map_err(|e| failed(&format!("could not run {}: {e}", python.display())))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(&match result {
                    Err(e) => format!("could not wait for it: {e}"),
                    _ => format!("it took longer than {} seconds", TIMEOUT.as_secs()),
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

fn failed(why: &str) -> TypedFailure {
    TypedFailure::new(
        "UnityDecoderFailed",
        format!("the Unity decoder failed: {why}"),
        "run `makingrest-wb payload verify unitypy`; if that passes, the file is one the decoder cannot handle",
    )
}

fn unusable(path: &Path, error: &std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "FileWriteFailed",
        format!("could not write {}: {error}", path.display()),
        "make sure that the temporary folder can be written to and has free space",
    )
}

/// A new folder that is deleted again, also when the decoder fails.
struct Work(PathBuf);

impl Work {
    fn new() -> WbResult<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let name = format!(
            "makingrest-unity-{}-{}",
            std::process::id(),
            now.unwrap_or_default().as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        // Fails if it is there already, so nothing else is in it.
        std::fs::create_dir(&path).map_err(|e| unusable(&path, &e))?;
        Ok(Self(path))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
