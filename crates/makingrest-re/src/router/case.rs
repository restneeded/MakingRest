//! `re_analysis_case`: investigations kept by target in the evidence store.

use super::{Inner, ReSpec, ReToolkit, compose, object, resolve, str_arg};
use makingrest_memory::{
    RE_CASE_CHANGES, ReCase, ReCaseChange, ReCaseStance, ReCaseStatus, SqliteStore,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) const CASE: &str = "re_analysis_case";

const DEFAULT_LISTED: u64 = 20;
const MAX_LISTED: u64 = 100;

pub(super) fn spec() -> ReSpec {
    ReSpec {
        name: CASE,
        description: "Investigation cases, kept per binary across runs: hypotheses, candidates, evidence for and against, completed stages, next action. create (path, title); list (path); show (case_id); update (case_id, expected_revision, changes) makes all changes or none. Give the last answer's revision as expected_revision; if stale, show, then redo. Nothing is removed; link conflicting evidence on both sides.",
        parameters: object(
            json!({
                "action": {"type": "string", "enum": ["create", "show", "list", "update"]},
                "path": {"type": "string"},
                "title": {"type": "string", "description": "Max 200 characters."},
                "case_id": {"type": "string"},
                "expected_revision": {"type": "integer"},
                // The fields are told here and checked by `change`; a schema for each would
                // cost every request more than the rest of this tool.
                "changes": {"type": "array", "items": {"type": "object"}, "description": "1 to 32, each {op, ...}. add_hypothesis, add_candidate: id (your own, unique), text. set_status: id, status (hypothesis open, supported, refuted; candidate open, confirmed, eliminated). link_evidence: id, evidence (stored rs_ handle or evidence id of this binary), stance (support, refute). complete_stage: stage. set_next_action: text, kept exactly, \"\" clears."},
                "limit": {"type": "integer", "description": "Default 20, max 100."},
            }),
            &["action"],
        ),
    }
}

/// Reads one change, refusing fields its `op` does not use.
fn change(item: &Value) -> Result<ReCaseChange<'_>, String> {
    let op = item["op"].as_str().unwrap_or_default();
    let fields: &[&str] = match op {
        "add_hypothesis" | "add_candidate" => &["id", "text"],
        "set_status" => &["id", "status"],
        "link_evidence" => &["id", "evidence", "stance"],
        "complete_stage" => &["stage"],
        "set_next_action" => &["text"],
        _ => return Err("`op` is add_hypothesis, add_candidate, set_status, link_evidence, complete_stage, or set_next_action".into()),
    };
    for (name, value) in item.as_object().into_iter().flatten() {
        if name != "op" && !value.is_null() && !fields.contains(&name.as_str()) {
            return Err(format!("{op} does not take `{name}`"));
        }
    }
    let field = |name: &str| {
        item[name]
            .as_str()
            .ok_or_else(|| format!("{op} needs `{name}`"))
    };
    Ok(match op {
        "add_hypothesis" => ReCaseChange::AddHypothesis {
            id: field("id")?,
            text: field("text")?,
        },
        "add_candidate" => ReCaseChange::AddCandidate {
            id: field("id")?,
            text: field("text")?,
        },
        "set_status" => ReCaseChange::SetStatus {
            id: field("id")?,
            status: ReCaseStatus::parse(field("status")?)
                .ok_or("`status` is open, supported, refuted, confirmed, or eliminated")?,
        },
        "link_evidence" => ReCaseChange::LinkEvidence {
            id: field("id")?,
            evidence: field("evidence")?,
            stance: ReCaseStance::parse(field("stance")?).ok_or("`stance` is support or refute")?,
        },
        "complete_stage" => ReCaseChange::CompleteStage(field("stage")?),
        _ => ReCaseChange::SetNextAction(Some(field("text")?).filter(|text| !text.is_empty())),
    })
}

fn short(hash: &str) -> &str {
    hash.get(..16).unwrap_or(hash)
}

fn whole(case: &ReCase) -> Value {
    json!({
        "case_id": case.case_id,
        "target": short(&case.target_hash),
        "title": case.title,
        "revision": case.revision,
        "hypotheses": case.document.hypotheses,
        "candidates": case.document.candidates,
        "completed_stages": case.document.completed_stages,
        "next_action": case.document.next_action,
    })
}

/// A case as a listing shows it.
pub(super) fn outline(case: &ReCase) -> Value {
    let document = &case.document;
    let open = document
        .hypotheses
        .iter()
        .chain(&document.candidates)
        .filter(|item| item.status == ReCaseStatus::Open)
        .count();
    json!({
        "case_id": case.case_id,
        "title": case.title,
        "revision": case.revision,
        "hypotheses": document.hypotheses.len(),
        "candidates": document.candidates.len(),
        "open": open,
        "completed_stages": document.completed_stages.len(),
        "next_action": document.next_action,
    })
}

impl ReToolkit {
    pub(super) fn re_analysis_case(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
    ) -> Result<Value, String> {
        let malformed = |why: String| format!("malformed case request: {why}");
        compose::check(&spec().parameters, args, "", &[]).map_err(malformed)?;
        let run_id = inner.finder.clone().or_else(|| self.cfg.run_id.clone());
        let case = match str_arg(args, "action")? {
            "create" => {
                let title = str_arg(args, "title")?;
                let hash = self.case_target(inner, args, workdir)?;
                self.case_store(inner)?
                    .re_create_case(&hash, title, run_id.as_deref())
            }
            "list" => {
                let hash = self.case_target(inner, args, workdir)?;
                let limit = args["limit"].as_u64().unwrap_or(DEFAULT_LISTED);
                let cases = self
                    .case_store(inner)?
                    .re_cases_for(&hash, limit.clamp(1, MAX_LISTED) as usize)
                    .map_err(|e| e.to_string())?;
                let cases: Vec<Value> = cases.iter().map(outline).collect();
                let value = json!({"target": short(&hash), "cases": cases});
                return Ok(self.spilled(inner, CASE, &value));
            }
            "show" => {
                let id = str_arg(args, "case_id")?;
                let store = self.case_store(inner)?;
                let case = store.re_case(id);
                if let (Ok(_), Some(run)) = (&case, &run_id) {
                    // Only picks which case a digest shows, so the answer does not hang on it.
                    let _ = store.re_take_up_case(id, run);
                }
                case
            }
            _ => {
                let id = str_arg(args, "case_id")?;
                let expected = args["expected_revision"].as_u64().ok_or_else(|| {
                    malformed("update needs `expected_revision`, the revision last seen".into())
                })?;
                let items = args["changes"]
                    .as_array()
                    .filter(|items| (1..=RE_CASE_CHANGES).contains(&items.len()))
                    .ok_or_else(|| {
                        malformed(format!("update needs 1 to {RE_CASE_CHANGES} `changes`"))
                    })?;
                let changes = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        change(item).map_err(|why| malformed(format!("changes[{i}]: {why}")))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                self.case_store(inner)?
                    .re_update_case(id, expected, &changes, run_id.as_deref())
            }
        }
        .map_err(|e| e.to_string())?;
        inner.current = Some(case.target_hash.clone());
        let job = self.case_store(inner)?.re_unfinished_job(&case.case_id);
        let job = job.ok().flatten().map(|job| compose::job::outline(&job));
        let mut value = whole(&case);
        if let Some(job) = &job {
            value["job"] = job.clone();
        }
        let mut out = self.spilled(inner, CASE, &value);
        // The case itself says which evidence it links.
        if let Some(out) = out.as_object_mut() {
            out.remove("evidence_ids");
        }
        // A case too large to show whole comes as an outline with a handle, which may leave
        // out what the next update needs.
        if out["result"].get("case_id").is_none() {
            out["case_id"] = json!(case.case_id);
            out["revision"] = json!(case.revision);
            out["next_action"] = json!(case.document.next_action);
            if let Some(job) = job {
                out["job"] = job;
            }
        }
        Ok(out)
    }

    fn case_target(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
    ) -> Result<String, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let hash = self
            .target_hash(inner, &path)
            .ok_or_else(|| format!("missing target: could not read {}", path.display()))?;
        inner.current = Some(hash.clone());
        Ok(hash)
    }

    fn case_store<'a>(&self, inner: &'a mut Inner) -> Result<&'a SqliteStore, String> {
        self.store(inner).ok_or_else(|| {
            "no evidence store is configured for this run, so cases cannot be kept".into()
        })
    }
}

#[cfg(test)]
mod tests;
