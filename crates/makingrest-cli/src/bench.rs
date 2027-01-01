//! `makingrest bench`: how long the harness itself takes, with no model in the way.
//!
//! Each scenario is a real `makingrest run` with scripted models that answer at once, on
//! a small project made for it, so everything that takes time is the harness: tools,
//! checks, and its own work between steps. It needs no provider and no key, and touches
//! nothing outside the folder it makes.

use clap::Args;
use makingrest_core::eventlog::read_events;
use makingrest_core::{Event, EventKind};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

#[derive(Args)]
pub struct BenchArgs {
    /// Folder to work in. Default: a new folder under bench/ in the state folder.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// The state folder to put the default folder in.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Print the numbers as JSON.
    #[arg(long)]
    pub json: bool,
}

/// What one scenario's run spent its time on.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Timing {
    pub wall_ms: u64,
    pub replies: u64,
    pub tool_ms: BTreeMap<String, (u64, u64)>,
    pub checks_run: u64,
    pub checks_reused: u64,
    pub check_ms: u64,
}

impl Timing {
    fn tools_total(&self) -> u64 {
        self.tool_ms.values().map(|(_, ms)| ms).sum()
    }

    /// Time that was neither a tool nor a check: the harness's own work.
    fn own_ms(&self) -> u64 {
        self.wall_ms
            .saturating_sub(self.tools_total())
            .saturating_sub(self.check_ms)
    }

    fn to_json(&self) -> Value {
        json!({
            "wall_ms": self.wall_ms,
            "replies": self.replies,
            "tools": self.tool_ms.iter().map(|(name, (n, ms))| (name.clone(), json!({"calls": n, "ms": ms}))).collect::<serde_json::Map<_, _>>(),
            "checks_run": self.checks_run,
            "checks_reused": self.checks_reused,
            "check_ms": self.check_ms,
            "own_ms": self.own_ms(),
        })
    }
}

/// Reads a run's events, its executors' included, into a `Timing`.
pub fn timing(events: &[Event]) -> Timing {
    let mut t = Timing::default();
    let mut flat: Vec<Event> = Vec::new();
    for event in events {
        match makingrest_core::delegate::unwrap(event) {
            Some((_, inner)) => flat.push(inner),
            None => flat.push(event.clone()),
        }
    }
    let mut open_call: Option<(String, u64)> = None;
    for event in &flat {
        match event.kind {
            EventKind::ModelMessage => t.replies += 1,
            EventKind::ToolCall => {
                let name = event.data["name"].as_str().unwrap_or("?").to_string();
                open_call = Some((name, event.at_ms));
            }
            EventKind::ToolResult => {
                if let Some((name, at)) = open_call.take() {
                    let entry = t.tool_ms.entry(name).or_default();
                    entry.0 += 1;
                    entry.1 += event.at_ms.saturating_sub(at);
                }
            }
            EventKind::Verification => {
                if event.data["reused"] == true {
                    t.checks_reused += 1;
                } else {
                    t.checks_run += 1;
                    t.check_ms += event.data["elapsed_ms"].as_u64().unwrap_or(0);
                }
            }
            EventKind::RunEnded if t.wall_ms == 0 => {
                t.wall_ms = event.data["elapsed_ms"].as_u64().unwrap_or(0);
            }
            _ => {}
        }
    }
    // The planner's run ends last; its elapsed time is the whole run's.
    if let Some(last) = flat.iter().rev().find(|e| e.kind == EventKind::RunEnded) {
        t.wall_ms = last.data["elapsed_ms"].as_u64().unwrap_or(t.wall_ms);
    }
    t
}

fn call(name: &str, args: Value) -> Value {
    json!({"tool_calls": [{"name": name, "arguments": args}]})
}

/// A check that passes once `path` exists, in the shell the shell tool uses.
fn exists_check(path: &str) -> String {
    if cfg!(windows) {
        format!("if (Test-Path '{path}') {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f '{path}'")
    }
}

/// The small project the scenarios work on.
fn make_project(dir: &Path) -> Result<(), String> {
    let write = |rel: &str, text: &str| -> Result<(), String> {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&path, text).map_err(|e| e.to_string())
    };
    write("README.md", "# Bench project\n\nNotes live in notes/.\n")?;
    for i in 0..40 {
        write(
            &format!("src/part{i}.txt"),
            &format!("part {i}\n{}", "a line of text\n".repeat(60)),
        )?;
    }
    // A git repository, as most projects are, when git is there to make one.
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if git(&["init", "-q"]) {
        git(&["add", "-A"]);
        git(&[
            "-c",
            "user.name=bench",
            "-c",
            "user.email=bench@localhost",
            "commit",
            "-q",
            "-m",
            "start",
        ]);
    }
    Ok(())
}

struct Scenario {
    name: &'static str,
    what: &'static str,
    model: Vec<Value>,
    executor: Option<Vec<Value>>,
    check: String,
}

/// The model's answer to the finish audit: the check shows everything asked for.
fn audit_passes() -> Value {
    let entries: Vec<Value> = (1..=6)
        .map(|id| json!({"id": id, "met": true, "evidence": ["C1"]}))
        .collect();
    json!({"text": json!({"requirements": entries, "missing": []}).to_string()})
}

fn scenarios() -> Vec<Scenario> {
    let mut single = Vec::new();
    for i in 0..8 {
        single.push(call(
            "read_file",
            json!({"path": format!("src/part{i}.txt")}),
        ));
        single.push(call(
            "write_file",
            json!({"path": format!("notes/n{i}.txt"), "content": "a note\n"}),
        ));
        single.push(call("shell", json!({"command": "echo hi"})));
    }
    single.push(call("finish", json!({"summary": "wrote the notes"})));
    single.push(audit_passes());

    let handoff = json!({
        "task": "Add a greeting note at notes/hello.txt.",
        "step": 1,
        "owns": ["notes/hello.txt"],
        "detail": "The project keeps plain text notes in notes/. This piece adds one note so the README can point to it later; nothing else reads it yet. Keep it to one line of plain text.",
        "actions": [
            "In notes/hello.txt, create the file with the single line: hello from the bench.",
            "In notes/hello.txt, end the file with a newline."
        ],
        "checks": [exists_check("notes/hello.txt")]
    });
    let planner = vec![
        call(
            "update_plan",
            json!({
                "brief": "A small project of plain text files: src/ holds forty parts, notes/ holds one note per topic, each a lower case .txt file that ends with a newline. Nothing reads notes/ yet; the README will point to it later.",
                "steps": [{"title": "Add the greeting note", "detail": "one new file in notes/"}]
            }),
        ),
        call("delegate", handoff),
        call("finish", json!({"summary": "the note is there"})),
        audit_passes(),
    ];
    let executor = vec![
        call("read_file", json!({"path": "README.md"})),
        call(
            "write_file",
            json!({"path": "notes/hello.txt", "content": "hello from the bench\n"}),
        ),
        call("finish", json!({"summary": "wrote notes/hello.txt"})),
    ];
    vec![
        Scenario {
            name: "single",
            what: "one model: 8 reads, 8 writes, 8 shell commands, then finish",
            model: single,
            executor: None,
            check: exists_check("notes/n7.txt"),
        },
        Scenario {
            name: "handoff",
            what: "a planner hands one piece to an executor, which writes it; both finish",
            model: planner,
            executor: Some(executor),
            check: exists_check("notes/hello.txt"),
        },
    ]
}

/// Writes a config of the scenario's own, so the person's does not change what is measured.
/// RestMemory is on by default, and its network time is not the harness's.
fn write_config(dir: &Path) -> Result<PathBuf, String> {
    let config = dir.join("config.toml");
    fs::write(&config, "[restmemory]\nenabled = false\n").map_err(|e| e.to_string())?;
    Ok(config)
}

fn run_scenario(root: &Path, scenario: &Scenario) -> Result<(Timing, u64), String> {
    let dir = root.join(scenario.name);
    let project = dir.join("project");
    fs::create_dir_all(&project).map_err(|e| e.to_string())?;
    make_project(&project)?;
    let script = dir.join("model.json");
    fs::write(&script, Value::Array(scenario.model.clone()).to_string())
        .map_err(|e| e.to_string())?;
    let config = write_config(&dir)?;
    let state = dir.join("state");
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(exe);
    command
        .arg("run")
        .arg("--quiet")
        .arg("--config")
        .arg(&config)
        .arg("--state-dir")
        .arg(&state)
        .arg("--workdir")
        .arg(&project)
        .arg("--model")
        .arg(format!("fake:{}", script.display()))
        .args(["--goal", scenario.what])
        .args([
            "--max-steps",
            "60",
            "--no-default-checks",
            "--no-research",
            "--no-workbench",
        ])
        .arg("--verify")
        .arg(&scenario.check)
        .env("MAKINGREST_KEY_STORE", "none")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match &scenario.executor {
        Some(steps) => {
            let path = dir.join("executor.json");
            fs::write(&path, Value::Array(steps.clone()).to_string()).map_err(|e| e.to_string())?;
            command
                .arg("--executor")
                .arg(format!("fake:{}", path.display()));
        }
        None => {
            command.arg("--no-executor");
        }
    }
    let started = Instant::now();
    let status = command
        .status()
        .map_err(|e| format!("could not start the run: {e}"))?;
    let process_ms = started.elapsed().as_millis() as u64;
    let runs = state.join("runs");
    let run_dir = fs::read_dir(&runs)
        .map_err(|e| format!("{} has no run ({status}): {e}", runs.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.join("events.jsonl").is_file())
        .ok_or_else(|| format!("the {} run left no event log ({status})", scenario.name))?;
    let events = read_events(&run_dir.join("events.jsonl")).map_err(|e| e.to_string())?;
    let verified = events
        .iter()
        .rev()
        .find(|e| e.kind == EventKind::RunEnded)
        .is_some_and(|e| e.data["end"] == "verified");
    if !verified {
        return Err(format!(
            "the {} run did not end verified; see {}",
            scenario.name,
            run_dir.display()
        ));
    }
    Ok((timing(&events), process_ms))
}

/// How long one shell command takes: the first, and the average of the next ones.
fn shell_latency(dir: &Path) -> (Duration, Duration) {
    let once = || {
        let start = Instant::now();
        let _ = makingrest_tools::run_shell("echo hi", dir, Duration::from_secs(60), 4096);
        start.elapsed()
    };
    let first = once();
    let n = 5;
    let rest: Duration = (0..n).map(|_| once()).sum();
    (first, rest / n)
}

pub fn cmd_bench(args: BenchArgs) -> Result<ExitCode, String> {
    let root = match args.out {
        Some(out) => out,
        None => {
            let state = crate::state_dir_or_default(args.state_dir)?;
            state
                .join("bench")
                .join(makingrest_core::paths::new_run_id())
        }
    };
    fs::create_dir_all(&root).map_err(|e| format!("could not make {}: {e}", root.display()))?;
    let (first, warm) = shell_latency(&root);
    let mut report = json!({
        "folder": root.display().to_string(),
        "shell": {"first_ms": first.as_millis() as u64, "warm_ms": warm.as_millis() as u64},
        "scenarios": {},
    });
    if !args.json {
        println!("bench in {}", root.display());
        println!(
            "shell: first command {} ms, then {} ms each",
            first.as_millis(),
            warm.as_millis()
        );
    }
    let mut failed = false;
    for scenario in scenarios() {
        match run_scenario(&root, &scenario) {
            Ok((t, process_ms)) => {
                if !args.json {
                    println!("\n{}: {}", scenario.name, scenario.what);
                    println!(
                        "  run {} ms ({} ms with startup), {} replies",
                        t.wall_ms, process_ms, t.replies
                    );
                    println!(
                        "  checks: {} run in {} ms, {} reused",
                        t.checks_run, t.check_ms, t.checks_reused
                    );
                    let tools: Vec<String> = t
                        .tool_ms
                        .iter()
                        .map(|(name, (n, ms))| format!("{name} {n}x {ms} ms"))
                        .collect();
                    println!("  tools: {}", tools.join(", "));
                    println!(
                        "  the harness's own work: {} ms, {:.1} ms a reply",
                        t.own_ms(),
                        t.own_ms() as f64 / t.replies.max(1) as f64
                    );
                }
                let mut entry = t.to_json();
                entry["process_ms"] = json!(process_ms);
                report["scenarios"][scenario.name] = entry;
            }
            Err(e) => {
                failed = true;
                eprintln!("{}: {e}", scenario.name);
                report["scenarios"][scenario.name] = json!({"error": e});
            }
        }
    }
    let _ = fs::write(
        root.join("report.json"),
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    );
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, at_ms: u64, kind: EventKind, data: Value) -> Event {
        Event {
            seq,
            at_ms,
            kind,
            data,
        }
    }

    #[test]
    fn a_scenario_config_turns_restmemory_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(dir.path()).unwrap();
        let config = makingrest_models::config::Config::load(&path, true).unwrap();
        assert_eq!(config.restmemory.enabled, Some(false));
    }

    #[test]
    fn timing_splits_a_run_into_tools_checks_and_the_rest() {
        let events = vec![
            event(0, 0, EventKind::RunStarted, json!({})),
            event(1, 0, EventKind::Verification, json!({"elapsed_ms": 300})),
            event(2, 310, EventKind::ModelMessage, json!({})),
            event(3, 311, EventKind::ToolCall, json!({"name": "shell"})),
            event(4, 1011, EventKind::ToolResult, json!({"name": "shell"})),
            event(
                5,
                1020,
                EventKind::Executor,
                json!({"executor": 1, "kind": "verification", "data": {"elapsed_ms": 999, "reused": true}}),
            ),
            event(6, 1030, EventKind::RunEnded, json!({"elapsed_ms": 1100})),
        ];
        let t = timing(&events);
        assert_eq!(t.wall_ms, 1100);
        assert_eq!(t.replies, 1);
        assert_eq!(t.tool_ms["shell"], (1, 700));
        assert_eq!((t.checks_run, t.checks_reused, t.check_ms), (1, 1, 300));
        assert_eq!(t.own_ms(), 100);
    }
}
