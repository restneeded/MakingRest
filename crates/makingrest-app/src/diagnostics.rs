//! The diagnostics archive: one local ZIP a person can choose to share when something goes
//! wrong. Nothing is copied from the logs. Each event is rebuilt from a short list of
//! allowed fields, so a field added to the log later stays out until it is added here.
//!
//! Goals, messages, tool arguments and output, source, screenshots, memory, and settings
//! are never read into the archive. The only free text is a short error message, and that
//! goes through `Scrubber` first, which rather takes out too much than too little.

use crate::backend;
use makingrest_core::eventlog::{Event, EventKind, now_ms, unwrap_executor};
use makingrest_core::paths;
use makingrest_goal::RunStatus;
use regex::{Captures, Match, Regex};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::net::Ipv6Addr;
use std::path::Path;
use std::sync::LazyLock;
use zip::write::SimpleFileOptions;

/// The newest runs looked at.
pub const MAX_RUNS: usize = 20;
/// How much of the end of one run's log is read.
const MAX_RUN_BYTES: u64 = 2 * 1024 * 1024;
/// How much is read over all runs.
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// The newest events kept from one run.
const MAX_RUN_EVENTS: usize = 2_000;
/// How long an error text may be in the archive.
const MAX_ERROR_CHARS: usize = 240;
/// How much of one text is searched or cleaned.
const MAX_SCAN_BYTES: usize = 256 * 1024;
const MAX_ERROR_SCAN_BYTES: usize = 4 * 1024;
/// How many module offsets or fault codes one event may list.
const MAX_LISTED: usize = 8;

/// Numbers that may be exported, wherever they are at the top of an event's data.
const NUMBERS: [&str; 17] = [
    "step",
    "steps",
    "tool_calls",
    "elapsed_ms",
    "prior_elapsed_ms",
    "exit_code",
    "http_status",
    "before_tokens",
    "after_tokens",
    "limit_tokens",
    "tokens_before",
    "tokens_after",
    "context_window",
    "compact_at_tokens",
    "max_steps",
    "max_wall_secs",
    "rung_number",
];
const FLAGS: [&str; 7] = [
    "ok",
    "refused",
    "passed",
    "timed_out",
    "retrying",
    "truncated",
    "stopped",
];
const TOKENS: [&str; 3] = ["prompt_tokens", "completion_tokens", "cached_tokens"];

/// What the window shows after an export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticsOut {
    pub path: String,
    pub runs: usize,
    pub events: usize,
}

/// Writes the archive for the newest runs in `state_dir` to `dest`. `live` says whether a
/// process is running a run.
pub fn export(
    state_dir: &Path,
    dest: &Path,
    live: impl Fn(&str) -> bool,
) -> Result<DiagnosticsOut, String> {
    export_with(state_dir, dest, live, &Scrubber::for_this_computer())
}

fn export_with(
    state_dir: &Path,
    dest: &Path,
    live: impl Fn(&str) -> bool,
    scrubber: &Scrubber,
) -> Result<DiagnosticsOut, String> {
    if !dest.is_absolute() {
        return Err("Choose a full path for the diagnostics file.".into());
    }
    let (archive, runs, events) = build(state_dir, live, scrubber)?;
    // Built in full first, so a failed read never leaves half an archive behind.
    fs::write(dest, archive).map_err(|e| format!("Could not save the diagnostics file: {e}"))?;
    Ok(DiagnosticsOut {
        path: dest.display().to_string(),
        runs,
        events,
    })
}

fn build(
    state_dir: &Path,
    live: impl Fn(&str) -> bool,
    scrubber: &Scrubber,
) -> Result<(Vec<u8>, usize, usize), String> {
    let tasks = backend::open_tasks(state_dir);
    let mut lines: Vec<Value> = Vec::new();
    let (mut runs, mut events, mut unreadable) = (0, 0, 0);
    let mut left = MAX_TOTAL_BYTES;
    for id in backend::run_ids(state_dir).into_iter().take(MAX_RUNS) {
        if left == 0 {
            break;
        }
        let path = paths::events_path(state_dir, &id);
        let Ok(log) = read_tail(&path, left.min(MAX_RUN_BYTES)) else {
            unreadable += 1;
            continue;
        };
        left = left.saturating_sub(log.bytes);
        runs += 1;
        events += log.events.len();
        let record = tasks.as_ref().and_then(|t| t.run(&id).ok().flatten());
        let status = record.as_ref().map(|r| match r.status {
            RunStatus::Running if !live(&id) => "interrupted",
            status => status.as_str(),
        });
        let goal = record.map(|r| r.contract.goal).or_else(|| {
            let started = log
                .events
                .iter()
                .find(|e| e.kind == EventKind::RunStarted)?;
            started.data["goal"].as_str().map(str::to_string)
        });
        let outcome = log
            .events
            .iter()
            .rev()
            .find(|e| matches!(e.kind, EventKind::RunEnded | EventKind::RunResumed))
            .filter(|e| e.kind == EventKind::RunEnded)
            .and_then(|e| scrubber.label(&e.data["end"]));
        lines.push(json!({
            "type": "run",
            "run": runs,
            "status": status,
            "outcome": outcome,
            "first_at_ms": log.events.first().map(|e| e.at_ms),
            "last_at_ms": log.events.last().map(|e| e.at_ms),
            "events": log.events.len(),
            "older_events_left_out": log.cut,
            "unreadable_lines": log.bad_lines,
        }));
        for event in &log.events {
            lines.push(event_line(runs, event, goal.as_deref(), scrubber));
        }
    }
    let manifest = json!({
        "format": 1,
        "app": "MakingRest",
        "app_version": env!("CARGO_PKG_VERSION"),
        "created_at_ms": now_ms(),
        "files": ["diagnostics.jsonl"],
        "runs": runs,
        "events": events,
        "unreadable_logs": unreadable,
        "limits": {
            "runs": MAX_RUNS,
            "bytes_per_run": MAX_RUN_BYTES,
            "bytes_total": MAX_TOTAL_BYTES,
            "events_per_run": MAX_RUN_EVENTS,
        },
    });
    let mut jsonl = String::new();
    for line in &lines {
        jsonl.push_str(&line.to_string());
        jsonl.push('\n');
    }
    let archive = pack(&[
        ("manifest.json", format!("{manifest:#}\n").as_bytes()),
        ("diagnostics.jsonl", jsonl.as_bytes()),
    ])
    .map_err(|e| format!("Could not make the diagnostics file: {e}"))?;
    Ok((archive, runs, events))
}

fn pack(files: &[(&str, &[u8])]) -> zip::result::ZipResult<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in files {
        zip.start_file(*name, options)?;
        zip.write_all(bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

struct LogTail {
    events: Vec<Event>,
    /// Bytes read for it.
    bytes: u64,
    /// Whether older events were left out.
    cut: bool,
    bad_lines: usize,
}

/// The events in the last `max` bytes of a log. `read_events_tail` bounds the number of
/// lines but not their size, and one line can hold a whole tool result.
fn read_tail(path: &Path, max: u64) -> std::io::Result<LogTail> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(max);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    let mut text = bytes.as_slice();
    if start > 0 {
        // The first line is most likely cut in the middle.
        let line_end = text.iter().position(|b| *b == b'\n');
        text = line_end.map_or(&[], |at| &text[at + 1..]);
    }
    let mut events = Vec::new();
    let mut bad_lines = 0;
    for line in text.split(|b| *b == b'\n') {
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice::<Event>(line) {
            Ok(event) => events.push(event),
            Err(_) => bad_lines += 1,
        }
    }
    let extra = events.len().saturating_sub(MAX_RUN_EVENTS);
    events.drain(..extra);
    Ok(LogTail {
        events,
        bytes: bytes.len() as u64,
        cut: start > 0 || extra > 0,
        bad_lines,
    })
}

/// One event rebuilt from its allowed fields.
fn event_line(run: usize, event: &Event, goal: Option<&str>, scrubber: &Scrubber) -> Value {
    let mut out = Map::new();
    out.insert("type".into(), "event".into());
    out.insert("run".into(), run.into());
    out.insert("seq".into(), event.seq.into());
    out.insert("at_ms".into(), event.at_ms.into());
    let inner = unwrap_executor(event);
    if let Some((number, _)) = &inner {
        out.insert("executor".into(), (*number).into());
    }
    let event = inner.as_ref().map_or(event, |(_, inner)| inner);
    out.insert("kind".into(), json!(event.kind));
    let data = &event.data;
    for key in NUMBERS {
        if data[key].is_number() {
            out.insert(key.into(), data[key].clone());
        }
    }
    for key in FLAGS {
        if data[key].is_boolean() {
            out.insert(key.into(), data[key].clone());
        }
    }
    for key in TOKENS {
        if data["usage"][key].is_number() {
            out.insert(key.into(), data["usage"][key].clone());
        }
    }
    let labels: &[(&str, &str)] = match event.kind {
        EventKind::ToolCall | EventKind::ToolResult => &[("name", "tool")],
        EventKind::Desktop => &[("tool", "tool")],
        EventKind::RunEnded => &[("end", "outcome")],
        EventKind::ModelMessage => &[("finish_reason", "finish_reason")],
        EventKind::Stuck => &[("signal", "signal"), ("rung", "rung")],
        _ => &[],
    };
    for (from, to) in labels {
        if let Some(label) = scrubber.label(&data[*from]) {
            out.insert((*to).into(), label.into());
        }
    }

    // Text that is searched for offsets and codes, and never exported itself.
    let mut searched = "";
    let mut error: Option<String> = None;
    let failed = data["ok"] == Value::Bool(false);
    match event.kind {
        EventKind::ModelError => {
            searched = data["message"].as_str().unwrap_or("");
            error = Some(searched.to_string());
            for key in ["safeguard", "recovery", "prompt_framing_version"] {
                if data[key].is_boolean() || data[key].is_number() {
                    out.insert(key.into(), data[key].clone());
                }
            }
            if data["stop_response_hash"]
                .as_str()
                .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                out.insert(
                    "stop_response_hash".into(),
                    data["stop_response_hash"].clone(),
                );
            }
            if let Some(status) = HTTP_STATUS.captures(clip(searched, MAX_SCAN_BYTES)) {
                let status = status[1].parse::<u16>().unwrap_or(0);
                out.insert("http_status".into(), status.into());
            }
        }
        // For other ends the detail is the model's own words or a report on the goal.
        EventKind::RunEnded
            if matches!(
                data["end"].as_str(),
                Some("model_failed" | "context_exhausted")
            ) =>
        {
            searched = data["detail"].as_str().unwrap_or("");
            error = Some(searched.to_string());
        }
        EventKind::ToolResult => {
            searched = data["content"].as_str().unwrap_or("");
            if failed {
                // Output can hold source or a diff, and a tool's own words name files. So
                // only the kind of failure and its numbers are kept. The workbench is the
                // exception: its errors have a message of their own.
                out.insert("failure".into(), failure_kind(searched).into());
                if data["name"] == "workbench"
                    && let Some(failure) = workbench_error(searched)
                {
                    if let Some(code) = scrubber.label(&failure["code"]) {
                        out.insert("error_code".into(), code.into());
                    }
                    error = failure["message"].as_str().map(str::to_string);
                }
                for (key, pattern) in [("exit_code", &EXIT_CODE), ("os_error", &OS_ERROR)] {
                    if let Some(code) = pattern.captures(clip(searched, MAX_SCAN_BYTES))
                        && let Ok(code) = code[1].parse::<i64>()
                    {
                        out.insert(key.into(), code.into());
                    }
                }
            }
        }
        EventKind::Verification => searched = data["output"].as_str().unwrap_or(""),
        EventKind::Stuck => searched = data["detail"].as_str().unwrap_or(""),
        _ => {}
    }
    let searched = clip(searched, MAX_SCAN_BYTES);
    let modules = listed(
        MODULE_RVA
            .find_iter(searched)
            .map(|m| scrubber.module(m.as_str())),
    );
    if !modules.is_empty() {
        out.insert("modules".into(), modules.into());
    }
    let codes = listed(FAULT_CODE.captures_iter(searched).map(|c| {
        let digits = c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str());
        format!("0x{}", digits.to_ascii_lowercase())
    }));
    if !codes.is_empty() {
        out.insert("fault_codes".into(), codes.into());
    }
    let error = error
        .map(|text| scrubber.error(&text, goal))
        .filter(|text| !text.is_empty());
    if let Some(error) = error {
        out.insert("error".into(), error.into());
    }
    Value::Object(out)
}

/// What kind of failure a tool reported, going by the start of its first line. The answer
/// is one of the words here and never part of the text.
fn failure_kind(content: &str) -> &'static str {
    const STARTS: [(&str, &str); 6] = [
        ("exit code", "exit_code"),
        ("ended without an exit code", "no_exit_code"),
        ("timed out", "timed_out"),
        ("refused", "refused"),
        ("skipped", "skipped"),
        ("not handed out", "not_handed_out"),
    ];
    const PARTS: [(&str, &str); 11] = [
        ("exited with code", "exit_code"),
        (
            "is outside the working directory",
            "outside_working_directory",
        ),
        ("is outside the files you own", "outside_owned_files"),
        ("cannot find the", "not_found"),
        ("No such file", "not_found"),
        ("could not read", "could_not_read"),
        ("was not found in", "text_not_found"),
        ("no function or export", "no_such_function"),
        (
            "is not available for this profile",
            "unavailable_for_profile",
        ),
        ("missing string argument", "missing_argument"),
        (" needs ", "missing_argument"),
    ];
    let line = clip(content.lines().next().unwrap_or(""), MAX_ERROR_SCAN_BYTES);
    let start = STARTS.iter().find(|(text, _)| line.starts_with(text));
    start
        .or_else(|| PARTS.iter().find(|(text, _)| line.contains(text)))
        .map_or("other", |(_, kind)| kind)
}

/// The error in a failed workbench call: a line with the exit code, then the output, which
/// is `{ok, code, message, ..}` or has those inside `error`.
fn workbench_error(content: &str) -> Option<Value> {
    let content = clip(content, MAX_SCAN_BYTES);
    let json = &content[content.find('{')?..];
    let mut value: Value = serde_json::Deserializer::from_str(json)
        .into_iter()
        .next()?
        .ok()?;
    if value["ok"] != Value::Bool(false) {
        return None;
    }
    if value["error"].is_object() {
        value = value["error"].take();
    }
    value["code"].is_string().then_some(value)
}
fn listed(found: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    found
        .filter(|item| seen.insert(item.clone()))
        .take(MAX_LISTED)
        .collect()
}

/// The start of `text`, at most `max` bytes, cut between characters.
fn clip(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("diagnostics pattern is valid")
}

/// `game.dll+0x1a2b`: where in a module something happened, which says nothing private.
static MODULE_RVA: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b[\w.-]{1,64}\.(?:dll|exe|sys|asi|ocx|drv|so|dylib|bin)\+0x[0-9a-f]{1,16}\b")
});
/// NTSTATUS errors and Win32 HRESULTs, with or without the `0x` a crash line leaves out.
static FAULT_CODE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:0x(c0[0-9a-f]{6}|8007[0-9a-f]{4})|(c0000[0-9a-f]{3}))\b"));
static HTTP_STATUS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:http|status)(?:\s+(?:code|status))?[\s:=]+([1-5]\d\d)\b"));
static EXIT_CODE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:exit code |[^\n]*exited with code Some\()(-?\d{1,10})\b"));
static OS_ERROR: LazyLock<Regex> = LazyLock::new(|| re(r"\(os error (\d{1,5})\)"));
static LABEL: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z][A-Za-z0-9_.-]{0,63}$"));

/// Quoted text. One with a space in it is a line of source, a message, or a command. A
/// single quote counts only at the start of a word, so `doesn't` opens nothing.
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| re(r#""[^"]*(?:"|$)|`[^`]*(?:`|$)|(?:^|[\s(\[=:,])'[^']*(?:'|$)"#));
/// Text that ends in a name for a secret, or for a host or user, so what follows is one.
static SECRET_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)(?:key|secret|token|passw(?:or)?d|passphrase|pwd|credential|auth|authorization|cookie|",
        r"session|signature|bearer|basic|license)[\w.-]*['`]?(?:\s+[a-z]+){0,3}\s*$",
    ))
});
static NAMED_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:host|server|computer|machine|workstation|domain|peer|user|login|account)",
        r"(?:[\s_-]?name)?['`]?\s*$",
    ))
});
/// `name=value`, `name: value`, and `name is value` for a name that suggests a secret.
static SECRET_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)([\w.-]*(?:api[\s_-]?key|access[\s_-]?key|private[\s_-]?key|secret|token|passw(?:or)?d|"#,
        r#"passphrase|pwd|credential|auth|authorization|cookie|session|signature|bearer|license)[\w.-]*["'`]?"#,
        r#"(?:\s+[a-z]+){0,3}\s*(?:=>|[:=]|\bis\b)\s*)"#,
        r#"(?:(?:bearer|basic|digest|token)\s+[^\s,;]+|"[^"]*"?|'[^']*'?|`[^`]*`?|[^\s,;&]+)"#,
    ))
});
/// `--password value` and `Bearer value`.
static SECRET_WORD: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)(--?(?:password|passwd|pwd|token|api-?key|secret|access-key)|\b(?:bearer|basic))\s+",
        r#"(?:"[^"]*"?|'[^']*'?|`[^`]*`?|[^\s"'`]+)"#,
    ))
});
/// A long run of letters and digits, which is a key, a hash, or an id.
static LONG_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Za-z0-9_+/=-]{20,}"));
static URL: LazyLock<Regex> = LazyLock::new(|| re(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"'<>`]+"#));
static EMAIL: LazyLock<Regex> = LazyLock::new(|| re(r"[\w.+%-]+@[\w-]+(?:\.[\w-]+)*"));
/// A drive, UNC, or device path. Names in it can have spaces, so it goes on to a character
/// no path has. That takes some words after the path too, and never half a name.
static WINDOWS_PATH: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)(?:\bfile:/+)?(?:\\\\[?.]\\)?(?:\b[a-z]:[\\/]|\\\\(?:[?.]\\)?|%\w+%[\\/]|\$env:\w+[\\/])"#,
        r#"(?:[^:"<>|\r\n]|:[\\/])*"#,
    ))
});
/// A path from the root or the home folder. The slash has to start a word.
static ROOTED_PATH: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)(^|[\s"'`(\[{=:,;<>|])"#,
        r#"(?:(?:file:|~\w*|\$\{?\w+\}?)[\\/]+|[\\/]+[^\s\\/:"<>|])[^:"<>|\r\n]*"#,
    ))
});
static IPV4: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5}|/\d{1,2})?\b"));
static COLON_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"[\w.:%-]*:[\w.%-]*:[\w.:%-]*"));
static MAC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b[0-9a-f]{2}(?:[:-][0-9a-f]{2}){5}\b"));
/// A name given as a host, computer, or user: `host=box`, `computer "box"`.
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)\b((?:host(?:[\s_-]?name)?|server|computer(?:[\s_-]?name)?|machine|workstation|domain|peer|"#,
        r#"user(?:[\s_-]?name)?|login|account)(?:["'`]?\s*[=:]\s*|\s+)["'`]|"#,
        r#"(?:host(?:[\s_-]?name)?|server|computer(?:[\s_-]?name)?|machine|workstation|domain|peer|"#,
        r#"user(?:[\s_-]?name)?|login|account)\s*[=:]\s*)[^\s"'`,;]+"#,
    ))
});
static WINDOWS_HOST: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:desktop|laptop|win)-[a-z0-9]{5,}\b"));
static DOTTED: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:[a-z0-9_](?:[a-z0-9_-]*[a-z0-9_])?\.)+[a-z][a-z0-9-]*[a-z0-9]\b(?::\d{1,5}\b)?")
});
static HOST_PORT: LazyLock<Regex> = LazyLock::new(|| re(r"\b([A-Za-z][\w-]*):\d{4,5}\b"));

/// Endings that make a dotted name a file. Those that are also top level domains, such as
/// `rs` and `sh`, are not here, so `main.rs` is taken out as a host would be.
const FILE_ENDINGS: [&str; 17] = [
    "dll", "exe", "sys", "asi", "ocx", "drv", "pdb", "lib", "obj", "json", "jsonl", "toml", "txt",
    "log", "cpp", "hpp", "yaml",
];

/// Takes private things out of text. It knows this computer's names, and otherwise goes by
/// what paths, addresses, and secrets look like.
struct Scrubber {
    /// The user and computer names to take out, each with what it becomes.
    names: Vec<(Regex, &'static str)>,
}

impl Scrubber {
    fn for_this_computer() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let folder = |name: &str| {
            Path::new(&var(name))
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let mut hosts = vec![var("COMPUTERNAME"), var("HOSTNAME"), var("USERDOMAIN")];
        if cfg!(unix) {
            hosts.push(fs::read_to_string("/etc/hostname").unwrap_or_default());
        }
        let users = [
            var("USERNAME"),
            var("USER"),
            var("LOGNAME"),
            folder("USERPROFILE"),
            folder("HOME"),
        ];
        Self::new(&users, &hosts)
    }

    fn new(users: &[String], hosts: &[String]) -> Self {
        let mut names: Vec<(&str, &'static str)> = users
            .iter()
            .map(|name| (name.trim(), "[user]"))
            .chain(hosts.iter().map(|name| (name.trim(), "[host]")))
            .filter(|(name, _)| name.chars().count() >= 2)
            .collect();
        // The longest first, so a name inside another does not leave the rest of it.
        names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        Self {
            names: names
                .into_iter()
                .map(|(name, mask)| {
                    let name_re = regex::escape(name);
                    // A short name is inside many ordinary words, so it must stand alone.
                    let pattern = if name.chars().count() >= 4 {
                        format!("(?i){name_re}")
                    } else {
                        format!(r"(?i)(?-u:\b){name_re}(?-u:\b)")
                    };
                    (re(&pattern), mask)
                })
                .collect(),
        }
    }

    fn names(&self, text: &str) -> String {
        self.names
            .iter()
            .fold(text.to_string(), |text, (name, mask)| {
                name.replace_all(&text, *mask).into_owned()
            })
    }

    /// A fixed word such as a tool name or an outcome. Anything that does not look like
    /// one, or that cleaning would change, is left out.
    fn label(&self, value: &Value) -> Option<String> {
        let text = value.as_str()?;
        let plain = LABEL.is_match(text)
            && makingrest_memory::redact(text).as_str() == text
            && self.names(text) == text
            && !WINDOWS_HOST.is_match(text)
            && !DOTTED.is_match(text)
            && !is_long_secret(text);
        plain.then(|| text.to_string())
    }

    /// `module.dll+0x1234`, without a user or computer name inside the module's name.
    fn module(&self, text: &str) -> String {
        let Some((name, offset)) = text.rsplit_once('+') else {
            return String::new();
        };
        if self.names(name) == name && !WINDOWS_HOST.is_match(name) && !is_long_secret(name) {
            return text.to_string();
        }
        let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
        format!("[module].{ending}+{offset}")
    }

    /// The first line of an error, cleaned and short.
    fn error(&self, text: &str, goal: Option<&str>) -> String {
        let text = without_goal(text, goal);
        let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) else {
            return String::new();
        };
        let mut start = clip(line, MAX_ERROR_SCAN_BYTES);
        if start.len() < line.len() {
            // Half a secret may not look like one.
            start = start
                .rsplit_once(char::is_whitespace)
                .map_or("", |(s, _)| s);
        }
        // Quotes and paths go first. A secret ends at a space and they do not, so taking
        // `token=C:\My Files\x` for a secret would leave the end of the path.
        let text = QUOTED.replace_all(start, |c: &Captures| {
            if !c[0].trim_start().contains(char::is_whitespace) {
                return c[0].to_string();
            }
            let mut kept = String::from(" [quoted]");
            for module in MODULE_RVA.find_iter(&c[0]) {
                kept.push(' ');
                kept.push_str(module.as_str());
            }
            kept
        });
        let text = between_modules(&text, without_paths, str::to_string);
        let text = makingrest_memory::redact(&text);
        let text = SECRET_PAIR.replace_all(text.as_str(), "${1}[redacted]");
        let text = SECRET_WORD.replace_all(&text, "${1} [redacted]");
        let out = between_modules(&text, |t| self.piece(t), |m| self.module(m));
        let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
        match out.char_indices().nth(MAX_ERROR_CHARS) {
            Some((end, _)) => format!("{}...", &out[..end]),
            None => out,
        }
    }

    /// Takes addresses and names out of text that has no paths or module offsets in it.
    fn piece(&self, text: &str) -> String {
        let text = EMAIL.replace_all(text, "[email]");
        let text = MAC.replace_all(&text, "[address]");
        let text = IPV4.replace_all(&text, "[ip]");
        let text = COLON_WORD.replace_all(&text, |c: &Captures| {
            if holds_ipv6(&c[0]) {
                "[ip]".into()
            } else {
                c[0].to_string()
            }
        });
        let text = NAMED.replace_all(&text, "${1}[name]");
        let text = WINDOWS_HOST.replace_all(&text, "[host]");
        let text = DOTTED.replace_all(&text, |c: &Captures| {
            let ending = c[0].rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if FILE_ENDINGS.contains(&ending.as_str()) {
                c[0].to_string()
            } else {
                "[host]".into()
            }
        });
        let text = HOST_PORT.replace_all(&text, |c: &Captures| {
            let word = c[1].to_ascii_lowercase();
            let number = ["error", "code", "status", "line", "limit"].contains(&word.as_str());
            if number {
                c[0].to_string()
            } else {
                "[host]".into()
            }
        });
        let text = LONG_TOKEN.replace_all(&text, |c: &Captures| {
            if is_long_secret(&c[0]) {
                "[redacted]".into()
            } else {
                c[0].to_string()
            }
        });
        self.names(&text)
    }
}

/// Rebuilds `text` from its module offsets and what is between them, so that a path before
/// an offset does not take it along.
fn between_modules(
    text: &str,
    clean: impl Fn(&str) -> String,
    module: impl Fn(&str) -> String,
) -> String {
    let mut out = String::new();
    let mut from = 0;
    for found in MODULE_RVA.find_iter(text) {
        out.push_str(&clean(&text[from..found.start()]));
        if out.ends_with(']') {
            out.push(' ');
        }
        out.push_str(&module(found.as_str()));
        from = found.end();
    }
    out + &clean(&text[from..])
}

/// Takes out paths and URLs.
fn without_paths(text: &str) -> String {
    // A path takes the words after it along, up to a colon or a quote. When those end in
    // `password`, what comes next still has to be seen as one.
    let masked = |text: &str, path: Match| {
        let more = path.end() < text.len();
        if more && SECRET_TAIL.is_match(path.as_str()) {
            "[path] --secret "
        } else if more && NAMED_TAIL.is_match(path.as_str()) {
            "[path] host "
        } else {
            "[path]"
        }
    };
    let whole = |c: &Captures| c[0].to_string();
    let text = WINDOWS_PATH.replace_all(text, |c: &Captures| {
        // `\\` alone is no path.
        if c[0].chars().all(|c| c == '\\') {
            return whole(c);
        }
        masked(text, c.get_match()).to_string()
    });
    let text = URL.replace_all(&text, |c: &Captures| {
        let is_file = c[0].to_ascii_lowercase().starts_with("file:");
        if is_file { whole(c) } else { "[url]".into() }
    });
    ROOTED_PATH
        .replace_all(&text, |c: &Captures| {
            format!("{}{}", &c[1], masked(&text, c.get_match()))
        })
        .into_owned()
}
/// Whether a word is long and mixes letters with digits, as keys and hashes do.
fn is_long_secret(word: &str) -> bool {
    word.len() >= 20
        && word.bytes().any(|b| b.is_ascii_digit())
        && word.bytes().any(|b| b.is_ascii_alphabetic())
}

/// Whether a word with colons is an IPv6 address, or has one after a name or before a port,
/// as in `peer:fe80::1`.
fn holds_ipv6(word: &str) -> bool {
    let word = word.split('%').next().unwrap_or("");
    let parts: Vec<&str> = word.trim_end_matches(['.', '-']).split(':').collect();
    let is_address = |parts: &[&str]| {
        let text = parts.join(":");
        text.bytes().any(|b| b.is_ascii_hexdigit()) && text.parse::<Ipv6Addr>().is_ok()
    };
    (0..parts.len().min(3)).any(|from| {
        (0..3).any(|less| {
            let to = parts.len().saturating_sub(less);
            to > from && is_address(&parts[from..to])
        })
    })
}

/// An error can repeat what the model was asked. Lines of the goal are taken out whole.
fn without_goal(text: &str, goal: Option<&str>) -> String {
    let mut text = text.to_string();
    for line in goal.unwrap_or("").lines().map(str::trim) {
        if line.chars().count() >= 8 {
            text = text.replace(line, "[goal]");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrubber() -> Scrubber {
        Scrubber::new(&["rosalind".into(), "al".into()], &["WORKBOX9".into()])
    }

    fn clean(text: &str) -> String {
        scrubber().error(text, None)
    }

    fn write_log(state: &Path, id: &str, events: &[(&str, Value)]) {
        let path = paths::events_path(state, id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = String::new();
        for (seq, (kind, data)) in events.iter().enumerate() {
            let at_ms = 1_000 + seq;
            text += &format!(
                "{}\n",
                json!({"seq": seq, "at_ms": at_ms, "kind": kind, "data": data})
            );
        }
        fs::write(path, text).unwrap();
    }

    /// Every file of an archive, unpacked, with the names of the files themselves.
    fn unpack(path: &Path) -> Vec<(String, String)> {
        let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        (0..zip.len())
            .map(|i| {
                let mut file = zip.by_index(i).unwrap();
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                (file.name().unwrap().into_owned(), text)
            })
            .collect()
    }

    fn exported(state: &Path) -> (DiagnosticsOut, Value, Vec<Value>, String) {
        let dest = state.join("out.zip");
        let out = export_with(state, &dest, |_| false, &scrubber()).unwrap();
        let files = unpack(&dest);
        let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["manifest.json", "diagnostics.jsonl"]);
        let manifest = serde_json::from_str(&files[0].1).unwrap();
        let lines = files[1]
            .1
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let raw = files.iter().map(|(n, t)| format!("{n}\n{t}")).collect();
        (out, manifest, lines, raw)
    }

    #[test]
    fn nothing_private_is_in_the_unpacked_archive() {
        let dir = tempfile::tempdir().unwrap();
        let key = format!("sk-or-v1-{}", "a1b2c3d4".repeat(6));
        let model_error = |message: String| {
            (
                "model_error",
                json!({"step": 2, "message": message, "retrying": true}),
            )
        };
        let failure = |message: &str| {
            let content = json!({"ok": false, "code": "NotFound", "message": message, "fix": "ask Fixperson", "retryable": false});
            (
                "tool_result",
                json!({"step": 3, "id": "call_private", "name": "workbench", "ok": false, "content": content.to_string()}),
            )
        };
        write_log(
            dir.path(),
            "20261207T143100Z-3f2a",
            &[
                ("run_started", json!({
                    "goal": "Reverse the Zanzibar launcher", "workdir": "C:\\Users\\rosalind\\Zanzibar",
                    "model": "secretvendor/private-model", "project": "Zanzibar", "max_steps": 50,
                    "settings": {"api_key": "settingskey", "game_dir": "D:\\Games\\Hidden"},
                    "contract": {"goal": "Reverse the Zanzibar launcher"}, "tools": ["shell"],
                })),
                ("user_message", json!({"text": "please hurry, usertext", "images": ["shot-private.png"]})),
                ("model_message", json!({
                    "step": 1, "text": "modeltext", "reasoning": "thinkingtext", "finish_reason": "tool_calls",
                    "usage": {"prompt_tokens": 1200, "completion_tokens": 34, "cached_tokens": 1000, "note": "nestedtext"},
                })),
                ("tool_call", json!({"step": 1, "id": "call_private", "name": "shell", "arguments": "{\"command\":\"type argumenttext\"}"})),
                ("tool_result", json!({
                    "step": 1, "name": "shell", "ok": false, "screenshot": "shot-private.png",
                    "content": "exit code 101\n\nstdout:\n-let sourcetext = 1;\nstderr:\nC:\\Users\\rosalind\\Zanzibar\\game.dll+0x1a2b3c:c0000005",
                })),
                failure("cannot open C:\\Users\\Rosalind Franklin\\Secret Plans\\notes.txt: access denied (os error 5)"),
                failure("no match for \"let quotedsource = 1;\" in the file"),
                failure("open /home/otheruser/My Papers/diary.txt failed"),
                failure("\\\\fileserver\\share\\Payroll is gone"),
                model_error(format!("model provider returned HTTP 401: Incorrect API key provided: {key}")),
                model_error("could not reach https://internal.corp.example/v1?user=bob for carol@corp.example".into()),
                model_error("connect to 192.168.7.44:8443 and [fe80::1ff:fe23:4567:890a]:443 on WORKBOX9 via gateway.lan failed".into()),
                model_error("password=hunter2 token: 'two words' DB_SECRET => shh".into()),
                model_error("Reverse the Zanzibar launcher was refused for rosalind".into()),
                model_error("engine.dll+0xBEEF faulted in C:\\Users\\rosalind\\bin\\core.dll+0x77".into()),
                ("memory", json!({"action": "recorded", "context": "memorytext"})),
                ("plan", json!({"steps": [{"text": "plantext"}], "why": "whytext"})),
                ("executor", json!({"executor": 2, "kind": "model_error", "data": {"step": 1, "message": "HTTP 503 from 10.1.2.3"}})),
                ("model_error", json!({"step": 2, "message": "provider safeguard reply", "safeguard": true, "recovery": false, "prompt_framing_version": 1, "stop_response_hash": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"})),
                ("run_ended", json!({"end": "needs_review", "detail": "detailtext", "steps": 9, "tool_calls": 4, "elapsed_ms": 5000})),
            ],
        );
        let (out, manifest, lines, raw) = exported(dir.path());
        let lower = raw.to_lowercase();
        for secret in [
            "zanzibar",
            "rosalind",
            "franklin",
            "secret plans",
            "notes.txt",
            "secretvendor",
            "settingskey",
            "hidden",
            "usertext",
            "shot-private",
            "modeltext",
            "thinkingtext",
            "nestedtext",
            "argumenttext",
            "call_private",
            "sourcetext",
            "stdout",
            "quotedsource",
            "fixperson",
            "otheruser",
            "papers",
            "diary",
            "fileserver",
            "payroll",
            "a1b2c3d4",
            "internal.corp",
            "bob",
            "carol",
            "192.168",
            "8443",
            "fe80",
            "890a",
            "workbox9",
            "gateway",
            "hunter2",
            "two words",
            "shh",
            "memorytext",
            "plantext",
            "whytext",
            "10.1.2.3",
            "detailtext",
            "c:\\",
            "users",
            "/home",
            "20261207",
            "3f2a",
        ] {
            assert!(
                !lower.contains(secret),
                "{secret} is in the archive:\n{raw}"
            );
        }

        // What helps is still there.
        assert_eq!((out.runs, out.events), (1, 20));
        assert_eq!(manifest["app_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(lines[0]["outcome"], "needs_review");
        let event = |seq: usize| &lines[seq + 1];
        assert_eq!(event(0)["max_steps"], 50);
        assert_eq!(event(2)["prompt_tokens"], 1200);
        assert_eq!(event(3)["tool"], "shell");
        assert_eq!(event(4)["exit_code"], 101);
        assert_eq!(event(4)["modules"], json!(["game.dll+0x1a2b3c"]));
        assert_eq!(event(4)["fault_codes"], json!(["0xc0000005"]));
        assert_eq!(event(5)["error_code"], "NotFound");
        assert_eq!(
            event(5)["error"],
            "cannot open [path]: access denied (os error 5)"
        );
        assert_eq!(event(9)["http_status"], 401);
        assert_eq!(
            event(14)["error"],
            "engine.dll+0xBEEF faulted in [path] core.dll+0x77"
        );
        assert_eq!(event(17)["executor"], 2);
        assert_eq!(event(17)["kind"], "model_error");
        assert_eq!(event(17)["error"], "HTTP 503 from [ip]");
        assert_eq!(event(18)["safeguard"], true);
        assert_eq!(event(18)["recovery"], false);
        assert_eq!(event(18)["prompt_framing_version"], 1);
        assert_eq!(
            event(18)["stop_response_hash"],
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        assert_eq!(event(19)["elapsed_ms"], 5000);
        assert_eq!(event(19).get("error"), None);
    }

    #[test]
    fn a_tool_failure_is_a_kind_and_numbers_and_never_its_text() {
        let failed = |tool: &str, content: &str| {
            let data = json!({"step": 1, "name": tool, "ok": false, "content": content});
            let event = json!({"seq": 0, "at_ms": 1, "kind": "tool_result", "data": data});
            let event = serde_json::from_value(event).unwrap();
            event_line(1, &event, None, &scrubber())
        };
        let missing = failed(
            "read_file",
            "could not read `plans/launch.md`: The system cannot find the file specified. (os error 2)",
        );
        assert_eq!(missing["failure"], "not_found");
        assert_eq!(missing["os_error"], 2);
        assert_eq!(missing.get("error"), None);
        assert!(!missing.to_string().contains("launch"));
        for (tool, content, kind) in [
            (
                "edit_file",
                "`old_text` was not found in src/secretplan.rs",
                "text_not_found",
            ),
            (
                "shell",
                "timed out after 120.0s and was stopped\nstdout:\nsecretplan",
                "timed_out",
            ),
            (
                "shell",
                "refused: `run secretplan` failed before",
                "refused",
            ),
            (
                "delegate",
                "not handed out: the check `secretplan` passes",
                "not_handed_out",
            ),
            (
                "re_crash_correlate",
                "re_crash_correlate secretplan needs `rva`",
                "missing_argument",
            ),
            ("re_probe", "secretplan went wrong", "other"),
            // Only the workbench has errors whose own message is kept.
            (
                "shell",
                "{\"ok\": false, \"code\": \"X\", \"message\": \"secretplan\"}",
                "other",
            ),
        ] {
            let line = failed(tool, content);
            assert_eq!(line["failure"], kind, "{content}");
            assert!(!line.to_string().contains("secretplan"), "{line}");
        }
        let nested = failed(
            "workbench",
            "workbench `session` exited with code Some(1)\nstdout:\n{\"error\": {\"code\": \"SessionMissing\", \"fix\": \"fixtext\", \"message\": \"no session at C:\\\\Users\\\\rosalind\\\\session.json\"}, \"ok\": false}\nstderr:\n",
        );
        assert_eq!(nested["failure"], "exit_code");
        assert_eq!(nested["exit_code"], 1);
        assert_eq!(nested["error_code"], "SessionMissing");
        assert_eq!(nested["error"], "no session at [path]");
        assert!(!nested.to_string().contains("fixtext"));
    }

    #[test]
    fn paths_are_taken_out_whole() {
        for (text, wanted) in [
            (r"open C:\Users\A B\c d.txt: denied", "open [path]: denied"),
            (
                r"copy C:\one two and D:\three four: denied",
                "copy [path]: denied",
            ),
            (r"open C:\\Users\\bob\\x: denied", "open [path]: denied"),
            (r"open c:/Users/bob/x: denied", "open [path]: denied"),
            (r"open \\?\C:\Users\bob\x: denied", "open [path]: denied"),
            (r"open \\nas\my share\x: denied", "open [path]: denied"),
            (r"open %USERPROFILE%\my file: denied", "open [path]: denied"),
            ("open ~/my file: denied", "open [path]: denied"),
            (
                "open file:///home/bob/my file: denied",
                "open [path]: denied",
            ),
            ("open /srv/my data/x: denied", "open [path]: denied"),
            ("ran (/opt/tool)", "ran ([path]"),
        ] {
            let out = clean(text);
            assert_eq!(out, wanted, "{text}");
        }
        assert_eq!(
            clean("read and/or write failed"),
            "read and/or write failed"
        );
    }

    #[test]
    fn addresses_and_names_are_taken_out() {
        for text in [
            "connect 10.0.0.7 failed",
            "connect ::1 failed",
            "connect peer:fe80::7 failed",
            "connect [2001:db8::7]:443 failed",
            "connect fe80::7%eth0 failed",
            "connect aa:bb:cc:dd:ee:07 failed",
            "connect gamepc07:43655 failed",
            "connect build07.corp.example failed",
            "connect host=build07 failed",
            "connect DESKTOP-AB12C07 failed",
            "mail x07@corp.example failed",
            "sign in user: 'x07' failed",
        ] {
            let out = clean(text);
            assert!(
                !out.contains('7') && !out.contains("::1"),
                "{text} -> {out}"
            );
            assert!(out.ends_with("failed"), "{text} -> {out}");
        }
        assert_eq!(clean("Rosalind@workbox9: no"), "[email]: no");
        assert_eq!(
            clean("al has no access, although"),
            "[user] has no access, although"
        );
        assert_eq!(
            clean("std::fs failed at 12:30:45"),
            "std::fs failed at 12:30:45"
        );
        assert_eq!(clean("missing helper.dll"), "missing helper.dll");
    }

    #[test]
    fn secrets_are_taken_out() {
        for text in [
            "password=zq9",
            "password = \"zq9 zq9\"",
            "\"api_key\": \"zq9\"",
            "Authorization: Basic zq9",
            "Authorization: Bearer zq9",
            "the password is zq9",
            "run --token zq9 now",
            "api key provided: zq9",
            "MY_SECRET_THING=zq9;x",
            "cookie: zq9",
            "got zq9Lm3Xp7Rw2zq9Lm3Xp7Rw2 back",
            "jwt eyJhbGciOizq9.eyJzdWIizq9zq9.c2lnbmF0zq9zq9",
        ] {
            let out = clean(text);
            assert!(!out.contains("zq9"), "{text} -> {out}");
        }
    }

    #[test]
    fn a_path_and_a_secret_side_by_side_are_both_taken_out() {
        for text in [
            r"no session at C:\Users\Zed Zq9\My zq9\x.json",
            r"token=C:\Users\Zed zq9\x",
            "token=/home/zed/my zq9/x",
            "cookie jar at /home/zed/my zq9/x: denied",
            r"read C:\cfg dir\a.ini password: zq9",
            "read /etc/a.ini password: zq9",
            "read /etc/a.ini --password \"zq9\"",
            "read /etc/a.ini with Bearer 'zq9 zq9'",
            "read /etc/a.ini for host: zq9",
            "read /etc/a.ini 'private words: zq9 words'",
            "\"path\": \"/etc/a b\", \"api_key\": \"zq9 zq9\"",
            "file:///home/zed/my zq9/x",
        ] {
            let out = clean(text).to_lowercase();
            assert!(
                !out.contains("zq9") && !out.contains("zed"),
                "{text} -> {out}"
            );
        }
    }
    #[test]
    fn module_offsets_stay_without_the_names_around_them() {
        assert_eq!(
            clean("fault at module.dll+0x1234"),
            "fault at module.dll+0x1234"
        );
        assert_eq!(
            clean(r"fault at C:\Users\A B\module.dll+0x1234 again"),
            "fault at [path] module.dll+0x1234 again"
        );
        assert_eq!(clean("in rosalind-mod.dll+0x10"), "in [module].dll+0x10");
        assert_eq!(
            clean("said \"private words game.exe+0x20 more words\" then"),
            "said [quoted] game.exe+0x20 then"
        );
    }

    #[test]
    fn an_error_is_one_short_line() {
        assert_eq!(clean("\nfirst\nsecond"), "first");
        let long = clean(&"word ".repeat(5_000));
        assert_eq!(long.chars().count(), MAX_ERROR_CHARS + 3);
        // A made-up tool name is not a label.
        let label = |text: &str| scrubber().label(&json!(text));
        assert_eq!(label("read_file").as_deref(), Some("read_file"));
        for odd in [
            "two words",
            "rosalind_tool",
            "C:\\x",
            "box.corp.example",
            "",
        ] {
            assert_eq!(label(odd), None, "{odd}");
        }
    }

    #[test]
    fn the_newest_runs_and_events_are_read_up_to_a_limit() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..MAX_RUNS + 3 {
            let step = json!({"step": n});
            write_log(
                dir.path(),
                &format!("20261207T1431{n:02}Z-aaaa"),
                &[("tool_call", step)],
            );
        }
        let (out, _, lines, _) = exported(dir.path());
        assert_eq!(out.runs, MAX_RUNS);
        assert_eq!(lines[1]["step"], MAX_RUNS + 2, "the newest run is first");

        let path = dir.path().join("long.jsonl");
        let line = |seq: usize, pad: usize| {
            let data = json!({"content": "x".repeat(pad)});
            format!(
                "{}\n",
                json!({"seq": seq, "at_ms": 1, "kind": "tool_result", "data": data})
            )
        };
        fs::write(&path, (0..10).map(|n| line(n, 1_000)).collect::<String>()).unwrap();
        let tail = read_tail(&path, 3_500).unwrap();
        assert!(tail.cut && tail.bytes == 3_500 && tail.bad_lines == 0);
        assert_eq!(
            tail.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [7, 8, 9]
        );

        let many = (0..MAX_RUN_EVENTS + 5)
            .map(|n| line(n, 1))
            .collect::<String>();
        fs::write(&path, many + "{\"seq\":").unwrap();
        let tail = read_tail(&path, MAX_RUN_BYTES).unwrap();
        assert_eq!((tail.events.len(), tail.events[0].seq), (MAX_RUN_EVENTS, 5));
        assert!(tail.cut && tail.bad_lines == 1);
    }

    #[test]
    fn a_state_folder_without_runs_gives_an_empty_archive() {
        let dir = tempfile::tempdir().unwrap();
        let (out, manifest, lines, _) = exported(dir.path());
        assert_eq!((out.runs, out.events, lines.len()), (0, 0, 0));
        assert_eq!(manifest["runs"], 0);
        assert!(export(dir.path(), Path::new("relative.zip"), |_| false).is_err());
    }
}
