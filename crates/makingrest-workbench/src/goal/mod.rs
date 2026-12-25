//! Goal-to-field: rank candidate fields from the binary DB and bind a field + address.

pub mod diff;
pub mod plan;
pub mod rank;

use crate::common;
use clap::{Args, Subcommand};
use makingrest_access::{DiffFilter, Snapshot};
use makingrest_bindb::FactWrite;
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure};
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
    Bind {
        #[arg(long = "struct")]
        struct_name: String,
        #[arg(long)]
        field: String,
        #[arg(long)]
        address: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        confirm: bool,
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
        GoalCmd::Bind {
            struct_name,
            field,
            address,
            evidence,
            binary,
            confirm,
        } => {
            let binary_id =
                common::binary_arg(binary.as_deref(), session.as_ref())?.ok_or_else(|| {
                    TypedFailure::new(
                        "SessionMissing",
                        "no target binary is selected for the binding",
                        "pass --binary <hash|path> or run `session init` first",
                    )
                })?;
            let address_ref = AddressRef::parse_loose(&address, None).map_err(|e| {
                TypedFailure::invalid_argument(e, "write the address as module+0xRVA or 0xADDRESS")
            })?;
            let evidence_items: Vec<String> = evidence
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if evidence_items.is_empty() {
                return Err(TypedFailure::invalid_argument(
                    "evidence is empty",
                    "pass --evidence before,after (snapshot tags or read ids)",
                ));
            }
            let db = common::open_db()?;
            let key = format!("{struct_name}::{field}");
            let field_fact = db.find_fact(&binary_id, "field", &key)?;
            let offset = field_fact
                .as_ref()
                .and_then(|f| f.value.get("offset").cloned());
            let ty = field_fact.as_ref().and_then(|f| f.value.get("ty").cloned());
            let confirmed = confirm || evidence_items.len() >= 2;
            let status = if confirmed {
                FactStatus::Confirmed
            } else {
                FactStatus::Observed
            };
            let confidence = if confirmed {
                Confidence::High
            } else {
                Confidence::Medium
            };
            let value = json!({
                "struct": struct_name,
                "field": field,
                "address": address_ref,
                "offset": offset,
                "ty": ty,
                "evidence": evidence_items,
            });
            let mut db = db;
            let fact = db.record_fact(&FactWrite {
                binary_id: binary_id.clone(),
                kind: "binding".into(),
                key,
                value,
                status,
                confidence,
                source: Source::new(
                    "goal-snapshot-diff + runtime-read",
                    common::workbench_version(),
                    Provenance::Derived,
                )
                .with_command(common::command_line()),
                evidence: Some(evidence_items.join(", ")),
                carried_from: None,
            })?;
            common::print_json(&json!({
                "ok": true,
                "binary_id": binary_id,
                "fact": fact,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
