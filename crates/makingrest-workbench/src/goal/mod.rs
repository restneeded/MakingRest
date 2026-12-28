//! Goal-to-field: rank candidate fields from the binary DB and bind a field + address.

pub mod bind;
pub mod diff;
pub mod plan;
pub mod rank;
pub mod visual;

use crate::common;
use clap::{Args, Subcommand};
use makingrest_access::{DiffFilter, Snapshot};
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::{FactStatus, TypedFailure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::process::ExitCode;

#[derive(Args)]
pub struct GoalArgs {
    #[command(subcommand)]
    pub action: GoalCmd,
}

#[derive(Subcommand)]
pub enum GoalCmd {
    /// Rank fields that match a goal from the binary DB (no title names).
    Plan {
        #[arg(long)]
        goal: String,
        #[arg(long)]
        binary: Option<String>,
        #[arg(long, default_value_t = 20)]
        max: usize,
        /// Snapshot tag captured before the trigger, for delta-aware ranking.
        #[arg(long)]
        before: Option<String>,
        /// Snapshot tag captured after the trigger, for delta-aware ranking.
        #[arg(long)]
        after: Option<String>,
        /// Restrict the snapshot diff to one module.
        #[arg(long)]
        module: Option<String>,
    },
    /// Bind a class/field to an address with snapshot/read evidence.
    Bind(bind::BindArgs),
    /// Bind the roles of the visual data to stored facts, all of them or none.
    VisualBind(visual::VisualBindArgs),
    /// Whether this binary's visual data is READY, or the roles that are missing or invalid.
    /// VISIBILITY_MISSING is for a recipe that lacks only visibility roles.
    VisualStatus {
        #[arg(long)]
        binary: Option<String>,
        /// What the data is for: overlay, chams, or aim. Chams and aim need the visibility of
        /// each entity. A recipe that has a role of a later one is always checked for that.
        #[arg(long, default_value = "overlay")]
        feature: makingrest_bindb::Feature,
    },
    /// Read the camera and entities of the session's process with the READY visual data, and
    /// project their positions to a screen of this size.
    VisualCheck {
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        width: u32,
        #[arg(long)]
        height: u32,
        /// The most entities to read, up to 3000.
        #[arg(long, default_value_t = 3000)]
        maximum: usize,
        /// How many times to read them, up to 120. With more than 1, a frame must differ from
        /// the others.
        #[arg(long, default_value_t = 1)]
        frames: u32,
        /// The milliseconds to wait between frames, up to 1000.
        #[arg(long, default_value_t = 16)]
        interval_ms: u64,
    },
}

pub fn run(args: GoalArgs) -> Result<ExitCode, TypedFailure> {
    let session = common::load_session().ok().flatten();
    match args.action {
        GoalCmd::Plan {
            goal,
            binary,
            max,
            before,
            after,
            module,
        } => {
            let binary_id = common::binary_arg(binary.as_deref(), session.as_ref())?;
            let db = common::open_db()?;
            let mut deltas: HashMap<AddressRef, i64> = HashMap::new();
            let mut changes = Vec::new();
            let mut diff_summary = Value::Null;
            let mut unverified = "";
            if let (Some(before_tag), Some(after_tag)) = (before.as_deref(), after.as_deref()) {
                let before_snapshot = Snapshot::load(&common::snapshot_path(before_tag)?)?;
                let after_snapshot = Snapshot::load(&common::snapshot_path(after_tag)?)?;
                let filter = DiffFilter {
                    module: module.clone(),
                    ..DiffFilter::default()
                };
                let result = makingrest_access::diff(&before_snapshot, &after_snapshot, &filter)?;
                changes = diff::significant(&result.changes, 1)
                    .into_iter()
                    .cloned()
                    .collect();
                for change in &changes {
                    if let Some(reference) = diff::change_reference(change) {
                        deltas.insert(reference, change.delta);
                    }
                }
                if result.launch.warning().is_some() {
                    unverified = " (launch unverified)";
                }
                diff_summary = json!({
                    "before": before_tag,
                    "after": after_tag,
                    "launch": result.launch,
                    "warning": result.launch.warning(),
                    "changes": changes.len(),
                    "regions_scanned": result.regions_scanned,
                    "bytes_compared": result.bytes_compared,
                    "modules_loaded": result.modules_loaded,
                    "modules_unloaded": result.modules_unloaded,
                    "no_change": result.no_change,
                });
            }
            let mut candidates = match binary_id.as_deref() {
                Some(id) => plan::candidates(&db, id, &goal, max, &deltas)?,
                None => Vec::new(),
            };
            let known: HashSet<AddressRef> = candidates
                .iter()
                .flat_map(|c| c.address.iter().cloned())
                .collect();
            for change in &changes {
                if candidates.len() >= max {
                    break;
                }
                let Some(reference) = diff::change_reference(change) else {
                    continue;
                };
                if known.contains(&reference) {
                    continue;
                }
                candidates.push(plan::FieldCandidate {
                    class: "Unbound".to_string(),
                    field: reference.to_string(),
                    offset: None,
                    ty: None,
                    bound: false,
                    address: vec![reference],
                    evidence: vec![format!(
                        "snapshot-diff:{}->{} delta={}{unverified}",
                        before.as_deref().unwrap_or_default(),
                        after.as_deref().unwrap_or_default(),
                        change.delta
                    )],
                    score: 0.0,
                    status: FactStatus::Inferred,
                    source: Some("snapshot-diff".to_string()),
                    delta: Some(change.delta),
                    reason: Some(
                        "no struct or dump field matches this changed address".to_string(),
                    ),
                });
            }
            common::print_json(&json!({
                "ok": true,
                "goal": goal,
                "binary_id": binary_id,
                "count": candidates.len(),
                "candidates": candidates,
                "diff": diff_summary,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        GoalCmd::Bind(args) => bind::run(args, session.as_ref()),
        GoalCmd::VisualBind(args) => visual::bind(args, session.as_ref()),
        GoalCmd::VisualStatus { binary, feature } => {
            visual::status(binary.as_deref(), feature, session.as_ref())
        }
        GoalCmd::VisualCheck {
            binary,
            width,
            height,
            maximum,
            frames,
            interval_ms,
        } => visual::check_scene(
            binary.as_deref(),
            width,
            height,
            maximum,
            frames,
            interval_ms,
            session.as_ref(),
        ),
    }
}
