//! Runs the bundled Unity asset decoder, `scripts/unitypy/unity_assets.py`. It is a process of its
//! own, since UnityPy is made for files that are what they say they are.

use super::isolated::{Work, unusable};
use crate::common;
use makingrest_dump::unity_assets::{self, UnityAssets};
use makingrest_wbcore::{TypedFailure, WbResult};
use std::process::Command;
use std::time::Duration;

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
    let work = Work::new("unity")?;
    let input = work.0.join("input");
    std::fs::write(&input, bytes).map_err(|e| unusable(&input, &e))?;
    let mut command = Command::new(&tool.path);
    command
        // No settings or packages of the user, and nothing is written next to the script.
        .args(["-I", "-B"])
        .arg(tool.root.join(SCRIPT))
        .arg(&input)
        .arg(work.0.join("output.json"));
    work.run(&mut command, TIMEOUT, failed)?;
    unity_assets::parse(&work.read("output.json", MAX_OUTPUT_BYTES, failed)?)
}

fn failed(why: &str) -> TypedFailure {
    TypedFailure::new(
        "UnityDecoderFailed",
        format!("the Unity decoder failed: {why}"),
        "run `makingrest-wb payload verify unitypy`; if that passes, the file is one the decoder cannot handle",
    )
}
