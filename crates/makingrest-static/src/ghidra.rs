//! Ghidra headless wrapper and export parsing. One persistent, versioned project is
//! cached per binary SHA-256 so a second function decompile or xref query reuses the
//! analyzed program instead of importing it again.

use crate::jobs::{self, Flights, ProcessGate};
use crate::process::{ProcessErrorKind, run_captured_with};
use makingrest_wbcore::{BinaryId, TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn never_cancel() -> bool {
    false
}

fn cancelled() -> TypedFailure {
    backend_failure(
        "Ghidra analysis was cancelled",
        "retry the operation when ready",
    )
}

fn check_cancel(cancel: &dyn Fn() -> bool) -> WbResult<()> {
    if cancel() { Err(cancelled()) } else { Ok(()) }
}

/// Its own limit of 2 GB is not enough for a program of 20 MB on Unreal Engine.
const DEFAULT_HEAP: &str = "8G";
/// The variables that set another limit.
const HEAP_VARIABLES: [&str; 2] = ["GHIDRA_HEADLESS_MAXMEM", "GHIDRA_MAXMEM"];
/// What a Ghidra process needs for a small program, where up to 2.8 GB was seen, and for each
/// byte of a larger one. Few come near their limit, and to keep all of it free for each would
/// let only one run.
const BASE_MEMORY: u64 = 3 << 30;
const MEMORY_PER_BYTE: u64 = 128;
/// The error code of a Ghidra process that took too long.
const TIMED_OUT: &str = "GhidraTimedOut";
/// How much of the log of such a process its error shows.
const LOG_TAIL_LINES: usize = 15;
const LOG_TAIL_BYTES: usize = 2000;

/// The gate that all Ghidra processes of this process go through, whatever their session.
static GHIDRA_GATE: LazyLock<ProcessGate> = LazyLock::new(|| {
    let most = std::env::var("MAKINGREST_GHIDRA_PROCESSES")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or_else(default_processes);
    ProcessGate::new(most, jobs::available_memory)
});

/// How many Ghidra processes may run at once when `MAKINGREST_GHIDRA_PROCESSES` is not set.
/// Fewer do when there is not the memory for them.
fn default_processes() -> usize {
    std::thread::available_parallelism().map_or(2, |cores| cores.get().clamp(2, 4))
}

/// The memory to have free for a run on a program of `size` bytes with this heap limit.
fn memory_need(size: u64, heap: u64) -> u64 {
    size.saturating_mul(MEMORY_PER_BYTE)
        .saturating_add(BASE_MEMORY)
        .min(heap)
}

/// The size of the program that a run with these arguments works on.
fn program_size(work: &Path, args: &[String]) -> u64 {
    match args {
        [import, binary, ..] if import == "-import" => {
            std::fs::metadata(binary).map_or(0, |file| file.len())
        }
        _ => read_meta(work).map_or(0, |meta| meta.binary_len),
    }
}

/// What a request computes. Two that are equal have the same answer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Job {
    /// The cache folder of the binary, which is named by its SHA-256.
    work: PathBuf,
    /// The id of the IL2CPP metadata the answer has to include.
    metadata: Option<String>,
    view: View,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum View {
    Index,
    /// Pseudocode, callees, and callers of the function at an address.
    Function(u64),
    /// References to these addresses, in this order.
    Xrefs(Vec<u64>),
}

static INDEXES: Flights<Job, Arc<GhidraIndex>> = Flights::new();
static FUNCTIONS: Flights<Job, GhidraFunction> = Flights::new();
static XREFS: Flights<Job, Vec<XrefRow>> = Flights::new();

/// The bytes a Java memory limit such as `8G` or `4096m` stands for.
fn parse_heap(limit: &str) -> Option<u64> {
    let limit = limit.trim().to_ascii_lowercase();
    let digits = limit.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match &limit[digits.len()..] {
        "" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        "t" => 40,
        _ => return None,
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// The last lines of what a process wrote, without the empty ones.
fn log_tail(text: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0;
    for line in text.lines().rev().map(str::trim_end) {
        if line.is_empty() {
            continue;
        }
        bytes += line.len() + 1;
        if kept.len() == LOG_TAIL_LINES || (bytes > LOG_TAIL_BYTES && !kept.is_empty()) {
            break;
        }
        // One line alone can be longer than all that is shown.
        let from = line.ceil_char_boundary(line.len().saturating_sub(LOG_TAIL_BYTES));
        kept.push(&line[from..]);
    }
    kept.reverse();
    kept.join("\n")
}

/// Bump when the cached project layout or scripts change incompatibly, together with the
/// version `ExportFunctions.java` writes.
pub const GHIDRA_CACHE_VERSION: u32 = 13;
/// The oldest cache whose Ghidra project is still good: only what the export script adds
/// about classes and names is missing, so running it again brings it up to date without a
/// new analysis.
const OLDEST_REUSABLE_PROJECT: u32 = 2;
/// Tells `ExportFunctions.java` to add what RTTI proves about classes: names, fields, and
/// targets of virtual calls, and to name other functions by what they provably are. Only
/// runs that save the project pass it.
const NAME_METHODS: &str = "name-methods";
/// Most functions kept in one index. The script stops at fewer unless the program is an
/// IL2CPP game, which has all of its libraries in one module.
pub const FUNCTION_INDEX_CAP: usize = 250_000;

/// Where the metadata of an IL2CPP game is kept for the native module with this hash. When
/// the file is there, the module's Ghidra project gets what it says.
pub fn il2cpp_metadata_path(cache_dir: &Path, sha: &str) -> PathBuf {
    cache_dir.join("il2cpp").join(format!("{sha}.tsv"))
}

/// The first line of the metadata file, which has an id of its content.
fn metadata_id(path: &Path) -> Option<String> {
    use std::io::BufRead;
    let mut line = String::new();
    let file = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    Some(line.trim().to_string()).filter(|line| !line.is_empty())
}

/// The names of functions in the IL2CPP metadata imported into `cache_dir` for a binary, by
/// address, such as `Game::Player::Hit`. A function that several methods share has none. This
/// needs no Ghidra.
pub fn il2cpp_names(cache_dir: &Path, binary: &Path) -> std::collections::HashMap<u64, String> {
    let text = BinaryId::of_file(binary)
        .and_then(|id| std::fs::read_to_string(il2cpp_metadata_path(cache_dir, &id.0)))
        .unwrap_or_default();
    let named = |line: &str| {
        let mut parts = line.split('\t');
        if !matches!(parts.next()?, "M" | "N") {
            return None;
        }
        let rva = u64::from_str_radix(parts.next()?, 16).ok()?;
        let scope = parts.next()?.replace('\u{1f}', "::");
        let name = parts.next()?;
        Some((rva, format!("{scope}::{name}")))
    };
    text.lines().filter_map(named).collect()
}

/// Typed marker for an RVA with no function in the Ghidra export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoFunctionAtRva {
    pub rva: u64,
}

impl NoFunctionAtRva {
    pub fn failure(&self) -> TypedFailure {
        TypedFailure::new(
            "NoFunctionAtRva",
            format!("Ghidra has no function starting at rva 0x{:x}", self.rva),
            "check the RVA with `re_inspect` sections or disassemble around it first",
        )
    }
}

/// One function exported by the Ghidra scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhidraFunction {
    pub name: String,
    pub entry_rva: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_rva: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pseudo_c: Option<String>,
    #[serde(default)]
    pub callees: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callee_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caller_names: Vec<String>,
    #[serde(default)]
    pub xrefs: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

/// The function index written once per analyzed binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhidraIndex {
    pub cache_version: u32,
    pub functions: Vec<GhidraFunction>,
}

impl GhidraIndex {
    /// The function starting exactly at `rva`.
    pub fn exact(&self, rva: u64) -> Option<&GhidraFunction> {
        self.functions.iter().find(|f| f.entry_rva == rva)
    }

    /// The function containing `rva` (entry <= rva < end).
    pub fn containing(&self, rva: u64) -> Option<&GhidraFunction> {
        self.functions
            .iter()
            .find(|f| f.entry_rva <= rva && f.end_rva.is_some_and(|end| rva < end))
            .or_else(|| self.exact(rva))
    }

    /// First function by name (case-insensitive), exact match preferred.
    pub fn by_name(&self, name: &str) -> Option<&GhidraFunction> {
        self.functions.iter().find(|f| f.name == name).or_else(|| {
            self.functions
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
        })
    }
}

/// One reference row from the batch xref export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XrefRow {
    pub from_rva: u64,
    pub to_rva: u64,
    pub kind: String,
}

/// Paths for running Ghidra headless from the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhidraTool {
    pub headless: PathBuf,
    pub java_home: Option<PathBuf>,
    pub script_dir: PathBuf,
}

/// Analysis counters exposed to the toolpack's stats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GhidraCounters {
    pub analysis_runs: u32,
    pub cache_hits: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    cache_version: u32,
    program: String,
    sha256: String,
    binary_len: u64,
    imported_at: u64,
    /// The id of the IL2CPP metadata the project has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    il2cpp: Option<String>,
}

fn backend_failure(message: impl Into<String>, fix: &str) -> TypedFailure {
    TypedFailure::new("GhidraFailed", message, fix)
}

fn parse_rva_value(v: &serde_json::Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        v.as_str()
            .and_then(|s| s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")))
            .and_then(|h| u64::from_str_radix(h, 16).ok())
    })
}

fn number_list(item: &serde_json::Value, key: &str) -> Vec<u64> {
    item.get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(parse_rva_value).collect())
        .unwrap_or_default()
}

fn string_list(item: &serde_json::Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_function_item(item: &serde_json::Value) -> GhidraFunction {
    let name = item
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("FUN_unknown")
        .to_string();
    let entry = item
        .get("entry_rva")
        .or_else(|| item.get("rva"))
        .or_else(|| item.get("address"))
        .and_then(parse_rva_value)
        .unwrap_or(0);
    let end_rva = item
        .get("end_rva")
        .and_then(parse_rva_value)
        .filter(|end| *end > entry);
    let pseudo_c = item
        .get("pseudo_c")
        .or_else(|| item.get("body"))
        .or_else(|| item.get("code"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let signature = item
        .get("signature")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let callers = number_list(item, "callers");
    let xrefs = number_list(item, "xrefs")
        .into_iter()
        .chain(callers.iter().copied())
        .collect();
    GhidraFunction {
        name,
        entry_rva: entry,
        end_rva,
        signature,
        pseudo_c,
        callees: number_list(item, "callees")
            .into_iter()
            .chain(number_list(item, "calls"))
            .collect(),
        callers,
        callee_names: string_list(item, "callee_names"),
        caller_names: string_list(item, "caller_names"),
        xrefs,
        raw: Some(item.clone()),
    }
}

/// Parses an export JSON: `{ "functions": [ {name, entry_rva, body, callees, xrefs} ] }`
/// or a single function object.
pub fn export_all(text: &str) -> WbResult<Vec<GhidraFunction>> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        backend_failure(
            format!("Ghidra export is not valid JSON: {e}"),
            "re-run `makingrest-wb static decompile` with the bundled Ghidra scripts",
        )
    })?;
    let list = match value.get("functions") {
        Some(serde_json::Value::Array(items)) => items.clone(),
        _ if value.get("entry_rva").is_some() || value.get("address").is_some() => vec![value],
        _ => Vec::new(),
    };
    Ok(list.iter().map(parse_function_item).collect())
}

/// Parses the sorted function index written by `ExportFunctions.java`.
pub fn parse_index(text: &str) -> WbResult<GhidraIndex> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        backend_failure(
            format!("Ghidra function index is not valid JSON: {e}"),
            "delete the binary's cache folder and retry",
        )
    })?;
    let cache_version = value
        .get("cache_version")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let items = value
        .get("functions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            backend_failure(
                "Ghidra function index has no `functions` array",
                "delete the binary's cache folder and retry",
            )
        })?;
    let mut functions: Vec<GhidraFunction> = items.iter().map(parse_function_item).collect();
    functions.sort_by_key(|f| f.entry_rva);
    functions.truncate(FUNCTION_INDEX_CAP);
    Ok(GhidraIndex {
        cache_version,
        functions,
    })
}

/// Finds the function at `rva` in an export.
pub fn parse_export(text: &str, rva: u64) -> WbResult<GhidraFunction> {
    let functions = export_all(text)?;
    functions
        .into_iter()
        .find(|f| {
            f.entry_rva == rva || (f.entry_rva < rva && f.end_rva.is_some_and(|end| rva < end))
        })
        .ok_or_else(|| NoFunctionAtRva { rva }.failure())
}

/// Parses a batch xref export.
pub fn parse_xrefs_batch(text: &str) -> WbResult<Vec<XrefRow>> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        backend_failure(
            format!("Ghidra xref export is not valid JSON: {e}"),
            "re-run the export",
        )
    })?;
    let mut out = Vec::new();
    if let Some(items) = value.get("xrefs").and_then(|v| v.as_array()) {
        for item in items {
            let from = item.get("from_rva").and_then(parse_rva_value).unwrap_or(0);
            let to = item.get("to_rva").and_then(parse_rva_value).unwrap_or(0);
            let kind = item
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("reference")
                .to_string();
            if from != 0 || to != 0 {
                out.push(XrefRow {
                    from_rva: from,
                    to_rva: to,
                    kind,
                });
            }
        }
    }
    out.sort_by_key(|x| (x.to_rva, x.from_rva));
    out.dedup_by_key(|x| (x.to_rva, x.from_rva));
    Ok(out)
}

/// Xrefs to `target_rva` from a Ghidra export.
pub fn parse_xrefs(text: &str, target_rva: u64) -> WbResult<Vec<u64>> {
    let mut out: Vec<u64> = parse_xrefs_batch(text)?
        .into_iter()
        .filter(|x| x.to_rva == target_rva)
        .map(|x| x.from_rva)
        .collect();
    for f in export_all(text)? {
        if f.xrefs.contains(&target_rva) {
            out.push(f.entry_rva);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// A lock directory with a RAII release.
struct DirLock {
    path: PathBuf,
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn acquire_lock(path: &Path, timeout: Duration, cancel: &dyn Fn() -> bool) -> WbResult<DirLock> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            backend_failure(
                format!("could not create cache {}: {e}", parent.display()),
                "check that the cache folder is writable",
            )
        })?;
    }
    let start = Instant::now();
    loop {
        check_cancel(cancel)?;
        match std::fs::create_dir(path) {
            Ok(()) => {
                return Ok(DirLock {
                    path: path.to_path_buf(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if start.elapsed() > timeout {
                    return Err(backend_failure(
                        format!(
                            "timed out waiting for the Ghidra cache lock at {}",
                            path.display()
                        ),
                        "another analysis is still using this binary; wait and retry, or delete the lock folder",
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(backend_failure(
                    format!(
                        "could not take the Ghidra cache lock at {}: {e}",
                        path.display()
                    ),
                    "check that the cache folder is writable",
                ));
            }
        }
    }
}

fn read_only_incompatibility(log: &str) -> bool {
    let lower = log.to_ascii_lowercase();
    let names_option = lower.contains("readonly") || lower.contains("read only");
    let rejected = [
        "unknown option",
        "unrecognized option",
        "invalid option",
        "incompatible option",
        "conflicting option",
        "not supported",
        "cannot be used",
        "can't be used",
    ]
    .iter()
    .any(|message| lower.contains(message));
    names_option && rejected
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The metadata of a cache of any version.
fn read_meta(work: &Path) -> Option<CacheMeta> {
    let text = std::fs::read_to_string(work.join("meta.json")).ok()?;
    let meta: CacheMeta = serde_json::from_str(&text).ok()?;
    (!meta.program.is_empty()).then_some(meta)
}

fn write_meta(work: &Path, meta: &CacheMeta) -> WbResult<()> {
    let meta_json = serde_json::to_string_pretty(meta).map_err(|e| {
        backend_failure(
            format!("could not encode cache metadata: {e}"),
            "report this as a bug",
        )
    })?;
    std::fs::write(work.join("meta.json"), meta_json + "\n").map_err(|e| {
        backend_failure(
            format!("could not write cache metadata: {e}"),
            "check that the cache folder is writable",
        )
    })
}

/// Removes files named like an address. Before version 3 the Windows launcher split the
/// xref target list, and the export went to a file named after the second target.
fn remove_stray_exports(work: &Path) {
    for entry in std::fs::read_dir(work).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let stray = name
            .to_str()
            .and_then(|n| n.strip_prefix("0x"))
            .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        if stray && entry.path().is_file() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn read_index(path: &Path) -> Option<GhidraIndex> {
    let text = std::fs::read_to_string(path).ok()?;
    let index = parse_index(&text).ok()?;
    (index.cache_version == GHIDRA_CACHE_VERSION).then_some(index)
}

fn cache_work_dir(cache_dir: &Path, sha: &str) -> PathBuf {
    let cache_dir = if cache_dir.is_absolute() {
        cache_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(cache_dir)
    };
    cache_dir.join("ghidra-v2").join(sha)
}

/// The Ghidra scripts in a folder and what is in them, by name.
fn read_scripts(dir: &Path) -> std::io::Result<Vec<(String, Vec<u8>)>> {
    let mut scripts = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "java")
            && let Some(name) = path.file_name()
        {
            let name = name.to_string_lossy().into_owned();
            scripts.push((name, std::fs::read(&path)?));
        }
    }
    scripts.sort();
    Ok(scripts)
}

/// The folder Ghidra runs the scripts in `source` from: a copy named by what is in them.
///
/// Ghidra keeps the classes it compiles by the path of the script folder, and compiles a
/// script again only when its file is newer than its class. An installer keeps the dates of
/// the files, so after an upgrade the scripts of the version before could go on running.
/// Other scripts get another folder here, and the same ones the same, with their classes.
fn current_scripts(source: &Path, cache_dir: &Path) -> std::io::Result<PathBuf> {
    let scripts = read_scripts(source)?;
    let mut hash = Sha256::new();
    for (name, text) in &scripts {
        for part in [name.as_bytes(), text] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
    }
    let id: String = hash.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let root = cache_dir.join("ghidra-scripts");
    let dir = root.join(&id);
    let is_current = || read_scripts(&dir).is_ok_and(|copy| copy == scripts);
    if is_current() {
        return Ok(dir);
    }
    // Another process may be here too, so the folder appears with everything in it.
    static COPIES: AtomicU32 = AtomicU32::new(0);
    let copy = COPIES.fetch_add(1, Ordering::Relaxed);
    let staged = root.join(format!("{id}-{}-{copy}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged)?;
    for (name, text) in &scripts {
        // Not a file copy, which would keep the date.
        std::fs::write(staged.join(name), text)?;
    }
    let mut moved = std::fs::rename(&staged, &dir);
    if moved.is_err() && !is_current() {
        let _ = std::fs::remove_dir_all(&dir);
        moved = std::fs::rename(&staged, &dir);
    }
    if moved.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
        if !is_current() {
            moved?;
        }
    }
    Ok(dir)
}

/// A persistent Ghidra session for one cache folder.
#[derive(Debug)]
pub struct GhidraSession {
    tool: GhidraTool,
    cache_dir: PathBuf,
    open_timeout: Duration,
    call_timeout: Duration,
    decompile_timeout: Duration,
    counters: Mutex<GhidraCounters>,
}

impl GhidraSession {
    pub fn new(
        tool: GhidraTool,
        cache_dir: impl Into<PathBuf>,
        open_timeout: Duration,
        call_timeout: Duration,
        decompile_timeout: Duration,
    ) -> Self {
        Self {
            tool,
            cache_dir: cache_dir.into(),
            open_timeout,
            call_timeout,
            decompile_timeout,
            counters: Mutex::new(GhidraCounters::default()),
        }
    }

    pub fn tool(&self) -> &GhidraTool {
        &self.tool
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn counters(&self) -> GhidraCounters {
        *self.counters.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn count(&self, run: bool) {
        let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        if run {
            c.analysis_runs += 1;
        } else {
            c.cache_hits += 1;
        }
    }

    fn sha(binary: &Path) -> WbResult<String> {
        BinaryId::of_file(binary).map(|id| id.0).map_err(|e| {
            backend_failure(
                format!("could not hash {}: {e}", binary.display()),
                "check file permissions",
            )
        })
    }

    /// Answers a request from what is `cached`, or with what `make` computes. Equal requests
    /// made meanwhile wait for that one answer, and others for the same binary take turns.
    fn answer<T: Clone>(
        &self,
        flights: &Flights<Job, T>,
        binary: &Path,
        view: View,
        cancel: &dyn Fn() -> bool,
        cached: impl Fn(&Path) -> Option<T>,
        make: impl FnOnce(&Path, &str) -> WbResult<T>,
    ) -> WbResult<T> {
        if !self.tool.headless.is_file() {
            return Err(backend_failure(
                format!(
                    "Ghidra headless was not found at {}",
                    self.tool.headless.display()
                ),
                "run `makingrest-wb payload verify ghidra`, or reinstall MakingRest",
            ));
        }
        check_cancel(cancel)?;
        let sha = Self::sha(binary)?;
        let work = cache_work_dir(&self.cache_dir, &sha);
        // This does not wait for whatever else is being done with the binary.
        if self.is_current(&work, &sha)
            && let Some(answer) = cached(&work)
        {
            self.count(false);
            return Ok(answer);
        }
        let job = Job {
            work: work.clone(),
            metadata: self.il2cpp_metadata(&sha).map(|(_, id)| id),
            view,
        };
        let (answer, shared) = flights.run(
            job,
            cancel,
            || Err(cancelled()),
            || {
                // Only another process can hold the lock for longer than its timeout then.
                let turn = jobs::turn(&work);
                let _turn = turn.enter(0, cancel).ok_or_else(cancelled)?;
                let timeout = self.open_timeout.max(Duration::from_secs(5));
                let _lock = acquire_lock(&work.join("lock"), timeout, cancel)?;
                make(&work, &sha)
            },
        );
        if shared && answer.is_ok() {
            self.count(false);
        }
        answer
    }

    /// Whether the cache of a binary is complete and of this version, so that what is in it
    /// can be used.
    fn is_current(&self, work: &Path, sha: &str) -> bool {
        read_meta(work).is_some_and(|meta| meta.cache_version == GHIDRA_CACHE_VERSION)
            && !self.lacks_metadata(work, sha)
    }

    /// The IL2CPP metadata there is for a binary, and its id.
    fn il2cpp_metadata(&self, sha: &str) -> Option<(PathBuf, String)> {
        let path = il2cpp_metadata_path(&self.cache_dir, sha);
        let path = std::path::absolute(&path).unwrap_or(path);
        let id = metadata_id(&path)?;
        Some((path, id))
    }

    /// Whether metadata was imported that the project does not have yet, so that what is
    /// cached has names from before.
    fn lacks_metadata(&self, work: &Path, sha: &str) -> bool {
        self.il2cpp_metadata(sha)
            .is_some_and(|(_, id)| read_meta(work).is_none_or(|meta| meta.il2cpp != Some(id)))
    }

    fn current_index(&self, work: &Path, sha: &str) -> Option<GhidraIndex> {
        if self.lacks_metadata(work, sha) {
            return None;
        }
        read_index(&work.join("functions.json"))
    }

    /// What came of the IL2CPP metadata in the project of a binary, or none when there was
    /// none to put in.
    pub fn il2cpp_result(&self, binary: &Path) -> Option<serde_json::Value> {
        let work = cache_work_dir(&self.cache_dir, &Self::sha(binary).ok()?);
        serde_json::from_str(&std::fs::read_to_string(work.join("il2cpp.json")).ok()?).ok()
    }

    /// The addresses of the methods with this name in the IL2CPP metadata of a binary, with
    /// their declarations. It also has methods that share a function, which the index
    /// cannot name.
    pub fn il2cpp_methods(&self, binary: &Path, name: &str) -> Vec<(u64, String)> {
        let Some((path, _)) = Self::sha(binary)
            .ok()
            .and_then(|s| self.il2cpp_metadata(&s))
        else {
            return Vec::new();
        };
        let name = name.replace("$$", ".").replace("::", ".");
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut found = Vec::new();
        for line in text.lines() {
            let Some((rva, method)) = line
                .strip_prefix("D\t")
                .and_then(|line| line.split_once('\t'))
            else {
                continue;
            };
            // Without its parameters, and perhaps without its namespace or class.
            let is_meant = method
                .strip_prefix(&name)
                .is_some_and(|rest| rest.starts_with('('))
                || method.match_indices(&name).any(|(at, _)| {
                    method[..at].ends_with('.')
                        && method[at + name.len()..].starts_with('(')
                        && !method[..at].contains('(')
                })
                || method == name;
            if is_meant && let Ok(rva) = u64::from_str_radix(rva, 16) {
                found.push((rva, method.to_string()));
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Brings a cache from an older version up to date in place. `Ok(false)` means its
    /// project cannot be used and the binary has to be imported again.
    fn upgrade_project_locked(
        &self,
        work: &Path,
        sha: &str,
        mut meta: CacheMeta,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<bool> {
        // The first two hold the old names, and resolved virtual calls add xrefs. The
        // metadata keeps its old version until the end, so a stopped upgrade starts over.
        let index_path = work.join("functions.json");
        let _ = std::fs::remove_file(&index_path);
        let _ = std::fs::remove_dir_all(work.join("functions"));
        let _ = std::fs::remove_dir_all(work.join("xrefs"));
        remove_stray_exports(work);
        let mut args = [
            "-process",
            &meta.program,
            "-noanalysis",
            "-postScript",
            "ExportFunctions.java",
            &index_path.to_string_lossy(),
            NAME_METHODS,
        ]
        .map(str::to_string)
        .to_vec();
        let metadata = self.il2cpp_metadata(sha);
        args.extend(
            metadata
                .iter()
                .map(|(path, _)| path.to_string_lossy().into_owned()),
        );
        if let Err(e) = self.run_headless(work, &args, self.open_timeout, cancel) {
            // An import takes longer than this did, so it cannot help after a timeout. Nor
            // can it when the project is current and only the IL2CPP metadata is new.
            let is_current = meta.cache_version == GHIDRA_CACHE_VERSION;
            return if cancel() || is_current || e.code == TIMED_OUT {
                Err(e)
            } else {
                Ok(false)
            };
        }
        if !index_path.is_file() {
            return Ok(false);
        }
        if read_index(&index_path).is_none() {
            return Err(backend_failure(
                format!(
                    "ExportFunctions.java did not write a version {GHIDRA_CACHE_VERSION} function index"
                ),
                "the Ghidra scripts are from another MakingRest version; reinstall MakingRest",
            ));
        }
        meta.cache_version = GHIDRA_CACHE_VERSION;
        meta.il2cpp = metadata.map(|(_, id)| id);
        write_meta(work, &meta)?;
        self.count(true);
        Ok(true)
    }

    /// Ensures the persistent project exists and is current, importing or upgrading it
    /// once when needed.
    fn ensure_project_locked(
        &self,
        binary: &Path,
        work: &Path,
        sha: &str,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<String> {
        if let Some(meta) = read_meta(work)
            && work.join("project").is_dir()
        {
            let program = meta.program.clone();
            if meta.cache_version == GHIDRA_CACHE_VERSION && !self.lacks_metadata(work, sha) {
                return Ok(program);
            }
            if (OLDEST_REUSABLE_PROJECT..=GHIDRA_CACHE_VERSION).contains(&meta.cache_version)
                && self.upgrade_project_locked(work, sha, meta, cancel)?
            {
                return Ok(program);
            }
        }
        let program = binary
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "program.exe".into());
        // A stale or partial cache is removed before one fresh import.
        for entry in [
            "project",
            "functions.json",
            "functions",
            "xrefs",
            "meta.json",
        ] {
            let path = work.join(entry);
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        std::fs::create_dir_all(work).map_err(|e| {
            backend_failure(
                format!("could not create cache {}: {e}", work.display()),
                "check that the cache folder is writable",
            )
        })?;
        std::fs::create_dir_all(work.join("project")).map_err(|e| {
            backend_failure(
                format!("could not create Ghidra project folder: {e}"),
                "check that the cache folder is writable",
            )
        })?;
        let functions = work.join("functions.json");
        let metadata = self.il2cpp_metadata(sha);
        let mut args = vec![
            "-import".to_string(),
            binary.to_string_lossy().into_owned(),
            "-preScript".to_string(),
            "SelectSignatures.java".to_string(),
            "-postScript".to_string(),
            "ExportFunctions.java".to_string(),
            functions.to_string_lossy().into_owned(),
            NAME_METHODS.to_string(),
        ];
        args.extend(
            metadata
                .iter()
                .map(|(path, _)| path.to_string_lossy().into_owned()),
        );
        self.run_headless(work, &args, self.open_timeout, cancel)?;
        let meta = CacheMeta {
            cache_version: GHIDRA_CACHE_VERSION,
            program: program.clone(),
            sha256: sha.to_string(),
            binary_len: std::fs::metadata(binary).map(|m| m.len()).unwrap_or(0),
            imported_at: now_secs(),
            il2cpp: metadata.map(|(_, id)| id),
        };
        write_meta(work, &meta)?;
        self.count(true);
        Ok(program)
    }

    /// Runs one script against an already imported project.
    fn run_process_script(
        &self,
        work: &Path,
        program: &str,
        script: &str,
        script_args: &[String],
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<()> {
        let mut args = vec![
            "-process".to_string(),
            program.to_string(),
            "-noanalysis".to_string(),
            "-readOnly".to_string(),
            "-postScript".to_string(),
            script.to_string(),
        ];
        args.extend(script_args.iter().cloned());
        match self.run_headless(work, &args, timeout, cancel) {
            Ok(()) => Ok(()),
            Err(first) => {
                // Only a command-line incompatibility justifies a retry. In particular,
                // timeouts, cancellations, and script failures must not multiply latency.
                let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap_or_default();
                if cancel() || first.code == TIMED_OUT || !read_only_incompatibility(&log) {
                    return Err(first);
                }
                let mut retry = args;
                retry.retain(|a| a != "-readOnly");
                self.run_headless(work, &retry, timeout, cancel)
                    .map_err(|second| {
                        backend_failure(
                            format!(
                                "{}; retry without -readOnly: {}",
                                first.message, second.message
                            ),
                            "inspect the Ghidra log in the binary's cache folder",
                        )
                    })
            }
        }
    }

    /// The function index if it is already on disk, without importing or analyzing.
    pub fn cached_index(&self, binary: &Path) -> Option<GhidraIndex> {
        let sha = Self::sha(binary).ok()?;
        let work = cache_work_dir(&self.cache_dir, &sha);
        self.current_index(&work, &sha)
    }

    /// The function index, importing/analyzing the binary on first use.
    pub fn ensure_index(&self, binary: &Path) -> WbResult<GhidraIndex> {
        self.ensure_index_with_cancel(binary, &never_cancel)
    }

    pub fn ensure_index_with_cancel(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<GhidraIndex> {
        self.answer(
            &INDEXES,
            binary,
            View::Index,
            cancel,
            |work| read_index(&work.join("functions.json")).map(Arc::new),
            |work, sha| self.make_index(binary, work, sha, cancel).map(Arc::new),
        )
        .map(Arc::unwrap_or_clone)
    }

    fn make_index(
        &self,
        binary: &Path,
        work: &Path,
        sha: &str,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<GhidraIndex> {
        let index_path = work.join("functions.json");
        if let Some(index) = self.current_index(work, sha) {
            self.count(false);
            return Ok(index);
        }
        let program = self.ensure_project_locked(binary, work, sha, cancel)?;
        let index = match read_index(&index_path) {
            Some(index) => index,
            None => {
                let args = vec![index_path.to_string_lossy().into_owned()];
                self.run_process_script(
                    work,
                    &program,
                    "ExportFunctions.java",
                    &args,
                    self.call_timeout,
                    cancel,
                )?;
                let text = std::fs::read_to_string(&index_path).map_err(|e| {
                    backend_failure(
                        format!(
                            "Ghidra did not write the function index {}: {e}",
                            index_path.display()
                        ),
                        "check payload/ghidra_scripts/makingrest/ExportFunctions.java and the log",
                    )
                })?;
                parse_index(&text)?
            }
        };
        if index.cache_version != GHIDRA_CACHE_VERSION {
            return Err(backend_failure(
                format!(
                    "Ghidra function index cache version {} does not match {}",
                    index.cache_version, GHIDRA_CACHE_VERSION
                ),
                "delete the binary's cache folder and retry",
            ));
        }
        Ok(index)
    }

    /// Decompiles the function at (or containing) `rva`, cached by function entry.
    pub fn decompile(&self, binary: &Path, rva: u64) -> WbResult<GhidraFunction> {
        self.decompile_with_cancel(binary, rva, &never_cancel)
    }

    pub fn decompile_with_cancel(
        &self,
        binary: &Path,
        rva: u64,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<GhidraFunction> {
        self.answer(
            &FUNCTIONS,
            binary,
            View::Function(rva),
            cancel,
            |work| cached_function(work, rva),
            |work, sha| self.make_function(binary, work, sha, rva, cancel),
        )
    }

    fn make_function(
        &self,
        binary: &Path,
        work: &Path,
        sha: &str,
        rva: u64,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<GhidraFunction> {
        // A request for another address in the function may have been before this one.
        if self.is_current(work, sha)
            && let Some(function) = cached_function(work, rva)
        {
            self.count(false);
            return Ok(function);
        }
        let program = self.ensure_project_locked(binary, work, sha, cancel)?;
        let out = work.join(format!("function-{rva:016x}.json"));
        let args = vec![format!("{rva:#x}"), out.to_string_lossy().into_owned()];
        self.run_process_script(
            work,
            &program,
            "ExportFunction.java",
            &args,
            self.decompile_timeout,
            cancel,
        )?;
        let text = std::fs::read_to_string(&out).map_err(|e| {
            backend_failure(
                format!("Ghidra did not write {}: {e}", out.display()),
                "check payload/ghidra_scripts/makingrest/ExportFunction.java and the log",
            )
        })?;
        let func = parse_export(&text, rva)?;
        let cache_file = work
            .join("functions")
            .join(format!("{:016x}.json", func.entry_rva));
        if let Some(parent) = cache_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&cache_file, &text);
        let _ = std::fs::remove_file(&out);
        self.count(true);
        Ok(func)
    }

    /// Batch xrefs for target RVAs, one Ghidra run for the missing targets.
    pub fn xrefs(&self, binary: &Path, targets: &[u64]) -> WbResult<Vec<XrefRow>> {
        self.xrefs_with_cancel(binary, targets, &never_cancel)
    }

    pub fn xrefs_with_cancel(
        &self,
        binary: &Path,
        targets: &[u64],
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<Vec<XrefRow>> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        self.answer(
            &XREFS,
            binary,
            View::Xrefs(targets.to_vec()),
            cancel,
            |work| {
                let (found, missing) = cached_xrefs(work, targets);
                missing.is_empty().then(|| merge_xrefs(found, targets))
            },
            |work, sha| self.make_xrefs(binary, work, sha, targets, cancel),
        )
    }

    fn make_xrefs(
        &self,
        binary: &Path,
        work: &Path,
        sha: &str,
        targets: &[u64],
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<Vec<XrefRow>> {
        if self.lacks_metadata(work, sha) {
            // Its functions can start elsewhere, so this clears what was cached.
            self.ensure_project_locked(binary, work, sha, cancel)?;
        }
        let (mut by_target, missing) = cached_xrefs(work, targets);
        if missing.is_empty() {
            self.count(false);
            return Ok(merge_xrefs(by_target, targets));
        }
        let program = self.ensure_project_locked(binary, work, sha, cancel)?;
        let out = work.join("xrefs-batch.json");
        let target_arg = missing
            .iter()
            .map(|rva| format!("{rva:#x}"))
            .collect::<Vec<_>>()
            // Not a comma, semicolon, or equals sign: batch files split arguments at them.
            .join(":");
        let args = vec![target_arg, out.to_string_lossy().into_owned()];
        self.run_process_script(
            work,
            &program,
            "ExportXrefs.java",
            &args,
            self.call_timeout,
            cancel,
        )?;
        let text = std::fs::read_to_string(&out).map_err(|e| {
            backend_failure(
                format!("Ghidra did not write {}: {e}", out.display()),
                "check payload/ghidra_scripts/makingrest/ExportXrefs.java and the log",
            )
        })?;
        let all = parse_xrefs_batch(&text)?;
        let xref_dir = work.join("xrefs");
        let _ = std::fs::create_dir_all(&xref_dir);
        for &target in &missing {
            let rows: Vec<XrefRow> = all.iter().filter(|r| r.to_rva == target).cloned().collect();
            if let Ok(encoded) = serde_json::to_string(&serde_json::json!({"xrefs": rows})) {
                let _ = std::fs::write(xref_dir.join(format!("{target:016x}.json")), encoded);
            }
            by_target.insert(target, rows);
        }
        let _ = std::fs::remove_file(&out);
        self.count(true);
        Ok(merge_xrefs(by_target, targets))
    }

    /// Runs `analyzeHeadless` with the given arguments; logs stdout/stderr beside the
    /// project.
    fn run_headless(
        &self,
        work: &Path,
        args: &[String],
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> WbResult<()> {
        let absolute = |path: &Path| {
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(path)
            }
        };
        let headless = absolute(&self.tool.headless);
        let scripts = &self.tool.script_dir;
        let script_dir = current_scripts(scripts, &absolute(&self.cache_dir)).map_err(|e| {
            backend_failure(
                format!(
                    "could not copy the Ghidra scripts from {}: {e}",
                    scripts.display()
                ),
                "check that the cache folder is writable, or reinstall MakingRest",
            )
        })?;
        let project = work.join("project");
        let mut full: Vec<String> = vec![
            project.to_string_lossy().into_owned(),
            "makingrest".to_string(),
        ];
        full.extend(args.iter().cloned());
        full.push("-scriptPath".into());
        full.push(script_dir.to_string_lossy().into_owned());

        let mut cmd = if cfg!(windows)
            && headless
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"))
        {
            let root = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            let mut c = Command::new(root.join("System32").join("cmd.exe"));
            c.arg("/C").arg(&headless).args(&full);
            c
        } else {
            let mut c = Command::new(&headless);
            c.args(&full);
            c
        };
        if let Some(java) = &self.tool.java_home {
            cmd.env("JAVA_HOME", java);
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut joined = std::ffi::OsString::from(java.join("bin"));
            joined.push(if cfg!(windows) { ";" } else { ":" });
            joined.push(path);
            cmd.env("PATH", joined);
        }
        let heap = HEAP_VARIABLES
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .unwrap_or_else(|| {
                cmd.env(HEAP_VARIABLES[0], DEFAULT_HEAP);
                DEFAULT_HEAP.into()
            });
        let need = memory_need(
            program_size(work, args),
            parse_heap(&heap).unwrap_or(8 << 30),
        );
        cmd.current_dir(work);
        let log_path = work.join("ghidra.log");
        let write_log = |exit: &str, stdout: &[u8], stderr: &[u8]| {
            let log = format!(
                "args: {}\nexit: {exit}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                full.join(" "),
                String::from_utf8_lossy(stdout),
                String::from_utf8_lossy(stderr)
            );
            let _ = std::fs::write(&log_path, log);
        };
        // The time it waits here is not part of its timeout.
        let slot = GHIDRA_GATE.enter(need, cancel).ok_or_else(cancelled)?;
        let _ = std::fs::remove_file(&log_path);
        let watch = |child: &Child| slot.watch(child);
        let output = run_captured_with(&mut cmd, timeout, cancel, "Ghidra headless", &watch);
        let output = output.map_err(|e| {
            if e.kind != ProcessErrorKind::Spawn {
                write_log(&e.message, &e.stdout, &e.stderr);
            }
            let fix = match e.kind {
                ProcessErrorKind::Timeout => {
                    let mut message = format!("{}; log: {}", e.message, log_path.display());
                    for (name, bytes) in [("output", &e.stdout), ("errors", &e.stderr)] {
                        let tail = log_tail(&String::from_utf8_lossy(bytes));
                        if !tail.is_empty() {
                            message += &format!("\nlast {name}:\n{tail}");
                        }
                    }
                    return TypedFailure::new(
                        TIMED_OUT,
                        message,
                        format!(
                            "raise [re] {}, or use `re_search`/`static disasm`",
                            timeout_setting(args)
                        ),
                    );
                }
                ProcessErrorKind::Spawn => {
                    "verify the bundled Ghidra and JDK with `makingrest-wb payload verify ghidra`"
                }
                ProcessErrorKind::Cancelled => "retry the operation when ready",
                ProcessErrorKind::Wait => "check the Ghidra log",
            };
            backend_failure(e.message, fix)
        })?;
        write_log(
            &format!("{:?}", output.status.code()),
            &output.stdout,
            &output.stderr,
        );
        if !output.status.success() {
            return Err(backend_failure(
                format!(
                    "Ghidra headless exited with {:?}; log: {}",
                    output.status.code(),
                    log_path.display()
                ),
                "inspect the log; the binary may be packed or the bundled JDK missing",
            ));
        }
        Ok(())
    }
}

/// The setting in `[re]` for how long a run with these arguments may take.
fn timeout_setting(args: &[String]) -> &'static str {
    let has = |name: &str| args.iter().any(|arg| arg == name);
    if has("-import") {
        "open_timeout_secs"
    } else if has("ExportFunction.java") {
        "decompile_timeout_secs"
    } else {
        "call_timeout_secs"
    }
}

/// The export of the function at or around `rva` in the cache folder of a binary.
fn cached_function(work: &Path, rva: u64) -> Option<GhidraFunction> {
    let read = |entry: u64| {
        let file = work.join("functions").join(format!("{entry:016x}.json"));
        parse_export(&std::fs::read_to_string(file).ok()?, rva).ok()
    };
    // The index of a large program takes long to read, and a start needs none.
    read(rva).or_else(|| {
        let entry = read_index(&work.join("functions.json"))?
            .containing(rva)?
            .entry_rva;
        (entry != rva).then(|| read(entry)).flatten()
    })
}

/// The references in the cache folder of a binary by target, and the targets it lacks.
fn cached_xrefs(
    work: &Path,
    targets: &[u64],
) -> (std::collections::BTreeMap<u64, Vec<XrefRow>>, Vec<u64>) {
    let mut by_target = std::collections::BTreeMap::new();
    let mut missing = Vec::new();
    for &target in targets {
        let file = work.join("xrefs").join(format!("{target:016x}.json"));
        let cached = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| parse_xrefs_batch(&text).ok());
        match cached {
            Some(rows) => {
                by_target.insert(target, rows);
            }
            None => missing.push(target),
        }
    }
    (by_target, missing)
}

fn merge_xrefs(
    mut by_target: std::collections::BTreeMap<u64, Vec<XrefRow>>,
    targets: &[u64],
) -> Vec<XrefRow> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for target in targets {
        if let Some(rows) = by_target.remove(target) {
            for row in rows {
                if seen.insert((row.to_rva, row.from_rva)) {
                    out.push(row);
                }
            }
        }
    }
    out
}

/// Runs `analyzeHeadless` to decompile the function at `rva`, reusing the persistent
/// project cache under `cache_dir/ghidra-v2/<binary sha256>/`.
pub fn run_decompile(
    tool: &GhidraTool,
    binary: &Path,
    cache_dir: &Path,
    rva: u64,
    timeout: Duration,
) -> WbResult<GhidraFunction> {
    let session = GhidraSession::new(tool.clone(), cache_dir, timeout, timeout, timeout);
    session.decompile(binary, rva)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::jobs::tests::wait_until;

    #[test]
    fn an_export_finds_the_function_and_xrefs() {
        let text = r#"{"functions":[
            {"name":"take_damage","entry_rva":4096,"end_rva":4200,"body":"void take_damage(int n) { health -= n; }","callees":[8192],"caller_names":["other"],"xrefs":[4352]},
            {"name":"other","entry_rva":4352,"end_rva":4400,"body":"void other() { take_damage(1); }","xrefs":[]}
        ],"xrefs":[{"from_rva":4352,"to_rva":4096,"kind":"call"}]}"#;
        let func = parse_export(text, 4096).unwrap();
        assert_eq!(func.name, "take_damage");
        let interior = parse_export(text, 4100).unwrap();
        assert_eq!(interior.entry_rva, 4096);
        assert_eq!(interior.name, "take_damage");
        assert_eq!(func.end_rva, Some(4200));
        assert!(func.pseudo_c.unwrap().contains("health -= n"));
        assert_eq!(func.callees, vec![8192]);
        assert_eq!(func.caller_names, vec!["other".to_string()]);
        let err = parse_export(text, 9999).unwrap_err();
        assert_eq!(err.code, "NoFunctionAtRva");
        let refs = parse_xrefs(text, 4096).unwrap();
        assert!(refs.contains(&4352));
    }

    #[test]
    fn an_index_parses_sorts_and_finds_containing_functions() {
        let text = r#"{"cache_version":2,"functions":[
            {"name":"b","entry_rva":8192,"end_rva":8300,"signature":"void b()","calls":[4096]},
            {"name":"a","entry_rva":4096,"end_rva":4200,"signature":"void a()","calls":[]}
        ]}"#;
        let index = parse_index(text).unwrap();
        assert_eq!(index.cache_version, 2);
        assert_eq!(index.functions[0].name, "a");
        assert!(index.exact(4096).is_some());
        assert_eq!(index.containing(4100).unwrap().name, "a");
        assert_eq!(index.by_name("B").unwrap().entry_rva, 8192);
        assert!(parse_index("{}").is_err());
        assert!(parse_index("nope").is_err());
    }

    #[test]
    fn read_only_retries_are_limited_to_option_incompatibilities() {
        assert!(read_only_incompatibility("ERROR: unknown option -readOnly"));
        assert!(read_only_incompatibility(
            "-readOnly is not supported with -process"
        ));
        assert!(!read_only_incompatibility("decompiler timed out"));
        assert!(!read_only_incompatibility(
            "script failed while opening a read only project"
        ));
    }

    #[test]
    fn the_index_script_writes_the_version_the_cache_expects() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../payload/ghidra_scripts/makingrest/ExportFunctions.java");
        let text = std::fs::read_to_string(script).unwrap();
        let written = format!(r#"\"cache_version\":{GHIDRA_CACHE_VERSION},"#);
        assert!(text.contains(&written), "{written}");
        assert!(text.contains(&format!("\"{NAME_METHODS}\"")));
    }

    #[test]
    fn edited_scripts_run_from_another_folder_whatever_their_date() {
        let dir = tempfile::tempdir().unwrap();
        let (source, cache) = (dir.path().join("scripts"), dir.path().join("cache"));
        std::fs::create_dir_all(&source).unwrap();
        let old = SystemTime::now() - Duration::from_secs(90 * 24 * 60 * 60);
        let write = |name: &str, text: &str, date: SystemTime| {
            std::fs::write(source.join(name), text).unwrap();
            let file = std::fs::File::options()
                .write(true)
                .open(source.join(name))
                .unwrap();
            file.set_modified(date).unwrap();
        };
        let date = |path: PathBuf| std::fs::metadata(path).unwrap().modified().unwrap();
        write("A.java", "one", old);
        write("B.java", "helper", old);
        let first = current_scripts(&source, &cache).unwrap();
        let written = date(first.join("A.java"));
        assert!(written > old + Duration::from_secs(60), "a date of its own");

        // Nothing is compiled again when only the date is another.
        write("A.java", "one", SystemTime::now() + Duration::from_secs(60));
        assert_eq!(current_scripts(&source, &cache).unwrap(), first);
        assert_eq!(date(first.join("A.java")), written);

        write("A.java", "two", old - Duration::from_secs(60));
        let second = current_scripts(&source, &cache).unwrap();
        assert_ne!(second, first);
        assert_eq!(std::fs::read(second.join("A.java")).unwrap(), b"two");
        write("B.java", "another", old);
        let third = current_scripts(&source, &cache).unwrap();
        assert!(third != second && third != first, "helpers count too");

        // A damaged copy is made again, and nothing is left half done.
        std::fs::write(third.join("A.java"), "tw").unwrap();
        assert_eq!(current_scripts(&source, &cache).unwrap(), third);
        assert_eq!(std::fs::read(third.join("A.java")).unwrap(), b"two");
        let folders = std::fs::read_dir(cache.join("ghidra-scripts")).unwrap();
        assert_eq!(folders.count(), 3);
    }

    /// A session whose launcher takes its arguments one by one, as `analyzeHeadless.bat`
    /// does, so `cmd` splits them the same way. It logs them to `args.txt` and answers
    /// the index and xref scripts at the output path each is given, and the script for one
    /// function when there is a `function.json` to answer with. While there is a `hold` file
    /// it does not end, and it has a `running` folder for as long as it runs.
    #[cfg(windows)]
    fn fake_session(dir: &Path) -> (GhidraSession, PathBuf, PathBuf) {
        let binary = dir.join("game.exe");
        std::fs::write(&binary, "a binary").unwrap();
        let headless = dir.join("headless.bat");
        let script = [
            "@echo off",
            // `shift` moves %0 as well.
            r#"set "DIR=%~dp0""#,
            r#"md "%DIR%running" 2>nul"#,
            "echo Working on it",
            ":loop",
            r#"if "%~1"=="" goto done"#,
            r#">>"%DIR%args.txt" echo %~1"#,
            r#"if "%~1"=="ExportXrefs.java" set "XREFS=%~3""#,
            r#"if "%~1"=="ExportFunctions.java" set "INDEX=%~2""#,
            r#"if "%~1"=="ExportFunction.java" set "FUNCTION=%~3""#,
            "shift",
            "goto loop",
            ":done",
            r#"if not exist "%DIR%hold" goto go"#,
            "ping -n 2 127.0.0.1 >nul",
            "goto done",
            ":go",
            r#"rd "%DIR%running" 2>nul"#,
            r#"if exist "%DIR%fail-process" findstr /x /c:"-import" "%DIR%args.txt" >nul || exit /b 1"#,
            r#"if defined XREFS >"%XREFS%" echo {"xrefs":[{"from_rva":1,"to_rva":4096,"kind":"call"},{"from_rva":2,"to_rva":8192,"kind":"call"}]}"#,
            &format!(
                r#"if defined INDEX >"%INDEX%" echo {{"cache_version":{GHIDRA_CACHE_VERSION},"functions":[{{"name":"Player::vfunc_0","entry_rva":4096,"end_rva":4112}}]}}"#
            ),
            r#"if defined FUNCTION if exist "%DIR%function.json" copy /y "%DIR%function.json" "%FUNCTION%" >nul"#,
            "exit /b 0",
        ]
        .join("\r\n");
        std::fs::write(&headless, script + "\r\n").unwrap();
        let tool = GhidraTool {
            headless,
            java_home: None,
            script_dir: dir.to_path_buf(),
        };
        let timeout = Duration::from_secs(30);
        let session = GhidraSession::new(tool, dir.join("cache"), timeout, timeout, timeout);
        let work = cache_work_dir(&dir.join("cache"), &GhidraSession::sha(&binary).unwrap());
        (session, binary, work)
    }

    /// Fills `work` with a cache as version 2 left it, stray xref export included.
    #[cfg(windows)]
    fn write_version_2_cache(work: &Path) {
        for dir in ["project", "functions", "xrefs"] {
            std::fs::create_dir_all(work.join(dir)).unwrap();
        }
        let function = r#"{"name":"FUN_140001000","entry_rva":4096,"end_rva":4112,"pseudo_c":"void FUN_140001000(void)"}"#;
        for (file, text) in [
            ("project/analysis", "hours of work".to_string()),
            (
                "functions.json",
                format!(r#"{{"cache_version":2,"functions":[{function}]}}"#),
            ),
            (
                "functions/0000000000001000.json",
                format!(r#"{{"functions":[{function}]}}"#),
            ),
            (
                "xrefs/0000000000001000.json",
                r#"{"xrefs":[{"from_rva":7,"to_rva":4096,"kind":"call"}]}"#.to_string(),
            ),
            ("0x2000", r#"{"xrefs":[]}"#.to_string()),
            (
                "meta.json",
                r#"{"cache_version":2,"program":"original.exe","sha256":"","binary_len":8,"imported_at":5}"#
                    .to_string(),
            ),
        ] {
            std::fs::write(work.join(file), text).unwrap();
        }
    }

    #[cfg(windows)]
    fn launcher_args(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("args.txt"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_launcher_gets_several_xref_targets_as_one_argument() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, work) = fake_session(dir.path());
        session.ensure_index(&binary).unwrap();
        let rows = session.xrefs(&binary, &[0x1000, 0x2000]).unwrap();
        let pairs: Vec<_> = rows.iter().map(|r| (r.to_rva, r.from_rva)).collect();
        assert_eq!(pairs, [(0x1000, 1), (0x2000, 2)]);
        let args = launcher_args(dir.path());
        assert!(args.contains(&"0x1000:0x2000".to_string()), "{args:?}");
        // The second target used to become the output file.
        assert!(!work.join("0x2000").exists());
        assert_eq!(session.xrefs(&binary, &[0x2000]).unwrap().len(), 1);
        assert_eq!(session.counters().cache_hits, 1, "each target is cached");
    }

    #[cfg(windows)]
    #[test]
    fn a_version_2_cache_gains_names_and_keeps_its_analysis() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, work) = fake_session(dir.path());
        write_version_2_cache(&work);
        assert!(session.cached_index(&binary).is_none());
        let index = session.ensure_index(&binary).unwrap();
        assert_eq!(index.functions[0].name, "Player::vfunc_0");

        let args = launcher_args(dir.path());
        let has = |arg: &str| args.iter().any(|a| a == arg);
        assert!(has("-process") && has("original.exe"), "{args:?}");
        assert!(has("-noanalysis") && has(NAME_METHODS), "{args:?}");
        // Read-only would drop the names from the project.
        assert!(!has("-import") && !has("-readOnly"), "{args:?}");
        assert!(work.join("project/analysis").is_file());
        assert!(!work.join("functions").exists(), "old pseudocode is gone");
        assert!(!work.join("0x2000").exists(), "stray export is gone");
        let meta = read_meta(&work).unwrap();
        assert_eq!(meta.cache_version, GHIDRA_CACHE_VERSION);
        assert_eq!(
            (meta.program.as_str(), meta.imported_at),
            ("original.exe", 5)
        );

        // Once only.
        session.ensure_index(&binary).unwrap();
        assert_eq!(session.counters().analysis_runs, 1);
        assert_eq!(launcher_args(dir.path()), args);
        // The saved xref, from 7, lacks the virtual calls resolved since.
        assert_eq!(session.xrefs(&binary, &[0x1000]).unwrap()[0].from_rva, 1);
    }

    #[cfg(windows)]
    #[test]
    fn old_pseudocode_is_not_served_before_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, work) = fake_session(dir.path());
        write_version_2_cache(&work);
        // The launcher has no answer for one function, so only the cache could give one.
        assert!(session.decompile(&binary, 0x1000).is_err());
        assert_eq!(
            read_meta(&work).unwrap().cache_version,
            GHIDRA_CACHE_VERSION
        );
    }

    #[cfg(windows)]
    #[test]
    fn new_il2cpp_metadata_is_put_into_the_project_once() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, work) = fake_session(dir.path());
        session.ensure_index(&binary).unwrap();
        std::fs::create_dir_all(work.join("project")).unwrap();
        std::fs::create_dir_all(work.join("functions")).unwrap();
        let sha = GhidraSession::sha(&binary).unwrap();
        let metadata = il2cpp_metadata_path(&dir.path().join("cache"), &sha);
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        let methods = "D\t1000\tGame.Player.Hit(float amount)\n\
             D\t2000\tGame.Player.Hit(float amount, Player by)\n\
             D\t2000\tUI.Bar.Fill(Game.Player.Hit x)\n";
        for id in ["one", "two"] {
            std::fs::write(&metadata, format!("{id}\n{methods}")).unwrap();
            assert!(session.cached_index(&binary).is_none(), "{id}");
            let _ = std::fs::remove_file(dir.path().join("args.txt"));
            session.ensure_index(&binary).unwrap();
            let args = launcher_args(dir.path());
            assert!(args.contains(&"-process".to_string()), "{args:?}");
            let at = args.iter().position(|arg| arg == NAME_METHODS).unwrap();
            assert!(args[at + 1].ends_with(&format!("{sha}.tsv")), "{args:?}");
            assert_eq!(read_meta(&work).unwrap().il2cpp.as_deref(), Some(id));
            assert!(!work.join("functions").exists(), "old pseudocode is gone");
            assert!(session.cached_index(&binary).is_some());
        }
        assert_eq!(session.counters().analysis_runs, 3);

        let find = |name: &str| -> Vec<u64> {
            let found = session.il2cpp_methods(&binary, name);
            found.into_iter().map(|(rva, _)| rva).collect()
        };
        for name in [
            "Game.Player.Hit",
            "Game::Player::Hit",
            "Game.Player$$Hit",
            "Player.Hit",
        ] {
            assert_eq!(find(name), [0x1000, 0x2000], "{name}");
        }
        assert_eq!(find("Game.Player.Hit(float amount)"), [0x1000]);
        assert!(find("layer.Hit").is_empty() && find("Game.Player").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_version_2_project_ghidra_cannot_open_is_imported_again() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, work) = fake_session(dir.path());
        write_version_2_cache(&work);
        std::fs::write(dir.path().join("fail-process"), "").unwrap();
        let index = session.ensure_index(&binary).unwrap();
        assert_eq!(index.functions[0].name, "Player::vfunc_0");
        assert!(launcher_args(dir.path()).contains(&"-import".to_string()));
        assert!(!work.join("project/analysis").exists());
        assert_eq!(read_meta(&work).unwrap().program, "game.exe");
    }

    /// Lets the launcher of `fake_session` answer for the functions at 0x1000 and 0x2000.
    #[cfg(windows)]
    fn answer_functions(dir: &Path) {
        let functions = r#"{"functions":[{"name":"one","entry_rva":4096,"end_rva":4112,"pseudo_c":"one"},{"name":"two","entry_rva":8192,"end_rva":8208,"pseudo_c":"two"}]}"#;
        std::fs::write(dir.join("function.json"), functions).unwrap();
    }

    /// How often the launcher of `fake_session` ran a script.
    #[cfg(windows)]
    fn runs_of(dir: &Path, script: &str) -> usize {
        let args = launcher_args(dir);
        args.iter().filter(|arg| *arg == script).count()
    }

    #[cfg(windows)]
    #[test]
    fn equal_requests_at_once_share_one_ghidra_run_and_its_failure() {
        for works in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (session, binary, work) = fake_session(dir.path());
            session.ensure_index(&binary).unwrap();
            if works {
                answer_functions(dir.path());
            }
            // Another session of the same cache shares the run as well.
            let timeout = Duration::from_secs(30);
            let other = GhidraSession::new(
                session.tool().clone(),
                session.cache_dir(),
                timeout,
                timeout,
                timeout,
            );
            let hold = dir.path().join("hold");
            std::fs::write(&hold, "").unwrap();
            let job = Job {
                work,
                metadata: None,
                view: View::Function(0x1000),
            };
            let results: Vec<_> = std::thread::scope(|scope| {
                let threads: Vec<_> = [&session, &session, &other, &other]
                    .map(|session| scope.spawn(|| session.decompile(&binary, 0x1000)))
                    .into_iter()
                    .collect();
                wait_until(|| FUNCTIONS.waiting(&job) == 3);
                std::fs::remove_file(&hold).unwrap();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert_eq!(runs_of(dir.path(), "ExportFunction.java"), 1);
            for result in &results {
                assert_eq!(result.is_ok(), works, "{result:?}");
            }
            // An answer is kept for later, a failure is not.
            assert_eq!(session.decompile(&binary, 0x1000).is_ok(), works);
            let runs = if works { 1 } else { 2 };
            assert_eq!(runs_of(dir.path(), "ExportFunction.java"), runs);
        }
    }

    #[cfg(windows)]
    #[test]
    fn requests_that_differ_do_not_share_an_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, _) = fake_session(dir.path());
        answer_functions(dir.path());
        let other = dir.path().join("other.exe");
        std::fs::write(&other, "another binary").unwrap();
        let same = dir.path().join("copy.exe");
        std::fs::copy(&binary, &same).unwrap();

        let ran = |script: &str| runs_of(dir.path(), script);
        let name = |binary: &Path, rva| session.decompile(binary, rva).unwrap().name;
        for _ in 0..2 {
            assert_eq!(name(&binary, 0x1000), "one");
            assert_eq!(name(&binary, 0x2000), "two");
            assert_eq!(name(&other, 0x1000), "one");
            // The contents count, not the path.
            assert_eq!(name(&same, 0x1000), "one");
            assert_eq!(session.xrefs(&binary, &[0x1000]).unwrap()[0].from_rva, 1);
            assert_eq!(session.xrefs(&binary, &[0x2000]).unwrap()[0].from_rva, 2);
        }
        assert_eq!(ran("-import"), 2);
        assert_eq!(ran("ExportFunction.java"), 3);
        assert_eq!(ran("ExportXrefs.java"), 2);

        let job = |work: &str, metadata: Option<&str>, view| Job {
            work: work.into(),
            metadata: metadata.map(str::to_string),
            view,
        };
        let jobs = std::collections::BTreeSet::from([
            job("a", None, View::Index),
            job("b", None, View::Index),
            job("a", Some("one"), View::Index),
            job("a", Some("two"), View::Index),
            job("a", None, View::Function(1)),
            job("a", None, View::Function(2)),
            job("a", None, View::Xrefs(vec![1])),
            job("a", None, View::Xrefs(vec![1, 2])),
            job("a", None, View::Xrefs(vec![2, 1])),
        ]);
        assert_eq!(jobs.len(), 9);
    }

    #[cfg(windows)]
    #[test]
    fn a_timeout_shows_the_end_of_the_log_and_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let (session, binary, work) = fake_session(dir.path());
        session.ensure_index(&binary).unwrap();
        let long = Duration::from_secs(30);
        let short = Duration::from_secs(4);
        let hasty = GhidraSession::new(
            session.tool().clone(),
            session.cache_dir(),
            long,
            long,
            short,
        );
        std::fs::write(dir.path().join("hold"), "").unwrap();
        let error = hasty.decompile(&binary, 0x1000).unwrap_err();
        assert_eq!(error.code, TIMED_OUT);
        assert!(error.fix.contains("decompile_timeout_secs"), "{error:?}");
        assert_eq!(timeout_setting(&["-import".into()]), "open_timeout_secs");
        assert_eq!(timeout_setting(&["-process".into()]), "call_timeout_secs");
        let log_path = work.join("ghidra.log");
        for part in [
            "timed out after 4s",
            "last output:\nWorking on it",
            &log_path.display().to_string(),
        ] {
            assert!(error.message.contains(part), "{part}: {}", error.message);
        }
        let log = std::fs::read_to_string(&log_path).unwrap();
        assert!(log.contains("exit: Ghidra headless timed out"), "{log}");
        assert!(log.contains("Working on it"), "{log}");
        assert_eq!(runs_of(dir.path(), "ExportFunction.java"), 1);

        // The next request is not held up by what the stopped one left.
        std::fs::remove_file(dir.path().join("hold")).unwrap();
        answer_functions(dir.path());
        assert_eq!(hasty.decompile(&binary, 0x1000).unwrap().name, "one");
    }

    #[cfg(windows)]
    #[test]
    fn sessions_together_keep_to_the_process_limit() {
        let dirs: Vec<_> = (0..default_processes() + 3)
            .map(|_| tempfile::tempdir().unwrap())
            .collect();
        let sessions: Vec<_> = dirs.iter().map(|dir| fake_session(dir.path())).collect();
        for dir in &dirs {
            std::fs::write(dir.path().join("hold"), "").unwrap();
        }
        let running = || {
            let dirs = dirs.iter();
            dirs.filter(|dir| dir.path().join("running").is_dir())
                .count()
        };
        std::thread::scope(|scope| {
            for (session, binary, _) in &sessions {
                scope.spawn(|| session.ensure_index(binary).unwrap());
            }
            wait_until(|| running() > 0);
            std::thread::sleep(Duration::from_secs(2));
            let most = running();
            for dir in &dirs {
                std::fs::remove_file(dir.path().join("hold")).unwrap();
            }
            assert!((1..=default_processes()).contains(&most), "{most} at once");
        });
        for (session, _, _) in &sessions {
            assert_eq!(session.counters().analysis_runs, 1);
        }
    }

    #[test]
    fn a_heap_limit_is_read_as_java_does() {
        assert_eq!(parse_heap("8G"), Some(8 << 30));
        assert_eq!(parse_heap(" 4096m "), Some(4 << 30));
        assert_eq!(parse_heap("1024"), Some(1024));
        for wrong in ["", "G", "8 apples", "99999999999999999999g"] {
            assert_eq!(parse_heap(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_run_needs_memory_for_its_program_and_not_all_of_its_heap() {
        const GIB: u64 = 1 << 30;
        assert_eq!(memory_need(0, 8 * GIB), BASE_MEMORY);
        assert_eq!(memory_need(8 << 20, 8 * GIB), 4 * GIB);
        assert_eq!(memory_need(500 << 20, 8 * GIB), 8 * GIB);
        assert_eq!(memory_need(0, GIB), GIB);
        // Two on small programs fit in 8 GB.
        assert!(2 * memory_need(3 << 20, 8 * GIB) < 8 * GIB);

        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("game.exe");
        std::fs::write(&binary, [0; 300]).unwrap();
        let import = ["-import".to_string(), binary.display().to_string()];
        assert_eq!(program_size(dir.path(), &import), 300);
        let process = ["-process".to_string(), "game.exe".to_string()];
        assert_eq!(program_size(dir.path(), &process), 0);
        let meta = r#"{"cache_version":2,"program":"game.exe","sha256":"","binary_len":70,"imported_at":5}"#;
        std::fs::write(dir.path().join("meta.json"), meta).unwrap();
        assert_eq!(program_size(dir.path(), &process), 70);
    }

    #[test]
    fn a_log_tail_is_short_and_ends_with_the_last_line() {
        let long: String = (0..100).map(|n| format!("line {n}\r\n\r\n")).collect();
        let tail = log_tail(&long);
        assert_eq!(tail.lines().count(), LOG_TAIL_LINES);
        assert!(tail.starts_with("line 85\n") && tail.ends_with("line 99"));
        let wide = log_tail(&"\u{e9}".repeat(LOG_TAIL_BYTES));
        assert!(!wide.is_empty() && wide.len() <= LOG_TAIL_BYTES);
        assert_eq!(log_tail("\n \n"), "");
    }

    #[test]
    fn a_batch_xref_export_parses_and_dedups() {
        let text = r#"{"xrefs":[
            {"from_rva":4096,"to_rva":8192,"kind":"call"},
            {"from_rva":4096,"to_rva":8192,"kind":"call"},
            {"from_rva":4100,"to_rva":9999,"kind":"reference"}
        ]}"#;
        let rows = parse_xrefs_batch(text).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].to_rva, 8192);
    }
}
