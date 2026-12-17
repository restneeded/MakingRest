//! `makingrest eval`: a fixed set of goals run before a release, so a change to prompts,
//! tools, or models that makes the agent worse shows up as a failed gate.
//!
//! Each case is a folder in the suite (`evals/` in the repository):
//!
//! * `eval.json`: `goal`, `checks` (commands that must exit 0), `max_steps`, `max_time`,
//!   and `about`, a line saying what the case tests.
//! * `project/`: the files the run starts from.
//! * `solution/`: files that, laid over `project/`, meet the goal. Only `--validate` uses
//!   them, to prove the checks fail at the start and can pass.
//!
//! Every case runs in a fresh git repository of its own, as a separate `makingrest run`,
//! with a fresh state folder for the whole eval, so memory from earlier runs does not
//! help. The checks are run again by the eval after the run ends: the run's own verdict
//! is not trusted. Results go to `report.json` and `report.md`.

use clap::Args;
use makingrest_core::eventlog::{Event, EventKind, read_events};
use makingrest_core::{paths, usage};
use makingrest_goal::{Verifier, run_verifier};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// Longest a check may run when the eval runs it.
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// How long past its own time limit a run gets before the eval stops it.
const GRACE: Duration = Duration::from_secs(300);

#[derive(Args)]
pub struct EvalArgs {
    /// Folder of eval cases. Each case is a folder with eval.json, project/, and
    /// solution/.
    #[arg(long, default_value = "evals")]
    pub suite: PathBuf,
    /// Run only this case, by folder name. Can be repeated.
    #[arg(long = "case", value_name = "NAME")]
    pub only: Vec<String>,
    /// Check the cases themselves, without a model: the checks must fail on the project
    /// and pass once the solution is laid over it.
    #[arg(long)]
    pub validate: bool,
    /// Model for the runs, as for `makingrest run`. Defaults to the config file's.
    #[arg(long)]
    pub model: Option<String>,
    /// Executor for the runs, as for `makingrest run`.
    #[arg(long, conflicts_with = "no_executor")]
    pub executor: Option<String>,
    /// Let one model do all the work, even if [roles] executor is set.
    #[arg(long)]
    pub no_executor: bool,
    /// Config file to read instead of config.toml in the state folder.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// The share of cases that must pass for the gate to pass, from 0 to 1.
    #[arg(long, default_value_t = 0.8)]
    pub min_pass: f64,
    /// The report.json of an earlier eval. A case that passed there and fails now fails
    /// the gate, whatever the pass rate.
    #[arg(long)]
    pub baseline: Option<PathBuf>,
    /// Folder for the results. Default: a new folder under evals/ in the state folder.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// The state folder whose config file the runs use.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Case {
    pub name: String,
    pub dir: PathBuf,
    pub goal: String,
    pub checks: Vec<String>,
    pub max_steps: u32,
    pub max_time: String,
}

/// The cases in `suite`, sorted by name, or only those named in `only`.
pub fn load_suite(suite: &Path, only: &[String]) -> Result<Vec<Case>, String> {
    let entries = fs::read_dir(suite)
        .map_err(|e| format!("cannot read the eval suite {}: {e}", suite.display()))?;
    let mut cases = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        let spec_path = dir.join("eval.json");
        if !spec_path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        let text = fs::read_to_string(&spec_path)
            .map_err(|e| format!("cannot read {}: {e}", spec_path.display()))?;
        let spec: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{} is not valid JSON: {e}", spec_path.display()))?;
        let goal = spec["goal"].as_str().unwrap_or("").trim().to_string();
        let checks: Vec<String> = spec["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        if goal.is_empty() || checks.is_empty() {
            return Err(format!(
                "{} needs a goal and at least one check",
                spec_path.display()
            ));
        }
        if !dir.join("project").is_dir() {
            return Err(format!("{} has no project folder", dir.display()));
        }
        cases.push(Case {
            name,
            dir,
            goal,
            checks,
            max_steps: spec["max_steps"].as_u64().unwrap_or(30) as u32,
            max_time: spec["max_time"].as_str().unwrap_or("10m").to_string(),
        });
    }
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(missing) = only.iter().find(|n| !cases.iter().any(|c| &c.name == *n)) {
        return Err(format!("no case named `{missing}` in {}", suite.display()));
    }
    if cases.is_empty() {
        return Err(format!("no cases in {}", suite.display()));
    }
    Ok(cases)
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("cannot make {}: {e}", to.display()))?;
    let entries = fs::read_dir(from).map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    for entry in entries.filter_map(Result::ok) {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)
                .map_err(|e| format!("cannot copy to {}: {e}", target.display()))?;
        }
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=makingrest eval",
            "-c",
            "user.email=eval@makingrest.invalid",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Copies the case's project into `dest`, with the solution laid over it when `solved`,
/// and commits it all to a new git repository there.
pub fn prepare(case: &Case, dest: &Path, solved: bool) -> Result<(), String> {
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    copy_dir(&case.dir.join("project"), dest)?;
    if solved {
        copy_dir(&case.dir.join("solution"), dest)?;
    }
    git(dest, &["init", "-q"])?;
    git(dest, &["add", "-A"])?;
    git(dest, &["commit", "-q", "-m", "eval start"])
}

#[derive(Debug, Clone)]
pub struct CheckResult {
    pub command: String,
    pub passed: bool,
    pub output: String,
}

pub fn run_checks(dir: &Path, checks: &[String]) -> Vec<CheckResult> {
    checks
        .iter()
        .map(|command| {
            let verifier = Verifier::Command {
                command: command.clone(),
                expect_exit: 0,
            };
            match run_verifier(&verifier, dir, CHECK_TIMEOUT) {
                Ok(v) => CheckResult {
                    command: command.clone(),
                    passed: v.passed,
                    output: v.output,
                },
                Err(e) => CheckResult {
                    command: command.clone(),
                    passed: false,
                    output: e.to_string(),
                },
            }
        })
        .collect()
}

fn tail(text: &str, max: usize) -> String {
    let text = text.trim();
    let cut = text.len().saturating_sub(max);
    let start = (cut..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    text[start..].to_string()
}

/// Problems with the cases themselves: checks that pass before any work, or that the
/// solution does not pass. Empty when every case is sound.
pub fn validate(cases: &[Case], root: &Path) -> Result<Vec<String>, String> {
    let mut problems = Vec::new();
    for case in cases {
        let start = root.join(&case.name).join("start");
        prepare(case, &start, false)?;
        if run_checks(&start, &case.checks).iter().all(|c| c.passed) {
            problems.push(format!(
                "{}: every check passes before any work, so the case tests nothing",
                case.name
            ));
        }
        let solved = root.join(&case.name).join("solved");
        prepare(case, &solved, true)?;
        for check in run_checks(&solved, &case.checks)
            .iter()
            .filter(|c| !c.passed)
        {
            problems.push(format!(
                "{}: `{}` fails on the solution:\n{}",
                case.name,
                check.command,
                tail(&check.output, 600)
            ));
        }
    }
    Ok(problems)
}

/// What one case's run came to.
#[derive(Debug, Clone, Default)]
pub struct CaseResult {
    pub name: String,
    pub run_id: String,
    /// Every check passed when the eval ran them after the run.
    pub passed: bool,
    /// How the run itself said it ended, such as `verified` or `out_of_steps`.
    pub end: String,
    pub checks: Vec<(String, bool)>,
    pub totals: usage::TokenTotals,
    pub seconds: f64,
    /// The run handed work to an executor.
    pub delegated: bool,
    /// The run handed out work side by side, with delegate_parallel.
    pub side_by_side: bool,
    /// The most memory the run's own process held, in bytes, where it can be read.
    pub peak_bytes: Option<u64>,
    /// The most memory the run's process and its executor processes held together, in
    /// bytes, sampled while it went. Programs the run started, such as tests, are left out.
    pub peak_tree_bytes: Option<u64>,
}

/// Reads what a finished run did from its log.
fn summarize(events: &[Event], result: &mut CaseResult) {
    for role in usage::role_totals(events) {
        result.totals.merge(&role.totals);
    }
    if let Some(end) = events.iter().rev().find(|e| e.kind == EventKind::RunEnded) {
        result.end = end.data["end"].as_str().unwrap_or("").to_string();
    }
    let calls = events
        .iter()
        .filter(|e| e.kind == EventKind::ModelMessage)
        .flat_map(|e| e.data["tool_calls"].as_array().cloned().unwrap_or_default());
    for call in calls {
        match call["name"].as_str() {
            Some("delegate") => result.delegated = true,
            Some("delegate_parallel") => {
                result.delegated = true;
                result.side_by_side = true;
            }
            _ => {}
        }
    }
}

/// The settings every run of the eval shares.
pub struct RunSettings {
    pub exe: PathBuf,
    pub state_dir: PathBuf,
    pub model: Option<String>,
    pub executor: Option<String>,
    pub no_executor: bool,
    pub config: Option<PathBuf>,
}

fn run_case(case: &Case, settings: &RunSettings, root: &Path) -> Result<CaseResult, String> {
    let case_dir = root.join(&case.name);
    let work = case_dir.join("work");
    prepare(case, &work, false)?;
    let run_id = paths::new_run_id();
    let out = fs::File::create(case_dir.join("run.out"))
        .map_err(|e| format!("cannot write the run's output: {e}"))?;
    let mut command = Command::new(&settings.exe);
    command
        .arg("run")
        .args(["--goal", &case.goal])
        .args(case.checks.iter().flat_map(|c| ["--verify", c.as_str()]))
        .arg("--workdir")
        .arg(&work)
        .arg("--state-dir")
        .arg(&settings.state_dir)
        .args(["--run-id", &run_id])
        .args(["--project", &format!("eval-{}", case.name)])
        .args(["--max-steps", &case.max_steps.to_string()])
        .args(["--max-time", &case.max_time])
        .args([
            "--quiet",
            "--no-default-checks",
            "--no-research",
            "--no-allow-control",
        ]);
    if let Some(model) = &settings.model {
        command.args(["--model", model]);
    }
    if let Some(executor) = &settings.executor {
        command.args(["--executor", executor]);
    }
    if settings.no_executor {
        command.arg("--no-executor");
    }
    if let Some(config) = &settings.config {
        command.arg("--config").arg(config);
    }
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(|e| e.to_string())?)
        .stderr(out)
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", settings.exe.display()))?;
    let limit = crate::parse_duration(&case.max_time).unwrap_or(Duration::from_secs(600)) + GRACE;
    let exe_name = settings
        .exe
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut peak_tree: Option<u64> = None;
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        if let Some(now) = makingrest_tools::killtree::tree_working_set(child.id(), &exe_name) {
            peak_tree = Some(peak_tree.unwrap_or(0).max(now));
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let mut result = CaseResult {
        name: case.name.clone(),
        run_id: run_id.clone(),
        seconds: started.elapsed().as_secs_f64(),
        end: "no end in the log".into(),
        peak_bytes: makingrest_tools::killtree::peak_working_set(&child),
        peak_tree_bytes: peak_tree,
        ..Default::default()
    };
    drop(child);
    let checks = run_checks(&work, &case.checks);
    result.passed = checks.iter().all(|c| c.passed);
    result.checks = checks.into_iter().map(|c| (c.command, c.passed)).collect();
    let events = read_events(&paths::events_path(&settings.state_dir, &run_id)).unwrap_or_default();
    summarize(&events, &mut result);
    Ok(result)
}

/// Whether the eval passes: enough cases passed, and none that passed in the baseline
/// fails now. Returns the pass and the names of the cases that got worse.
pub fn gate(results: &[CaseResult], min_pass: f64, baseline: &[String]) -> (bool, Vec<String>) {
    let passed = results.iter().filter(|r| r.passed).count();
    let rate = passed as f64 / results.len().max(1) as f64;
    let worse: Vec<String> = results
        .iter()
        .filter(|r| !r.passed && baseline.contains(&r.name))
        .map(|r| r.name.clone())
        .collect();
    (rate + 1e-9 >= min_pass && worse.is_empty(), worse)
}

/// The names of the cases that passed in an earlier report.json.
fn baseline_passes(path: &Path) -> Result<Vec<String>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("cannot read the baseline {}: {e}", path.display()))?;
    let report: Value = serde_json::from_str(&text)
        .map_err(|e| format!("the baseline {} is not valid JSON: {e}", path.display()))?;
    Ok(report["cases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["passed"] == true)
        .filter_map(|c| c["name"].as_str().map(str::to_string))
        .collect())
}

fn megabytes(bytes: Option<u64>) -> Option<f64> {
    bytes.map(|b| (b as f64 / (1024.0 * 1024.0) * 10.0).round() / 10.0)
}

fn megabytes_text(bytes: Option<u64>) -> String {
    megabytes(bytes).map_or_else(|| "?".into(), |mb| format!("{mb:.0} MB"))
}

fn cost_of(totals: &usage::TokenTotals) -> String {
    totals.cost_text().unwrap_or_else(|| "unknown".into())
}

fn report_json(
    results: &[CaseResult],
    settings: &RunSettings,
    min_pass: f64,
    passed_gate: bool,
    worse: &[String],
) -> Value {
    let mut all = usage::TokenTotals::default();
    for r in results {
        all.merge(&r.totals);
    }
    json!({
        "model": settings.model,
        "executor": settings.executor,
        "no_executor": settings.no_executor,
        "passed": results.iter().filter(|r| r.passed).count(),
        "total": results.len(),
        "tokens": {"input": all.input, "output": all.output, "cached": all.cached},
        "cost_micros": all.cost_micros,
        "unpriced": all.unpriced,
        "gate": {"min_pass": min_pass, "passed": passed_gate, "worse_than_baseline": worse},
        "cases": results.iter().map(|r| json!({
            "name": r.name,
            "passed": r.passed,
            "end": r.end,
            "run_id": r.run_id,
            "checks": r.checks.iter().map(|(c, p)| json!({"command": c, "passed": p})).collect::<Vec<_>>(),
            "replies": r.totals.requests,
            "tokens": {"input": r.totals.input, "output": r.totals.output, "cached": r.totals.cached},
            "cost_micros": r.totals.cost_micros,
            "unpriced": r.totals.unpriced,
            "seconds": (r.seconds * 10.0).round() / 10.0,
            "delegated": r.delegated,
            "side_by_side": r.side_by_side,
            "peak_mb": megabytes(r.peak_bytes),
            "peak_with_executors_mb": megabytes(r.peak_tree_bytes),
        })).collect::<Vec<_>>(),
    })
}

fn report_markdown(results: &[CaseResult], passed_gate: bool, worse: &[String]) -> String {
    let passed = results.iter().filter(|r| r.passed).count();
    let mut all = usage::TokenTotals::default();
    for r in results {
        all.merge(&r.totals);
    }
    let mut md = format!(
        "# Eval report\n\n{passed} of {} cases passed. The gate {}. Tokens: {} in, {} out. Cost: {}.\n\n",
        results.len(),
        if passed_gate { "passed" } else { "failed" },
        all.input,
        all.output,
        cost_of(&all)
    );
    if !worse.is_empty() {
        md.push_str(&format!(
            "Passed in the baseline and fail now: {}.\n\n",
            worse.join(", ")
        ));
    }
    md.push_str(
        "| Case | Result | Run ended | Replies | Tokens | Cost | Seconds | Handed off | Peak memory |\n",
    );
    md.push_str("|---|---|---|---|---|---|---|---|---|\n");
    for r in results {
        let handed = if r.side_by_side {
            "side by side"
        } else if r.delegated {
            "yes"
        } else {
            "no"
        };
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {:.0} | {handed} | {} |\n",
            r.name,
            if r.passed { "pass" } else { "fail" },
            r.end,
            r.totals.requests,
            r.totals.input + r.totals.output,
            cost_of(&r.totals),
            r.seconds,
            megabytes_text(r.peak_tree_bytes.or(r.peak_bytes)),
        ));
    }
    md
}

pub fn cmd_eval(args: EvalArgs) -> Result<ExitCode, String> {
    if !(0.0..=1.0).contains(&args.min_pass) {
        return Err("--min-pass must be between 0 and 1".into());
    }
    let cases = load_suite(&args.suite, &args.only)?;
    let state_dir = crate::state_dir_or_default(args.state_dir.clone())?;
    let root = match &args.out {
        Some(out) => std::path::absolute(out).map_err(|e| e.to_string())?,
        None => state_dir.join("evals").join(paths::new_run_id()),
    };
    if root.exists() && fs::read_dir(&root).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!("{} is not empty", root.display()));
    }
    fs::create_dir_all(&root).map_err(|e| format!("cannot make {}: {e}", root.display()))?;

    if args.validate {
        let problems = validate(&cases, &root)?;
        for problem in &problems {
            eprintln!("{problem}\n");
        }
        println!(
            "{} of {} cases are sound. Copies are in {}",
            cases.len()
                - problems
                    .iter()
                    .map(|p| p.split(':').next())
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
            cases.len(),
            root.display()
        );
        return Ok(if problems.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    let baseline = match &args.baseline {
        Some(path) => baseline_passes(path)?,
        None => Vec::new(),
    };
    let (config, required) = crate::config_path(args.config.clone(), &state_dir);
    let config = (required || config.exists())
        .then(|| std::path::absolute(&config))
        .transpose()
        .map_err(|e| e.to_string())?;
    let settings = RunSettings {
        exe: std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?,
        state_dir: root.join("state"),
        model: args.model.clone(),
        executor: args.executor.clone(),
        no_executor: args.no_executor,
        config,
    };
    println!(
        "Running {} cases. Results go to {}",
        cases.len(),
        root.display()
    );
    let mut results = Vec::new();
    for case in &cases {
        let result = run_case(case, &settings, &root)?;
        println!(
            "  {:<22} {}  {} replies, {} tokens, {}, {:.0}s, {} peak{}",
            result.name,
            if result.passed { "pass" } else { "FAIL" },
            result.totals.requests,
            result.totals.input + result.totals.output,
            cost_of(&result.totals),
            result.seconds,
            megabytes_text(result.peak_tree_bytes.or(result.peak_bytes)),
            if result.side_by_side {
                ", side by side"
            } else {
                ""
            }
        );
        results.push(result);
    }
    let (passed_gate, worse) = gate(&results, args.min_pass, &baseline);
    let report = report_json(&results, &settings, args.min_pass, passed_gate, &worse);
    let json_text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    fs::write(root.join("report.json"), json_text).map_err(|e| e.to_string())?;
    let md = report_markdown(&results, passed_gate, &worse);
    fs::write(root.join("report.md"), &md).map_err(|e| e.to_string())?;
    let passed = results.iter().filter(|r| r.passed).count();
    println!(
        "{passed} of {} passed. The gate {}{}. Report: {}",
        results.len(),
        if passed_gate { "passed" } else { "failed" },
        if worse.is_empty() {
            String::new()
        } else {
            format!(": worse than the baseline on {}", worse.join(", "))
        },
        root.join("report.md").display()
    );
    Ok(if passed_gate {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(name: &str, passed: bool) -> CaseResult {
        CaseResult {
            name: name.into(),
            passed,
            ..Default::default()
        }
    }

    #[test]
    fn the_gate_needs_the_pass_rate_and_no_case_worse_than_the_baseline() {
        let results = [
            result("a", true),
            result("b", true),
            result("c", true),
            result("d", false),
        ];
        assert_eq!(gate(&results, 0.75, &[]), (true, vec![]));
        assert_eq!(gate(&results, 0.8, &[]), (false, vec![]));
        // d passed before: the rate is enough, but d got worse.
        assert_eq!(
            gate(&results, 0.5, &["d".into()]),
            (false, vec!["d".to_string()])
        );
    }

    #[test]
    fn a_log_says_how_the_run_ended_what_it_cost_and_whether_it_handed_out_work() {
        let event = |seq, kind, data| Event {
            seq,
            at_ms: 0,
            kind,
            data,
        };
        let events = vec![
            event(0, EventKind::RunStarted, json!({"model": "m"})),
            event(
                1,
                EventKind::ModelMessage,
                json!({
                    "tool_calls": [{"name": "delegate_parallel"}],
                    "usage": {"prompt_tokens": 100, "completion_tokens": 10, "cost_micros": 0},
                }),
            ),
            event(2, EventKind::RunEnded, json!({"end": "verified"})),
        ];
        let mut r = CaseResult::default();
        summarize(&events, &mut r);
        assert_eq!(r.end, "verified");
        assert!(r.delegated && r.side_by_side);
        assert_eq!((r.totals.input, r.totals.requests), (100, 1));
        assert_eq!(cost_of(&r.totals), "$0.00");
    }

    /// The cases shipped in evals/ must each fail at the start and pass with their
    /// solution. Needs git and python on the PATH; skipped without them.
    #[test]
    fn the_shipped_eval_cases_are_sound() {
        let have = |program: &str, arg: &str| {
            Command::new(program)
                .arg(arg)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !have("git", "--version") || !have("python", "--version") {
            eprintln!("skipped: needs git and python");
            return;
        }
        let suite = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals");
        let cases = load_suite(&suite, &[]).unwrap();
        assert!(cases.len() >= 5);
        let dir = tempfile::tempdir().unwrap();
        let problems = validate(&cases, dir.path()).unwrap();
        assert!(problems.is_empty(), "{problems:#?}");
    }
}
