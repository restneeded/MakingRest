//! `render camera`: which constant of several draws takes world positions to the screen.
//!
//! It works on saved answers of `render draw --vsin` and replays nothing. Each vertex of them has the
//! position that the vertex shader read and the one it made, so a camera is a matrix for which
//!
//! ```text
//! layout * camera * model * position = position after the shader
//! ```
//!
//! holds for every vertex. `camera` has to be one constant with the same values in all draws, and
//! `model` is any affine constant of the draw, chosen for each instance. Constants are tried both as
//! they are and transposed, since a shader can have the vector on either side.

use super::{Action, Block, Capture, Inputs, Mesh, Scalar, Stage, Variable, Viewport};
use crate::common;
use clap::Args;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// `render draw` writes up to 32 MiB before it is indented.
const MAX_REPORT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_REPORTS: usize = 64;
/// The most vertices of an instance that are compared, spread over those in the reports.
const MAX_VERTICES: usize = 32;
/// Fewer say too little about the model matrix of an instance.
const MIN_VERTICES: usize = 3;
/// The most products of a vertex, a model matrix, and a camera.
const MAX_WORK: u64 = 1 << 28;

/// How far a clip coordinate can be off, for each unit of the terms it is the sum of. The shader has
/// 24 bits for each, and this is some 30 times the last one.
const CLIP_TOLERANCE: f64 = 2e-6;
/// How far a vertex in view can be off on the screen.
const PIXEL_TOLERANCE: f64 = 0.5;
/// Another candidate that explains this much of the vertices makes the best one doubtful.
const RIVAL_SCORE: f64 = 0.5;
/// How far the points have to leave their best plane, as part of their extent.
const MIN_DEPTH: f64 = 1e-3;

#[derive(Args)]
pub struct CameraArgs {
    /// A saved answer of `render draw --vsin`. Repeat it for each draw, all of one capture and view.
    #[arg(long = "draw", required = true, value_name = "FILE")]
    draws: Vec<PathBuf>,
    /// The input with the vertex positions. Without it, that is POSITION, ATTRIBUTE0, or the only
    /// one with "pos" in its name.
    #[arg(long, value_name = "NAME")]
    position: Option<String>,
    /// Most candidates to list, best first.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u16).range(1..=256))]
    limit: u16,
}

/// What `render draw` prints.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    source: ReportSource,
    tool: String,
    capture: Capture,
    action: Action,
    viewports: Vec<Viewport>,
    constants: Vec<Block>,
    constants_omitted: u64,
    meshes: Vec<Mesh>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReportSource {
    name: Option<String>,
    sha256: String,
    bytes: u64,
}

/// One row after the other, for vectors on the right.
type Matrix = [[f64; 4]; 4];

/// Which constant it is, in whatever draw.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Constant {
    block: String,
    space: u32,
    register: u32,
    array_element: u32,
    name: String,
}

/// Where a draw has a constant.
#[derive(Debug, Clone, Serialize)]
struct Binding {
    event_id: u32,
    shader: u64,
    slot: u32,
    buffer: Option<u64>,
    /// Of the block, and not of the constant in it.
    byte_offset: u64,
}

struct Found {
    /// None if some of it is missing or not finite.
    values: Option<Matrix>,
    row_major: Option<bool>,
    binding: Binding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Orientation {
    /// The constant times a column, as in `mul(m, v)`.
    AsGiven,
    /// A row times the constant, as in `mul(v, m)`.
    Transposed,
}

/// What the shader does to the result of the camera before it is the position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Layout {
    /// It negates y.
    flip_y: bool,
    /// It takes depths from -w..w to 0..w.
    remap_depth: bool,
}

/// The plain one is first, and is taken if several fit alike.
const LAYOUTS: [Layout; 4] = [
    Layout {
        flip_y: false,
        remap_depth: false,
    },
    Layout {
        flip_y: true,
        remap_depth: false,
    },
    Layout {
        flip_y: false,
        remap_depth: true,
    },
    Layout {
        flip_y: true,
        remap_depth: true,
    },
];

/// Pixels and depth are `offset + scale * clip / w`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Screen {
    offset: [f64; 3],
    scale: [f64; 3],
}

struct Point {
    input: [f64; 3],
    clip: [f64; 4],
}

struct Instance {
    event_id: u32,
    instance: u32,
    /// By element, so that pages and repeated reports of an instance add up.
    points: BTreeMap<u64, (i64, Point)>,
}

struct DrawEvidence {
    constants: BTreeMap<Constant, Found>,
    screen: Option<Screen>,
    instances: BTreeMap<u32, Instance>,
}

/// Model matrices that are the same, in one draw.
struct Model<'a> {
    matrix: Matrix,
    orientation: Orientation,
    sources: Vec<&'a Constant>,
}

#[derive(Debug, Clone, Serialize)]
struct ModelUse {
    event_id: u32,
    instance: u32,
    orientation: Orientation,
    /// The constants with these values. Which of them the shader reads is not known.
    constants: Vec<Constant>,
    #[serde(skip)]
    matrix: Matrix,
}

/// How a camera does with one layout.
#[derive(Default, Clone)]
struct Fit {
    matched: u64,
    /// For each instance that has a vertex that fits.
    models: Vec<ModelUse>,
    points: Vec<[f64; 3]>,
    max_pixel_error: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Camera,
    /// It explains every vertex, but another one does too, or nearly.
    Ambiguous,
    /// It explains at least half of the vertices, and not all.
    Partial,
    Mismatch,
    /// A model matrix of a candidate that fits.
    Model,
    /// Its values differ between the draws.
    PerDraw,
    /// A draw does not have it, or not all of its values.
    Missing,
    /// It changes nothing, so that the model matrix would have to be the camera too.
    Identity,
    /// It only projects, so that the model matrices go to view space and not to the world.
    ProjectionOnly,
    /// It fits, but every instance has the same model matrix. That could as well be the camera.
    SingleModel,
    /// It fits, but all points are in one plane.
    Flat,
}

#[derive(Serialize)]
struct Candidate {
    constant: Constant,
    /// Null if it was not compared, as are `layout` and `score`.
    orientation: Option<Orientation>,
    layout: Option<Layout>,
    /// The part of the vertices it explains, from 0 to 1.
    score: Option<f64>,
    matched: u64,
    verdict: Verdict,
    bindings: Vec<Binding>,
    #[serde(skip)]
    fit: Fit,
    #[serde(skip)]
    values: Option<Matrix>,
    #[serde(skip)]
    row_major: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Camera,
    Ambiguous,
    Insufficient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    SeveralFit,
    /// Fewer than two draws with enough vertices.
    TooFewDraws,
    /// The draws have different viewports, or one has none that can be used.
    Viewports,
    /// No 4x4 constant is the same in all draws.
    NoSharedMatrix,
    NoFit,
    ProjectionOnly,
    SingleModel,
    Flat,
}

#[derive(Serialize)]
struct Recipe {
    constant: Constant,
    orientation: Orientation,
    layout: Layout,
    row_major: Option<bool>,
    /// What 16 floats in a row are in the constant buffer: the rows of the camera for vectors on the
    /// right, or its columns. Before `layout`.
    memory_order: Option<&'static str>,
    perspective: bool,
    /// One row after the other, for a column (x, y, z, 1) of the world, with `layout` in it.
    world_to_clip: Matrix,
    screen: Screen,
    max_pixel_error: f64,
    bindings: Vec<Binding>,
    models: Vec<ModelUse>,
}

#[derive(Serialize)]
struct InstanceEvidence {
    event_id: u32,
    instance: u32,
    vertices: usize,
    /// It has enough vertices.
    used: bool,
}

#[derive(Serialize)]
struct Answer {
    outcome: Outcome,
    reason: Option<Reason>,
    source: ReportSource,
    view: u32,
    vertices: u64,
    instances: Vec<InstanceEvidence>,
    recipe: Option<Recipe>,
    candidates: Vec<Candidate>,
    candidates_omitted: usize,
    /// How many constants the reports leave out, all together. A camera is only known to be the one
    /// that fits among the rest.
    constants_omitted: u64,
}

pub fn run(args: &CameraArgs) -> WbResult<ExitCode> {
    if args.draws.len() > MAX_REPORTS {
        return Err(TypedFailure::new(
            "InvalidArgument",
            format!(
                "{} reports are more than the limit of {MAX_REPORTS}",
                args.draws.len()
            ),
            "leave some out; a few draws of different objects are enough",
        ));
    }
    let mut evidence = Evidence::default();
    for file in &args.draws {
        let report = read(file)?;
        evidence.add(file, report, args.position.as_deref())?;
    }
    common::print_json(&evidence.judge(args.limit.into())?)?;
    Ok(ExitCode::SUCCESS)
}

fn read(file: &Path) -> WbResult<Report> {
    let unreadable = |e: std::io::Error| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", file.display()),
            "pass the path of a saved answer of `makingrest-wb render draw --vsin`",
        )
    };
    let mut bytes = Vec::new();
    File::open(file)
        .map_err(unreadable)?
        .take(MAX_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err(TypedFailure::new(
            "FileTooLarge",
            format!(
                "{} is larger than the limit of {MAX_REPORT_BYTES} bytes",
                file.display()
            ),
            "describe the draw again with a lower --limit",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| invalid(file, &e.to_string()))
}

fn invalid(file: &Path, why: &str) -> TypedFailure {
    TypedFailure::new(
        "RenderReportInvalid",
        format!("{} cannot be used: {why}", file.display()),
        "save the answer of `makingrest-wb render draw --vsin` as it is, in UTF-8",
    )
}

#[derive(Default)]
struct Evidence {
    /// The capture and view that all reports are of, and the version of the reader.
    of: Option<(ReportSource, u32, String)>,
    draws: BTreeMap<u32, DrawEvidence>,
    constants_omitted: u64,
}

impl Evidence {
    fn add(&mut self, file: &Path, report: Report, position: Option<&str>) -> WbResult<()> {
        let event_id = report.action.event_id;
        if report.action.draw.is_none() || report.meshes.is_empty() {
            return Err(invalid(file, "it has no draw"));
        }
        for mesh in &report.meshes {
            if mesh.event_id != event_id || !mesh.is_shaped() {
                return Err(invalid(file, "a mesh does not fit the draw"));
            }
            let view = mesh.view;
            match &self.of {
                None => {
                    self.of = Some((report.source.clone(), view, report.tool.clone()));
                }
                Some((source, of, tool)) => {
                    if (&source.sha256, *of, tool) != (&report.source.sha256, view, &report.tool) {
                        return Err(TypedFailure::new(
                            "RenderReportMismatch",
                            format!(
                                "{} is of another capture, view, or version of the reader",
                                file.display()
                            ),
                            "describe all draws again from one capture, with the same --view",
                        ));
                    }
                }
            }
        }

        self.constants_omitted = self
            .constants_omitted
            .saturating_add(report.constants_omitted);

        // Where pixels are counted from in OpenGL depends on the render target.
        let y_down = match report.capture.api.as_str() {
            "d3d11" | "d3d12" => false,
            "vulkan" => true,
            api => {
                return Err(TypedFailure::new(
                    "RenderCaptureBackendUnsupported",
                    format!("the screen positions of {api} are not known"),
                    "pass draws of a D3D11, D3D12, or Vulkan capture",
                ));
            }
        };
        let screen = report
            .viewports
            .iter()
            .find(|v| v.index == 0 && v.enabled)
            .and_then(|v| screen(v, y_down));

        let draw = self.draws.entry(event_id).or_insert_with(|| DrawEvidence {
            constants: BTreeMap::new(),
            screen,
            instances: BTreeMap::new(),
        });
        for block in &report.constants {
            // What the other shaders have does not move vertices.
            if block.stage == "vertex" && block.used {
                for variable in &block.variables {
                    collect(block, event_id, variable, "", &mut draw.constants);
                }
            }
        }
        for mesh in &report.meshes {
            let points = points(mesh, position).map_err(|problem| match problem {
                Unusable::Shape(why) => invalid(file, why),
                Unusable::Position(names) => TypedFailure::new(
                    "RenderPositionNotFound",
                    format!(
                        "it is not clear which input of {} is the position: {}",
                        file.display(),
                        names.join(", ")
                    ),
                    "name one with three or four decoded components with --position, or pass another draw",
                ),
            })?;
            let instance = draw
                .instances
                .entry(mesh.instance)
                .or_insert_with(|| Instance {
                    event_id,
                    instance: mesh.instance,
                    points: BTreeMap::new(),
                });
            instance.points.extend(points);
        }
        Ok(())
    }

    fn judge(&self, limit: usize) -> WbResult<Answer> {
        let (source, view, _) = self.of.clone().expect("there is a report");
        let mut used = Vec::new();
        let mut instances = Vec::new();
        for draw in self.draws.values() {
            for instance in draw.instances.values() {
                let points = spread(instance);
                instances.push(InstanceEvidence {
                    event_id: instance.event_id,
                    instance: instance.instance,
                    vertices: points.len(),
                    used: points.len() >= MIN_VERTICES,
                });
                if points.len() >= MIN_VERTICES {
                    used.push((draw, instance, points));
                }
            }
        }
        let vertices: u64 = used.iter().map(|(_, _, points)| points.len() as u64).sum();
        let events: BTreeSet<u32> = used.iter().map(|(_, i, _)| i.event_id).collect();
        let screens: Vec<Option<Screen>> = self.draws.values().map(|d| d.screen).collect();
        let screen = screens[0].filter(|_| screens.iter().all(|s| *s == screens[0]));

        let mut candidates = self.candidates();
        let lacking = if events.len() < 2 {
            Some(Reason::TooFewDraws)
        } else if screen.is_none() {
            Some(Reason::Viewports)
        } else if candidates.iter().all(|c| c.orientation.is_none()) {
            Some(Reason::NoSharedMatrix)
        } else {
            None
        };
        let (outcome, reason, recipe) = match (lacking, screen) {
            (None, Some(screen)) => {
                compare(&mut candidates, &used, &screen)?;
                decide(&mut candidates, vertices, &screen)
            }
            (reason, _) => {
                // Nothing was compared.
                candidates.retain(|c| c.orientation != Some(Orientation::Transposed));
                for candidate in &mut candidates {
                    candidate.orientation = None;
                }
                (Outcome::Insufficient, reason, None)
            }
        };
        candidates.sort_by(|a, b| {
            let score = |c: &Candidate| c.score.unwrap_or(-1.0);
            (b.verdict == Verdict::Camera)
                .cmp(&(a.verdict == Verdict::Camera))
                .then(score(b).total_cmp(&score(a)))
                .then_with(|| a.constant.cmp(&b.constant))
        });
        let candidates_omitted = candidates.len().saturating_sub(limit);
        candidates.truncate(limit);
        Ok(Answer {
            outcome,
            reason,
            source,
            view,
            vertices,
            instances,
            recipe,
            candidates,
            candidates_omitted,
            constants_omitted: self.constants_omitted,
        })
    }

    /// Each 4x4 constant of any draw. Those that can be compared are there for each orientation.
    fn candidates(&self) -> Vec<Candidate> {
        let constants: BTreeSet<&Constant> = self
            .draws
            .values()
            .flat_map(|draw| draw.constants.keys())
            .collect();
        let mut candidates = Vec::new();
        for constant in constants {
            let found: Vec<&Found> = self
                .draws
                .values()
                .filter_map(|draw| draw.constants.get(constant))
                .collect();
            let first = found[0];
            let verdict =
                if found.len() < self.draws.len() || found.iter().any(|f| f.values.is_none()) {
                    Some(Verdict::Missing)
                } else if found
                    .iter()
                    .any(|f| f.values != first.values || f.row_major != first.row_major)
                {
                    Some(Verdict::PerDraw)
                } else {
                    None
                };
            let orientations = match (verdict, first.values) {
                (None, Some(m)) if m == transposed(&m) => vec![Some(Orientation::AsGiven)],
                (None, Some(_)) => {
                    vec![Some(Orientation::AsGiven), Some(Orientation::Transposed)]
                }
                _ => vec![None],
            };
            for orientation in orientations {
                candidates.push(Candidate {
                    constant: constant.clone(),
                    orientation,
                    layout: None,
                    score: None,
                    matched: 0,
                    verdict: verdict.unwrap_or(Verdict::Mismatch),
                    bindings: found.iter().map(|f| f.binding.clone()).collect(),
                    fit: Fit::default(),
                    values: first.values.filter(|_| verdict.is_none()),
                    row_major: first.row_major,
                });
            }
        }
        candidates
    }
}

type UsedInstance<'a> = (&'a DrawEvidence, &'a Instance, Vec<&'a Point>);

/// Gives each candidate its best layout, and the model matrices that it needs for that.
fn compare(candidates: &mut [Candidate], used: &[UsedInstance], screen: &Screen) -> WbResult<()> {
    let cameras: Vec<(usize, Matrix)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(at, c)| Some((at, oriented(&c.values?, c.orientation?))))
        .collect();
    let mut fits = vec![LAYOUTS.map(|_| Fit::default()); cameras.len()];
    let mut work = 0u64;
    for (draw, instance, points) in used {
        let models = models(draw);
        work += (models.len() * points.len()) as u64 * cameras.len() as u64;
        if work > MAX_WORK {
            return Err(TypedFailure::new(
                "RenderReportsTooLarge",
                "the draws have too many matrices and instances to compare them all",
                "pass fewer draws, or describe them with fewer --instance and a lower --elements",
            ));
        }
        // Where each model matrix puts the points, and how large the terms of that are.
        let placed: Vec<Vec<([f64; 4], [f64; 4])>> = models
            .iter()
            .map(|model| {
                let place = |p: &&Point| {
                    let [x, y, z] = p.input;
                    apply(&model.matrix, [x, y, z, 1.0])
                };
                points.iter().map(place).collect()
            })
            .collect();
        for ((at, camera), fits) in cameras.iter().zip(&mut fits) {
            let itself = &candidates[*at].constant;
            // For each layout, how many points fit, with which model, and how far off they are.
            let mut best = [(0usize, 0usize, 0f64); LAYOUTS.len()];
            for (m, (model, placed)) in models.iter().zip(&placed).enumerate() {
                if model.sources.contains(&itself) {
                    continue;
                }
                let mut found = [(0usize, 0f64); LAYOUTS.len()];
                for (i, ((world, size), point)) in placed.iter().zip(points).enumerate() {
                    let clip = multiply(camera, *world);
                    let size = multiply(&camera.map(|row| row.map(f64::abs)), *size);
                    for (layout, found) in LAYOUTS.iter().zip(&mut found) {
                        if let Some(pixels) = layout.error(clip, size, point.clip, screen) {
                            found.0 += 1;
                            found.1 = found.1.max(pixels);
                        }
                    }
                    let left = points.len() - i - 1;
                    if found.iter().zip(&best).all(|(f, b)| f.0 + left <= b.0) {
                        break;
                    }
                }
                for (found, best) in found.iter().zip(&mut best) {
                    if found.0 > best.0 {
                        *best = (found.0, m, found.1);
                    }
                }
            }
            for ((matched, m, pixels), fit) in best.into_iter().zip(fits) {
                if matched == 0 {
                    continue;
                }
                let model = &models[m];
                fit.matched += matched as u64;
                fit.max_pixel_error = fit.max_pixel_error.max(pixels);
                fit.points
                    .extend(placed[m].iter().map(|([x, y, z, _], _)| [*x, *y, *z]));
                fit.models.push(ModelUse {
                    event_id: instance.event_id,
                    instance: instance.instance,
                    orientation: model.orientation,
                    constants: model.sources.iter().map(|&c| c.clone()).collect(),
                    matrix: model.matrix,
                });
            }
        }
    }
    for ((at, _), fits) in cameras.into_iter().zip(fits) {
        let mut best = 0;
        for (i, fit) in fits.iter().enumerate() {
            if fit.matched > fits[best].matched {
                best = i;
            }
        }
        candidates[at].layout = Some(LAYOUTS[best]);
        candidates[at].matched = fits[best].matched;
        candidates[at].fit = fits[best].clone();
    }
    Ok(())
}

fn decide(
    candidates: &mut [Candidate],
    vertices: u64,
    screen: &Screen,
) -> (Outcome, Option<Reason>, Option<Recipe>) {
    for candidate in candidates.iter_mut() {
        let (Some(values), Some(orientation)) = (&candidate.values, candidate.orientation) else {
            continue;
        };
        let camera = oriented(values, orientation);
        let score = candidate.matched as f64 / vertices as f64;
        candidate.score = Some(score);
        let fit = &candidate.fit;
        candidate.verdict = if is_identity(&camera) {
            Verdict::Identity
        } else if candidate.matched < vertices {
            if score >= RIVAL_SCORE {
                Verdict::Partial
            } else {
                Verdict::Mismatch
            }
        } else if is_projection(&camera) {
            Verdict::ProjectionOnly
        } else if fit.models.iter().all(|m| m.matrix == fit.models[0].matrix) {
            Verdict::SingleModel
        } else if is_flat(&fit.points) {
            Verdict::Flat
        } else {
            // Until it is known whether it is the only one.
            Verdict::Camera
        };
    }
    let fitting: Vec<usize> = (0..candidates.len())
        .filter(|&i| candidates[i].verdict == Verdict::Camera)
        .collect();
    let models: BTreeSet<Constant> = fitting
        .iter()
        .flat_map(|&i| &candidates[i].fit.models)
        .flat_map(|m| m.constants.iter().cloned())
        .collect();
    let has = |verdict| candidates.iter().any(|c| c.verdict == verdict);
    let reason = match fitting.len() {
        0 if has(Verdict::Flat) => Some(Reason::Flat),
        0 if has(Verdict::SingleModel) => Some(Reason::SingleModel),
        0 if has(Verdict::ProjectionOnly) => Some(Reason::ProjectionOnly),
        0 => Some(Reason::NoFit),
        1 if !has(Verdict::Partial) && !has(Verdict::SingleModel) && !has(Verdict::Flat) => None,
        _ => Some(Reason::SeveralFit),
    };
    for candidate in candidates.iter_mut() {
        if candidate.verdict == Verdict::Camera && reason.is_some() {
            candidate.verdict = Verdict::Ambiguous;
        }
        if candidate.verdict == Verdict::Mismatch && models.contains(&candidate.constant) {
            candidate.verdict = Verdict::Model;
        }
    }
    match reason {
        Some(Reason::SeveralFit) => (Outcome::Ambiguous, reason, None),
        Some(_) => (Outcome::Insufficient, reason, None),
        None => {
            let recipe = recipe(&candidates[fitting[0]], screen);
            (Outcome::Camera, None, recipe)
        }
    }
}

fn recipe(winner: &Candidate, screen: &Screen) -> Option<Recipe> {
    let (orientation, layout) = (winner.orientation?, winner.layout?);
    let camera = oriented(&winner.values?, orientation);
    Some(Recipe {
        constant: winner.constant.clone(),
        orientation,
        layout,
        row_major: winner.row_major,
        memory_order: winner.row_major.map(|row_major| {
            if row_major == (orientation == Orientation::AsGiven) {
                "rows"
            } else {
                "columns"
            }
        }),
        perspective: !is_affine(&camera),
        world_to_clip: layout.applied(&camera),
        screen: *screen,
        max_pixel_error: winner.fit.max_pixel_error,
        bindings: winner.bindings.clone(),
        models: winner.fit.models.clone(),
    })
}

impl Layout {
    fn applied(self, camera: &Matrix) -> Matrix {
        let mut result = *camera;
        if self.flip_y {
            result[1] = result[1].map(|v| -v);
        }
        if self.remap_depth {
            result[2] = std::array::from_fn(|i| (camera[2][i] + camera[3][i]) / 2.0);
        }
        result
    }

    /// How many pixels `clip` is from `expected`, or None if they are not the same point. `size` is
    /// the sum of the sizes of the terms of `clip`.
    fn error(
        self,
        mut clip: [f64; 4],
        mut size: [f64; 4],
        expected: [f64; 4],
        screen: &Screen,
    ) -> Option<f64> {
        if self.flip_y {
            clip[1] = -clip[1];
        }
        if self.remap_depth {
            clip[2] = (clip[2] + clip[3]) / 2.0;
            size[2] = (size[2] + size[3]) / 2.0;
        }
        let close = |i: usize| {
            (clip[i] - expected[i]).abs() <= CLIP_TOLERANCE * size[i] + f64::from(f32::MIN_POSITIVE)
        };
        if !(0..4).all(close) {
            return None;
        }
        // Points near the plane of the camera can be anywhere on the screen.
        let w = expected[3];
        if w <= 0.0 || clip[3] <= 0.0 || expected[0].abs() > w || expected[1].abs() > w {
            return Some(0.0);
        }
        let off = |i: usize| screen.scale[i] * (clip[i] / clip[3] - expected[i] / w);
        let pixels = off(0).hypot(off(1));
        (pixels <= PIXEL_TOLERANCE).then_some(pixels)
    }
}

fn screen(viewport: &Viewport, y_down: bool) -> Option<Screen> {
    let [x, y, width, height, near, far] = [
        &viewport.x,
        &viewport.y,
        &viewport.width,
        &viewport.height,
        &viewport.min_depth,
        &viewport.max_depth,
    ]
    .map(number);
    let (x, y, width, height, near, far) = (x?, y?, width?, height?, near?, far?);
    let down = if y_down { 1.0 } else { -1.0 };
    (width != 0.0 && height != 0.0).then_some(Screen {
        offset: [x + width / 2.0, y + height / 2.0, near],
        scale: [width / 2.0, down * height / 2.0, far - near],
    })
}

fn number(value: &Scalar) -> Option<f64> {
    match value {
        Scalar::Number(n) => n.as_f64().filter(|n| n.is_finite()),
        Scalar::Other(_) => None,
    }
}

fn collect(
    block: &Block,
    event_id: u32,
    variable: &Variable,
    parent: &str,
    constants: &mut BTreeMap<Constant, Found>,
) {
    let name = format!("{parent}{}", variable.name);
    // The elements of an array have its name in theirs, as in `objects[3]`.
    let inside = match variable.elements {
        Some(_) => parent,
        None => &format!("{name}."),
    };
    for member in &variable.members {
        collect(block, event_id, member, inside, constants);
    }
    if (variable.rows, variable.columns) != (4, 4) || variable.elements.is_some() {
        return;
    }
    let values = variable.values.as_ref().and_then(|values| {
        let values: Vec<f64> = values.iter().map(number).collect::<Option<_>>()?;
        let values: [f64; 16] = values.try_into().ok()?;
        Some(std::array::from_fn(|r| {
            std::array::from_fn(|c| values[r * 4 + c])
        }))
    });
    let constant = Constant {
        block: block.name.clone(),
        space: block.space,
        register: block.register,
        array_element: block.array_element,
        name,
    };
    constants.entry(constant).or_insert(Found {
        values,
        row_major: variable.row_major,
        binding: Binding {
            event_id,
            shader: block.shader,
            slot: block.slot,
            buffer: block.buffer,
            byte_offset: block.byte_offset,
        },
    });
}

enum Unusable {
    Shape(&'static str),
    /// The inputs there are.
    Position(Vec<String>),
}

/// The vertices of a mesh that have a position before and after the shader, by element.
fn points(mesh: &Mesh, name: Option<&str>) -> Result<Vec<(u64, (i64, Point))>, Unusable> {
    if mesh.stage != Stage::Vs {
        return Err(Unusable::Shape(
            "its vertices are not those of the vertex shader",
        ));
    }
    let Some(inputs) = &mesh.vsin else {
        return Err(Unusable::Shape("it was made without --vsin"));
    };
    let after = mesh
        .attributes
        .iter()
        .position(|a| a.system_value.as_deref() == Some("position") && a.components == 4)
        .ok_or(Unusable::Shape("the shader gives no position"))?;
    let before = position_input(inputs, name).ok_or_else(|| {
        Unusable::Position(inputs.attributes.iter().map(|a| a.name.clone()).collect())
    })?;
    let point = |(i, v): (&super::InputVertex, &super::Vertex)| {
        let index = i.index?;
        let input = i.values[before].as_ref()?;
        let after: Vec<f64> = v
            .values
            .get(after)?
            .iter()
            .map(number)
            .collect::<Option<_>>()?;
        Some((
            v.element,
            (
                index,
                Point {
                    // A fourth component is often something else, and the shader has 1 for it.
                    input: [number(&input[0])?, number(&input[1])?, number(&input[2])?],
                    clip: after.try_into().ok()?,
                },
            ),
        ))
    };
    Ok(inputs
        .vertices
        .iter()
        .zip(&mesh.vertices)
        .filter_map(point)
        .collect())
}

fn position_input(inputs: &Inputs, name: Option<&str>) -> Option<usize> {
    let usable = |a: &super::InputAttribute| a.components >= 3 && !a.per_instance;
    let find = |name: &str| {
        inputs
            .attributes
            .iter()
            .position(|a| usable(a) && a.name.eq_ignore_ascii_case(name))
    };
    if let Some(name) = name {
        return find(name);
    }
    ["POSITION", "POSITION0", "ATTRIBUTE0"]
        .into_iter()
        .find_map(find)
        .or_else(|| {
            let mut named = (0..inputs.attributes.len()).filter(|&i| {
                let a = &inputs.attributes[i];
                usable(a) && a.name.to_ascii_lowercase().contains("pos")
            });
            named.next().filter(|_| named.next().is_none())
        })
}

/// Up to [`MAX_VERTICES`] different vertices, from all over the mesh.
fn spread(instance: &Instance) -> Vec<&Point> {
    let mut seen = BTreeSet::new();
    let mut points: Vec<&Point> = Vec::new();
    for (index, point) in instance.points.values() {
        // Vertices with other texture coordinates can be at the same place.
        if seen.insert(*index) && points.iter().all(|p| p.input != point.input) {
            points.push(point);
        }
    }
    let count = points.len();
    if count > MAX_VERTICES {
        points = (0..MAX_VERTICES)
            .map(|i| points[i * (count - 1) / (MAX_VERTICES - 1)])
            .collect();
    }
    points
}

/// The affine constants of a draw, in each orientation that is one.
fn models(draw: &DrawEvidence) -> Vec<Model<'_>> {
    let mut models: Vec<Model> = Vec::new();
    let mut places = BTreeMap::new();
    for (constant, found) in &draw.constants {
        let Some(values) = &found.values else {
            continue;
        };
        for orientation in [Orientation::AsGiven, Orientation::Transposed] {
            let matrix = oriented(values, orientation);
            let symmetric = orientation == Orientation::Transposed && matrix == *values;
            if symmetric || !is_affine(&matrix) {
                continue;
            }
            // Adding 0 makes -0 the same as 0.
            let bits = matrix.map(|row| row.map(|v| (v + 0.0).to_bits()));
            let at = *places.entry(bits).or_insert(models.len());
            if at == models.len() {
                models.push(Model {
                    matrix,
                    orientation,
                    sources: Vec::new(),
                });
            }
            models[at].sources.push(constant);
        }
    }
    models
}

fn transposed(m: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]))
}

fn oriented(m: &Matrix, orientation: Orientation) -> Matrix {
    match orientation {
        Orientation::AsGiven => *m,
        Orientation::Transposed => transposed(m),
    }
}

fn multiply(m: &Matrix, v: [f64; 4]) -> [f64; 4] {
    m.map(|row| row.iter().zip(v).map(|(a, b)| a * b).sum())
}

/// The product, and the sum of the sizes of its terms.
fn apply(m: &Matrix, v: [f64; 4]) -> ([f64; 4], [f64; 4]) {
    (
        multiply(m, v),
        multiply(&m.map(|row| row.map(f64::abs)), v.map(f64::abs)),
    )
}

fn is_affine(m: &Matrix) -> bool {
    near(&m[3], &[0.0, 0.0, 0.0, 1.0])
}

fn near(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1e-6)
}

/// Also if it mirrors.
fn is_identity(m: &Matrix) -> bool {
    (0..4).all(|r| {
        let row = m[r].map(f64::abs);
        near(&row, &std::array::from_fn(|c| f64::from(r == c)))
    })
}

/// A perspective from the origin along z. A camera in the world is only there by chance.
fn is_projection(m: &Matrix) -> bool {
    let w = m[3].map(f64::abs);
    near(&w, &[0.0, 0.0, 1.0, 0.0])
        && near(&[m[0][1], m[0][3], m[1][0], m[1][3]], &[0.0; 4])
        && near(&[m[2][0], m[2][1], 0.0, 0.0], &[0.0; 4])
}

/// Whether the points are all in one plane, or nearly.
fn is_flat(points: &[[f64; 3]]) -> bool {
    let sub = |a: [f64; 3], b: [f64; 3]| -> [f64; 3] { std::array::from_fn(|i| a[i] - b[i]) };
    let dot = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    // Takes the direction to the farthest point out of the rest, three times.
    let mut rest: Vec<[f64; 3]> = points.iter().map(|&p| sub(p, points[0])).collect();
    let mut extent = 0.0;
    for axis in 0..3 {
        let farthest = rest
            .iter()
            .copied()
            .max_by(|a, b| dot(*a, *a).total_cmp(&dot(*b, *b)))
            .unwrap_or_default();
        let length = dot(farthest, farthest).sqrt();
        if axis == 0 {
            extent = length;
        }
        if length <= extent * MIN_DEPTH {
            return true;
        }
        let unit = farthest.map(|v| v / length);
        for point in &mut rest {
            let along = dot(*point, unit);
            *point = std::array::from_fn(|i| point[i] - along * unit[i]);
        }
    }
    false
}
