//! `re_analysis_start` and `re_analysis_collect`: compositions that survive an interruption.
//!
//! A job is a composition whose request is stored before its first step, and whose every call
//! is stored as soon as it is done: its arguments, its target's hash, and its output or error.
//! It runs in the call that started it. When that call is cut short, or a step fails, collect
//! rebuilds what was done from the store and goes on with the rest; a call that succeeded is
//! not made again. Nothing is rebuilt from a store that does not add up, or for a file that
//! has changed.

use super::{
    Fan, MAX_ERROR_CHARS, MAX_RECORDED_BYTES, Outcome, Output, Plan, Progress, Run, SCHEMA, Status,
    check, object, verdict,
};
use crate::probe::{self, Probe};
use crate::router::case::CASE;
use crate::router::{ReOutput, ReSpec, ReToolkit, resolve, str_arg};
use crate::{clip, spill};
use makingrest_memory::{
    NewReJob, ReJob, ReJobError, ReJobProgress, ReJobStatus, ReJobUnit, SqliteStore,
};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

pub(in crate::router) const START: &str = "re_analysis_start";
pub(in crate::router) const COLLECT: &str = "re_analysis_collect";

/// How often a long call says that its job is still being worked on. Well under
/// `RE_JOB_STALE_MS`.
const BEAT: Duration = Duration::from_secs(5);
/// Stands for the hash of a file that could not be read, and matches none.
const UNREADABLE: &str = "unreadable";
/// Most handles an answer about an unfinished job lists.
const MAX_HANDLES: usize = 12;

pub(in crate::router) fn specs() -> [ReSpec; 2] {
    [
        ReSpec {
            name: START,
            description: "re_analysis_compose as a durable job, for long chains: runs now, saves each finished step and item, and answers the same, with a job_id.",
            // The fields are those of compose, and are checked as such.
            parameters: object(
                json!({
                    "steps": {"type": "array", "items": {"type": "object"}, "description": "As in re_analysis_compose."},
                    "result": {"type": "object"},
                    "case_id": {"type": "string"},
                }),
                &["steps"],
            ),
        },
        ReSpec {
            name: COLLECT,
            description: "Resume a cancelled, failed, or killed job where it stopped, or get a finished one's result. What succeeded never reruns.",
            parameters: object(json!({"job_id": {"type": "string"}}), &["job_id"]),
        },
    ]
}

/// An unfinished job as a case shows it.
pub(in crate::router) fn outline(job: &ReJob) -> Value {
    json!({
        "job_id": job.job_id,
        "status": job.status.as_str(),
        "steps_done": job.progress.steps_ok,
        "steps": job.steps,
        "next": format!("{COLLECT} goes on with it"),
    })
}

/// The arguments of a call that name a file it reads.
fn file_args(op: &str, args: &Value) -> &'static [&'static str] {
    match op {
        // With these a path is not looked at.
        "re_evidence" if args["handle"].is_string() || args["evidence_id"].is_string() => &[],
        CASE if args["case_id"].is_string() => &[],
        "re_evidence_query" | "re_crash_logs" | SCHEMA => &[],
        "re_crash_correlate" => &["dump", "binary"],
        "re_binary_diff" => &["old_path", "new_path"],
        _ => &["path"],
    }
}

fn corrupt(job: &ReJob, why: impl Into<String>) -> String {
    ReJobError::Corrupt {
        job_id: job.job_id.clone(),
        why: why.into(),
    }
    .to_string()
}

/// How far a composition got. `open` is the step being run.
fn progress(runs: &[Run], open: Option<&Fan>) -> ReJobProgress {
    let mut out = ReJobProgress::default();
    let fans = runs.iter().filter_map(|run| match &run.outcome {
        Outcome::Each(fan) => Some(fan),
        Outcome::One(result) => {
            match result {
                Ok(_) => out.calls_ok += 1,
                Err(_) => out.calls_failed += 1,
            }
            None
        }
    });
    let fans: Vec<&Fan> = fans.chain(open).collect();
    for fan in fans {
        let ok = fan.succeeded();
        out.calls_ok += ok;
        out.calls_failed += fan.items.len() - ok;
    }
    out.steps_ok = runs.iter().filter(|r| r.status() == Status::Ok).count();
    let stopped_in = runs.last().filter(|run| run.ends());
    let fan = open.or_else(|| match &stopped_in?.outcome {
        Outcome::Each(fan) => Some(fan),
        Outcome::One(_) => None,
    });
    out.next_step = runs.len() - usize::from(stopped_in.is_some());
    out.next_item = fan.map_or(0, |fan| {
        let open = fan.items.iter().position(|item| item.output().is_none());
        open.unwrap_or(fan.items.len())
    });
    out
}

fn status_of(runs: &[Run]) -> ReJobStatus {
    match runs.iter().find(|run| run.ends()) {
        Some(run) if run.cancelled() => ReJobStatus::Cancelled,
        Some(_) => ReJobStatus::Failed,
        None if runs.iter().all(|run| run.status() == Status::Ok) => ReJobStatus::Completed,
        None => ReJobStatus::Partial,
    }
}

// ---- what is stored ------------------------------------------------------------------

fn fan_state(fan: &Fan) -> Value {
    json!({"total": fan.total, "stopped": fan.stopped, "handle": fan.handle})
}

fn read_fan(state: &Value) -> Option<Fan> {
    Some(Fan {
        total: state["total"].as_u64()? as usize,
        items: Vec::new(),
        stopped: state["stopped"].as_bool()?,
        handle: state["handle"].as_str().map(str::to_string),
    })
}

/// A single call. `files` has the hash of each file it read.
fn call_state(run: &Run, files: BTreeMap<String, String>) -> Value {
    let mut out = json!({"args": run.args, "target": run.target, "files": files});
    match &run.outcome {
        Outcome::One(Ok(output)) => {
            out["ok"] = json!({
                "bytes": output.bytes,
                "wrapped": output.wrapped,
                "handle": output.handle,
            });
            // The record writes a small output out even when it has a handle.
            if let Some(data) = &output.data
                && (output.bytes <= MAX_RECORDED_BYTES || output.handle.is_none())
            {
                out["ok"]["data"] = data.clone();
            }
        }
        Outcome::One(Err(message)) => out["error"] = json!(message),
        Outcome::Each(_) => {}
    }
    out
}

fn read_call(state: &Value) -> Option<Run> {
    let outcome = match (state.get("ok"), state.get("error")) {
        (Some(ok), None) => {
            let output = Output {
                data: ok.get("data").cloned(),
                handle: ok["handle"].as_str().map(str::to_string),
                bytes: ok["bytes"].as_u64()? as usize,
                wrapped: ok["wrapped"].as_bool()?,
            };
            if state["args"].is_null() || (output.data.is_none() && output.handle.is_none()) {
                return None;
            }
            Ok(output)
        }
        (None, Some(message)) => Err(message.as_str()?.to_string()),
        _ => return None,
    };
    Some(Run {
        args: state.get("args").filter(|args| !args.is_null()).cloned(),
        target: state["target"].as_str().map(str::to_string),
        outcome: Outcome::One(outcome),
    })
}

/// The steps as they were saved, and the hash of each file they read.
fn read_runs(
    plan: &Plan,
    units: &[ReJobUnit],
) -> Result<(Vec<Run>, HashMap<String, String>), String> {
    let mut runs: Vec<Run> = Vec::new();
    let mut files = HashMap::new();
    for unit in units {
        let bad = || format!("step {} cannot be read", unit.step);
        let state: Value = serde_json::from_str(&unit.state).map_err(|_| bad())?;
        for (path, hash) in state["files"].as_object().into_iter().flatten() {
            let hash = hash.as_str().ok_or_else(bad)?.to_string();
            if files
                .insert(path.clone(), hash.clone())
                .is_some_and(|known| known != hash)
            {
                return Err(format!("its steps read different versions of {path}"));
            }
        }
        let Some(item) = unit.item else {
            let step = plan.steps.get(unit.step).ok_or_else(bad)?;
            // Only the last step may be one that ended the job, or one not done yet.
            let after_open = runs.last().is_some_and(|run| {
                run.ends()
                    || matches!(&run.outcome, Outcome::Each(fan) if fan.items.len() < fan.total)
            });
            if unit.step != runs.len() || after_open {
                return Err(bad());
            }
            let run = match read_fan(&state) {
                Some(fan) => Run {
                    args: None,
                    target: None,
                    outcome: Outcome::Each(fan),
                },
                None => read_call(&state).ok_or_else(bad)?,
            };
            let fits = match &run.outcome {
                Outcome::Each(_) => step.foreach.is_some(),
                Outcome::One(Ok(_)) => step.foreach.is_none(),
                Outcome::One(Err(_)) => true,
            };
            if !fits {
                return Err(bad());
            }
            runs.push(run);
            continue;
        };
        let current = unit.step + 1 == runs.len();
        match runs.last_mut().map(|run| &mut run.outcome) {
            Some(Outcome::Each(fan)) if current && item == fan.items.len() && item < fan.total => {
                fan.items.push(read_call(&state).ok_or_else(bad)?);
            }
            _ => return Err(bad()),
        }
    }
    Ok((runs, files))
}

/// Takes off the end what has to run again: a step that failed, and the items left of a
/// `foreach` step. Failed items that a later step has already gone on without stay as they
/// are, since that step would have to run again with them.
fn to_resume(mut runs: Vec<Run>) -> Progress {
    if matches!(
        runs.last().map(|run| &run.outcome),
        Some(Outcome::One(Err(_)))
    ) {
        runs.pop();
    }
    let open = match runs.pop() {
        Some(Run {
            outcome: Outcome::Each(fan),
            ..
        }) if fan.succeeded() < fan.total => Some(fan),
        Some(done) => {
            runs.push(done);
            None
        }
        None => None,
    };
    Progress { runs, open }
}

/// Every stored output of these steps, once each.
fn handles(runs: &[Run]) -> Vec<&String> {
    let mut out: Vec<&String> = Vec::new();
    for run in runs {
        let items: &[Run] = match &run.outcome {
            Outcome::One(_) => &[],
            Outcome::Each(fan) => &fan.items,
        };
        for handle in run
            .handle()
            .into_iter()
            .chain(items.iter().filter_map(Run::handle))
        {
            if !out.contains(&handle) {
                out.push(handle);
            }
        }
    }
    out
}

// ---- running -------------------------------------------------------------------------

/// One process running a job, from taking it up to its end. It has a connection of its own,
/// since a heartbeat comes while the toolkit is locked by the call.
struct Turn<'a> {
    kit: &'a ReToolkit,
    plan: &'a Plan,
    store: SqliteStore,
    job: ReJob,
    workdir: PathBuf,
    /// The hash of each file read, as it was first seen.
    files: RefCell<HashMap<String, String>>,
    /// Each unit as it is stored.
    saved: RefCell<HashMap<(usize, Option<usize>), String>>,
    beat: Cell<Instant>,
    lost: Cell<bool>,
}

impl Turn<'_> {
    /// Says now and then that the job is being worked on. False once it is another's.
    fn alive(&self) -> bool {
        if self.beat.get().elapsed() >= BEAT {
            self.beat.set(Instant::now());
            let beat = self
                .store
                .re_beat_job(&self.job.job_id, self.job.resume_count);
            if matches!(beat, Err(ReJobError::Lost(_))) {
                self.lost.set(true);
            }
        }
        !self.lost.get()
    }

    fn hash_of(&self, path: &Path) -> String {
        let name = path.display().to_string();
        if let Some(hash) = self.files.borrow().get(&name) {
            return hash.clone();
        }
        let known = self.kit.lock().probes.get(path).map(|p| p.sha256.clone());
        let hash = known
            .or_else(|| probe::probe(path).ok().map(|p| p.sha256))
            .unwrap_or_else(|| UNREADABLE.into());
        if hash != UNREADABLE {
            self.files.borrow_mut().insert(name, hash.clone());
        }
        hash
    }

    fn call(&self, step: usize, item: Option<usize>, run: &Run) -> ReJobUnit {
        let mut files = BTreeMap::new();
        if let Some(args) = &run.args {
            for key in file_args(self.plan.steps[step].op, args) {
                if let Some(path) = args[*key].as_str().filter(|p| !p.trim().is_empty()) {
                    let path = resolve(&self.workdir, path);
                    let hash = self.hash_of(&path);
                    // A call that failed for want of the file can be made once it is there.
                    if hash != UNREADABLE || run.output().is_some() {
                        files.insert(path.display().to_string(), hash);
                    }
                }
            }
        }
        ReJobUnit {
            step,
            item,
            state: call_state(run, files).to_string(),
        }
    }

    fn fan(&self, step: usize, fan: &Fan, units: &mut Vec<ReJobUnit>) {
        units.push(ReJobUnit {
            step,
            item: None,
            state: fan_state(fan).to_string(),
        });
        let items = fan.items.iter().enumerate();
        units.extend(items.map(|(i, item)| self.call(step, Some(i), item)));
    }

    /// Saves what changed. A later step can give an earlier result a handle, so after a step
    /// all of them are looked at.
    fn save(&self, runs: &mut [Run], open: Option<&Fan>) -> Result<(), String> {
        let mut units = Vec::new();
        if let Some(fan) = open {
            self.fan(runs.len(), fan, &mut units);
        } else {
            for (i, run) in runs.iter_mut().enumerate() {
                self.kit.store_large(self.plan.steps[i].op, run);
                match &run.outcome {
                    Outcome::One(_) => units.push(self.call(i, None, run)),
                    Outcome::Each(fan) => self.fan(i, fan, &mut units),
                }
            }
        }
        let mut saved = self.saved.borrow_mut();
        units.retain(|unit| saved.get(&(unit.step, unit.item)) != Some(&unit.state));
        self.store
            .re_checkpoint_job(
                &self.job.job_id,
                self.job.resume_count,
                &units,
                &progress(runs, open),
            )
            .map_err(|e| format!("{e} (job {} was not saved further)", self.job.job_id))?;
        self.beat.set(Instant::now());
        saved.extend(units.into_iter().map(|u| ((u.step, u.item), u.state)));
        Ok(())
    }

    fn run(self, finder: Option<&str>, from: Progress, cancel: &dyn Fn() -> bool) -> ReOutput {
        let (kit, plan) = (self.kit, self.plan);
        let stop = || cancel() || !self.alive();
        let end = |status, progress: &ReJobProgress, record: Option<&str>, error: Option<&str>| {
            let (id, turn) = (&self.job.job_id, self.job.resume_count);
            self.store
                .re_end_job(id, turn, status, progress, record, error)
        };
        let done = kit.execute(
            finder,
            plan,
            from,
            &self.workdir,
            &stop,
            &mut |runs, open| self.save(runs, open),
        );
        let mut runs = match done {
            Ok(runs) => runs,
            Err(message) => {
                // The progress stored last is the one that holds.
                if let Ok(job) = self.store.re_job(&self.job.job_id) {
                    let _ = end(ReJobStatus::Failed, &job.progress, None, Some(&message));
                }
                return ReOutput::err(message);
            }
        };
        let kept = kit.record(plan, &mut runs);
        let status = status_of(&runs);
        let error = runs.iter().find_map(Run::error);
        let error = error.map(|(_, message)| clip(message, MAX_ERROR_CHARS));
        let progress = progress(&runs, None);
        let record = kept.1["handle"].as_str();
        if let Err(e) = end(status, &progress, record, error.as_deref()) {
            return ReOutput::err(format!("{e} (job {} did not end)", self.job.job_id));
        }
        kit.job_answer(plan, &runs, kept, &self.job, status)
    }
}

impl ReToolkit {
    pub(in crate::router) fn start_job(
        &self,
        finder: Option<&str>,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> ReOutput {
        self.try_start(finder, args, workdir, cancel)
            .unwrap_or_else(ReOutput::err)
    }

    pub(in crate::router) fn collect_job(
        &self,
        finder: Option<&str>,
        args: &Value,
        cancel: &dyn Fn() -> bool,
    ) -> ReOutput {
        self.try_collect(finder, args, cancel)
            .unwrap_or_else(ReOutput::err)
    }

    fn try_start(
        &self,
        finder: Option<&str>,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<ReOutput, String> {
        let [own, _] = specs();
        check(&own.parameters, args, "", &[]).map_err(|e| format!("malformed job request: {e}"))?;
        // Objects keep their keys sorted, so the text is the same however they were given.
        let mut request = args.clone();
        if let Some(fields) = request.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
        let plan = job_plan(&request)?;
        let store = self.job_store()?;
        let case_id = request["case_id"].as_str();
        if let Some(id) = case_id {
            store.re_case(id).map_err(|e| e.to_string())?;
        }
        let workdir = std::path::absolute(workdir)
            .map_err(|e| format!("could not use {}: {e}", workdir.display()))?;
        let job = store
            .re_create_job(&NewReJob {
                request: &request.to_string(),
                workdir: &workdir.display().to_string(),
                steps: plan.steps.len(),
                case_id,
                run_id: finder.or(self.cfg.run_id.as_deref()),
            })
            .map_err(|e| e.to_string())?;
        self.forget_files(Vec::new());
        let turn = Turn {
            kit: self,
            plan: &plan,
            store,
            job,
            workdir,
            files: RefCell::default(),
            saved: RefCell::default(),
            beat: Cell::new(Instant::now()),
            lost: Cell::new(false),
        };
        Ok(turn.run(finder, Progress::default(), cancel))
    }

    fn try_collect(
        &self,
        finder: Option<&str>,
        args: &Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<ReOutput, String> {
        let [_, own] = specs();
        check(&own.parameters, args, "", &[]).map_err(|e| format!("malformed job request: {e}"))?;
        let store = self.job_store()?;
        let text = |e: ReJobError| e.to_string();
        let job = store
            .re_job(str_arg(args, "job_id")?.trim())
            .map_err(text)?;
        store.re_check_job_idle(&job).map_err(text)?;
        let units = store.re_job_units(&job).map_err(text)?;

        let request: Value = serde_json::from_str(&job.request)
            .map_err(|e| corrupt(&job, format!("its request cannot be read: {e}")))?;
        let plan = job_plan(&request).map_err(|e| corrupt(&job, e))?;
        if plan.steps.len() != job.steps {
            return Err(corrupt(&job, "its request has another number of steps"));
        }
        let (mut runs, files) = read_runs(&plan, &units).map_err(|e| corrupt(&job, e))?;
        for handle in handles(&runs) {
            self.check_stored(handle).map_err(|e| corrupt(&job, e))?;
        }
        let probes = unchanged(&job, &files)?;

        if matches!(job.status, ReJobStatus::Completed | ReJobStatus::Partial) {
            if runs.len() != job.steps || status_of(&runs) != job.status {
                return Err(corrupt(
                    &job,
                    "it ended, and not all of its steps are saved",
                ));
            }
            let settled = runs.last().is_none_or(|run| run.status() == Status::Ok);
            if settled {
                let kept = self.record(&plan, &mut runs);
                return Ok(self.job_answer(&plan, &runs, kept, &job, job.status));
            }
        }

        let from = to_resume(runs);
        let keep = from.runs.len() + usize::from(from.open.is_some());
        let run_id = finder.or(self.cfg.run_id.as_deref());
        let job = store.re_resume_job(&job, keep, run_id).map_err(text)?;
        self.forget_files(probes);
        let saved = units.into_iter().filter(|unit| unit.step < keep);
        let turn = Turn {
            kit: self,
            plan: &plan,
            store,
            workdir: PathBuf::from(&job.workdir),
            job,
            files: RefCell::new(files),
            saved: RefCell::new(saved.map(|u| ((u.step, u.item), u.state)).collect()),
            beat: Cell::new(Instant::now()),
            lost: Cell::new(false),
        };
        Ok(turn.run(finder, from, cancel))
    }

    fn job_store(&self) -> Result<SqliteStore, String> {
        let db = self.cfg.memory_db.as_ref().ok_or(
            "no evidence store is configured for this run, so jobs cannot be kept; use re_analysis_compose",
        )?;
        SqliteStore::open(db).map_err(|e| e.to_string())
    }

    /// Makes the job hash every file itself, except those just hashed: a hash from earlier
    /// in the session may be of an older version.
    fn forget_files(&self, known: Vec<Probe>) {
        let mut inner = self.lock();
        inner.probes = known.into_iter().map(|p| (p.path.clone(), p)).collect();
        inner.crashes.clear();
    }

    /// Fails unless a stored output is there and is still what its handle says.
    fn check_stored(&self, handle: &str) -> Result<(), String> {
        let path = self
            .find_spill(&mut self.lock(), handle)
            .ok_or_else(|| format!("its output {handle} is gone"))?;
        match std::fs::read_to_string(&path) {
            Ok(text) if spill::handle_for(&text) == handle => Ok(()),
            Ok(_) => Err(format!("its output {handle} was changed")),
            Err(e) => Err(format!("its output {handle} cannot be read: {e}")),
        }
    }

    /// What compose answers, with the job. A job that is not done answers with where it
    /// stands and what it has, and no result.
    fn job_answer(
        &self,
        plan: &Plan,
        runs: &[Run],
        kept: (Value, Value, Option<String>),
        job: &ReJob,
        status: ReJobStatus,
    ) -> ReOutput {
        let progress = progress(runs, None);
        let mut out = Map::new();
        out.insert("job_id".into(), json!(job.job_id));
        out.insert("status".into(), json!(status.as_str()));
        out.insert("resume_count".into(), json!(job.resume_count));
        out.insert(
            "completed".into(),
            json!({
                "steps": progress.steps_ok,
                "of": job.steps,
                "calls": progress.calls_ok,
                "failed_calls": progress.calls_failed,
            }),
        );
        if matches!(status, ReJobStatus::Completed | ReJobStatus::Partial) {
            return self.answer(plan, runs, kept, out);
        }
        out.insert("record".into(), kept.1);
        verdict(plan, runs, &mut out);
        let fix = if status == ReJobStatus::Cancelled {
            format!("if the run goes on, {COLLECT} with this job_id continues from here")
        } else {
            let fix = out["fix"].as_str().unwrap_or_default();
            format!(
                "{fix}. {COLLECT} tries the step again as it is; changed arguments need a new job"
            )
        };
        out.insert("fix".into(), json!(fix));
        let handles = handles(runs);
        out.insert(
            "evidence".into(),
            json!(handles.iter().take(MAX_HANDLES).collect::<Vec<_>>()),
        );
        if handles.len() > MAX_HANDLES {
            out.insert("more_evidence".into(), json!(handles.len() - MAX_HANDLES));
        }
        ReOutput {
            ok: false,
            content: Value::Object(out).to_string(),
        }
    }
}

/// The plan of a request, which is that of `re_analysis_compose` and the case.
fn job_plan(request: &Value) -> Result<Plan, String> {
    let mut args = request.clone();
    if let Some(fields) = args.as_object_mut() {
        fields.remove("case_id");
    }
    Plan::parse(&args)
}

/// Fails when a file is not the one the saved results are about.
fn unchanged(job: &ReJob, files: &HashMap<String, String>) -> Result<Vec<Probe>, String> {
    let mut probes = Vec::with_capacity(files.len());
    for (path, hash) in files {
        let now = match probe::probe(Path::new(path)) {
            Ok(probe) if probe.sha256 == *hash => {
                probes.push(probe);
                continue;
            }
            Ok(probe) => format!("its SHA-256 now starts with {}", probe.short_hash()),
            Err(e) => format!("it cannot be read: {}", clip(&e, 200)),
        };
        let record = job.record_handle.as_deref();
        let record = record.map(|r| format!("; {r} has its results so far"));
        return Err(format!(
            "changed job target: {path} is not the file {} ran on, {}: {now}{}",
            job.job_id,
            clip(hash, 17),
            record.unwrap_or_default()
        ));
    }
    Ok(probes)
}
