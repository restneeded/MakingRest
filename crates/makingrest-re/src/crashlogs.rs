//! Finding recent crashes on this machine in one pass: the Windows Event Log's crash
//! entries, dump files Windows Error Reporting and applications leave behind, and the
//! error lines and managed exceptions of recent log files.

use crate::crash::{exception_name, file_name, iso_secs};
use crate::managed_log::{self, ManagedLog};
use makingrest_memory::CrashSignature;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Entries examined while walking a folder tree, so a huge folder cannot stall a call.
const WALK_BUDGET: usize = 6000;
/// Bytes read from the end of a log file.
const LOG_TAIL: u64 = 256 * 1024;
/// Bytes read from the start, where Unity says where the game is.
const LOG_HEAD: u64 = 16 * 1024;
const LOG_LINES: usize = 6;

/// What to look for.
#[derive(Debug, Clone)]
pub struct LogQuery {
    /// Only crashes of this program (a file name such as `game.exe`, or part of one).
    pub process: Option<String>,
    pub limit: usize,
    pub since_hours: Option<u64>,
    pub events: bool,
    pub dumps: bool,
    pub logs: bool,
    /// Log folders to read, besides the configured ones.
    pub dirs: Vec<PathBuf>,
}

impl Default for LogQuery {
    fn default() -> Self {
        Self {
            process: None,
            limit: 6,
            since_hours: None,
            events: true,
            dumps: true,
            logs: true,
            dirs: Vec::new(),
        }
    }
}

/// A crash the Event Log recorded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrashEvent {
    pub time: String,
    pub event_id: u32,
    pub provider: String,
    pub app: String,
    pub app_path: Option<String>,
    pub module: Option<String>,
    pub exception_code: Option<u32>,
    pub offset: Option<u64>,
    pub pid: Option<String>,
    /// WER's event name, such as APPCRASH or BEX64, or the .NET exception type.
    pub kind: Option<String>,
    /// Dump files and report folders the entry names.
    pub files: Vec<String>,
    /// A short excerpt, for .NET entries.
    pub detail: Option<String>,
}

impl CrashEvent {
    /// The crash's signature, when it has a module, offset, and code.
    pub fn signature(&self) -> Option<CrashSignature> {
        let module = self
            .module
            .as_ref()
            .filter(|m| !m.is_empty() && *m != "unknown")?;
        Some(CrashSignature {
            module: module.clone(),
            rva: self.offset?,
            exception_code: self.exception_code?,
        })
    }

    pub fn line(&self) -> String {
        let mut line = format!("{} {}", self.time, self.app);
        if let Some(pid) = &self.pid {
            line.push_str(&format!(" pid {pid}"));
        }
        line.push(':');
        if let Some(kind) = &self.kind {
            line.push_str(&format!(" {kind}"));
        }
        match (&self.module, self.offset) {
            (Some(m), Some(off)) => line.push_str(&format!(" {}+{off:#x}", file_name(m))),
            (Some(m), None) => line.push_str(&format!(" {}", file_name(m))),
            _ => {}
        }
        if let Some(code) = self.exception_code {
            line.push_str(&format!(" {code:08x}"));
            if let Some(name) = exception_name(code) {
                line.push_str(&format!(" {name}"));
            }
        }
        if let Some(detail) = &self.detail {
            line.push_str(&format!(" | {}", crate::clip(detail, 300)));
        }
        line.push_str(&format!(" (event {})", self.event_id));
        line
    }
}

/// A dump file or WER report folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DumpEntry {
    pub time: i64,
    /// The dump file, or the report folder when it holds no dump.
    pub path: PathBuf,
    pub dump: Option<PathBuf>,
    pub size: u64,
    pub app: Option<String>,
    pub module: Option<String>,
    pub exception_code: Option<u32>,
    pub offset: Option<u64>,
    pub kind: Option<String>,
}

impl DumpEntry {
    pub fn line(&self) -> String {
        let mut line = format!("{} {}", iso_secs(self.time), self.path.display());
        if self.dump.is_some() {
            line.push_str(&format!(" {}", human_size(self.size)));
        }
        if let Some(app) = &self.app {
            line.push_str(&format!(" app {app}"));
        }
        if let Some(kind) = &self.kind {
            line.push_str(&format!(" {kind}"));
        }
        if let (Some(m), Some(off)) = (&self.module, self.offset) {
            line.push_str(&format!(" {}+{off:#x}", file_name(m)));
        }
        if let Some(code) = self.exception_code {
            line.push_str(&format!(" {code:08x}"));
        }
        line
    }
}

/// A recent log file and its error lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogEntry {
    pub time: i64,
    pub path: PathBuf,
    pub size: u64,
    pub lines: Vec<String>,
    pub exit_codes: Vec<String>,
    /// Exceptions and error stacks of managed code.
    pub managed: ManagedLog,
    /// Only the end of the file was read.
    pub tail_only: bool,
}

/// Everything found.
#[derive(Debug, Clone, Default)]
pub struct CrashLogs {
    pub events: Vec<CrashEvent>,
    pub dumps: Vec<DumpEntry>,
    pub logs: Vec<LogEntry>,
    /// Sources that could not be read, and why.
    pub notes: Vec<String>,
}

/// Collects crashes from every source the query asks for.
pub fn collect(query: &LogQuery, log_dirs: &[PathBuf]) -> CrashLogs {
    let mut out = CrashLogs::default();
    let since = query.since_hours.map(|h| now() - (h as i64) * 3600);
    let wanted = |name: &str| match &query.process {
        Some(p) => name.to_ascii_lowercase().contains(&p.to_ascii_lowercase()),
        None => true,
    };
    if query.events {
        match read_event_log(query) {
            Ok(xml) => {
                out.events = parse_events(&xml)
                    .into_iter()
                    .filter(|e| wanted(&e.app) || e.app_path.as_deref().is_some_and(wanted))
                    .take(query.limit)
                    .collect();
            }
            Err(e) => out.notes.push(format!("event log: {e}")),
        }
    }
    if query.dumps {
        let mut dumps = Vec::new();
        for dir in dump_dirs() {
            scan_dump_dir(&dir, &mut dumps);
        }
        dumps.retain(|d| {
            since.is_none_or(|s| d.time >= s)
                && (query.process.is_none()
                    || d.app.as_deref().is_some_and(wanted)
                    || wanted(&d.path.display().to_string()))
        });
        dumps.sort_by_key(|d| std::cmp::Reverse(d.time));
        dumps.dedup_by(|a, b| a.path == b.path);
        dumps.truncate(query.limit);
        out.dumps = dumps;
    }
    if query.logs {
        let mut dirs: Vec<PathBuf> = log_dirs.iter().chain(&query.dirs).cloned().collect();
        if let Some(process) = &query.process {
            dirs.extend(app_dirs(process));
        }
        if dirs.is_empty() {
            out.notes.push(
                "logs: no folders to read; pass dirs or process, or set [re] log_dirs".into(),
            );
        }
        let mut files = Vec::new();
        for dir in &dirs {
            let mut budget = WALK_BUDGET;
            walk(dir, 3, &mut budget, &mut |path, meta| {
                if meta.is_file() && is_log_file(path) {
                    files.push((mtime(meta), path.to_path_buf(), meta.len()));
                }
            });
        }
        files.retain(|(t, _, _)| since.is_none_or(|s| *t >= s));
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        files.dedup_by(|a, b| a.1 == b.1);
        out.logs = files
            .into_iter()
            .take(query.limit)
            .map(|(time, path, size)| {
                let (text, tail_only) = tail(&path);
                let (lines, exit_codes) = error_lines_in(&text);
                let managed = managed_log_in(&path, &text, tail_only);
                LogEntry {
                    time,
                    path,
                    size,
                    lines,
                    exit_codes,
                    managed,
                    tail_only,
                }
            })
            .collect();
    }
    out
}

// ---- the event log -------------------------------------------------------------------

fn read_event_log(query: &LogQuery) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("only on Windows".into());
    }
    let mut filter = "Provider[@Name='Application Error' or @Name='Windows Error Reporting' or @Name='.NET Runtime'] and (EventID=1000 or EventID=1001 or EventID=1026)".to_string();
    if let Some(hours) = query.since_hours {
        filter.push_str(&format!(
            " and TimeCreated[timediff(@SystemTime) <= {}]",
            hours.saturating_mul(3_600_000)
        ));
    }
    // A process filter is applied after reading, so read more to still fill the limit.
    let count = if query.process.is_some() {
        (query.limit * 8).clamp(40, 300)
    } else {
        (query.limit * 2).clamp(10, 100)
    };
    let args = [
        "qe".to_string(),
        "Application".into(),
        format!("/q:*[System[{filter}]]"),
        format!("/c:{count}"),
        "/rd:true".into(),
        "/f:xml".into(),
    ];
    run_capture(Path::new("wevtutil"), &args, Duration::from_secs(20))
}

/// Parses the `<Event>` elements `wevtutil qe /f:xml` prints, newest first as given.
pub fn parse_events(xml: &str) -> Vec<CrashEvent> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Event") {
        let after = &rest[start..];
        let Some(end) = after.find("</Event>") else {
            break;
        };
        let block = &after[..end];
        rest = &after[end + "</Event>".len()..];
        if let Some(event) = parse_event(block) {
            out.push(event);
        }
    }
    out
}

/// The names of Event 1000's fields, for entries that list them without names.
const APP_ERROR_FIELDS: [&str; 13] = [
    "AppName",
    "AppVersion",
    "AppTimeStamp",
    "ModuleName",
    "ModuleVersion",
    "ModuleTimeStamp",
    "ExceptionCode",
    "FaultingOffset",
    "ProcessId",
    "ProcessCreationTime",
    "AppPath",
    "ModulePath",
    "ReportId",
];

fn parse_event(block: &str) -> Option<CrashEvent> {
    let provider = attr(block, "Provider", "Name").unwrap_or_default();
    let event_id: u32 = element_text(block, "EventID")?.trim().parse().ok()?;
    let time = attr(block, "TimeCreated", "SystemTime")
        .map(|t| short_time(&t))
        .unwrap_or_default();
    let data = data_items(block);
    let named = |name: &str| -> Option<String> {
        data.iter()
            .find(|(n, _)| n.as_deref() == Some(name))
            .map(|(_, v)| v.clone())
            .or_else(|| {
                // Unnamed fields are positional.
                if data.iter().any(|(n, _)| n.is_some()) {
                    return None;
                }
                let i = APP_ERROR_FIELDS.iter().position(|f| *f == name)?;
                data.get(i).map(|(_, v)| v.clone())
            })
            .filter(|v| !v.is_empty())
    };
    let mut event = CrashEvent {
        time,
        event_id,
        provider: provider.clone(),
        ..CrashEvent::default()
    };
    match (event_id, provider.as_str()) {
        (1000, _) => {
            event.app = named("AppName").unwrap_or_default();
            event.app_path = named("AppPath");
            event.module = named("ModuleName");
            event.exception_code = named("ExceptionCode")
                .and_then(|v| parse_hex(&v))
                .map(|v| v as u32);
            event.offset = named("FaultingOffset").and_then(|v| parse_hex(&v));
            event.pid = named("ProcessId");
        }
        (1001, _) => {
            // Windows Error Reporting: bucket, type, event name, response, cab id, P1..P10,
            // attached files, report folder, ...
            let values: Vec<String> = data.iter().map(|(_, v)| v.clone()).collect();
            let at = |i: usize| values.get(i).filter(|v| !v.is_empty()).cloned();
            event.kind = at(2);
            event.app = at(5).unwrap_or_default();
            if event.kind.as_deref() == Some("APPCRASH") {
                event.module = at(8);
                event.exception_code = at(11).and_then(|v| parse_hex(&v)).map(|v| v as u32);
                event.offset = at(12).and_then(|v| parse_hex(&v));
            }
            for value in values.iter().skip(15) {
                for part in value.split(['\n', '\r']).map(str::trim) {
                    let lower = part.to_ascii_lowercase();
                    if lower.ends_with(".dmp")
                        || lower.ends_with(".mdmp")
                        || lower.ends_with(".hdmp")
                        || lower.contains("\\wer\\report")
                    {
                        event.files.push(part.to_string());
                    }
                }
            }
        }
        (1026, _) => {
            let text = data.first().map(|(_, v)| v.clone()).unwrap_or_default();
            for line in text.lines().map(str::trim) {
                if let Some(app) = line.strip_prefix("Application:") {
                    event.app = app.trim().to_string();
                } else if let Some(exc) = line.strip_prefix("Exception Info:") {
                    event.kind = Some(exc.trim().to_string());
                }
            }
            let frames: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| l.starts_with("at "))
                .take(3)
                .collect();
            if !frames.is_empty() {
                event.detail = Some(frames.join(" < "));
            }
        }
        _ => return None,
    }
    Some(event)
}

/// `2026-12-12T16:55:59.2906491Z` to `2026-12-12T16:55:59Z`.
fn short_time(t: &str) -> String {
    match t.find('.') {
        Some(dot) => format!("{}Z", &t[..dot]),
        None => t.to_string(),
    }
}

fn attr(block: &str, tag: &str, name: &str) -> Option<String> {
    let start = block.find(&format!("<{tag} "))?;
    let element = &block[start..];
    let element = &element[..element.find('>')?];
    let at = element.find(&format!(" {name}="))? + name.len() + 2;
    let quote = element[at..].chars().next()?;
    let value = &element[at + 1..];
    Some(unescape(&value[..value.find(quote)?]))
}

fn element_text(block: &str, tag: &str) -> Option<String> {
    let open = block.find(&format!("<{tag}"))?;
    let body = &block[open..];
    let body = &body[body.find('>')? + 1..];
    Some(unescape(&body[..body.find(&format!("</{tag}>"))?]))
}

/// The `<Data>` elements, with their names when they have them.
fn data_items(block: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(i) = rest.find("<Data") {
        let after = &rest[i + 5..];
        if !after.starts_with([' ', '>', '/']) {
            rest = after;
            continue;
        }
        let Some(close) = after.find('>') else { break };
        let head = &after[..close];
        let name = attr(&format!("<Data {head}>"), "Data", "Name");
        if head.ends_with('/') {
            out.push((name, String::new()));
            rest = &after[close + 1..];
            continue;
        }
        let body = &after[close + 1..];
        let Some(end) = body.find("</Data>") else {
            break;
        };
        out.push((name, unescape(&body[..end])));
        rest = &body[end + 7..];
    }
    out
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#xD;", "\r")
        .replace("&#xA;", "\n")
        .replace("&amp;", "&")
}

fn parse_hex(text: &str) -> Option<u64> {
    let t = text.trim();
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    u64::from_str_radix(t, 16).ok()
}

// ---- dump files ----------------------------------------------------------------------

/// Where Windows and common runtimes leave crash dumps.
pub fn dump_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
    if let Some(local) = &local {
        dirs.push(local.join("CrashDumps"));
        for queue in ["ReportArchive", "ReportQueue"] {
            dirs.push(local.join("Microsoft\\Windows\\WER").join(queue));
        }
    }
    if let Some(pd) = &program_data {
        for queue in ["ReportArchive", "ReportQueue"] {
            dirs.push(pd.join("Microsoft\\Windows\\WER").join(queue));
        }
    }
    // Unity and other engines write `%TEMP%\<company>\<product>\Crashes\...`.
    if let Some(temp) = std::env::var_os("TEMP").map(PathBuf::from) {
        let mut budget = WALK_BUDGET;
        walk(&temp, 3, &mut budget, &mut |path, meta| {
            if meta.is_dir()
                && path
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("Crashes"))
            {
                dirs.push(path.to_path_buf());
            }
        });
    }
    dirs
}

/// Adds the dumps and WER reports in one folder.
pub fn scan_dump_dir(dir: &Path, out: &mut Vec<DumpEntry>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten().take(WALK_BUDGET) {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && is_dump(&path) {
            out.push(DumpEntry {
                time: mtime(&meta),
                app: app_from_dump_name(&path),
                dump: Some(path.clone()),
                size: meta.len(),
                path,
                ..DumpEntry::default()
            });
        } else if meta.is_dir() {
            // A WER report folder, or an engine's per-crash folder.
            let mut entry = DumpEntry {
                time: mtime(&meta),
                path: path.clone(),
                ..DumpEntry::default()
            };
            let mut found = false;
            if let Ok(files) = std::fs::read_dir(&path) {
                for file in files.flatten().take(200) {
                    let fp = file.path();
                    let Ok(fm) = file.metadata() else { continue };
                    if fp
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("Report.wer"))
                        && let Ok(bytes) = std::fs::read(&fp)
                    {
                        let report = parse_wer_report(&decode(&bytes));
                        entry.app = report.app.or(entry.app);
                        entry.module = report.module;
                        entry.exception_code = report.exception_code;
                        entry.offset = report.offset;
                        entry.kind = report.kind;
                        found = true;
                    } else if fm.is_file() && is_dump(&fp) && entry.dump.is_none() {
                        entry.time = entry.time.max(mtime(&fm));
                        entry.size = fm.len();
                        entry.path = fp.clone();
                        entry.dump = Some(fp);
                        found = true;
                    }
                }
            }
            if found {
                out.push(entry);
            }
        }
    }
}

fn is_dump(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["dmp", "mdmp", "hdmp"].contains(&e.to_ascii_lowercase().as_str()))
}

/// `game.exe.1234.dmp` (the CrashDumps naming) to `game.exe`.
fn app_from_dump_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let end = lower.find(".exe.")?;
    Some(name[..end + 4].to_string())
}

/// The fields of a WER `Report.wer` worth showing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WerReport {
    pub kind: Option<String>,
    pub app: Option<String>,
    pub module: Option<String>,
    pub exception_code: Option<u32>,
    pub offset: Option<u64>,
}

pub fn parse_wer_report(text: &str) -> WerReport {
    let mut report = WerReport::default();
    let mut names: Vec<(String, String)> = Vec::new();
    let mut values: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim().to_string());
        match key {
            "EventType" => report.kind = Some(value),
            "AppName" if report.app.is_none() => report.app = Some(value),
            _ => {
                if let Some(slot) = key.strip_suffix(".Name").filter(|k| k.starts_with("Sig[")) {
                    names.push((slot.to_string(), value));
                } else if let Some(slot) =
                    key.strip_suffix(".Value").filter(|k| k.starts_with("Sig["))
                {
                    values.push((slot.to_string(), value));
                }
            }
        }
    }
    for (slot, name) in names {
        let Some(value) = values
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, v)| v.clone())
        else {
            continue;
        };
        match name.as_str() {
            "Application Name" => report.app = Some(value),
            "Fault Module Name" => report.module = Some(value),
            "Exception Code" => report.exception_code = parse_hex(&value).map(|v| v as u32),
            "Exception Offset" => report.offset = parse_hex(&value),
            _ => {}
        }
    }
    report
}

/// Text from bytes that may be UTF-16LE (as WER writes) or UTF-8.
fn decode(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() > 8 && bytes.iter().skip(1).step_by(2).take(64).all(|b| *b == 0));
    if utf16 {
        let start = if bytes.starts_with(&[0xFF, 0xFE]) {
            2
        } else {
            0
        };
        let units: Vec<u16> = bytes[start..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

// ---- log files -----------------------------------------------------------------------

/// Folders an application commonly logs to, by its name.
fn app_dirs(process: &str) -> Vec<PathBuf> {
    let stem = process
        .trim()
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_ascii_lowercase();
    if stem.len() < 3 {
        return Vec::new();
    }
    let mut roots: Vec<(PathBuf, usize)> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        if let Some(parent) = local.parent() {
            // Unity: LocalLow\<company>\<product>\Player.log
            roots.push((parent.join("LocalLow"), 2));
        }
        roots.push((local, 1));
    }
    if let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from) {
        roots.push((roaming, 1));
    }
    let mut found = Vec::new();
    for (root, depth) in roots {
        let mut budget = WALK_BUDGET;
        walk(&root, depth, &mut budget, &mut |path, meta| {
            if meta.is_dir()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().replace(' ', "").contains(&stem))
            {
                found.push(path.to_path_buf());
            }
        });
    }
    found
}

fn is_log_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.ends_with(".log")
        || name.ends_with(".log.txt")
        || name.ends_with(".err")
        || (name.ends_with(".txt") && (name.contains("log") || name.contains("crash")))
}

const ERROR_WORDS: [&str; 12] = [
    "exception",
    "fatal",
    "crash",
    "error",
    "panicked",
    "access violation",
    "segmentation",
    "unhandled",
    "exit code",
    "exited with",
    "assert",
    "abort",
];

/// The end of a log, and whether the file has more before it.
fn tail(path: &Path) -> (String, bool) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return (String::new(), false);
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL);
    let _ = file.seek(SeekFrom::Start(start));
    let mut bytes = Vec::new();
    let _ = file.take(LOG_TAIL).read_to_end(&mut bytes);
    (decode(&bytes), start > 0)
}

fn managed_log_in(path: &Path, text: &str, cut: bool) -> ManagedLog {
    use std::io::Read;
    let (groups, omitted) = managed_log::groups(text, cut);
    if groups.is_empty() {
        return ManagedLog::default();
    }
    let mut head = Vec::new();
    if cut && let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(LOG_HEAD).read_to_end(&mut head);
    }
    ManagedLog {
        groups,
        omitted,
        runtime: managed_log::runtime(&[&decode(&head), text]),
    }
}

/// The last error-looking lines of a log, and the exit codes it mentions.
pub fn error_lines(path: &Path) -> (Vec<String>, Vec<String>) {
    error_lines_in(&tail(path).0)
}

fn error_lines_in(text: &str) -> (Vec<String>, Vec<String>) {
    let mut lines: Vec<String> = Vec::new();
    let mut codes: Vec<String> = Vec::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if !ERROR_WORDS.iter().any(|w| lower.contains(w)) {
            continue;
        }
        for marker in ["exit code", "exited with code", "exit status", "exitcode"] {
            if let Some(i) = lower.find(marker) {
                let tail = lower[i + marker.len()..].trim_start_matches([' ', ':', '=']);
                let code: String = tail
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                if !code.is_empty()
                    && code.chars().any(|c| c.is_ascii_digit())
                    && !codes.contains(&code)
                {
                    codes.push(code);
                }
            }
        }
        lines.push(crate::clip(line.trim(), 200));
    }
    let skip = lines.len().saturating_sub(LOG_LINES);
    (lines.split_off(skip), codes)
}

// ---- helpers -------------------------------------------------------------------------

/// Calls `visit` for each entry under `root`, down to `depth` levels, within `budget`.
pub(crate) fn walk(
    root: &Path,
    depth: usize,
    budget: &mut usize,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata),
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        visit(&path, &meta);
        if meta.is_dir() && depth > 1 && !meta.file_type().is_symlink() {
            walk(&path, depth - 1, budget, visit);
        }
    }
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

/// Runs a program and returns its output, reading it as it comes so a long output
/// cannot block the child, and killing it after `timeout`.
pub fn run_capture(program: &Path, args: &[String], timeout: Duration) -> Result<String, String> {
    use std::io::Read;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", program.display()))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let mut stderr = child.stderr.take().ok_or("no stderr")?;
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} did not finish in {}s",
                    program.display(),
                    timeout.as_secs()
                ));
            }
        }
    };
    let bytes = out.join().unwrap_or_default();
    let errors = err.join().unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "{} failed: {}",
            program.display(),
            crate::clip(errors.trim(), 300)
        ));
    }
    Ok(decode(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENTS: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Application Error' Guid='{0}'/><EventID>1000</EventID><TimeCreated SystemTime='2026-12-12T16:55:59.2906491Z'/></System><EventData><Data Name='AppName'>demo.exe</Data><Data Name='AppVersion'>1.0.0.0</Data><Data Name='ModuleName'>game.dll</Data><Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>00000000001a2b3c</Data><Data Name='ProcessId'>0x7e74</Data><Data Name='AppPath'>C:\\Games\\Demo\\demo.exe</Data><Data Name='PackageFullName'></Data></EventData></Event>\
<Event xmlns='x'><System><Provider Name='Application Error'/><EventID>1000</EventID><TimeCreated SystemTime='2026-12-11T09:00:00.1Z'/></System><EventData><Data>other.exe</Data><Data>2.0</Data><Data>5f000000</Data><Data>ntdll.dll</Data><Data>10.0</Data><Data>00000000</Data><Data>c0000374</Data><Data>00000000000ff0a1</Data><Data>0x10</Data><Data>0x1</Data><Data>C:\\Other\\other.exe</Data><Data>C:\\Windows\\System32\\ntdll.dll</Data><Data>id</Data></EventData></Event>\
<Event xmlns='x'><System><Provider Name='Windows Error Reporting'/><EventID>1001</EventID><TimeCreated SystemTime='2026-12-12T16:56:10.5Z'/></System><EventData><Data>123</Data><Data>4</Data><Data>APPCRASH</Data><Data>Not available</Data><Data>0</Data><Data>demo.exe</Data><Data>1.0.0.0</Data><Data>65123456</Data><Data>game.dll</Data><Data>1.0.0.0</Data><Data>65123456</Data><Data>c0000005</Data><Data>00000000001a2b3c</Data><Data></Data><Data></Data><Data>\
C:\\Users\\me\\AppData\\Local\\Temp\\WER1.tmp.mdmp&#xA;C:\\Users\\me\\AppData\\Local\\Temp\\WER2.tmp.xml</Data><Data>C:\\ProgramData\\Microsoft\\Windows\\WER\\ReportArchive\\AppCrash_demo.exe_1</Data></EventData></Event>\
<Event xmlns='x'><System><Provider Name='.NET Runtime'/><EventID>1026</EventID><TimeCreated SystemTime='2026-12-12T17:00:00Z'/></System><EventData><Data>Application: tool.exe&#xD;&#xA;CoreCLR Version: 8.0&#xD;&#xA;Description: The process was terminated due to an unhandled exception.&#xD;&#xA;Exception Info: System.NullReferenceException: Object reference not set&#xD;&#xA;   at Tool.Program.Run(System.String)&#xD;&#xA;   at Tool.Program.Main(System.String[])</Data></EventData></Event>";

    #[test]
    fn parses_named_positional_wer_and_dotnet_events() {
        let events = parse_events(EVENTS);
        assert_eq!(events.len(), 4);
        let e = &events[0];
        assert_eq!(e.time, "2026-12-12T16:55:59Z");
        assert_eq!(e.app, "demo.exe");
        assert_eq!(e.module.as_deref(), Some("game.dll"));
        assert_eq!(e.exception_code, Some(0xC000_0005));
        assert_eq!(e.offset, Some(0x1a2b3c));
        assert_eq!(e.signature().unwrap().key(), "game.dll+0x1a2b3c:c0000005");
        assert!(
            e.line()
                .contains("game.dll+0x1a2b3c c0000005 EXCEPTION_ACCESS_VIOLATION")
        );

        let p = &events[1];
        assert_eq!(p.app, "other.exe");
        assert_eq!(p.module.as_deref(), Some("ntdll.dll"));
        assert_eq!(p.exception_code, Some(0xC000_0374));
        assert_eq!(p.app_path.as_deref(), Some("C:\\Other\\other.exe"));

        let w = &events[2];
        assert_eq!(w.kind.as_deref(), Some("APPCRASH"));
        assert_eq!(w.app, "demo.exe");
        assert_eq!(w.offset, Some(0x1a2b3c));
        assert_eq!(w.files.len(), 2);
        assert!(w.files[0].ends_with("WER1.tmp.mdmp"));

        let n = &events[3];
        assert_eq!(n.app, "tool.exe");
        assert!(
            n.kind
                .as_deref()
                .unwrap()
                .starts_with("System.NullReferenceException")
        );
        assert!(n.detail.as_deref().unwrap().contains("Tool.Program.Run"));
        assert!(n.signature().is_none());
    }

    #[test]
    fn reads_wer_reports_and_dump_folders() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("AppCrash_demo.exe_abc");
        std::fs::create_dir(&report).unwrap();
        let text = "Version=1\r\nEventType=APPCRASH\r\nSig[0].Name=Application Name\r\nSig[0].Value=demo.exe\r\nSig[3].Name=Fault Module Name\r\nSig[3].Value=game.dll\r\nSig[6].Name=Exception Code\r\nSig[6].Value=c0000005\r\nSig[7].Name=Exception Offset\r\nSig[7].Value=00000000001a2b3c\r\n";
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
        std::fs::write(report.join("Report.wer"), utf16).unwrap();
        std::fs::write(report.join("memory.hdmp"), b"MDMP").unwrap();
        std::fs::write(dir.path().join("demo.exe.4242.dmp"), b"MDMP").unwrap();
        std::fs::write(dir.path().join("readme.txt"), b"x").unwrap();
        let mut found = Vec::new();
        scan_dump_dir(dir.path(), &mut found);
        assert_eq!(found.len(), 2);
        let wer = found.iter().find(|d| d.kind.is_some()).unwrap();
        assert_eq!(wer.app.as_deref(), Some("demo.exe"));
        assert_eq!(wer.module.as_deref(), Some("game.dll"));
        assert_eq!(wer.exception_code, Some(0xC000_0005));
        assert_eq!(wer.offset, Some(0x1a2b3c));
        assert!(wer.dump.as_ref().unwrap().ends_with("memory.hdmp"));
        let plain = found.iter().find(|d| d.kind.is_none()).unwrap();
        assert_eq!(plain.app.as_deref(), Some("demo.exe"));
        assert!(plain.line().contains("demo.exe.4242.dmp"));
    }

    #[test]
    fn finds_error_lines_and_exit_codes_in_logs() {
        let dir = tempfile::tempdir().unwrap();
        let mut text = String::new();
        for i in 0..2000 {
            text.push_str(&format!("info: frame {i}\n"));
        }
        text.push_str("ERROR: texture missing\nWorker exited with code 3221225477\nNullReferenceException: Object reference\nProcess exit code: 0xC0000005\n");
        std::fs::write(dir.path().join("Player.log"), &text).unwrap();
        std::fs::write(dir.path().join("notes.md"), "error").unwrap();
        let query = LogQuery {
            events: false,
            dumps: false,
            dirs: vec![dir.path().to_path_buf()],
            ..LogQuery::default()
        };
        let logs = collect(&query, &[]);
        assert_eq!(logs.logs.len(), 1);
        let log = &logs.logs[0];
        assert_eq!(log.lines.len(), 4);
        assert!(log.lines[0].contains("texture missing"));
        assert_eq!(log.exit_codes, vec!["3221225477", "0xc0000005"]);
        assert!(logs.notes.is_empty());
        assert!(log.managed.groups.is_empty());
        assert!(!log.tail_only);
    }

    #[test]
    fn a_long_log_gives_its_last_exceptions_and_the_game_named_at_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("GameAssembly.dll");
        std::fs::write(&library, b"MZ").unwrap();
        let data = dir.path().join("Game_Data/data.unity3d");
        let mut text = format!("Loading player data from {}\n", data.display());
        let stack = "FooException: x\n  at Game.A.B () [0x0] in <0>:0 \n\n";
        text.push_str(stack);
        while text.len() < 2 * LOG_TAIL as usize {
            text.push_str("info: frame\n");
        }
        text.push_str(stack);
        let path = dir.path().join("Player.log");
        std::fs::write(&path, &text).unwrap();
        let (end, cut) = tail(&path);
        assert!(cut);
        let managed = managed_log_in(&path, &end, cut);
        assert_eq!(managed.groups.len(), 1);
        assert_eq!(managed.groups[0].count, 1);
        assert!(!managed.runtime.mono);
        assert_eq!(managed.runtime.library, Some(library));
    }
}
