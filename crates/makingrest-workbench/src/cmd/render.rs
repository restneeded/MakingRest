//! `makingrest-wb render capture`: what a RenderDoc capture (.rdc) of one frame draws. Nothing is
//! stored, and no game or RenderDoc window is started.
//!
//! The bundled reader, `scripts/renderdoc/render_capture.cpp`, opens the file with the replay API
//! of the pinned RenderDoc in a process of its own, and answers with JSON. There is no other way to
//! read a capture: if the reader refuses it or fails, that is the answer.

use super::artifact::PageArgs;
use super::isolated::Work;
use crate::common;
use clap::Subcommand;
use makingrest_payload::verify::sha256_file;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

const TOOL: &str = "renderdoc";
const SCHEMA: u32 = 1;

/// Enough for a full page of the longest names and deepest parents.
const MAX_OUTPUT_BYTES: u64 = 32 * 1024 * 1024;

/// The largest capture that is opened.
const MAX_CAPTURE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Opening a large capture makes all its resources and shaders again.
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Subcommand)]
pub enum RenderCmd {
    /// List the draws and other events of a RenderDoc capture (.rdc), with the markers they are in.
    /// Replays the capture on the GPU of this PC for each page. Starts no game and stores nothing.
    Capture {
        /// The .rdc file, of up to 16 GiB.
        #[arg(long)]
        file: PathBuf,
        /// Leave out what is not a draw, such as markers, clears, copies, and dispatches. A cursor
        /// means the same with and without this.
        #[arg(long)]
        draws: bool,
        #[command(flatten)]
        page: PageArgs,
    },
}

pub fn run(cmd: RenderCmd) -> WbResult<ExitCode> {
    match cmd {
        RenderCmd::Capture { file, draws, page } => capture(&file, draws, &page),
    }
}

// What render_capture.cpp writes.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    schema: u32,
    tool: String,
    result: Option<Listing>,
    error: Option<Problem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Problem {
    code: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    capture: Capture,
    items: Vec<Action>,
    next: Option<u64>,
}

/// The whole capture, whatever the page has of it.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    /// As the file names it. `api` is what RenderDoc makes of it.
    driver: String,
    api: String,
    replay_api: String,
    /// Replayed by a software renderer, and not by a GPU.
    software_gpu: bool,
    degraded: bool,
    /// RenderDoc would rather replay it on the kind of device it is from.
    remote_suggested: bool,
    recorded_on: String,
    actions: u64,
    draws: u64,
    /// The instances of all draws together.
    draw_instances: u64,
    dispatches: u64,
    markers: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Action {
    /// The place among all actions of the capture.
    position: u64,
    /// What RenderDoc knows the action by. It is the same each time this file is opened.
    event_id: u32,
    /// The first of the API calls since the action before, such as those that set its state.
    first_event_id: u32,
    /// Of RenderDoc. Markers share the one of what comes after them.
    action_id: u32,
    name: String,
    kind: String,
    /// The `ActionFlags` of RenderDoc.
    flags: u32,
    draw: Option<Draw>,
    /// The thread groups of a dispatch or mesh dispatch, or the size of a ray dispatch.
    groups: Option<[u32; 3]>,
    children: u64,
    /// How many of the outermost parents are not in `parents`.
    parents_omitted: u64,
    /// The markers and other actions that this is in, outermost first.
    parents: Vec<Parent>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Draw {
    indexed: bool,
    instanced: bool,
    indirect: bool,
    /// Indices if `indexed`, and vertices otherwise, of one instance.
    count: u32,
    instances: u32,
    first_index: u32,
    base_vertex: i32,
    first_vertex: u32,
    first_instance: u32,
    /// The place in a multi-draw.
    draw_index: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Parent {
    event_id: u32,
    name: String,
    kind: String,
}

fn capture(file: &Path, draws: bool, page: &PageArgs) -> WbResult<ExitCode> {
    let unreadable = |e: std::io::Error| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", file.display()),
            "pass the path of a .rdc file that no other program is writing",
        )
    };
    let tool = common::payload()?
        .resolve(TOOL)
        .map_err(common::payload_error)?;
    // The reader has another working folder.
    let path = std::path::absolute(file).map_err(unreadable)?;
    // A capture can be too large to copy. This stays open, so that what is replayed is what was
    // hashed.
    let held = hold(&path).map_err(unreadable)?;
    let size = held.metadata().map_err(unreadable)?.len();
    if size > MAX_CAPTURE_BYTES {
        return Err(TypedFailure::new(
            "FileTooLarge",
            format!(
                "{} is larger than the limit of {MAX_CAPTURE_BYTES} bytes",
                file.display()
            ),
            "capture a single frame of a simpler scene",
        ));
    }
    let (sha256, bytes) = sha256_file(&path).map_err(unreadable)?;

    let work = Work::new("render")?;
    let mut command = Command::new(&tool.path);
    command
        .arg(&path)
        .arg(work.0.join("output.json"))
        .arg(work.0.join("renderdoc.log"))
        .arg(page.after.to_string())
        .arg(page.limit.to_string())
        .arg(if draws { "draws" } else { "all" })
        // What RenderDoc leaves there goes away with the folder.
        .env("TEMP", &work.0)
        .env("TMP", &work.0);
    work.run(&mut command, TIMEOUT, failed)?;
    let output = work.read("output.json", MAX_OUTPUT_BYTES, failed)?;
    drop(held);

    let (tool, listing) = parse(&output, page.after, page.limit.into(), draws)?;
    common::print_json(&json!({
        "source": {
            "name": file.file_name().map(|name| name.to_string_lossy()),
            "sha256": sha256,
            "bytes": bytes,
        },
        "tool": tool,
        "capture": listing.capture,
        "filter": if draws { "draws" } else { "all" },
        "items": listing.items,
        "next": listing.next,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// Opens the file so that nobody can write, rename, or delete it until this is closed.
fn hold(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

fn parse(output: &[u8], after: u64, limit: u64, draws: bool) -> WbResult<(String, Listing)> {
    let broken = |why: String| {
        TypedFailure::new(
            "RenderReaderFailed",
            format!("the output of the RenderDoc capture reader cannot be used: {why}"),
            "reinstall MakingRest, so that the reader is the one of this version",
        )
    };
    let output: Output = serde_json::from_slice(output).map_err(|e| broken(e.to_string()))?;
    if output.schema != SCHEMA {
        return Err(broken(format!(
            "it has the schema {}, not {SCHEMA}",
            output.schema
        )));
    }
    let listing = match (output.result, output.error) {
        (Some(listing), None) => listing,
        (None, Some(problem)) => return Err(refused(&problem)),
        _ => return Err(broken("it has no single result".into())),
    };
    if listing.items.len() as u64 > limit {
        return Err(broken(format!("it has more than {limit} entries")));
    }
    // A cursor that does not move on would be followed forever.
    let mut least = after;
    for item in &listing.items {
        if item.position < least || item.position >= listing.capture.actions {
            return Err(broken(format!(
                "position {} is out of order",
                item.position
            )));
        }
        if draws && item.draw.is_none() {
            return Err(broken(format!("event {} is not a draw", item.event_id)));
        }
        least = item.position + 1;
    }
    if let Some(next) = listing.next
        && (listing.items.is_empty() || next < least || next >= listing.capture.actions)
    {
        return Err(broken(format!("the cursor {next} is out of order")));
    }
    Ok((output.tool, listing))
}

fn refused(problem: &Problem) -> TypedFailure {
    let (code, fix) = match problem.code.as_str() {
        "not_capture" => (
            "RenderCaptureInvalid",
            "pass a .rdc file that RenderDoc saved",
        ),
        "malformed" => (
            "RenderCaptureMalformed",
            "the file is damaged or was not saved completely; copy it again, or capture the frame again",
        ),
        "version" => (
            "RenderCaptureVersionUnsupported",
            "capture the frame again with RenderDoc 1.47, which is the bundled one",
        ),
        "backend" => (
            "RenderCaptureBackendUnsupported",
            "pass a D3D11, D3D12, Vulkan, or OpenGL capture that was made on Windows",
        ),
        "embedded_runtime" => (
            "RenderCaptureEmbeddedRuntime",
            "the capture would load D3D12 DLLs out of the file, which is refused; pass one of a program without its own D3D12 runtime",
        ),
        "replay_unavailable" => (
            "RenderCaptureReplayUnavailable",
            "replay needs a GPU and driver that can do what the program used; run this on the PC the capture is from",
        ),
        "replay_failed" => (
            "RenderCaptureReplayFailed",
            "RenderDoc could not replay the capture; update the GPU driver, or capture the frame again",
        ),
        other => return failed(&format!("it gave the unknown reason {other:?}")),
    };
    let message: Vec<&str> = problem.message.split_whitespace().collect();
    TypedFailure::new(
        code,
        format!("the capture cannot be listed: {}", message.join(" ")),
        fix,
    )
}

fn failed(why: &str) -> TypedFailure {
    TypedFailure::new(
        "RenderReaderFailed",
        format!("the RenderDoc capture reader failed: {why}"),
        "run `makingrest-wb payload verify renderdoc`; if that passes, the capture is one that RenderDoc cannot handle",
    )
}
