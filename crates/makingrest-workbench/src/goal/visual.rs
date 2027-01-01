//! The visual data of a binary: binds its roles to stored facts and reports what is missing.

use super::bind::{batch_entries, batch_text, evidence_items, target_binary};
use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Args;
use makingrest_access::evaluate::{
    CandidateFrame, CandidateRequest, candidate_native_at_cached, evaluate_candidates_at_cached,
};
use makingrest_access::{
    FrameStamp, MemoryAccess, SceneEvaluationCache, SceneFailure, classify_scene,
    evaluate_scene_at_cached,
};
use makingrest_bindb::visual::{Location, VisualStatus};
use makingrest_bindb::{FactKey, Feature, RoleBinding};
use makingrest_wbcore::address::parse_hex;
use makingrest_wbcore::session::WorkbenchSession;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Source, TypedFailure, WbResult, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Args)]
pub struct VisualBindArgs {
    #[arg(long)]
    binary: Option<String>,
    /// A JSON array with one object for each role, such as
    /// `[{"role": "health", "kind": "field", "key": "Player::health", "ty": "f32", "max": 100, "evidence": "read-1"}]`.
    ///
    /// Roles: view_matrix, entity_list, list_stride, local_player, world_position (or feet),
    /// head_position, health, armor, team, name, skeleton_root, bone_links. Chams also need
    /// visibility, bone_visibility, visibility_generation (or visibility_timestamp), and aim
    /// needs those and hitbox_bone, view_angles, crosshair.
    /// `kind` and `key` name the stored fact that locates the role. A place in a module can
    /// be a binding, a finding, or a signature; an offset into every entity can be a field, a
    /// binding of a known field, or a signature. A signature also needs `operand`, the byte
    /// where its instruction has the displacement (`"operand_size": 1` for a short one), and
    /// for a place in a module `next`, the byte where the next instruction starts.
    /// A field in a component of the entity also takes `path`, the 1 to 16 offsets from B02's
    /// owner chain that lead from the entity to it, with the field's own offset last:
    /// `"path": [48, 24]` reads the pointer at +0x30 of the entity, and the field is at +0x18
    /// of what it points to.
    /// `ty` can be left out when the fact has a type of the role. For entity_list and
    /// skeleton_root it is `ptr`, or `inline` when the array itself is there.
    /// The first null entry ends entity_list. With `"sparse": true` empty entries are skipped
    /// instead, and every entry up to the maximum of the check is read.
    /// list_stride takes `stride`, and bone_links takes `links` such as `[[0, 1], [1, 2]]`.
    /// visibility is a field of every entity, and any value but 0 is visible. bone_visibility
    /// is a number with a bit for each bone index, or `ptr` or `inline` for an array with a
    /// byte for each. visibility_generation is a field that changes when the game updates the
    /// visibility of that entity; it takes `max_age_ms`, and without a change for so long the
    /// visibility is unknown. hitbox_bone takes `bone`. crosshair is the entity under it (`i32`,
    /// `u32`, `ptr`) or its place on the screen (`f32[2]`).
    /// A role that the game does not have is `"absent": true`. An entry can also have
    /// `"confirm": true`.
    #[arg(
        long,
        value_name = "JSON",
        required_unless_present = "batch_file",
        conflicts_with = "batch_file"
    )]
    batch: Option<String>,
    /// The same array read from a file, for shells that change quotes in arguments.
    #[arg(long, value_name = "FILE")]
    batch_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    role: String,
    kind: Option<String>,
    key: Option<String>,
    ty: Option<String>,
    operand: Option<u64>,
    operand_size: Option<u64>,
    next: Option<u64>,
    path: Option<Vec<u64>>,
    min: Option<f64>,
    max: Option<f64>,
    stride: Option<u64>,
    links: Option<Vec<(u32, u32)>>,
    #[serde(default)]
    joint_names: Vec<Option<String>>,
    bone: Option<u32>,
    max_age_ms: Option<u64>,
    #[serde(default)]
    sparse: bool,
    #[serde(default)]
    absent: bool,
    evidence: String,
    #[serde(default)]
    confirm: bool,
}

pub fn bind(args: VisualBindArgs, session: Option<&WorkbenchSession>) -> WbResult<ExitCode> {
    // Clap requires one of the two.
    let text = batch_text(args.batch, args.batch_file.as_deref())?.unwrap_or_default();
    let requests: Vec<Request> = batch_entries(
        &text,
        r#"{"role": "health", "kind": "field", "key": "Player::health", "evidence": "read-1"}"#,
    )?;
    let bindings = requests
        .into_iter()
        .enumerate()
        .map(|(at, request)| {
            check(request).map_err(|e| TypedFailure {
                message: format!("batch entry {at}: {}", e.message),
                ..e
            })
        })
        .collect::<WbResult<Vec<_>>>()?;
    let binary_id = target_binary(args.binary.as_deref(), session)?;
    let source = Source::new(
        "goal-visual-bind",
        common::workbench_version(),
        Provenance::Derived,
    )
    .with_command(common::command_line());
    let (facts, visual) = common::open_db()?.bind_visual_roles(&binary_id, bindings, &source)?;
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "count": facts.len(),
        "facts": facts,
        "visual": visual,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn check(request: Request) -> WbResult<(RoleBinding, bool)> {
    let evidence = evidence_items(&request.evidence)?;
    let source = match (request.kind, request.key) {
        (Some(kind), Some(key)) => Some(FactKey { kind, key }),
        (None, None) => None,
        _ => {
            return Err(TypedFailure::invalid_argument(
                format!("{}: kind and key go together", request.role),
                "pass both from `makingrest-wb db find`",
            ));
        }
    };
    // A binding with no offsets is one without a path, so this would be lost.
    if request.path.as_ref().is_some_and(Vec::is_empty) {
        return Err(TypedFailure::invalid_argument(
            format!("{}: path is empty", request.role),
            "leave path out for a field of the entity itself",
        ));
    }
    let confirm = request.confirm || evidence.len() >= 2;
    let binding = RoleBinding {
        role: request.role,
        source,
        ty: request.ty,
        operand: request.operand,
        operand_size: request.operand_size,
        next: request.next,
        path: request.path.unwrap_or_default(),
        min: request.min,
        max: request.max,
        stride: request.stride,
        links: request.links,
        joint_names: request.joint_names,
        bone: request.bone,
        max_age_ms: request.max_age_ms,
        sparse: request.sparse,
        absent: request.absent,
        evidence,
    };
    Ok((binding, confirm))
}

pub fn status(
    binary: Option<&str>,
    feature: Feature,
    session: Option<&WorkbenchSession>,
) -> WbResult<ExitCode> {
    let binary_id = target_binary(binary, session)?;
    let mut db = common::open_db()?;
    makingrest_bindb::prebuilt::apply_prebuilt_visual(&mut db, &binary_id)?;
    let visual = db.visual_status(&binary_id, feature)?;
    let mut out = json!({"ok": true, "binary_id": binary_id});
    if let (Value::Object(out), Value::Object(visual)) = (&mut out, json!(visual)) {
        out.extend(visual);
    }
    common::print_json(&out)?;
    Ok(ExitCode::SUCCESS)
}

#[derive(Args)]
pub struct VisualCheckArgs {
    #[arg(long)]
    binary: Option<String>,
    #[arg(long)]
    width: u32,
    #[arg(long)]
    height: u32,
    /// The most entities to read, up to 3000.
    #[arg(long, default_value_t = 3000)]
    maximum: usize,
    /// How many times to read them, up to 120 without --stream. With more than 1, a frame must
    /// differ from the others and the `classification` must be NoFailure, except with --stream.
    /// A failed check also has the frames and the classification, such as StaleTransform or
    /// StaleVisibility. A stream can be effectively unbounded so its provider stays open.
    #[arg(long, default_value_t = 1)]
    frames: u32,
    /// The milliseconds to wait between frames, up to 1000.
    #[arg(long, default_value_t = 16)]
    interval_ms: u64,
    /// Print each frame as one line of JSON as soon as it is read, and nothing else. Needs more
    /// than 1 frame, which can all be the same. An error is one line of JSON on stderr, after the
    /// frames already printed.
    #[arg(long)]
    stream: bool,
}

/// Reads the scene of the session's process `frames` times, `interval_ms` apart. More than one
/// frame must show a change and no [`SceneFailure`], unless they are streamed. The target is
/// opened once, only for a recipe that is ready, and through DMA in a DMA session or else the
/// provider selected for it.
pub fn check_scene(
    args: VisualCheckArgs,
    session: Option<&WorkbenchSession>,
) -> WbResult<ExitCode> {
    let stream = args.stream;
    report(stream, read_scene(args, session))
}

fn report(stream: bool, result: WbResult<ExitCode>) -> WbResult<ExitCode> {
    match result {
        // Only frames go to the stdout of a stream.
        Err(e) if stream => {
            eprintln!("{}", json!(ErrorEnvelope::from(e)));
            Ok(ExitCode::from(1))
        }
        result => result,
    }
}

fn read_scene(args: VisualCheckArgs, session: Option<&WorkbenchSession>) -> WbResult<ExitCode> {
    let VisualCheckArgs {
        binary,
        width,
        height,
        maximum,
        frames,
        interval_ms,
        stream,
    } = args;
    let timing = Timing {
        frames,
        interval_ms,
        stream,
    };
    timing.check()?;
    let (_, visual, root) = open_ready(binary.as_deref(), session)?;
    let captured = read_frames(timing, |stamp, cache| {
        evaluate_scene_at_cached(root.as_ref(), &visual, width, height, maximum, stamp, cache)
    })?;
    // A scene that is paused or does not move is still a valid stream.
    if stream {
        return Ok(ExitCode::SUCCESS);
    }
    if frames == 1 {
        common::print_json(&captured[0])?;
        return Ok(ExitCode::SUCCESS);
    }
    let failure = classify_scene(&captured);
    let result = json!({
        "classification": failure.code(),
        "frame_count": captured.len(),
        "frames": captured,
    });
    let still = captured.iter().all(|frame| frame.same_scene(&captured[0]));
    let error = if failure == SceneFailure::StaleVisibility {
        // Also when nothing else changes, because the visibility is what cannot be trusted.
        Some(TypedFailure::new(
            "SceneValidationFailed",
            format!("the {frames} frames of the scene show {}", failure.code()),
            validation_fix(failure),
        ))
    } else if still {
        Some(TypedFailure::new(
            "FrameNotAdvancing",
            format!("all {frames} frames of the scene are the same"),
            not_advancing_fix(failure),
        ))
    } else if failure != SceneFailure::NoFailure {
        Some(TypedFailure::new(
            "SceneValidationFailed",
            format!(
                "the {frames} frames of the scene change, but show {}",
                failure.code()
            ),
            validation_fix(failure),
        ))
    } else {
        None
    };
    if let Some(error) = error {
        common::print_json(&ErrorEnvelope::from(error).with_result(result))?;
        return Ok(ExitCode::from(1));
    }
    let mut out = json!({"ok": true});
    if let (Value::Object(out), Value::Object(result)) = (&mut out, result) {
        out.extend(result);
    }
    common::print_json(&out)?;
    Ok(ExitCode::SUCCESS)
}

/// How many frames to read, and whether each is printed as soon as it is read.
#[derive(Clone, Copy)]
struct Timing {
    frames: u32,
    interval_ms: u64,
    stream: bool,
}

impl Timing {
    fn check(self) -> WbResult<()> {
        let Self {
            frames,
            interval_ms,
            stream,
        } = self;
        if frames == 0 || (!stream && frames > 120) {
            return Err(TypedFailure::invalid_argument(
                format!("frames is {frames}"),
                "pass --frames from 1 to 120, or more with --stream",
            ));
        }
        if interval_ms > 1000 {
            return Err(TypedFailure::invalid_argument(
                format!("interval-ms is {interval_ms}"),
                "pass --interval-ms from 0 to 1000",
            ));
        }
        if stream && frames == 1 {
            return Err(TypedFailure::invalid_argument(
                "a stream needs more than 1 frame",
                "pass --frames of at least 2 with --stream, or leave --stream out",
            ));
        }
        Ok(())
    }
}

/// The ready recipe of the session's binary, or of `binary`, and the session's process. The
/// process is opened only for a recipe that is ready.
fn open_ready(
    binary: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> WbResult<(String, VisualStatus, Box<dyn MemoryAccess>)> {
    let mut binary_id = target_binary(binary, session)?;
    let mut db = common::open_db()?;
    makingrest_bindb::prebuilt::apply_prebuilt_visual(&mut db, &binary_id)?;
    let mut visual = db.visual_status(&binary_id, Feature::Overlay)?;
    if binary.is_none()
        && !visual.ready()
        && let Some(engine) = makingrest_bindb::prebuilt::prebuilt_engine_for_launcher(&binary_id)
    {
        makingrest_bindb::prebuilt::apply_prebuilt_visual(&mut db, engine)?;
        binary_id = engine.into();
        visual = db.visual_status(&binary_id, Feature::Overlay)?;
    }
    if binary.is_none() && !visual.ready() {
        // A Unity/Unreal launcher is the session's executable, but its READY scene recipe often
        // belongs to an engine module beside it. Stream providers do not know that module's hash,
        // so select the unique ready recipe from the same installed game, never another title.
        let game_dir = session
            .and_then(|session| session.binary.as_ref())
            .and_then(|binary| {
                PathBuf::from(&binary.path)
                    .parent()
                    .map(|dir| dir.to_path_buf())
            });
        let mut ready = Vec::new();
        if let Some(game_dir) = game_dir {
            for candidate in db.binaries()? {
                let beside_target = candidate.path.is_empty()
                    || PathBuf::from(&candidate.path)
                        .parent()
                        .is_some_and(|dir| dir == game_dir);
                if candidate.binary_id == binary_id || !beside_target {
                    continue;
                }
                makingrest_bindb::prebuilt::apply_prebuilt_visual(&mut db, &candidate.binary_id)?;
                if db
                    .visual_status(&candidate.binary_id, Feature::Overlay)?
                    .ready()
                {
                    ready.push(candidate.binary_id);
                }
            }
        }
        match ready.len() {
            1 => {
                binary_id = ready.pop().unwrap();
                visual = db.visual_status(&binary_id, Feature::Overlay)?;
            }
            count if count > 1 => {
                return Err(TypedFailure::new(
                    "VisualBinaryAmbiguous",
                    format!("{count} binaries beside the target have READY visual data"),
                    "pass --binary with the engine module's SHA-256",
                ));
            }
            _ => {}
        }
    }
    if !visual.ready() {
        return Err(TypedFailure::invalid_argument(
            format!(
                "the visual data is {} for {}",
                visual.status, visual.feature
            ),
            "run `makingrest-wb goal visual-status` and bind the roles that are missing or invalid",
        ));
    }
    crate::cmd::backend::require_ready()?;
    let (_, root) = common::open_target(None, true, "auto", None)?;
    Ok((binary_id, visual, root))
}

/// Reads the frames, and returns those that were not streamed.
fn read_frames<F: Serialize>(
    timing: Timing,
    mut evaluate: impl FnMut(FrameStamp, &mut SceneEvaluationCache) -> WbResult<F>,
) -> WbResult<Vec<F>> {
    // The system clock can be set back during the check, so it is read only once.
    let (started_ms, started) = (now_ms(), Instant::now());
    let mut cache = SceneEvaluationCache::default();
    let mut captured = Vec::new();
    for at in 0..timing.frames {
        if at > 0 {
            std::thread::sleep(Duration::from_millis(timing.interval_ms));
        }
        let stamp = FrameStamp {
            sequence: at.into(),
            timestamp_ms: started_ms + started.elapsed().as_millis() as u64,
        };
        let mut frame = evaluate(stamp, &mut cache);
        if timing.stream && frame.is_err() {
            // Live games can replace an object whose pointer was stable for earlier frames.
            // Retry one frame with every cached address refreshed instead of ending the overlay's
            // stream. A real provider or recipe failure is still returned after this retry.
            cache = SceneEvaluationCache::default();
            frame = evaluate(stamp, &mut cache);
        }
        let frame = frame?;
        if timing.stream {
            print_line(&json!(frame))?;
        } else {
            captured.push(frame);
        }
    }
    Ok(captured)
}

#[derive(Args)]
pub struct VisualCandidatesArgs {
    #[arg(long)]
    binary: Option<String>,
    /// The native Transform at the root of the candidates, such as 0x1f2a3b40.
    #[arg(long, required_unless_present = "entity")]
    addr: Option<String>,
    /// Select the current candidate hierarchy owned by this entity.
    #[arg(long, required_unless_present = "addr")]
    entity: Option<String>,
    #[arg(long)]
    width: u32,
    #[arg(long)]
    height: u32,
    /// A JSON array with the pairs of joint `id`s to join, such as `[[522884928, 522885056]]`.
    /// Both must be different joints below --addr.
    #[arg(long, value_name = "JSON")]
    links: Option<String>,
    /// How many times to read them, up to 120 without --stream. More than 1 are printed together
    /// in `frames`, except with --stream.
    #[arg(long, default_value_t = 1)]
    frames: u32,
    /// The milliseconds to wait between frames, up to 1000.
    #[arg(long, default_value_t = 16)]
    interval_ms: u64,
    /// Print each frame as one line of JSON as soon as it is read, and nothing else. Needs more
    /// than 1 frame. An error is one line of JSON on stderr, after the frames already printed.
    #[arg(long)]
    stream: bool,
}

/// Reads the joints below one native Transform and projects them with the camera of the ready
/// recipe. The target is opened as for [`check_scene`], but the frames are not judged.
pub fn candidates(
    args: VisualCandidatesArgs,
    session: Option<&WorkbenchSession>,
) -> WbResult<ExitCode> {
    let stream = args.stream;
    report(stream, read_candidates(args, session))
}

fn read_candidates(
    args: VisualCandidatesArgs,
    session: Option<&WorkbenchSession>,
) -> WbResult<ExitCode> {
    let timing = Timing {
        frames: args.frames,
        interval_ms: args.interval_ms,
        stream: args.stream,
    };
    timing.check()?;
    let native = args
        .addr
        .as_deref()
        .map(|address| pointer_arg("addr", address))
        .transpose()?;
    let entity = args
        .entity
        .as_deref()
        .map(|entity| pointer_arg("entity", entity))
        .transpose()?;
    let links = candidate_links(args.links.as_deref())?;
    let (_, visual, root) = open_ready(args.binary.as_deref(), session)?;
    let captured = read_frames(timing, |stamp, cache| {
        let native = match native {
            Some(native) => native,
            None => candidate_native_at_cached(root.as_ref(), &visual, entity.unwrap(), cache)?,
        };
        let request = CandidateRequest {
            native,
            entity,
            links: &links,
            width: args.width,
            height: args.height,
        };
        evaluate_candidates_at_cached(root.as_ref(), &visual, request, stamp, cache)
    })?;
    if timing.stream {
        return Ok(ExitCode::SUCCESS);
    }
    if timing.frames == 1 {
        common::print_json(&captured[0])?;
    } else {
        common::print_json(&json!({
            "ok": true,
            "frame_count": captured.len(),
            "frames": captured,
        }))?;
    }
    Ok(ExitCode::SUCCESS)
}

fn pointer_arg(name: &str, text: &str) -> WbResult<u64> {
    let fix = format!("pass --{name} as an absolute address such as 0x1f2a3b40");
    let address = parse_hex(text)
        .map_err(|e| TypedFailure::invalid_argument(format!("{name}: {e}"), fix.clone()))?;
    if !makingrest_access::unity::plausible_pointer(address) {
        return Err(TypedFailure::invalid_argument(
            format!("{name} {address:#x} cannot be the address of an object"),
            fix,
        ));
    }
    Ok(address)
}

/// Whether the joints are known can only be said with the hierarchy.
fn candidate_links(text: Option<&str>) -> WbResult<Vec<[u64; 2]>> {
    let fix = "pass --links as pairs of different joint ids, such as [[522884928, 522885056]]";
    let links: Vec<[u64; 2]> = match text {
        None => Vec::new(),
        Some(text) => serde_json::from_str(text)
            .map_err(|e| TypedFailure::invalid_argument(format!("links: {e}"), fix))?,
    };
    if let Some([joint, _]) = links.iter().find(|[a, b]| a == b) {
        return Err(TypedFailure::invalid_argument(
            format!("links: {joint} is joined to itself"),
            fix,
        ));
    }
    Ok(links)
}

#[derive(Args)]
pub struct VisualFinishArgs {
    #[arg(long)]
    binary: Option<String>,
    /// The visible entity whose candidate hierarchy is being finished.
    #[arg(long)]
    entity: String,
    #[arg(long)]
    width: u32,
    #[arg(long)]
    height: u32,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum FinishOperation {
    Sample,
    Select { joint: u32, id: Option<u64> },
    Links { links: Vec<(u32, u32)> },
    Save,
    Close,
}

#[derive(Debug)]
struct Finishing {
    selected: Vec<Option<u64>>,
    links: Vec<(u32, u32)>,
}

impl Finishing {
    fn new(frame: &CandidateFrame, visual: &VisualStatus) -> Self {
        let links = visual
            .roles
            .iter()
            .find(|role| role.role == "bone_links")
            .and_then(|role| match &role.location {
                Location::Links { links, .. } => Some(links.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let mut selected = frame.proposal.clone();
        let overrides = visual
            .roles
            .iter()
            .find(|role| role.role == "bone_links")
            .and_then(|role| match &role.location {
                Location::Links { joint_names, .. } => Some(joint_names),
                _ => None,
            });
        if let Some(overrides) = overrides {
            for (index, name) in overrides.iter().enumerate().take(22) {
                if let Some(name) = name {
                    let mut matches = frame
                        .joints
                        .iter()
                        .filter(|joint| joint.name.as_deref() == Some(name))
                        .map(|joint| joint.id);
                    selected[index] = match matches.next() {
                        Some(id) if matches.next().is_none() => Some(id),
                        _ => None,
                    };
                }
            }
        }
        Self { selected, links }
    }

    fn select(&mut self, joint: u32, id: Option<u64>) -> WbResult<()> {
        let Some(selected) = self.selected.get_mut(joint as usize) else {
            return Err(TypedFailure::invalid_argument(
                "joint is not a semantic joint",
                "pass a joint from 0 to 21",
            ));
        };
        *selected = id;
        self.links.retain(|(a, b)| {
            self.selected[*a as usize].is_some() && self.selected[*b as usize].is_some()
        });
        Ok(())
    }

    fn set_links(&mut self, links: Vec<(u32, u32)>) -> WbResult<()> {
        if links.len() > 512
            || links.iter().any(|(a, b)| {
                a == b
                    || *a >= 22
                    || *b >= 22
                    || self.selected[*a as usize].is_none()
                    || self.selected[*b as usize].is_none()
            })
        {
            return Err(TypedFailure::invalid_argument(
                "a link does not join two selected semantic joints",
                "select both joints and pass distinct indexes from 0 to 21",
            ));
        }
        self.links = links;
        Ok(())
    }

    fn candidate_links(&self) -> Vec<[u64; 2]> {
        self.links
            .iter()
            .filter_map(|(a, b)| Some([self.selected[*a as usize]?, self.selected[*b as usize]?]))
            .collect()
    }
}

/// Interactive candidate preview and semantic finishing. Each operation answers with a fresh
/// projected frame; only `save` changes the ordinary visual recipe.
pub fn finish(args: VisualFinishArgs, session: Option<&WorkbenchSession>) -> WbResult<ExitCode> {
    report(true, read_finish(args, session))
}

fn read_finish(args: VisualFinishArgs, session: Option<&WorkbenchSession>) -> WbResult<ExitCode> {
    let entity = pointer_arg("entity", &args.entity)?;
    let (binary_id, visual, root) = open_ready(args.binary.as_deref(), session)?;
    let mut cache = SceneEvaluationCache::default();
    let mut sequence = 0u64;
    let first = evaluate_candidates_at_cached(
        root.as_ref(),
        &visual,
        CandidateRequest {
            native: candidate_native_at_cached(root.as_ref(), &visual, entity, &mut cache)?,
            entity: Some(entity),
            links: &[],
            width: args.width,
            height: args.height,
        },
        FrameStamp {
            sequence,
            timestamp_ms: now_ms(),
        },
        &mut cache,
    )?;
    sequence += 1;
    let mut state = Finishing::new(&first, &visual);
    print_line(&json!({
        "frame": first,
        "selected": state.selected,
        "semantic_links": state.links,
    }))?;
    let mut sample = |state: &Finishing| {
        let native = candidate_native_at_cached(root.as_ref(), &visual, entity, &mut cache)?;
        let frame = evaluate_candidates_at_cached(
            root.as_ref(),
            &visual,
            CandidateRequest {
                native,
                entity: Some(entity),
                links: &state.candidate_links(),
                width: args.width,
                height: args.height,
            },
            FrameStamp {
                sequence,
                timestamp_ms: now_ms(),
            },
            &mut cache,
        )?;
        sequence += 1;
        Ok(frame)
    };
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|error| {
            TypedFailure::new(
                "ReadFailed",
                error.to_string(),
                "restart candidate finishing",
            )
        })?;
        let operation: FinishOperation = serde_json::from_str(&line).map_err(|error| {
            TypedFailure::invalid_argument(
                format!("finishing operation: {error}"),
                "pass one JSON operation per line",
            )
        })?;
        match operation {
            FinishOperation::Close => return Ok(ExitCode::SUCCESS),
            FinishOperation::Select { joint, id } => {
                if id.is_some_and(|id| !first.joints.iter().any(|joint| joint.id == id)) {
                    return Err(TypedFailure::invalid_argument(
                        "the selected id is not a current candidate",
                        "choose a joint id from the candidate frame",
                    ));
                }
                state.select(joint, id)?;
            }
            FinishOperation::Links { links } => state.set_links(links)?,
            FinishOperation::Save => {
                let frame = sample(&state)?;
                let names = state
                    .selected
                    .iter()
                    .map(|selected| {
                        selected
                            .map(|id| {
                                frame
                                    .joints
                                    .iter()
                                    .find(|joint| joint.id == id)
                                    .and_then(|joint| joint.name.clone())
                                    .filter(|name| !name.is_empty())
                                    .ok_or_else(|| {
                                        TypedFailure::invalid_argument(
                                            "a selected candidate has no Unity name",
                                            "choose a named candidate before saving",
                                        )
                                    })
                            })
                            .transpose()
                    })
                    .collect::<WbResult<Vec<_>>>()?;
                let source = Source::new(
                    "goal-visual-finish",
                    common::workbench_version(),
                    Provenance::Derived,
                )
                .with_command(common::command_line());
                let binding = RoleBinding {
                    role: "bone_links".into(),
                    links: Some(state.links.clone()),
                    joint_names: names,
                    ..Default::default()
                };
                common::open_db()?.bind_visual_roles(&binary_id, vec![(binding, true)], &source)?;
                print_line(&json!({"ok": true, "saved": true}))?;
                return Ok(ExitCode::SUCCESS);
            }
            FinishOperation::Sample => {}
        }
        let frame = sample(&state)?;
        print_line(&json!({
            "frame": frame,
            "selected": state.selected,
            "semantic_links": state.links,
        }))?;
    }
    Ok(ExitCode::SUCCESS)
}

/// What to do about frames that are all the same.
fn not_advancing_fix(failure: SceneFailure) -> &'static str {
    match failure {
        SceneFailure::EmptyTargets => {
            "check that the game has entities right now, and the entity_list role"
        }
        SceneFailure::WrongCamera => {
            "check the view_matrix role: its values are zero or not finite"
        }
        SceneFailure::PooledEntity => {
            "no entity of the list can be read: check the entity_list, list_stride and position roles"
        }
        _ => {
            "check that the game is running and its camera or an entity moves, or pass more --frames or a longer --interval-ms"
        }
    }
}

/// What to do about frames that show `failure`, other than being all the same.
fn validation_fix(failure: SceneFailure) -> &'static str {
    match failure {
        SceneFailure::StaleVisibility => {
            "the visibility_generation of an entity did not change for its max_age_ms: check that the game is running and updates the visibility of every entity, and the field and max_age_ms of the role"
        }
        SceneFailure::PooledEntity => {
            "an entity in `errors` can never be read: check the entity_list and list_stride roles and the `role` of its error, and that the list has only live entities"
        }
        SceneFailure::Tearing => {
            "the entities in `errors` can be read only in some frames: check that the list does not change while it is read, and run the check again"
        }
        SceneFailure::NoProjectedTargets => {
            "no entity is on the screen: look at one in the game, and check the view_matrix and position roles, --width and --height"
        }
        // These say the same whether or not the frames change.
        _ => not_advancing_fix(failure),
    }
}

/// Prints `value` on one line that a reader gets at once. A reader that has gone is an error,
/// so that the target is not read for nobody.
fn print_line(value: &Value) -> WbResult<()> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{value}")
        .and_then(|()| stdout.flush())
        .map_err(|e| {
            TypedFailure::new(
                "OutputFailed",
                format!("could not print a frame: {e}"),
                "keep the reader of stdout open until the command ends",
            )
        })
}

#[cfg(test)]
mod finishing_tests {
    use super::*;

    #[test]
    fn finishing_replacements_and_deletions_update_preview_links() {
        let mut state = Finishing {
            selected: vec![Some(100); 22],
            links: vec![(0, 1), (1, 2)],
        };
        state.select(1, Some(200)).unwrap();
        assert_eq!(state.candidate_links(), [[100, 200], [200, 100]]);
        state.select(1, None).unwrap();
        assert!(state.links.is_empty());
        assert!(state.set_links(vec![(0, 1)]).is_err());
        assert!(state.set_links(vec![(0, 0)]).is_err());
        assert!(state.set_links(vec![(0, 22)]).is_err());
        state.set_links(vec![(0, 2)]).unwrap();
        assert_eq!(state.candidate_links(), [[100, 100]]);
    }
}
