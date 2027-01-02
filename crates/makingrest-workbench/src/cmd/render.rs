//! `makingrest-wb render`: what a RenderDoc capture (.rdc) of one frame draws, where a draw of it
//! puts its vertices, and what becomes of a draw at one pixel. Nothing is stored, and no game or RenderDoc window is started.
//!
//! The bundled reader, `scripts/renderdoc/render_capture.cpp`, opens the file with the replay API
//! of the pinned RenderDoc in a process of its own, and answers with JSON. There is no other way to
//! read a capture: if the reader refuses it or fails, that is the answer.

mod camera;

use super::artifact::{PageArgs, parse_sha256};
use super::isolated::Work;
use crate::common;
use clap::{Args, Subcommand, ValueEnum};
use makingrest_payload::verify::sha256_file;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

const TOOL: &str = "renderdoc";
const SCHEMA: u32 = 1;

/// Enough for a full page of the longest names and deepest parents, and for the most vertices and
/// constants of a draw.
const MAX_OUTPUT_BYTES: u64 = 32 * 1024 * 1024;

/// The largest capture that is opened.
const MAX_CAPTURE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Opening a large capture makes all its resources and shaders again.
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The most instances of a draw in one answer, as in the reader.
const MAX_INSTANCES: usize = 16;

/// The most fragments of a draw at a pixel in one answer, as in the reader.
const MAX_FRAGMENTS: usize = 64;

/// The most writes to a render target that are replayed for a pixel, as in the reader.
const MAX_HISTORY: u64 = 4096;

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
    /// Describe one draw of a RenderDoc capture: its vertices after the vertex or geometry shader,
    /// the constants of all its shaders, and its viewports. Replays the capture on the GPU of this
    /// PC. Starts no game and stores nothing.
    Draw(DrawArgs),
    /// Tell what became of one draw of a D3D11 capture at one pixel of a color target: `visible`, or
    /// what rejected it there. `not_submitted` means that the draw has no fragment at the pixel, and
    /// not that something hides it. `visible` is about the time of the draw; a later one can still
    /// cover it. Replays the capture on the GPU of this PC. Starts no game and stores nothing.
    Pixel(PixelArgs),
    /// Find the constant that holds the camera, from saved answers of `render draw --vsin` about two
    /// or more draws of one view. Reads only those files. It names a camera only if exactly one
    /// constant explains every vertex; otherwise the result is `ambiguous` or `insufficient`.
    Camera(camera::CameraArgs),
}

#[derive(Args)]
pub struct DrawArgs {
    /// The .rdc file, of up to 16 GiB.
    #[arg(long)]
    file: PathBuf,
    /// The `event_id` of a draw that `render capture` lists.
    #[arg(long)]
    event: u32,
    /// The `source.sha256` that `render capture` gave with it. An event means nothing in another file.
    #[arg(long, value_parser = parse_sha256, value_name = "SHA256")]
    capture_sha256: String,
    /// Which instances to give the vertices of, counted from 0 whatever the first instance of the
    /// draw is. Repeat it, or separate them with commas, for up to 16.
    #[arg(long = "instance", value_delimiter = ',', default_value = "0")]
    instances: Vec<u32>,
    /// Which view, if the draw is for several at once, as in VR.
    #[arg(long, default_value_t = 0)]
    view: u32,
    /// The shader that the vertices come from.
    #[arg(long, value_enum, default_value_t = Stage::Vs)]
    stage: Stage,
    /// The `next` of a mesh in the answer before.
    #[arg(long, default_value_t = 0, value_name = "CURSOR")]
    after: u64,
    /// Most vertices of each instance. With 0, only how many there are.
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u16).range(0..=4096))]
    limit: u16,
    /// Where to start in each outermost array of constants, such as that with the matrices of all
    /// instances.
    #[arg(long, default_value_t = 0)]
    first_element: u32,
    /// Most elements of each array of constants.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u16).range(0..=256))]
    elements: u16,
    /// Also give this many bytes of each constant buffer as hex. Those that cannot be decoded always
    /// have up to 4096.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u16).range(0..=16384))]
    raw_bytes: u16,
    /// Also give what the vertex shader read for each vertex, matched by `element`. Not with
    /// `--stage gs`, which has other vertices.
    #[arg(long)]
    vsin: bool,
}

#[derive(Args)]
pub struct PixelArgs {
    /// The .rdc file, of up to 16 GiB.
    #[arg(long)]
    file: PathBuf,
    /// The `event_id` of a draw that `render capture` lists.
    #[arg(long)]
    event: u32,
    /// The `source.sha256` that `render capture` gave with it. An event means nothing in another file.
    #[arg(long, value_parser = parse_sha256, value_name = "SHA256")]
    capture_sha256: String,
    /// The column of the pixel, from the left of the target.
    #[arg(long)]
    x: u32,
    /// The row of the pixel, from the top of the target.
    #[arg(long)]
    y: u32,
    /// The slot of the color target, if the draw has several.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=7), value_name = "SLOT")]
    target: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Vs,
    Gs,
}

pub fn run(cmd: RenderCmd) -> WbResult<ExitCode> {
    match cmd {
        RenderCmd::Capture { file, draws, page } => capture(&file, draws, &page),
        RenderCmd::Draw(args) => draw(&args),
        RenderCmd::Pixel(args) => pixel(&args),
        RenderCmd::Camera(args) => camera::run(&args),
    }
}

// What render_capture.cpp writes.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output<T> {
    schema: u32,
    tool: String,
    result: Option<T>,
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    capture: Capture,
    action: Action,
    viewports: Vec<Viewport>,
    constants: Vec<Block>,
    constants_omitted: u64,
    meshes: Vec<Mesh>,
}

/// A number as the shader has it. JSON has none for the others.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum Scalar {
    Number(Number),
    Other(NotFinite),
}

#[derive(Debug, Deserialize, Serialize)]
enum NotFinite {
    #[serde(rename = "nan")]
    Nan,
    #[serde(rename = "inf")]
    Infinity,
    #[serde(rename = "-inf")]
    MinusInfinity,
}

/// In pixels of the render target, from its top left. The height can be negative in Vulkan.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Viewport {
    index: u32,
    enabled: bool,
    x: Scalar,
    y: Scalar,
    width: Scalar,
    height: Scalar,
    min_depth: Scalar,
    max_depth: Scalar,
    scissor: Scissor,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scissor {
    enabled: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// A constant buffer that a shader of the draw declares.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Block {
    stage: String,
    /// The IDs of RenderDoc. They are the same each time this file is opened.
    shader: u64,
    /// The place among the constant buffers of the shader. `register` is where it is bound.
    slot: u32,
    name: String,
    register: u32,
    space: u32,
    array_element: u32,
    used: bool,
    buffer: Option<u64>,
    byte_offset: u64,
    declared_bytes: u64,
    /// Why there are no variables: `unbound`, `no_reflection`, or `too_large`.
    undecoded: Option<String>,
    variables: Vec<Variable>,
    variables_omitted: u64,
    raw: Option<Raw>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Variable {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    rows: u8,
    columns: u8,
    /// How the buffer stores a matrix. `values` always has one row after the other.
    row_major: Option<bool>,
    /// Null for a structure or an array, and for what is past the end of the buffer.
    values: Option<Vec<Scalar>>,
    /// How many an array has. `members` are then those that were asked for.
    elements: Option<u64>,
    members: Vec<Variable>,
    members_omitted: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    hex: String,
    truncated: bool,
}

/// One instance after a shader, before the division by w.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Mesh {
    /// The same mesh is often drawn more than once. This is which of them it is.
    event_id: u32,
    instance: u32,
    view: u32,
    stage: Stage,
    topology: String,
    vertex_count: u64,
    attributes: Vec<Attribute>,
    vertices: Vec<Vertex>,
    next: Option<u64>,
    /// Only if it was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vsin: Option<Inputs>,
}

/// What the input assembler read for the same elements as `vertices`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    attributes: Vec<InputAttribute>,
    vertices: Vec<InputVertex>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InputAttribute {
    name: String,
    /// How it is stored. Null if it is packed in a way that is not decoded.
    #[serde(rename = "type")]
    kind: Option<String>,
    components: u32,
    used: bool,
    per_instance: bool,
    buffer: Option<u64>,
    byte_offset: u64,
    byte_stride: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InputVertex {
    element: u64,
    /// The place in the vertex buffers of the game. Null where a strip starts again.
    index: Option<i64>,
    /// As in `attributes`. Null for what is not decoded or past the end of its buffer.
    values: Vec<Option<Vec<Scalar>>>,
}

impl Mesh {
    /// Whether each vertex has what the attributes say, and the inputs are of the same elements.
    fn is_shaped(&self) -> bool {
        let vertices = self.vertices.iter().all(|vertex| match vertex.vertex {
            None => vertex.values.is_empty(),
            Some(_) => vertex
                .values
                .iter()
                .map(|values| values.len() as u64)
                .eq(self.attributes.iter().map(|a| u64::from(a.components))),
        });
        let inputs = self.vsin.as_ref().is_none_or(|inputs| {
            inputs.vertices.len() == self.vertices.len()
                && inputs.vertices.iter().zip(&self.vertices).all(|(i, v)| {
                    i.element == v.element
                        && i.index.is_some() == v.vertex.is_some()
                        && match i.index {
                            None => i.values.is_empty(),
                            Some(_) => {
                                i.values.len() == inputs.attributes.len()
                                    && i.values.iter().zip(&inputs.attributes).all(|(v, a)| {
                                        v.as_ref().is_none_or(|v| {
                                            v.len() as u64 == u64::from(a.components)
                                        })
                                    })
                            }
                        }
                })
        });
        vertices && inputs
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Attribute {
    name: String,
    semantic_index: u32,
    system_value: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    components: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Vertex {
    /// The place in the draw, in the order of `topology`.
    element: u64,
    /// The same for elements that share a vertex. It is RenderDoc's number, and not the one of the
    /// vertex buffer of the game. Null where a strip starts again.
    vertex: Option<u64>,
    /// As in `attributes`.
    values: Vec<Vec<Scalar>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelHistory {
    capture: Capture,
    action: Action,
    pixel: [u32; 2],
    target: Target,
    /// How many writes to the target were replayed, up to the draw.
    history: u64,
    /// Of the fragment that got furthest.
    visibility: Visibility,
    /// Of all fragments, also those that are omitted.
    counts: Counts,
    /// RenderDoc counts no more fragments than this has, so there can be others.
    saturated: bool,
    fragments: Vec<Fragment>,
    fragments_omitted: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    slot: u8,
    /// The ID of RenderDoc.
    texture: u64,
    mip: u32,
    slice: u32,
    /// Of this mip.
    width: u32,
    height: u32,
}

/// What became of a fragment, from the one that gets least far to the one that gets furthest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Visibility {
    NotSubmitted,
    Clipped,
    ShaderDiscarded,
    DepthRejected,
    StencilRejected,
    Visible,
}

#[derive(Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    not_submitted: u64,
    clipped: u64,
    shader_discarded: u64,
    depth_rejected: u64,
    stencil_rejected: u64,
    visible: u64,
}

impl Counts {
    fn of(&mut self, visibility: Visibility) -> &mut u64 {
        match visibility {
            Visibility::NotSubmitted => &mut self.not_submitted,
            Visibility::Clipped => &mut self.clipped,
            Visibility::ShaderDiscarded => &mut self.shader_discarded,
            Visibility::DepthRejected => &mut self.depth_rejected,
            Visibility::StencilRejected => &mut self.stencil_rejected,
            Visibility::Visible => &mut self.visible,
        }
    }

    /// Each with how many there are, in the order of `Visibility`.
    fn all(&self) -> [(Visibility, u64); 6] {
        [
            (Visibility::NotSubmitted, self.not_submitted),
            (Visibility::Clipped, self.clipped),
            (Visibility::ShaderDiscarded, self.shader_discarded),
            (Visibility::DepthRejected, self.depth_rejected),
            (Visibility::StencilRejected, self.stencil_rejected),
            (Visibility::Visible, self.visible),
        ]
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fragment {
    /// The place among the fragments of the draw at the pixel, in the order they were drawn.
    index: u64,
    event_id: u32,
    action_id: u32,
    /// Counted over the draw as RenderDoc does. Null where RenderDoc cannot tell, as for what is
    /// clipped.
    primitive: Option<u32>,
    /// Counted from 0. Null for a draw of several, which RenderDoc does not tell apart.
    instance: Option<u32>,
    visibility: Visibility,
    /// The tests that it failed. The first one decides.
    failed: Vec<Test>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Test {
    Predication,
    SampleMask,
    BackfaceCull,
    DepthClip,
    Viewport,
    Scissor,
    ShaderDiscard,
    DepthBounds,
    DepthTest,
    StencilTest,
}

impl Test {
    fn visibility(self) -> Visibility {
        match self {
            Self::Predication => Visibility::NotSubmitted,
            Self::SampleMask
            | Self::BackfaceCull
            | Self::DepthClip
            | Self::Viewport
            | Self::Scissor => Visibility::Clipped,
            Self::ShaderDiscard => Visibility::ShaderDiscarded,
            Self::DepthBounds | Self::DepthTest => Visibility::DepthRejected,
            Self::StencilTest => Visibility::StencilRejected,
        }
    }
}

/// A capture that nobody can change while this exists.
struct Source {
    name: Option<String>,
    path: PathBuf,
    sha256: String,
    bytes: u64,
    _held: File,
}

impl Source {
    fn open(file: &Path) -> WbResult<Self> {
        let unreadable = |e: std::io::Error| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", file.display()),
                "pass the path of a .rdc file that no other program is writing",
            )
        };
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
        Ok(Self {
            name: file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            path,
            sha256,
            bytes,
            _held: held,
        })
    }

    /// What the reader answers to `request`.
    fn read(&self, tool: &Path, request: &[String]) -> WbResult<Vec<u8>> {
        let work = Work::new("render")?;
        let mut command = Command::new(tool);
        command
            .arg(&self.path)
            .arg(work.0.join("output.json"))
            .arg(work.0.join("renderdoc.log"))
            .args(request)
            // What RenderDoc leaves there goes away with the folder.
            .env("TEMP", &work.0)
            .env("TMP", &work.0);
        work.run(&mut command, TIMEOUT, failed)?;
        work.read("output.json", MAX_OUTPUT_BYTES, failed)
    }

    /// Refuses a capture other than the one that an event was listed in.
    fn expect(&self, file: &Path, sha256: &str) -> WbResult<()> {
        if self.sha256 == sha256 {
            return Ok(());
        }
        Err(TypedFailure::new(
            "RenderCaptureMismatch",
            format!(
                "the SHA-256 of {} is {}, not {sha256}",
                file.display(),
                self.sha256
            ),
            "list this file with `makingrest-wb render capture`, and use the event and SHA-256 from there",
        ))
    }

    fn json(&self) -> Value {
        json!({"name": self.name, "sha256": self.sha256, "bytes": self.bytes})
    }
}

fn reader() -> WbResult<PathBuf> {
    let tool = common::payload()?
        .resolve(TOOL)
        .map_err(common::payload_error)?;
    Ok(tool.path)
}

fn capture(file: &Path, draws: bool, page: &PageArgs) -> WbResult<ExitCode> {
    let reader = reader()?;
    let source = Source::open(file)?;
    let filter = if draws { "draws" } else { "all" };
    let request = [
        page.after.to_string(),
        page.limit.to_string(),
        filter.into(),
    ];
    let output = source.read(&reader, &request)?;
    let (tool, listing) = parse_listing(&output, page.after, page.limit.into(), draws)?;
    common::print_json(&json!({
        "source": source.json(),
        "tool": tool,
        "capture": listing.capture,
        "filter": filter,
        "items": listing.items,
        "next": listing.next,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn draw(args: &DrawArgs) -> WbResult<ExitCode> {
    if args.instances.len() > MAX_INSTANCES {
        return Err(TypedFailure::new(
            "InvalidArgument",
            format!(
                "{} instances are more than the limit of {MAX_INSTANCES}",
                args.instances.len()
            ),
            "ask for the others in another call",
        ));
    }
    if args.vsin && args.stage != Stage::Vs {
        return Err(TypedFailure::new(
            "InvalidArgument",
            "the vertices of a geometry shader are not those that the vertex shader read",
            "use --vsin with --stage vs",
        ));
    }
    let reader = reader()?;
    let source = Source::open(&args.file)?;
    source.expect(&args.file, &args.capture_sha256)?;
    let instances: Vec<String> = args.instances.iter().map(u32::to_string).collect();
    let stage = match args.stage {
        Stage::Vs => "vs",
        Stage::Gs => "gs",
    };
    let mut request = vec![
        "draw".into(),
        args.event.to_string(),
        // A comma would separate arguments for a batch file.
        instances.join("+"),
        args.view.to_string(),
        stage.into(),
        args.after.to_string(),
        args.limit.to_string(),
        args.first_element.to_string(),
        args.elements.to_string(),
        args.raw_bytes.to_string(),
    ];
    if args.vsin {
        request.push("vsin".into());
    }
    let output = source.read(&reader, &request)?;
    let (tool, draw) = parse_draw(&output, args)?;
    common::print_json(&json!({
        "source": source.json(),
        "tool": tool,
        "capture": draw.capture,
        "action": draw.action,
        "viewports": draw.viewports,
        "constants": draw.constants,
        "constants_omitted": draw.constants_omitted,
        "meshes": draw.meshes,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn pixel(args: &PixelArgs) -> WbResult<ExitCode> {
    let reader = reader()?;
    let source = Source::open(&args.file)?;
    source.expect(&args.file, &args.capture_sha256)?;
    let request = [
        "pixel".into(),
        args.event.to_string(),
        args.x.to_string(),
        args.y.to_string(),
        args.target.to_string(),
    ];
    let output = source.read(&reader, &request)?;
    let (tool, pixel) = parse_pixel(&output, args)?;
    common::print_json(&json!({
        "source": source.json(),
        "tool": tool,
        "capture": pixel.capture,
        "action": pixel.action,
        "pixel": pixel.pixel,
        "target": pixel.target,
        "history": pixel.history,
        "visibility": pixel.visibility,
        "counts": pixel.counts,
        "saturated": pixel.saturated,
        "fragments": pixel.fragments,
        "fragments_omitted": pixel.fragments_omitted,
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

fn broken(why: String) -> TypedFailure {
    TypedFailure::new(
        "RenderReaderFailed",
        format!("the output of the RenderDoc capture reader cannot be used: {why}"),
        "reinstall MakingRest, so that the reader is the one of this version",
    )
}

fn parse<T: DeserializeOwned>(output: &[u8]) -> WbResult<(String, T)> {
    let output: Output<T> = serde_json::from_slice(output).map_err(|e| broken(e.to_string()))?;
    if output.schema != SCHEMA {
        return Err(broken(format!(
            "it has the schema {}, not {SCHEMA}",
            output.schema
        )));
    }
    match (output.result, output.error) {
        (Some(result), None) => Ok((output.tool, result)),
        (None, Some(problem)) => Err(refused(&problem)),
        _ => Err(broken("it has no single result".into())),
    }
}

/// Checks that the answer is about what was asked for, above all which draw and instance it is.
fn parse_draw(output: &[u8], args: &DrawArgs) -> WbResult<(String, Description)> {
    let (tool, draw) = parse::<Description>(output)?;
    if draw.action.event_id != args.event || draw.action.draw.is_none() {
        return Err(broken(format!(
            "it describes event {} and not the draw {}",
            draw.action.event_id, args.event
        )));
    }
    if draw.meshes.len() != args.instances.len() {
        return Err(broken(format!("it has {} meshes", draw.meshes.len())));
    }
    for (mesh, &instance) in draw.meshes.iter().zip(&args.instances) {
        let of = |why: &str| Err(broken(format!("the mesh of instance {instance} {why}")));
        if (mesh.event_id, mesh.instance, mesh.view, mesh.stage)
            != (args.event, instance, args.view, args.stage)
        {
            return of("is another one");
        }
        let start = args.after.min(mesh.vertex_count);
        let end = start + mesh.vertices.len() as u64;
        if mesh.vertices.len() > args.limit.into() || end > mesh.vertex_count {
            return of("has too many vertices");
        }
        // A cursor that does not move on would be followed forever.
        let next = (args.limit != 0 && end < mesh.vertex_count).then_some(end);
        if mesh.next != next || (next.is_some() && end == start) {
            return of("has a wrong cursor");
        }
        for (element, vertex) in (start..).zip(&mesh.vertices) {
            if vertex.element != element {
                return of("has a vertex that does not fit");
            }
        }
        if !mesh.is_shaped() {
            return of("has a vertex that does not fit");
        }
        if mesh.vsin.is_some() != args.vsin {
            return of("does not have the inputs as they were asked for");
        }
    }
    Ok((tool, draw))
}

/// Checks that the answer is about the draw and pixel that were asked for, and agrees with itself.
fn parse_pixel(output: &[u8], args: &PixelArgs) -> WbResult<(String, PixelHistory)> {
    let (tool, pixel) = parse::<PixelHistory>(output)?;
    let Some(draw) = (pixel.action.draw.as_ref()).filter(|_| pixel.action.event_id == args.event)
    else {
        return Err(broken(format!(
            "it is about event {} and not the draw {}",
            pixel.action.event_id, args.event
        )));
    };
    let target = &pixel.target;
    if (pixel.pixel, target.slot) != ([args.x, args.y], args.target)
        || args.x >= target.width
        || args.y >= target.height
    {
        return Err(broken("it is about another pixel".into()));
    }
    let shown = pixel.fragments.len();
    if pixel.history > MAX_HISTORY
        || shown > MAX_FRAGMENTS
        || (pixel.fragments_omitted != 0 && shown != MAX_FRAGMENTS)
    {
        return Err(broken("it has a wrong number of fragments".into()));
    }
    let mut counts = Counts::default();
    for (index, fragment) in (0..).zip(&pixel.fragments) {
        let decided = fragment
            .failed
            .first()
            .map_or(Visibility::Visible, |test| test.visibility());
        if (fragment.index, fragment.event_id, fragment.action_id)
            != (index, args.event, pixel.action.action_id)
            || fragment
                .instance
                .is_some_and(|i| i >= draw.instances.max(1))
            || fragment.visibility != decided
        {
            return Err(broken(format!("the fragment {index} does not fit")));
        }
        *counts.of(fragment.visibility) += 1;
    }
    let (all, listed) = (pixel.counts.all(), counts.all());
    let total = all
        .iter()
        .try_fold(0u64, |sum, (_, count)| sum.checked_add(*count));
    let furthest = all.iter().rev().find(|(_, count)| *count != 0);
    if total != pixel.fragments_omitted.checked_add(shown as u64)
        || all
            .iter()
            .zip(&listed)
            .any(|(all, listed)| all.1 < listed.1)
        || pixel.visibility != furthest.map_or(Visibility::NotSubmitted, |(v, _)| *v)
    {
        return Err(broken("its fragments do not add up".into()));
    }
    Ok((tool, pixel))
}

fn parse_listing(
    output: &[u8],
    after: u64,
    limit: u64,
    draws: bool,
) -> WbResult<(String, Listing)> {
    let (tool, listing) = parse::<Listing>(output)?;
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
    Ok((tool, listing))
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
        "no_event" => (
            "RenderEventNotFound",
            "use the event_id of a draw that `makingrest-wb render capture --draws` lists",
        ),
        "not_draw" => (
            "RenderEventNotDraw",
            "use the event_id of a draw that `makingrest-wb render capture --draws` lists",
        ),
        "mesh_shader" => (
            "RenderMeshShaderUnsupported",
            "pass a draw without mesh shaders, such as one of the same object in another pass",
        ),
        "tessellation" => (
            "RenderTessellationUnsupported",
            "pass a draw without tessellation, such as one of the same object in another pass",
        ),
        "instance_range" => (
            "RenderInstanceNotFound",
            "count from 0, and stay below the `instances` of the draw",
        ),
        "view_range" => ("RenderViewNotFound", "leave out --view for a single view"),
        "stage_missing" => ("RenderStageNotBound", "use --stage vs"),
        "mesh_data" => (
            "RenderMeshUnavailable",
            "RenderDoc has no usable vertices for this draw; pass another draw of the same object",
        ),
        "pixel_backend" => (
            "RenderPixelBackendUnsupported",
            "pass a D3D11 capture; the draws of others can still be described with `makingrest-wb render draw`",
        ),
        "target_missing" => (
            "RenderTargetNotBound",
            "pass the --target slot of a color target that the draw has",
        ),
        "target_unwritten" => (
            "RenderTargetNotWritten",
            "pass the --target slot of a color target that the draw writes, or a draw that writes color",
        ),
        "target_unsupported" => (
            "RenderTargetUnsupported",
            "pass a draw to a 2D target without multisampling, such as one of the same object in another pass",
        ),
        "pixel_range" => (
            "RenderPixelOutOfRange",
            "count --x and --y from 0 at the top left, and stay within the target",
        ),
        "history_limit" => (
            "RenderPixelHistoryTooLong",
            "pass a draw that comes earlier in the frame, or one to a target with fewer draws",
        ),
        "pixel_ambiguous" => (
            "RenderPixelAmbiguous",
            "pass a pixel where the draw covers itself less, or another draw of the same object",
        ),
        "pixel_data" => (
            "RenderPixelHistoryUnavailable",
            "RenderDoc has no usable history for this target; pass another draw of the same object",
        ),
        other => return failed(&format!("it gave the unknown reason {other:?}")),
    };
    let message: Vec<&str> = problem.message.split_whitespace().collect();
    TypedFailure::new(
        code,
        format!("the capture cannot be read: {}", message.join(" ")),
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
