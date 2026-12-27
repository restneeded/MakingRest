//! Direct binary analysis on bundled tools: Ghidra headless for native decompilation, references
//! and call graphs, local PE inspection and capstone patterns, dnSpyEx for managed types/C#/IL,
//! and Detect It Easy for non-PE summaries. RestDecomp answers first for x64 and x86 files, but
//! only when `AnalysisTools` has it, which takes an explicit choice.
//!
//! The `Analysis` trait keeps the tool routing injectable: the tests and the offline
//! eval supply a deterministic fake engine, while runs use `DirectAnalysis`.

use crate::backends::AnalysisTools;
use crate::dotnet::DotnetAnalysis;
use crate::native::{self, Native};
use crate::probe::{self};
use crate::{AnalysisCounters, ReConfig};
use makingrest_static::ghidra::{GhidraCounters, GhidraIndex, GhidraSession, XrefRow};
use makingrest_static::pe::{LIST_CAP, PeSection};
use makingrest_static::restdecomp::{RestDecomp, RestDecompError};
use makingrest_static::{
    self, PeFile, direct_call_xrefs, disasm, find_all, parse_pattern, rip_relative_xrefs, run_die,
};
use makingrest_wbcore::TypedFailure;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

/// A decompile request after the router has parsed its arguments.
#[derive(Debug, Clone)]
pub struct DecompileRequest {
    pub path: PathBuf,
    pub address: Option<u64>,
    pub function: Option<String>,
    pub view: String,
    pub limit: Option<usize>,
}

/// A trace request (`call_graph`, `path`, or `feature`).
#[derive(Debug, Clone, Default)]
pub struct TraceRequest {
    pub path: PathBuf,
    pub mode: String,
    pub start: Option<String>,
    pub goal: Option<String>,
    pub direction: Option<String>,
    pub depth: Option<usize>,
    pub limit: Option<usize>,
    pub query: Option<String>,
}

/// Injectable analysis engine. All methods are read-only on the target.
pub trait Analysis: Send + Sync + std::fmt::Debug {
    /// Presence summary of the direct tools for `re_probe`.
    fn tools(&self) -> Value;
    fn inspect(
        &self,
        path: &Path,
        view: &str,
        filter: Option<&str>,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String>;
    fn search(
        &self,
        path: &Path,
        kind: &str,
        query: &str,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String>;
    fn decompile(&self, req: &DecompileRequest, cancel: &dyn Fn() -> bool)
    -> Result<Value, String>;
    fn trace(&self, req: &TraceRequest, cancel: &dyn Fn() -> bool) -> Result<Value, String>;
    fn counters(&self) -> AnalysisCounters {
        AnalysisCounters::default()
    }
}

fn fail(e: TypedFailure) -> String {
    format!("{} ({})", e.message, e.fix)
}

fn check_cancel(cancel: &dyn Fn() -> bool) -> Result<(), String> {
    if cancel() {
        Err("analysis was cancelled".into())
    } else {
        Ok(())
    }
}

fn hex_num(v: u64) -> String {
    format!("{v:#x}")
}

/// The managed assembly for a target: the file itself when it is a .NET PE, or Unity
/// Mono's `Assembly-CSharp.dll` beside the game executable.
pub fn dotnet_target(path: &Path) -> Option<PathBuf> {
    if let Ok(pe) = PeFile::open(path)
        && pe.is_dotnet()
    {
        return Some(path.to_path_buf());
    }
    let dir = path.parent()?;
    let stem = path.file_stem()?.to_str()?;
    let managed = dir
        .join(format!("{stem}_Data"))
        .join("Managed")
        .join("Assembly-CSharp.dll");
    managed.is_file().then_some(managed)
}

fn parse_hex_text(text: &str) -> Option<u64> {
    let t = text.trim();
    let (digits, explicit) = if let Some(d) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))
    {
        (d, true)
    } else {
        (t, false)
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    if !explicit && !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

fn normalize_rva(pe: &PeFile, address: u64) -> u64 {
    if address >= pe.image_base {
        let rva = address - pe.image_base;
        if rva == pe.entry_rva as u64 || pe.sections.iter().any(|s| s.contains_rva(rva)) {
            return rva;
        }
    }
    address
}

fn symbol_rva(pe: &PeFile, name: &str, index: Option<&GhidraIndex>) -> Option<u64> {
    pe.export_details()
        .into_iter()
        .find(|e| e.name == name || e.name.eq_ignore_ascii_case(name))
        .map(|e| e.rva as u64)
        .or_else(|| index.and_then(|i| i.by_name(name)).map(|f| f.entry_rva))
        .or_else(|| index.and_then(|i| unqualified_rva(i, name)))
        .or_else(|| placeholder_rva(pe, name))
}

/// The address in `sub_12a40`, which is what a function without a name is called here.
fn placeholder_rva(pe: &PeFile, name: &str) -> Option<u64> {
    let rva = u64::from_str_radix(name.strip_prefix("sub_")?, 16).ok()?;
    pe.section_of(rva)
        .is_some_and(section_executable)
        .then_some(rva)
}

/// The one method called `name` in any class: the index holds `Class::method`.
fn unqualified_rva(index: &GhidraIndex, name: &str) -> Option<u64> {
    let mut hits = index.functions.iter().filter(|f| {
        f.name
            .strip_suffix(name)
            .is_some_and(|scope| scope.ends_with("::"))
    });
    let hit = hits.next()?;
    hits.next().is_none().then_some(hit.entry_rva)
}

/// Ghidra's placeholder for a value of known size and unknown type, in the spelling
/// IDA and the Windows headers share. Sizes C has no word for keep Ghidra's name.
fn sized_type(word: &str) -> Option<&'static str> {
    Some(match word {
        "undefined1" => "_BYTE",
        "undefined2" => "_WORD",
        "undefined4" => "_DWORD",
        "undefined8" => "_QWORD",
        "undefined16" => "_OWORD",
        _ => return None,
    })
}

/// `uRam000000018002ad88`, an address no symbol covers, as the `DAT_18002ad88` its
/// neighbours use, so one address has one name.
fn raw_global(word: &str) -> Option<String> {
    let (prefix, digits) = word.split_once("Ram")?;
    let is_raw = !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_lowercase())
        && matches!(digits.len(), 8 | 16)
        && digits
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let address = is_raw.then(|| u64::from_str_radix(digits, 16).ok())??;
    Some(format!("DAT_{address:08x}"))
}

/// The length of the literal, comment, word, or run of anything else `code` starts with.
pub(crate) fn c_token(code: &str) -> usize {
    let rest = code.as_bytes();
    let until = |end: &[u8]| {
        rest.windows(end.len())
            .skip(2)
            .position(|w| w == end)
            .map_or(rest.len(), |p| p + 2 + end.len())
    };
    let is_word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    match rest[0] {
        quote @ (b'"' | b'\'') => {
            let mut end = 1;
            while end < rest.len() && rest[end] != quote {
                end += if rest[end] == b'\\' { 2 } else { 1 };
            }
            (end + 1).min(rest.len())
        }
        b'/' if rest.starts_with(b"/*") => until(b"*/"),
        b'/' if rest.starts_with(b"//") => until(b"\n"),
        b if is_word(&b) => rest.iter().take_while(|b| is_word(b)).count(),
        // Up to the next byte handled above, which is ASCII and so a char boundary.
        _ => {
            1 + rest[1..]
                .iter()
                .take_while(|b| !is_word(b) && !matches!(b, b'"' | b'\'' | b'/'))
                .count()
        }
    }
}

/// The bytes of C at the top level of `code`, outside literals and nested brackets, with
/// their positions. `None` when the brackets do not match.
fn top_level(code: &str) -> Option<Vec<(usize, u8)>> {
    let mut out = Vec::new();
    let (mut at, mut depth) = (0, 0usize);
    while at < code.len() {
        let len = c_token(&code[at..]);
        if !matches!(code.as_bytes()[at], b'"' | b'\'') {
            for (i, b) in code.bytes().enumerate().skip(at).take(len) {
                match b {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
                    _ if depth == 0 => out.push((i, b)),
                    _ => {}
                }
            }
        }
        at += len;
    }
    (depth == 0).then_some(out)
}

/// The two arguments in `(high,low)...`, and the length up to and with the bracket.
fn two_arguments(code: &str) -> Option<(&str, &str, usize)> {
    let (mut at, mut depth) = (0, 0usize);
    let end = loop {
        let token = code.get(at..).filter(|rest| !rest.is_empty())?;
        let len = c_token(token);
        if !token.starts_with(['"', '\'']) {
            for (i, b) in token.bytes().enumerate().take(len) {
                match b {
                    b'(' => depth += 1,
                    b')' if depth <= 1 => {
                        depth = 0;
                        at += i;
                        break;
                    }
                    b')' => depth -= 1,
                    _ => {}
                }
            }
            if depth == 0 {
                break at;
            }
        }
        at += len;
    };
    let inside = code.strip_prefix('(')?.get(..end - 1)?;
    let mut commas = top_level(inside)?.into_iter().filter(|(_, b)| *b == b',');
    let (comma, _) = commas.next()?;
    commas.next().is_none().then_some(())?;
    Some((inside[..comma].trim(), inside[comma + 1..].trim(), end + 1))
}

/// `CONCAT71((int7)(x >> 8),y)`, a value whose lowest byte was replaced, in plain C:
/// `(x & 0xffffffffffffff00 | (byte)y)`. `None` for any other use of `CONCAT`: joining two
/// unrelated values, or a low part that may be a float, has no equivalent this simple.
fn low_byte_replaced(word: &str, after: &str) -> Option<(String, usize)> {
    let (high_type, mask) = match word {
        "CONCAT71" => ("7)", "0xffffffffffffff00"),
        "CONCAT31" => ("3)", "0xffffff00"),
        "CONCAT11" => ("char)", "0xff00"),
        _ => return None,
    };
    let (high, low, len) = two_arguments(after)?;
    let (cast, shifted) = high.strip_prefix('(')?.split_at(high.find(')')?);
    let known = ["int", "uint", "undefined", ""]
        .iter()
        .any(|sign| cast.strip_prefix(sign) == Some(high_type));
    let shifted = shifted.strip_prefix('(')?.strip_suffix(')')?;
    let older = shifted.strip_suffix(">> 8")?.trim_end();
    // Anything that binds less tightly than the shift would make `older` only a part of it.
    let whole = top_level(older)?.iter().all(|(_, b)| {
        !matches!(
            b,
            b'&' | b'|' | b'^' | b'?' | b':' | b'<' | b'=' | b'!' | b','
        )
    });
    if !known || !whole || older.is_empty() {
        return None;
    }
    let is_byte = low.parse::<u8>().is_ok()
        || low
            .strip_prefix("0x")
            .is_some_and(|hex| u8::from_str_radix(hex, 16).is_ok());
    let is_name = low.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let older = readable_c(older);
    let low = readable_c(low);
    Some((
        if is_byte {
            format!("({older} & {mask} | {low})")
        } else if is_name {
            format!("({older} & {mask} | (byte){low})")
        } else {
            format!("({older} & {mask} | (byte)({low}))")
        },
        len,
    ))
}

/// `CONCAT22(x._2_2_,(ushort)x)`, both halves of `x` in order, as just `x`. Only for an `x`
/// that `code` declares with that size and no sign, so its value is the same everywhere.
fn halves_joined(code: &str, word: &str, after: &str) -> Option<(String, usize)> {
    let sizes = word.strip_prefix("CONCAT")?.as_bytes();
    let (&[high_size, low_size], (high, low, len)) = (sizes, two_arguments(after)?) else {
        return None;
    };
    let (high_size, low_size) = (high_size.checked_sub(b'0')?, low_size.checked_sub(b'0')?);
    let name = high.strip_suffix(&format!("._{low_size}_{high_size}_"))?;
    let types = match (high_size + low_size, low_size) {
        (2, 1) => ["undefined2", "ushort"],
        (4, 1..=3) => ["undefined4", "uint"],
        (8, 1..=7) => ["undefined8", "ulonglong"],
        _ => return None,
    };
    let is_low = low == format!("{name}._0_{low_size}_")
        || low.strip_suffix(name).is_some_and(|cast| {
            let unsigned = match low_size {
                1 => "(byte)",
                2 => "(ushort)",
                4 => "(uint)",
                _ => "",
            };
            cast == unsigned || cast == format!("(undefined{low_size})")
        });
    let is_name = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let declared = |line: &str| {
        types
            .iter()
            .any(|ty| line.trim() == format!("{ty} {name};"))
    };
    (is_name && is_low && code.lines().any(declared)).then(|| (name.to_string(), len))
}

/// Rewrites Ghidra's private notation in decompiled C without changing what it says.
/// Literals and comments are copied as they are.
fn readable_c(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut at = 0;
    while at < code.len() {
        let len = c_token(&code[at..]);
        let token = &code[at..at + len];
        at += len;
        if let Some(name) = sized_type(token) {
            out.push_str(name);
        } else if token == "undefined" && code[at..].trim_start().starts_with('*') {
            // On its own it can also mean "nothing known", such as a return type.
            out.push_str("_BYTE");
        } else if let Some(name) = raw_global(token) {
            out.push_str(&name);
        } else if let Some((plain, len)) = low_byte_replaced(token, &code[at..])
            .or_else(|| halves_joined(code, token, &code[at..]))
        {
            out.push_str(&plain);
            at += len;
        } else {
            out.push_str(token);
        }
    }
    out
}

/// Whether the left side of `name+0x10` names a module, so the number is an RVA.
fn is_module_name(path: &Path, name: &str) -> bool {
    let is = |part: Option<&std::ffi::OsStr>| part.is_some_and(|p| p.eq_ignore_ascii_case(name));
    name.is_empty()
        || is(path.file_name())
        || is(path.file_stem())
        || name.rsplit_once('.').is_some_and(|(_, ext)| {
            ["exe", "dll", "sys", "ocx", "asi"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}

/// Resolves a symbol, a hex RVA/VA, `symbol+offset`, or `module+rva` in `path`.
fn resolve_target_rva(
    pe: &PeFile,
    path: &Path,
    text: &str,
    index: Option<&GhidraIndex>,
) -> Result<u64, String> {
    let mut text = text.trim();
    if let Some((base, number)) = text.rsplit_once('+')
        && let Some(number) = parse_hex_text(number)
    {
        let base = base.trim();
        if let Some(start) = symbol_rva(pe, base, index).or_else(|| parse_hex_text(base)) {
            return start
                .checked_add(number)
                .map(|address| normalize_rva(pe, address))
                .ok_or_else(|| format!("`{text}` is past the end of the address space"));
        }
        if is_module_name(path, base) {
            return Ok(normalize_rva(pe, number));
        }
        text = base;
    }
    if let Some(address) = parse_hex_text(text) {
        return Ok(normalize_rva(pe, address));
    }
    if let Some(rva) = symbol_rva(pe, text, index) {
        return Ok(rva);
    }
    let mut suggestions: Vec<String> = Vec::new();
    if let Some(index) = index {
        let q = text.to_ascii_lowercase();
        for f in &index.functions {
            if f.name.to_ascii_lowercase().contains(&q) && suggestions.len() < 6 {
                suggestions.push(format!("{} ({:#x})", f.name, f.entry_rva));
            }
        }
    }
    let hint = if suggestions.is_empty() {
        String::new()
    } else {
        format!("; nearby: {}", suggestions.join(", "))
    };
    Err(format!(
        "no function or export named `{text}`{hint}. A hex address (0x...) is also accepted; use re_search kind=symbols or procedures to find one"
    ))
}

fn decompile_error(pe: &PeFile, rva: u64, e: TypedFailure) -> String {
    if e.code == "NoFunctionAtRva" {
        decompile_miss(pe, rva)
    } else {
        fail(e)
    }
}

/// Why `re_decompile` found nothing at `rva`, with the call to make next.
fn decompile_miss(pe: &PeFile, rva: u64) -> String {
    let extent = pe
        .sections
        .iter()
        .map(|s| s.rva + s.virtual_size.max(s.raw_size))
        .fold(pe.size_of_image, u64::max);
    // `normalize_rva` leaves a VA as it is when no section holds it.
    let rva = match rva.checked_sub(pe.image_base) {
        Some(offset) if rva >= extent && offset < extent => offset,
        _ => rva,
    };
    if rva >= extent {
        return format!(
            "{rva:#x} is unmapped: it is outside this module, which has image base {:#x} and size {extent:#x}. Next call re_probe to confirm this is the right binary; for an address from a running process, subtract the module's loaded base and pass the RVA",
            pe.image_base
        );
    }
    match pe.section_of(rva) {
        None => format!(
            "rva {rva:#x} is unmapped but in the module: it falls in the headers or a gap between sections, so no code is there. Next call re_inspect with view=sections and pick an address inside an executable section"
        ),
        Some(section) if section_executable(section) => format!(
            "rva {rva:#x} is outside the analysed range: it is mapped in section {}, but Ghidra has no function there. Next call re_decompile with address={rva:#x} and view=assembly to read the instructions",
            section.name
        ),
        Some(section) => format!(
            "rva {rva:#x} is outside the analysed range: it is mapped in section {}, which holds data, not code. Next call re_decompile with address={rva:#x} and view=callers to find the code that uses it",
            section.name
        ),
    }
}

/// Ghidra-backed native analysis.
#[derive(Debug, Clone)]
pub struct GhidraAnalysis {
    pub session: Arc<GhidraSession>,
}

impl GhidraAnalysis {
    pub fn new(session: Arc<GhidraSession>) -> Self {
        Self { session }
    }

    pub fn cached_index(&self, binary: &Path) -> Option<GhidraIndex> {
        self.session.cached_index(binary)
    }

    pub fn index(&self, binary: &Path) -> Result<GhidraIndex, String> {
        self.session.ensure_index(binary).map_err(fail)
    }

    pub fn index_with_cancel(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<GhidraIndex, String> {
        self.session
            .ensure_index_with_cancel(binary, cancel)
            .map_err(fail)
    }

    pub fn decompile(
        &self,
        binary: &Path,
        rva: u64,
    ) -> Result<makingrest_static::GhidraFunction, String> {
        self.session.decompile(binary, rva).map_err(fail)
    }

    pub fn decompile_with_cancel(
        &self,
        binary: &Path,
        rva: u64,
        cancel: &dyn Fn() -> bool,
    ) -> Result<makingrest_static::GhidraFunction, String> {
        self.session
            .decompile_with_cancel(binary, rva, cancel)
            .map_err(fail)
    }

    pub fn xrefs(&self, binary: &Path, targets: &[u64]) -> Result<Vec<XrefRow>, String> {
        self.session.xrefs(binary, targets).map_err(fail)
    }

    pub fn xrefs_with_cancel(
        &self,
        binary: &Path,
        targets: &[u64],
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<XrefRow>, String> {
        self.session
            .xrefs_with_cancel(binary, targets, cancel)
            .map_err(fail)
    }

    pub fn counters(&self) -> GhidraCounters {
        self.session.counters()
    }
}

/// Local, dependency-free analysis: PE views, strings, capstone disassembly, patterns,
/// and Detect It Easy summaries.
#[derive(Debug, Clone, Default)]
pub struct LocalAnalysis {
    pub die: Option<PathBuf>,
}

fn filter_match(filter: Option<&str>, text: &str) -> bool {
    filter.is_none_or(|f| text.to_ascii_lowercase().contains(&f.to_ascii_lowercase()))
}

fn section_executable(section: &PeSection) -> bool {
    section.characteristics & 0x2000_0000 != 0
}

fn section_rows(pe: &PeFile, filter: Option<&str>, limit: Option<usize>) -> Value {
    let rows: Vec<Value> = pe
        .sections
        .iter()
        .filter(|s| filter_match(filter, &s.name))
        .take(limit.unwrap_or(256))
        .map(|s| {
            json!({
                "name": s.name,
                "rva": hex_num(s.rva),
                "virtual_size": hex_num(s.virtual_size),
                "raw_offset": hex_num(s.raw_offset),
                "raw_size": s.raw_size,
                "flags": s.flags(),
                "characteristics": format!("{:#x}", s.characteristics),
            })
        })
        .collect();
    json!({"sections": rows})
}

fn imports_rows(pe: &PeFile, filter: Option<&str>, limit: Option<usize>) -> Value {
    let cap = limit.unwrap_or(LIST_CAP);
    let mut rows = Vec::new();
    let mut total = 0usize;
    for (delay, list) in [(false, pe.imports()), (true, pe.delayed_imports())] {
        for (dll, names) in list {
            let dll_match = filter_match(filter, &dll);
            let names: Vec<String> = names
                .into_iter()
                .filter(|n| dll_match || filter_match(filter, n))
                .collect();
            if names.is_empty() && filter.is_some() {
                continue;
            }
            total += names.len();
            if rows.len() < cap {
                rows.push(json!({"dll": dll, "functions": names, "delay": delay}));
            }
        }
    }
    json!({"imports": rows, "function_count": total})
}

fn exports_rows(pe: &PeFile, filter: Option<&str>, limit: Option<usize>) -> Value {
    let cap = limit.unwrap_or(LIST_CAP);
    let rows: Vec<Value> = pe
        .export_details()
        .into_iter()
        .filter(|e| {
            filter_match(filter, &e.name)
                || e.forwarder
                    .as_deref()
                    .is_some_and(|f| filter_match(filter, f))
        })
        .take(cap)
        .map(|e| {
            let mut v = json!({
                "name": e.name,
                "ordinal": e.ordinal,
                "rva": hex_num(e.rva as u64),
                "va": hex_num(pe.image_base + e.rva as u64),
            });
            if let Some(fwd) = e.forwarder {
                v["forwarder"] = json!(fwd);
            }
            v
        })
        .collect();
    json!({"exports": rows})
}

impl LocalAnalysis {
    fn die_summary(&self, path: &Path) -> Option<Value> {
        let die = self.die.as_ref()?;
        match run_die(die, path) {
            Ok(report) => Some(json!({
                "format": report.format,
                "packer": report.packer,
                "compiler": report.compiler,
                "labels": report.labels,
            })),
            Err(e) => Some(json!({"error": e.message})),
        }
    }

    pub fn strings_view(
        &self,
        path: &Path,
        filter: Option<&str>,
        limit: usize,
    ) -> Result<Value, String> {
        let limit = limit.clamp(1, 20_000);
        let (found, more) = probe::strings(path, 6, filter, limit)?;
        let pe = PeFile::open(path).ok();
        let text: String = found
            .iter()
            .map(|(at, s)| {
                if let Some(pe) = &pe
                    && let Some(rva) = pe.offset_to_rva(*at)
                {
                    format!("{rva:#010x} {s}\n")
                } else {
                    format!("{at:#010x} {s}\n")
                }
            })
            .collect();
        Ok(json!({
            "count": found.len(),
            "more": more,
            "strings": text,
        }))
    }

    pub fn inspect(
        &self,
        path: &Path,
        view: &str,
        filter: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value, String> {
        match view {
            "strings" => self.strings_view(path, filter, limit.unwrap_or(400)),
            "summary" | "sections" | "imports" | "exports" | "load_config" | "resources"
            | "entropy" => {
                let pe = match PeFile::open(path) {
                    Ok(pe) => pe,
                    Err(e) => {
                        if view == "summary" {
                            let p = probe::probe(path).map_err(image_error)?;
                            let mut out = json!({
                                "kind": p.kind,
                                "size": p.size,
                                "sha256": p.sha256,
                                "arch": p.arch,
                                "notes": p.notes,
                            });
                            if let Some(die) = self.die_summary(path) {
                                out["die"] = die;
                            }
                            return Ok(out);
                        }
                        return Err(format!(
                            "{view} view needs a PE file, but {}: {e}",
                            path.display()
                        ));
                    }
                };
                let value = match view {
                    "summary" => {
                        let mut out = pe.summary();
                        out["size"] = json!(pe.image_len());
                        if let Some(die) = self.die_summary(path) {
                            out["die"] = die;
                        }
                        out
                    }
                    "sections" => section_rows(&pe, filter, limit),
                    "imports" => imports_rows(&pe, filter, limit),
                    "exports" => exports_rows(&pe, filter, limit),
                    "load_config" => {
                        let cfg = pe.load_config();
                        if cfg.as_object().is_some_and(|m| m.is_empty()) {
                            json!({"load_config": Value::Null, "note": "no load config directory"})
                        } else {
                            cfg
                        }
                    }
                    "resources" => {
                        let cap = limit.unwrap_or(512);
                        let rows: Vec<_> = pe
                            .resources()
                            .into_iter()
                            .filter(|r| {
                                filter_match(filter, &r.type_name) || filter_match(filter, &r.name)
                            })
                            .take(cap)
                            .collect();
                        json!({"resources": rows})
                    }
                    "entropy" => pe.entropy(),
                    _ => unreachable!(),
                };
                Ok(value)
            }
            other => Err(format!(
                "unknown view `{other}`; use summary, sections, imports, exports, strings, load_config, resources, entropy, types, or native"
            )),
        }
    }

    /// IDA-style byte pattern search over executable sections.
    pub fn search_bytes(&self, path: &Path, pattern: &str, limit: usize) -> Result<Value, String> {
        let sig = parse_pattern(pattern).map_err(fail)?;
        let pe = PeFile::open(path).map_err(image_error)?;
        let limit = limit.clamp(1, 5000);
        let mut matches = Vec::new();
        let mut truncated = false;
        for section in pe.sections.iter().filter(|s| section_executable(s)) {
            let Some(bytes) = pe.read_at_offset(section.raw_offset, section.raw_size as usize)
            else {
                continue;
            };
            for at in find_all(&bytes, &sig) {
                if matches.len() >= limit {
                    truncated = true;
                    break;
                }
                let rva = section.rva + at as u64;
                matches.push(json!({
                    "rva": hex_num(rva),
                    "va": hex_num(pe.image_base + rva),
                }));
            }
            if truncated {
                break;
            }
        }
        Ok(json!({
            "pattern": sig.pattern(),
            "matches": matches,
            "count": matches.len(),
            "truncated": truncated,
        }))
    }

    /// Disassembles every executable section and matches instruction text.
    pub fn search_instructions(
        &self,
        path: &Path,
        query: &str,
        limit: usize,
    ) -> Result<Value, String> {
        let pe = PeFile::open(path).map_err(image_error)?;
        let arch = pe.machine_name();
        if arch != "x86_64" && arch != "x86" {
            return Err(format!(
                "instruction search supports x86/x64 PE files; this target is {arch}"
            ));
        }
        let needle = query.to_ascii_lowercase();
        let limit = limit.clamp(1, 500);
        let x64 = arch == "x86_64";
        let mut rows = Vec::new();
        let mut truncated = false;
        for section in pe.sections.iter().filter(|s| section_executable(s)) {
            if rows.len() >= limit {
                truncated = true;
                break;
            }
            let raw_len = (section.raw_size as usize).min(16 * 1024 * 1024);
            let Some(bytes) = pe.read_at_offset(section.raw_offset, raw_len) else {
                continue;
            };
            let Ok(report) = disasm(&bytes, pe.image_base + section.rva, x64) else {
                continue;
            };
            for insn in report.instructions {
                if insn.text.to_ascii_lowercase().contains(&needle) {
                    if rows.len() >= limit {
                        truncated = true;
                        break;
                    }
                    let rva = insn.address.saturating_sub(pe.image_base);
                    rows.push(json!({
                        "rva": hex_num(rva),
                        "va": hex_num(insn.address),
                        "bytes": insn.bytes,
                        "text": insn.text,
                    }));
                }
            }
        }
        Ok(json!({
            "instructions": rows,
            "count": rows.len(),
            "truncated": truncated,
        }))
    }

    /// Disassembles `[start_rva, end_rva)` within one section.
    pub fn disasm_range(
        &self,
        pe: &PeFile,
        start_rva: u64,
        end_rva: u64,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        let arch = pe.machine_name();
        if arch != "x86_64" && arch != "x86" {
            return Err(format!(
                "capstone disassembly supports x86/x64 PE files; this target is {arch}"
            ));
        }
        let Some(section) = pe.section_of(start_rva) else {
            return Err(decompile_miss(pe, start_rva));
        };
        let start_off = start_rva - section.rva;
        if start_off >= section.raw_size {
            return Ok(Vec::new());
        }
        let max_end = section.rva + section.raw_size;
        let end_rva = end_rva.max(start_rva + 1).min(max_end);
        let len = (end_rva - start_rva) as usize;
        let Some(bytes) = pe.read_at_offset(section.raw_offset + start_off, len) else {
            return Ok(Vec::new());
        };
        let report = disasm(&bytes, pe.image_base + start_rva, arch == "x86_64").map_err(fail)?;
        let mut rows = Vec::new();
        for insn in report.instructions.into_iter().take(limit) {
            let rva = insn.address.saturating_sub(pe.image_base);
            rows.push(json!({
                "rva": hex_num(rva),
                "va": hex_num(insn.address),
                "bytes": insn.bytes,
                "text": insn.text,
            }));
        }
        Ok(rows)
    }
}

fn image_error(e: String) -> String {
    e
}

fn local_pe_xrefs(path: &Path, target_rva: u64) -> Result<Vec<XrefRow>, String> {
    let pe = PeFile::open(path).map_err(image_error)?;
    let mut rows: Vec<XrefRow> = direct_call_xrefs(&pe, target_rva)
        .into_iter()
        .map(|x| XrefRow {
            from_rva: x.from_rva,
            to_rva: target_rva,
            kind: x.kind,
        })
        .collect();
    rows.extend(
        rip_relative_xrefs(&pe, target_rva)
            .into_iter()
            .map(|x| XrefRow {
                from_rva: x.from_rva,
                to_rva: target_rva,
                kind: x.kind,
            }),
    );
    rows.sort_by_key(|x| x.from_rva);
    rows.dedup_by_key(|x| x.from_rva);
    Ok(rows)
}

fn function_name_at(index: Option<&GhidraIndex>, rva: u64) -> Option<String> {
    index
        .and_then(|i| i.containing(rva))
        .map(|f| f.name.clone())
}

/// Orders rows by the addresses in their hex `keys`; as text, 0x10000 is before 0x2000.
fn sort_by_rva(rows: &mut [Value], keys: &[&str]) {
    rows.sort_by_cached_key(|row| {
        keys.iter()
            .map(|key| row[*key].as_str().and_then(parse_hex_text))
            .collect::<Vec<_>>()
    });
}

/// Index functions matching `query`. `va` is given only when the image base is known.
fn index_suggestions(
    index: &GhidraIndex,
    image_base: Option<u64>,
    query: &str,
    limit: usize,
) -> Vec<Value> {
    let q = query.to_ascii_lowercase();
    index
        .functions
        .iter()
        .filter(|f| f.name.to_ascii_lowercase().contains(&q))
        .take(limit)
        .map(|f| {
            let mut row = json!({
                "name": f.name,
                "rva": hex_num(f.entry_rva),
                "source": "ghidra",
            });
            if let Some(base) = image_base {
                row["va"] = json!(hex_num(base + f.entry_rva));
            }
            row
        })
        .collect()
}

/// Functions found by a search, and whether Ghidra's names were among those searched.
struct NativeProcedures {
    rows: Vec<Value>,
    indexed: bool,
}

const PSEUDOCODE_NOTE: &str = "types come from how the code uses each value, and calls of known imports have their real prototypes. Fields and classes are not recovered, and offsets are in bytes. view=assembly has names and strings beside each instruction";

/// Longest a RestDecomp call may take. The largest games need under a second.
const RESTDECOMP_TIMEOUT: Duration = Duration::from_secs(60);

fn restdecomp_of(tools: &AnalysisTools) -> Option<RestDecomp> {
    let exe = tools.restdecomp.clone()?;
    Some(RestDecomp::new(exe, RESTDECOMP_TIMEOUT))
}

/// The bundled-tool analysis engine used by runs.
#[derive(Debug)]
pub struct DirectAnalysis {
    tools: AnalysisTools,
    local: LocalAnalysis,
    restdecomp: Option<RestDecomp>,
    ghidra: Option<GhidraAnalysis>,
    dotnet: DotnetAnalysis,
    counters: Mutex<AnalysisCounters>,
}

impl DirectAnalysis {
    pub fn from_config(cfg: &ReConfig) -> Self {
        let tools = AnalysisTools::detect(cfg.ghidra.as_deref());
        let local = LocalAnalysis {
            die: tools.die.clone(),
        };
        let ghidra = tools.ghidra_tool().map(|tool| {
            GhidraAnalysis::new(Arc::new(GhidraSession::new(
                tool,
                cfg.cache_dir.clone(),
                cfg.open_timeout,
                cfg.call_timeout,
                cfg.decompile_timeout,
            )))
        });
        let dotnet = DotnetAnalysis::with_timeouts(
            tools.dnspy.clone(),
            cfg.cache_dir.clone(),
            cfg.open_timeout,
            cfg.call_timeout,
        );
        Self {
            restdecomp: restdecomp_of(&tools),
            tools,
            local,
            ghidra,
            dotnet,
            counters: Mutex::new(AnalysisCounters::default()),
        }
    }

    pub fn with_parts(
        tools: AnalysisTools,
        ghidra: Option<GhidraAnalysis>,
        dotnet: DotnetAnalysis,
    ) -> Self {
        let local = LocalAnalysis {
            die: tools.die.clone(),
        };
        Self {
            restdecomp: restdecomp_of(&tools),
            tools,
            local,
            ghidra,
            dotnet,
            counters: Mutex::new(AnalysisCounters::default()),
        }
    }

    pub fn tools(&self) -> &AnalysisTools {
        &self.tools
    }

    pub fn dotnet(&self) -> &DotnetAnalysis {
        &self.dotnet
    }

    pub fn ghidra(&self) -> Option<&GhidraAnalysis> {
        self.ghidra.as_ref()
    }

    /// RestDecomp for `path`, when it is installed and reads this kind of file.
    fn native<'a>(
        &'a self,
        path: &'a Path,
        pe: &'a PeFile,
        index: Option<&'a GhidraIndex>,
        cancel: &'a dyn Fn() -> bool,
    ) -> Option<Native<'a>> {
        let tool = self.restdecomp.as_ref()?;
        // Both use the same folder when they come from a config, but Ghidra can be missing.
        let cache_dir = match &self.ghidra {
            Some(ghidra) => ghidra.session.cache_dir(),
            None => self.dotnet.cache_dir(),
        };
        native::is_readable(pe).then(|| Native::new(tool, path, pe, index, cache_dir, cancel))
    }

    fn ghidra_required(&self) -> Result<&GhidraAnalysis, String> {
        self.ghidra.as_ref().ok_or_else(|| {
            "Ghidra headless is not available in the payload; native decompilation and re_trace need it. Local PE views, strings, capstone assembly, and crash analysis still work".to_string()
        })
    }

    fn counters_now(&self) -> AnalysisCounters {
        let mut out = *self.counters.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = &self.ghidra {
            let c = g.counters();
            out.analysis_runs = out.analysis_runs.saturating_add(c.analysis_runs);
            out.cache_hits = out.cache_hits.saturating_add(c.cache_hits);
        }
        let d = self.dotnet.counters();
        out.analysis_runs = out.analysis_runs.saturating_add(d.analysis_runs);
        out.cache_hits = out.cache_hits.saturating_add(d.cache_hits);
        out
    }

    fn dotnet_assembly(&self, path: &Path) -> Option<PathBuf> {
        dotnet_target(path)
    }

    fn inspect_dotnet(
        &self,
        assembly: &Path,
        view: &str,
        filter: Option<&str>,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        match view {
            "types" => self.dotnet.inspect_types_with_cancel(
                assembly,
                filter,
                limit.unwrap_or(200).clamp(1, 1000),
                cancel,
            ),
            "native" => self.dotnet.inspect_native_with_cancel(
                assembly,
                filter,
                limit.unwrap_or(200).clamp(1, 1000),
                cancel,
            ),
            other => Err(format!("unknown managed view `{other}`")),
        }
    }

    /// The tables and strings RestDecomp reads. None leaves the view to the local parser.
    fn native_view(
        &self,
        path: &Path,
        view: &str,
        filter: Option<&str>,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Value>, String> {
        if self.restdecomp.is_none() || !matches!(view, "strings" | "imports" | "exports") {
            return Ok(None);
        }
        let Ok(pe) = PeFile::open(path) else {
            return Ok(None);
        };
        let Some(native) = self.native(path, &pe, None, cancel) else {
            return Ok(None);
        };
        let answer = match view {
            "strings" => native.strings(filter, limit.unwrap_or(400)),
            "imports" => native.imports(filter, limit.unwrap_or(LIST_CAP)).map(Some),
            _ => native.exports(filter, limit.unwrap_or(LIST_CAP)).map(Some),
        };
        match answer {
            Ok(value) => Ok(value),
            Err(RestDecompError::Cancelled) => check_cancel(&|| true).map(|()| None),
            Err(_) => Ok(None),
        }
    }

    fn symbols_search(
        &self,
        path: &Path,
        query: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let q = query.to_ascii_lowercase();
        let mut hits: Vec<String> = Vec::new();
        if let Ok(pe) = PeFile::open(path) {
            for e in pe.export_details() {
                if e.name.to_ascii_lowercase().contains(&q) {
                    hits.push(format!("export {:#010x} {}", e.rva, e.name));
                }
            }
            for (dll, names) in pe.imports().into_iter().chain(pe.delayed_imports()) {
                for n in names {
                    if n.to_ascii_lowercase().contains(&q) {
                        hits.push(format!("import {dll}!{n}"));
                    }
                }
            }
        }
        if let Some(assembly) = self.dotnet_assembly(path)
            && let Ok(symbols) = self
                .dotnet
                .search_symbols_with_cancel(&assembly, query, limit, cancel)
        {
            hits.extend(symbols);
        }
        if let Some(ghidra) = &self.ghidra
            && let Some(index) = ghidra.cached_index(path)
        {
            for f in index.functions {
                if f.name.to_ascii_lowercase().contains(&q) && !f.name.starts_with("FUN_") {
                    hits.push(format!("ghidra {:#010x} {}", f.entry_rva, f.name));
                }
                if hits.len() >= limit.saturating_mul(2) {
                    break;
                }
            }
        }
        check_cancel(cancel)?;
        hits.dedup();
        hits.truncate(limit);
        Ok(json!({"symbols": hits, "count": hits.len()}))
    }

    /// Functions RestDecomp finds for `query`. None when it found none or cannot be used.
    fn native_procedures(
        &self,
        path: &Path,
        pe: &PeFile,
        query: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<NativeProcedures>, String> {
        let index = self.ghidra.as_ref().and_then(|g| g.cached_index(path));
        let Some(native) = self.native(path, pe, index.as_ref(), cancel) else {
            return Ok(None);
        };
        match native.procedures(query, limit) {
            Ok(rows) if rows.is_empty() && self.ghidra.is_some() => Ok(None),
            Ok(rows) => Ok(Some(NativeProcedures {
                rows,
                indexed: index.is_some(),
            })),
            Err(RestDecompError::Cancelled) => check_cancel(&|| true).map(|()| None),
            Err(_) => Ok(None),
        }
    }

    fn procedures_search(
        &self,
        path: &Path,
        query: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let mut rows: Vec<Value> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        if let Some(assembly) = self.dotnet_assembly(path) {
            match self
                .dotnet
                .search_procedures_with_cancel(&assembly, query, limit, cancel)
            {
                Ok(found) => rows.extend(found),
                Err(e) => notes.push(format!("dnSpyEx: {e}")),
            }
        }
        if let Ok(pe) = PeFile::open(path) {
            if pe.is_dotnet() {
                // Managed target handled above.
            } else if let Some(found) = self.native_procedures(path, &pe, query, limit, cancel)? {
                if self.ghidra.is_some() && !found.indexed {
                    notes.push("names Ghidra would recover are not included: this file has no Ghidra index".into());
                }
                rows.extend(found.rows);
            } else if let Some(ghidra) = &self.ghidra {
                match ghidra.index_with_cancel(path, cancel) {
                    Ok(index) => rows.extend(index_suggestions(
                        &index,
                        Some(pe.image_base),
                        query,
                        limit.saturating_sub(rows.len()),
                    )),
                    Err(e) => notes.push(format!("Ghidra: {e}")),
                }
            } else if self.dotnet_assembly(path).is_none() {
                notes.push("Ghidra headless is not available; only local views work".into());
            }
        } else if let Some(ghidra) = &self.ghidra {
            match ghidra.index_with_cancel(path, cancel) {
                Ok(index) => rows.extend(index_suggestions(&index, None, query, limit)),
                Err(e) => notes.push(format!("Ghidra: {e}")),
            }
        }
        check_cancel(cancel)?;
        rows.truncate(limit);
        let mut out = json!({"procedures": rows, "count": rows.len()});
        if !notes.is_empty() {
            out["notes"] = json!(notes);
        }
        if rows.is_empty()
            && notes.iter().any(|n| n.contains("not available"))
            && self.ghidra.is_none()
        {
            return Err(
                "Ghidra headless is not available in the payload; reinstall MakingRest or use re_inspect/re_search strings"
                    .into(),
            );
        }
        Ok(out)
    }

    /// The address of a C# method in an IL2CPP game, by its name in the imported metadata.
    /// None when the metadata has no such method. Overloads share a name, so it is an error
    /// to pick one of them.
    fn il2cpp_target(&self, path: &Path, name: &str) -> Option<Result<u64, String>> {
        let found = self.ghidra.as_ref()?.session.il2cpp_methods(path, name);
        let (first, _) = found.first()?;
        if found.iter().all(|(rva, _)| rva == first) {
            return Some(Ok(*first));
        }
        let shown: Vec<String> = found
            .iter()
            .take(12)
            .map(|(rva, method)| format!("{method} at {rva:#x}"))
            .collect();
        let more = found.len() - shown.len();
        let more = if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        };
        Some(Err(format!(
            "{} methods are named `{name}`: {}{more}. Next call with the address, or with the name and its parameters as written here",
            found.len(),
            shown.join("; ")
        )))
    }

    /// What to know about the IL2CPP metadata behind some pseudocode, if anything is wrong.
    fn il2cpp_note(&self, path: &Path) -> Option<String> {
        let name = path.file_name()?.to_str()?;
        if !name.eq_ignore_ascii_case("GameAssembly.dll") {
            return None;
        }
        match self.ghidra.as_ref()?.session.il2cpp_result(path) {
            None => Some(
                "no IL2CPP metadata is imported for this module, so C# names, fields and types are missing. Run Il2CppDumper on it and import its dump.cs with `makingrest-wb dump import --file <dump.cs> --binary <this file>`"
                    .into(),
            ),
            Some(result) if result["status"] == "applied" => None,
            Some(result) => Some(format!(
                "the imported IL2CPP metadata was not fully applied: {}",
                result["reason"].as_str().unwrap_or("see ghidra.log")
            )),
        }
    }

    fn decompile_native(
        &self,
        req: &DecompileRequest,
        pe: &PeFile,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        // Ghidra makes the pseudocode of x86 code, so it also finds the function.
        let reads_view = req.view != "pseudocode" || !native::is_x86(pe);
        let mut index: Option<GhidraIndex> =
            self.ghidra.as_ref().and_then(|g| g.cached_index(&req.path));
        let rva: u64 = if let Some(address) = req.address {
            normalize_rva(pe, address)
        } else if let Some(found) = req
            .function
            .as_ref()
            .and_then(|function| self.il2cpp_target(&req.path, function))
        {
            found?
        } else if let Some(function) = &req.function {
            match resolve_target_rva(pe, &req.path, function, index.as_ref()) {
                Ok(rva) => rva,
                Err(_) => {
                    let import = self
                        .native(&req.path, pe, None, cancel)
                        .filter(|_| reads_view)
                        .and_then(|native| native.symbol(function));
                    if let Some(slot) = import {
                        slot
                    } else {
                        if index.is_none()
                            && let Some(ghidra) = &self.ghidra
                        {
                            index = Some(ghidra.index_with_cancel(&req.path, cancel)?);
                        }
                        resolve_target_rva(pe, &req.path, function, index.as_ref())?
                    }
                }
            }
        } else {
            return Err("re_decompile needs `address` or `function`".into());
        };
        let cap = req.limit.unwrap_or(200).clamp(1, 2000);
        let native = self
            .native(&req.path, pe, index.as_ref(), cancel)
            .filter(|_| reads_view);
        if let Some(native) = &native {
            let answer = match req.view.as_str() {
                "assembly" => Some(native.assembly(rva, cap)),
                "callers" => Some(native.callers(rva, cap)),
                "callees" => Some(native.callees(rva, cap)),
                "pseudocode" => Some(native.pseudocode(rva, PSEUDOCODE_NOTE)),
                _ => None,
            };
            match answer {
                Some(Ok(value)) => return Ok(value),
                Some(Err(RestDecompError::NoCode)) => return Err(decompile_miss(pe, rva)),
                Some(Err(RestDecompError::Cancelled)) => check_cancel(&|| true)?,
                // The tools below still give some answer.
                Some(Err(RestDecompError::Failed(_))) | None => {}
            }
        }
        drop(native);
        // Without an index Ghidra has no project of the file, so nothing below may start the
        // same long analysis again only to see it fail again.
        let mut no_index: Option<String> = None;
        let known_index: Option<GhidraIndex> = match (&self.ghidra, index) {
            (Some(ghidra), None)
                if matches!(req.view.as_str(), "pseudocode" | "callers" | "callees") =>
            {
                ghidra
                    .index_with_cancel(&req.path, cancel)
                    .map_err(|e| no_index = Some(e))
                    .ok()
            }
            (_, index) => index,
        };
        let name = known_index
            .as_ref()
            .and_then(|i| i.containing(rva))
            .map(|f| f.name.clone())
            .or_else(|| {
                req.function.clone().or_else(|| {
                    pe.export_details()
                        .into_iter()
                        .find(|e| e.rva as u64 == rva)
                        .map(|e| e.name)
                })
            })
            .unwrap_or_else(|| format!("sub_{rva:x}"));
        let va = pe.image_base + rva;
        match req.view.as_str() {
            "pseudocode" => {
                let ghidra = self.ghidra_required()?;
                if let Some(e) = no_index {
                    return Err(e);
                }
                let func = ghidra
                    .session
                    .decompile_with_cancel(&req.path, rva, cancel)
                    .map_err(|e| decompile_error(pe, rva, e))?;
                let mut out = json!({
                    "function": func.name,
                    "address": hex_num(va),
                    "rva": hex_num(rva),
                    "signature": func.signature.as_deref().map(readable_c),
                    "pseudocode": readable_c(func.pseudo_c.as_deref().unwrap_or_default()),
                });
                if let Some(note) = self.il2cpp_note(&req.path) {
                    out["note"] = json!(note);
                }
                Ok(out)
            }
            "assembly" => {
                let (start, end) = match known_index.as_ref().and_then(|i| i.containing(rva)) {
                    Some(f) => (f.entry_rva, f.end_rva.unwrap_or(f.entry_rva + 256)),
                    None => (rva, rva + 256),
                };
                let instructions = self.local.disasm_range(pe, start, end, cap)?;
                Ok(json!({
                    "function": name,
                    "address": hex_num(va),
                    "rva": hex_num(rva),
                    "instructions": instructions,
                    "count": instructions.len(),
                }))
            }
            "callers" => {
                let mut rows: Vec<Value> = Vec::new();
                let mut used_ghidra = false;
                let mut note: Option<String> = None;
                if let Some(ghidra) = &self.ghidra
                    && !cancel()
                {
                    let refs = match no_index {
                        Some(e) => Err(e),
                        None => ghidra.xrefs_with_cancel(&req.path, &[rva], cancel),
                    };
                    match refs {
                        Ok(refs) => {
                            used_ghidra = true;
                            for r in refs.into_iter().filter(|r| r.to_rva == rva) {
                                let from_name = function_name_at(known_index.as_ref(), r.from_rva);
                                rows.push(json!({
                                    "from_rva": hex_num(r.from_rva),
                                    "from_va": hex_num(pe.image_base + r.from_rva),
                                    "function": from_name,
                                    "kind": r.kind,
                                    "source": "ghidra",
                                }));
                            }
                        }
                        Err(e) => note = Some(format!("Ghidra xrefs unavailable: {e}")),
                    }
                }
                if !used_ghidra {
                    check_cancel(cancel)?;
                    match local_pe_xrefs(&req.path, rva) {
                        Ok(refs) => {
                            for r in refs {
                                let from_name = function_name_at(known_index.as_ref(), r.from_rva);
                                rows.push(json!({
                                    "from_rva": hex_num(r.from_rva),
                                    "from_va": hex_num(pe.image_base + r.from_rva),
                                    "function": from_name,
                                    "kind": r.kind,
                                    "source": "local-pe",
                                }));
                            }
                        }
                        Err(e) => {
                            if note.is_none() {
                                note = Some(format!("local xref scan failed: {e}"));
                            }
                        }
                    }
                }
                sort_by_rva(&mut rows, &["from_rva"]);
                rows.truncate(cap);
                let mut out = json!({
                    "function": name,
                    "address": hex_num(va),
                    "rva": hex_num(rva),
                    "callers": rows,
                    "count": rows.len(),
                });
                if let Some(note) = note {
                    out["note"] = json!(note);
                }
                Ok(out)
            }
            "callees" => {
                let mut rows: Vec<Value> = Vec::new();
                let mut note: Option<String> = None;
                let mut used_ghidra = false;
                if let Some(ghidra) = &self.ghidra
                    && !cancel()
                {
                    let function = match no_index {
                        Some(e) => Err(e),
                        None => ghidra
                            .session
                            .decompile_with_cancel(&req.path, rva, cancel)
                            .map_err(|e| decompile_error(pe, rva, e)),
                    };
                    match function {
                        Ok(func) => {
                            used_ghidra = true;
                            for (i, target) in func.callees.iter().enumerate() {
                                let target = *target;
                                let target_name = func
                                    .callee_names
                                    .get(i)
                                    .filter(|n| !n.is_empty())
                                    .cloned()
                                    .or_else(|| function_name_at(known_index.as_ref(), target))
                                    .or_else(|| {
                                        pe.export_details()
                                            .into_iter()
                                            .find(|e| e.rva as u64 == target)
                                            .map(|e| e.name)
                                    })
                                    .unwrap_or_else(|| format!("sub_{target:x}"));
                                rows.push(json!({
                                    "rva": hex_num(target),
                                    "va": hex_num(pe.image_base + target),
                                    "name": target_name,
                                    "source": "ghidra",
                                }));
                            }
                        }
                        Err(e) => note = Some(format!("Ghidra callees unavailable: {e}")),
                    }
                }
                if !used_ghidra {
                    check_cancel(cancel)?;
                    // Capstone call-target fallback.
                    let (start, end) = match known_index.as_ref().and_then(|i| i.containing(rva)) {
                        Some(f) => (f.entry_rva, f.end_rva.unwrap_or(f.entry_rva + 256)),
                        None => (rva, rva + 256),
                    };
                    if let Ok(instructions) = self.local.disasm_range(pe, start, end, 512) {
                        for insn in instructions {
                            let text = insn["text"].as_str().unwrap_or("");
                            if !text.starts_with("call ") {
                                continue;
                            }
                            let Some(arg) = text.split_whitespace().nth(1) else {
                                continue;
                            };
                            let Some(target_va) = parse_hex_text(arg) else {
                                continue;
                            };
                            if target_va < pe.image_base {
                                continue;
                            }
                            let target = target_va - pe.image_base;
                            if target == rva || rows.iter().any(|r| r["rva"] == hex_num(target)) {
                                continue;
                            }
                            let target_name = function_name_at(known_index.as_ref(), target)
                                .or_else(|| pe.nearest_export(target as u32))
                                .unwrap_or_else(|| format!("sub_{target:x}"));
                            rows.push(json!({
                                "rva": hex_num(target),
                                "va": hex_num(target_va),
                                "name": target_name,
                                "source": "capstone",
                            }));
                        }
                    }
                    if note.is_none() && self.ghidra.is_none() {
                        note = Some("Ghidra headless is not available; callees are from a capstone call-target scan".into());
                    }
                }
                rows.truncate(cap);
                let mut out = json!({
                    "function": name,
                    "address": hex_num(va),
                    "rva": hex_num(rva),
                    "callees": rows,
                    "count": rows.len(),
                });
                if let Some(note) = note {
                    out["note"] = json!(note);
                }
                Ok(out)
            }
            other => Err(format!(
                "unknown view `{other}`; use pseudocode, assembly, callers, or callees"
            )),
        }
    }

    fn dotnet_decompile(
        &self,
        assembly: &Path,
        function: &str,
        view: &str,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        self.dotnet
            .decompile_with_cancel(assembly, function, view, cancel)
    }

    /// The entry and name of the function `text` falls in: call edges are keyed by entry.
    fn resolve_trace_starts(
        &self,
        pe: &PeFile,
        path: &Path,
        index: &GhidraIndex,
        text: &str,
    ) -> Result<(u64, String), String> {
        let rva = match self.il2cpp_target(path, text) {
            Some(found) => found?,
            None => resolve_target_rva(pe, path, text, Some(index))?,
        };
        Ok(index
            .containing(rva)
            .map(|f| (f.entry_rva, f.name.clone()))
            .unwrap_or_else(|| (rva, format!("sub_{rva:x}"))))
    }

    /// The address of a trace's `start` or `goal`, without starting an analysis.
    fn native_target(
        &self,
        native: &Native,
        pe: &PeFile,
        path: &Path,
        index: Option<&GhidraIndex>,
        text: &str,
    ) -> Result<u64, String> {
        if let Some(found) = self.il2cpp_target(path, text) {
            return found;
        }
        resolve_target_rva(pe, path, text, index).or_else(|e| native.symbol(text.trim()).ok_or(e))
    }

    /// A trace by RestDecomp. None leaves it to Ghidra: RestDecomp does not read the file, or a
    /// name may be one that only Ghidra knows.
    fn native_trace(
        &self,
        pe: &PeFile,
        req: &TraceRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Value>, String> {
        let index = self.ghidra.as_ref().and_then(|g| g.cached_index(&req.path));
        let Some(native) = self.native(&req.path, pe, index.as_ref(), cancel) else {
            return Ok(None);
        };
        if let Some(direction) = req.direction.as_deref()
            && direction != "callers"
            && direction != "callees"
        {
            return Err(format!(
                "unknown direction `{direction}`; use callers or callees"
            ));
        }
        // RestDecomp follows only callees in x86 code.
        let default = if req.mode == "path" {
            "callees"
        } else {
            "callers"
        };
        if native::is_x86(pe)
            && req.mode != "feature"
            && req.direction.as_deref().unwrap_or(default) == "callers"
        {
            return Ok(None);
        }
        let text = |value: &Option<String>, missing: &str| -> Result<String, String> {
            let text = value.as_deref().map(str::trim).filter(|t| !t.is_empty());
            text.map(str::to_string).ok_or_else(|| missing.to_string())
        };
        let target =
            |text: &str| match self.native_target(&native, pe, &req.path, index.as_ref(), text) {
                Ok(rva) => Ok(Some(rva)),
                Err(_) if self.ghidra.is_some() && index.is_none() => Ok(None),
                Err(e) => Err(e),
            };
        let answer = match req.mode.as_str() {
            "feature" => {
                let query = text(
                    &req.query,
                    "re_trace feature needs `query` (a literal name, string, or symbol fragment)",
                )?;
                native.feature(&query, req.limit.unwrap_or(100).clamp(1, 1000))
            }
            "path" => {
                let start = text(&req.start, "re_trace path needs `start`")?;
                let goal = text(&req.goal, "re_trace path needs `goal`")?;
                let (Some(start), Some(goal)) = (target(&start)?, target(&goal)?) else {
                    return Ok(None);
                };
                native.call_path(start, goal, req)
            }
            "call_graph" => {
                let start = text(
                    &req.start,
                    "re_trace call_graph needs `start` (a symbol name or hex address)",
                )?;
                let Some(start) = target(&start)? else {
                    return Ok(None);
                };
                native.call_graph(start, req)
            }
            _ => return Ok(None),
        };
        match answer {
            Ok(value) => Ok(Some(value)),
            Err(RestDecompError::Cancelled) => check_cancel(&|| true).map(|()| None),
            Err(e) if self.ghidra.is_none() => Err(e.to_string()),
            Err(_) => Ok(None),
        }
    }

    fn adjacency(
        index: &GhidraIndex,
        direction: &str,
    ) -> (HashMap<u64, Vec<u64>>, BTreeMap<u64, String>) {
        let names: BTreeMap<u64, String> = index
            .functions
            .iter()
            .map(|f| (f.entry_rva, f.name.clone()))
            .collect();
        let mut adj: HashMap<u64, Vec<u64>> = HashMap::new();
        for f in &index.functions {
            match direction {
                "callers" => {
                    for callee in &f.callees {
                        adj.entry(*callee).or_default().push(f.entry_rva);
                    }
                }
                _ => {
                    adj.entry(f.entry_rva)
                        .or_default()
                        .extend(f.callees.iter().copied());
                }
            }
        }
        for list in adj.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        (adj, names)
    }

    fn trace_call_graph(
        &self,
        pe: &PeFile,
        index: &GhidraIndex,
        req: &TraceRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        let start_text = req
            .start
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("re_trace call_graph needs `start` (a symbol name or hex address)")?;
        let (start_rva, start_name) =
            self.resolve_trace_starts(pe, &req.path, index, start_text)?;
        let direction = req.direction.as_deref().unwrap_or("callers");
        if direction != "callers" && direction != "callees" {
            return Err(format!(
                "unknown direction `{direction}`; use callers or callees"
            ));
        }
        let depth = req.depth.unwrap_or(1).clamp(1, 4);
        let limit = req.limit.unwrap_or(100).clamp(1, 2000);
        let (adj, names) = Self::adjacency(index, direction);
        let mut nodes: Vec<Value> = Vec::new();
        let mut edges: Vec<Value> = Vec::new();
        let mut seen: BTreeSet<u64> = BTreeSet::new();
        let mut queue: VecDeque<(u64, usize)> = VecDeque::new();
        seen.insert(start_rva);
        queue.push_back((start_rva, 0));
        let mut truncated = false;
        while let Some((rva, d)) = queue.pop_front() {
            check_cancel(cancel)?;
            let resolved = names.contains_key(&rva);
            let name = names
                .get(&rva)
                .cloned()
                .unwrap_or_else(|| format!("sub_{rva:x}"));
            if nodes.len() >= limit {
                truncated = true;
                break;
            }
            nodes.push(json!({
                "rva": hex_num(rva),
                "va": hex_num(pe.image_base + rva),
                "name": name,
                "depth": d,
                "resolved": resolved,
            }));
            if d >= depth {
                continue;
            }
            if let Some(next_list) = adj.get(&rva) {
                for next in next_list {
                    if seen.insert(*next) {
                        queue.push_back((*next, d + 1));
                    }
                    if edges.len() < limit.saturating_mul(4) {
                        edges.push(json!({
                            "from_rva": hex_num(if direction == "callers" { *next } else { rva }),
                            "to_rva": hex_num(if direction == "callers" { rva } else { *next }),
                            "resolved": names.contains_key(next),
                        }));
                    } else {
                        truncated = true;
                    }
                }
            }
        }
        Ok(json!({
            "mode": "call_graph",
            "start": {"rva": hex_num(start_rva), "va": hex_num(pe.image_base + start_rva), "name": start_name},
            "direction": direction,
            "depth": depth,
            "nodes": nodes,
            "edges": edges,
            "truncated": truncated,
            "note": "edges come from Ghidra's resolved calls; indirect calls Ghidra did not resolve are not enumerated, and unresolved target nodes have resolved=false",
        }))
    }

    fn trace_path(
        &self,
        pe: &PeFile,
        index: &GhidraIndex,
        req: &TraceRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        let start_text = req
            .start
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("re_trace path needs `start`")?;
        let goal_text = req
            .goal
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("re_trace path needs `goal`")?;
        let (start_rva, start_name) =
            self.resolve_trace_starts(pe, &req.path, index, start_text)?;
        let (goal_rva, goal_name) = self.resolve_trace_starts(pe, &req.path, index, goal_text)?;
        let direction = req.direction.as_deref().unwrap_or("callees");
        if direction != "callers" && direction != "callees" {
            return Err(format!(
                "unknown direction `{direction}`; use callers or callees"
            ));
        }
        let max_depth = req.depth.unwrap_or(6).clamp(1, 8);
        let limit = req.limit.unwrap_or(500).clamp(1, 5000);
        let (adj, names) = Self::adjacency(index, direction);
        let mut parent: HashMap<u64, u64> = HashMap::new();
        let mut seen: BTreeSet<u64> = BTreeSet::new();
        let mut queue: VecDeque<(u64, usize)> = VecDeque::new();
        seen.insert(start_rva);
        queue.push_back((start_rva, 0));
        let mut visited = 0usize;
        while let Some((rva, d)) = queue.pop_front() {
            check_cancel(cancel)?;
            visited += 1;
            if visited > limit {
                break;
            }
            if rva == goal_rva {
                break;
            }
            if d >= max_depth {
                continue;
            }
            if let Some(list) = adj.get(&rva) {
                for next in list {
                    if seen.insert(*next) {
                        parent.insert(*next, rva);
                        queue.push_back((*next, d + 1));
                    }
                }
            }
        }
        let base = json!({
            "mode": "path",
            "from": {"rva": hex_num(start_rva), "va": hex_num(pe.image_base + start_rva), "name": start_name},
            "to": {"rva": hex_num(goal_rva), "va": hex_num(pe.image_base + goal_rva), "name": goal_name},
            "direction": direction,
        });
        if !seen.contains(&goal_rva) {
            let mut out = base;
            out["found"] = json!(false);
            out["path"] = json!([]);
            out["unknown"] = json!(
                "no observed call path in the cached function index; an edge may be indirect (not resolved by Ghidra), past the depth limit, or the start/goal may be outside the index. Try re_trace feature or re_search procedures."
            );
            return Ok(out);
        }
        let mut chain = vec![goal_rva];
        let mut cur = goal_rva;
        while cur != start_rva {
            let Some(p) = parent.get(&cur).copied() else {
                break;
            };
            chain.push(p);
            cur = p;
        }
        chain.reverse();
        let path: Vec<Value> = chain
            .iter()
            .enumerate()
            .map(|(i, rva)| {
                let name = names
                    .get(rva)
                    .cloned()
                    .unwrap_or_else(|| format!("sub_{rva:x}"));
                let mut v = json!({
                    "rva": hex_num(*rva),
                    "va": hex_num(pe.image_base + *rva),
                    "name": name,
                    "step": i,
                });
                if i + 1 < chain.len() {
                    v["next_rva"] = json!(hex_num(chain[i + 1]));
                }
                v
            })
            .collect();
        let mut out = base;
        out["found"] = json!(true);
        out["path"] = json!(path);
        out["length"] = json!(chain.len().saturating_sub(1));
        Ok(out)
    }

    fn trace_feature(
        &self,
        pe: &PeFile,
        index: &GhidraIndex,
        req: &TraceRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        let query = req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or("re_trace feature needs `query` (a literal name, string, or symbol fragment)")?;
        let limit = req.limit.unwrap_or(100).clamp(1, 1000);
        let q = query.to_ascii_lowercase();
        let mut matches: Vec<Value> = Vec::new();
        let mut matched_rvas: Vec<u64> = Vec::new();
        let mut add_match = |kind: &str, rva: u64, label: String| {
            if matches.len() >= limit || matched_rvas.contains(&rva) {
                return;
            }
            matched_rvas.push(rva);
            matches.push(json!({
                "kind": kind,
                "rva": hex_num(rva),
                "va": hex_num(pe.image_base + rva),
                "text": label,
            }));
        };
        for f in &index.functions {
            check_cancel(cancel)?;
            if f.name.to_ascii_lowercase().contains(&q) {
                add_match("function", f.entry_rva, f.name.clone());
            }
        }
        for e in pe.export_details() {
            check_cancel(cancel)?;
            if e.name.to_ascii_lowercase().contains(&q) {
                add_match("export", e.rva as u64, e.name);
            }
        }
        if let Ok((found, _)) = probe::strings(&req.path, 4, Some(query), limit.min(200)) {
            for (at, text) in found {
                if let Some(rva) = pe.offset_to_rva(at) {
                    add_match("string", rva as u64, text);
                }
            }
        }
        if matches.len() >= limit {
            // Still search the collected targets for references.
        }
        let mut references: Vec<Value> = Vec::new();
        let mut unknowns: Vec<String> = Vec::new();
        if !matched_rvas.is_empty() {
            let targets: Vec<u64> = matched_rvas.iter().copied().take(64).collect();
            let mut used_ghidra = false;
            if let Some(ghidra) = &self.ghidra {
                match ghidra.xrefs_with_cancel(&req.path, &targets, cancel) {
                    Ok(rows) => {
                        used_ghidra = true;
                        let mut refs: Vec<Value> = rows
                            .into_iter()
                            .map(|r| {
                                let caller = index
                                    .containing(r.from_rva)
                                    .map(|f| f.name.clone());
                                json!({
                                    "to_rva": hex_num(r.to_rva),
                                    "from_rva": hex_num(r.from_rva),
                                    "from_va": hex_num(pe.image_base + r.from_rva),
                                    "caller": caller,
                                    "kind": r.kind,
                                    "source": "ghidra",
                                })
                            })
                            .collect();
                        sort_by_rva(&mut refs, &["to_rva", "from_rva"]);
                        references.extend(refs);
                    }
                    Err(e) => unknowns.push(format!(
                        "Ghidra batch xrefs failed: {e}; references are from the local direct-call/RIP scan only"
                    )),
                }
            } else {
                unknowns.push(
                    "Ghidra headless is not available; references are from the local direct-call/RIP scan only".into(),
                );
            }
            if !used_ghidra {
                check_cancel(cancel)?;
                for target in &targets {
                    if let Ok(rows) = local_pe_xrefs(&req.path, *target) {
                        for r in rows {
                            let caller = index.containing(r.from_rva).map(|f| f.name.clone());
                            references.push(json!({
                                "to_rva": hex_num(r.to_rva),
                                "from_rva": hex_num(r.from_rva),
                                "from_va": hex_num(pe.image_base + r.from_rva),
                                "caller": caller,
                                "kind": r.kind,
                                "source": "local-pe",
                            }));
                        }
                    }
                }
                sort_by_rva(&mut references, &["to_rva", "from_rva"]);
                references.dedup_by_key(|v| {
                    (
                        v["to_rva"].as_str().unwrap_or("").to_string(),
                        v["from_rva"].as_str().unwrap_or("").to_string(),
                    )
                });
            }
        }
        references.truncate(limit.saturating_mul(4));
        let mut out = json!({
            "mode": "feature",
            "query": query,
            "matches": matches,
            "references": references,
            "count": matches.len(),
            "reference_count": references.len(),
        });
        if !unknowns.is_empty() {
            out["unknowns"] = json!(unknowns);
        }
        Ok(out)
    }
}

impl Analysis for DirectAnalysis {
    fn tools(&self) -> Value {
        self.tools.summary()
    }

    fn inspect(
        &self,
        path: &Path,
        view: &str,
        filter: Option<&str>,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        match view {
            "types" | "native" => {
                let assembly = self.dotnet_assembly(path).ok_or_else(|| {
                    format!(
                        "{} is not a .NET assembly (and no Unity Mono Assembly-CSharp.dll was found beside it)",
                        path.display()
                    )
                })?;
                self.inspect_dotnet(&assembly, view, filter, limit, cancel)
            }
            other => match self.native_view(path, other, filter, limit, cancel)? {
                Some(value) => Ok(value),
                None => self.local.inspect(path, other, filter, limit),
            },
        }
    }

    fn search(
        &self,
        path: &Path,
        kind: &str,
        query: &str,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        match kind {
            "strings" => {
                let limit = limit.unwrap_or(200);
                match self.native_view(path, "strings", Some(query), Some(limit), cancel)? {
                    Some(value) => Ok(value),
                    None => self.local.strings_view(path, Some(query), limit),
                }
            }
            "symbols" => self.symbols_search(path, query, limit.unwrap_or(500), cancel),
            "procedures" => self.procedures_search(path, query, limit.unwrap_or(100), cancel),
            "instructions" => self
                .local
                .search_instructions(path, query, limit.unwrap_or(100)),
            "bytes" => self.local.search_bytes(path, query, limit.unwrap_or(100)),
            other => Err(format!(
                "unknown search kind `{other}`; use strings, symbols, procedures, instructions, or bytes"
            )),
        }
    }

    fn decompile(
        &self,
        req: &DecompileRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        let view = if req.view.is_empty() {
            "pseudocode"
        } else {
            req.view.as_str()
        };
        let pe = PeFile::open(&req.path).ok();
        let assembly = self.dotnet_assembly(&req.path);
        if let Some(assembly) = &assembly
            && req.address.is_none()
            && let Some(function) = &req.function
        {
            let is_direct_assembly = pe.as_ref().is_some_and(|p| p.is_dotnet())
                || req
                    .path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dll"));
            match self.dotnet_decompile(assembly, function, view, cancel) {
                Ok(value) => return Ok(value),
                Err(e) if is_direct_assembly => return Err(e),
                Err(_) => { /* Unity Mono game exe: fall through to native analysis */ }
            }
        }
        check_cancel(cancel)?;
        let pe = pe.ok_or_else(|| {
            format!(
                "re_decompile reads PE/.NET files; {} is not a readable PE image",
                req.path.display()
            )
        })?;
        self.decompile_native(req, &pe, cancel)
    }

    fn trace(&self, req: &TraceRequest, cancel: &dyn Fn() -> bool) -> Result<Value, String> {
        check_cancel(cancel)?;
        let pe = PeFile::open(&req.path)
            .map_err(|e| format!("re_trace reads PE files; {}: {e}", req.path.display()))?;
        if let Some(value) = self.native_trace(&pe, req, cancel)? {
            return Ok(value);
        }
        let ghidra = self.ghidra_required()?;
        let index = ghidra.index_with_cancel(&req.path, cancel)?;
        match req.mode.as_str() {
            "call_graph" => self.trace_call_graph(&pe, &index, req, cancel),
            "path" => self.trace_path(&pe, &index, req, cancel),
            "feature" => self.trace_feature(&pe, &index, req, cancel),
            other => Err(format!(
                "unknown trace mode `{other}`; use call_graph, path, or feature"
            )),
        }
    }

    fn counters(&self) -> AnalysisCounters {
        self.counters_now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::tests::tiny_pe;
    use std::time::Duration;

    fn never() -> bool {
        false
    }

    fn local_only() -> DirectAnalysis {
        let tools = AnalysisTools::default();
        let dotnet = DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1));
        DirectAnalysis::with_parts(tools, None, dotnet)
    }

    #[test]
    fn local_inspect_views_read_a_pe() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let engine = local_only();
        let summary = engine.inspect(&exe, "summary", None, None, &never).unwrap();
        assert_eq!(summary["machine"], "x86_64");
        assert_eq!(summary["entry_rva"], "0x1000");
        assert!(!summary["sections"].as_array().unwrap().is_empty());
        let imports = engine.inspect(&exe, "imports", None, None, &never).unwrap();
        assert_eq!(imports["imports"][0]["dll"], "KERNEL32.dll");
        assert_eq!(imports["imports"][0]["delay"], false);
        let exports = engine.inspect(&exe, "exports", None, None, &never).unwrap();
        assert_eq!(exports["exports"][0]["name"], "UpdateTick");
        assert_eq!(exports["exports"][0]["rva"], "0x1010");
        let sections = engine
            .inspect(&exe, "sections", None, None, &never)
            .unwrap();
        assert_eq!(sections["sections"][0]["name"], ".text");
        let entropy = engine.inspect(&exe, "entropy", None, None, &never).unwrap();
        assert!(entropy["file"]["entropy"].as_f64().unwrap() > 0.0);
        let strings = engine
            .inspect(&exe, "strings", Some("hello"), None, &never)
            .unwrap();
        assert!(
            strings["strings"]
                .as_str()
                .unwrap()
                .contains("Hello strings")
        );
        let err = engine.inspect(&exe, "rea", None, None, &never).unwrap_err();
        assert!(err.contains("unknown view"), "{err}");
    }

    #[test]
    fn byte_and_instruction_search_use_capstone_and_sections() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let mut bytes = tiny_pe(false);
        // Put `mov eax, 1; ret` in .text at RVA 0x1020 (file offset 0x220).
        let code = [0xb8, 0x01, 0x00, 0x00, 0x00, 0xc3];
        bytes[0x220..0x226].copy_from_slice(&code);
        std::fs::write(&exe, bytes).unwrap();
        let engine = local_only();
        let found = engine
            .search(&exe, "bytes", "B8 ?? 00 00 00 C3", None, &never)
            .unwrap();
        assert_eq!(found["count"], 1, "{found}");
        assert_eq!(found["matches"][0]["rva"], "0x1020");
        let insns = engine
            .search(&exe, "instructions", "mov eax", None, &never)
            .unwrap();
        assert!(insns["count"].as_u64().unwrap() >= 1, "{insns}");
        assert!(
            insns["instructions"][0]["text"]
                .as_str()
                .unwrap()
                .contains("mov")
        );
        let bad = engine
            .search(&exe, "bytes", "zz", None, &never)
            .unwrap_err();
        assert!(
            bad.contains("hex byte") || bad.contains("not a hex"),
            "{bad}"
        );
    }

    #[test]
    fn symbols_and_assembly_work_without_ghidra() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let mut bytes = tiny_pe(false);
        bytes[0x220..0x224].copy_from_slice(&[0x90, 0x90, 0x90, 0xc3]);
        std::fs::write(&exe, bytes).unwrap();
        let engine = local_only();
        let syms = engine
            .search(&exe, "symbols", "tick", None, &never)
            .unwrap();
        assert!(syms["symbols"][0].as_str().unwrap().contains("UpdateTick"));
        let req = DecompileRequest {
            path: exe.clone(),
            address: Some(0x140001010),
            function: None,
            view: "assembly".into(),
            limit: Some(10),
        };
        let out = engine.decompile(&req, &never).unwrap();
        assert_eq!(out["rva"], "0x1010");
        assert!(!out["instructions"].as_array().unwrap().is_empty());
        let callers = DecompileRequest {
            path: exe.clone(),
            address: Some(0x1010),
            function: None,
            view: "callers".into(),
            limit: None,
        };
        let out = engine.decompile(&callers, &never).unwrap();
        assert!(out["callers"].as_array().unwrap().is_empty());
        assert_eq!(out["function"], "UpdateTick");
        let pseudocode = DecompileRequest {
            path: exe,
            address: Some(0x1010),
            function: None,
            view: "pseudocode".into(),
            limit: None,
        };
        let err = engine.decompile(&pseudocode, &never).unwrap_err();
        assert!(err.contains("Ghidra"), "{err}");
        let no_trace = TraceRequest {
            path: dir.path().join("game.exe"),
            mode: "call_graph".into(),
            start: Some("UpdateTick".into()),
            ..TraceRequest::default()
        };
        let err = engine.trace(&no_trace, &never).unwrap_err();
        assert!(err.contains("Ghidra"), "{err}");
    }

    fn miss_request(path: &Path, address: u64, view: &str) -> DecompileRequest {
        DecompileRequest {
            path: path.to_path_buf(),
            address: Some(address),
            function: None,
            view: view.into(),
            limit: None,
        }
    }

    #[test]
    fn decompile_misses_say_where_the_address_is_and_what_to_call_next() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let engine = local_only();
        let miss = |address| {
            engine
                .decompile(&miss_request(&exe, address, "assembly"), &never)
                .unwrap_err()
        };

        let unmapped = miss(0x7ff6_1234_1000);
        assert!(unmapped.contains("outside this module"), "{unmapped}");
        assert!(unmapped.contains("Next call re_probe"), "{unmapped}");
        for address in [0x500, 0x1_4000_0500] {
            let gap = miss(address);
            assert!(
                gap.contains("rva 0x500 is unmapped but in the module"),
                "{gap}"
            );
            assert!(
                gap.contains("Next call re_inspect with view=sections"),
                "{gap}"
            );
        }

        let mut pe = PeFile::open(&exe).unwrap();
        let code = decompile_miss(&pe, 0x1020);
        assert!(code.contains("outside the analysed range"), "{code}");
        assert!(
            code.contains("Next call re_decompile with address=0x1020 and view=assembly"),
            "{code}"
        );
        pe.sections[0].characteristics = 0x4000_0040;
        let data = decompile_miss(&pe, 0x1020);
        assert!(data.contains("outside the analysed range"), "{data}");
        assert!(data.contains("view=callers"), "{data}");
    }

    /// An engine whose Ghidra cache in `dir` already holds `functions` for `exe`.
    fn with_cached_index(
        dir: &Path,
        exe: &Path,
        headless: PathBuf,
        functions: Value,
    ) -> DirectAnalysis {
        let sha = makingrest_wbcore::BinaryId::of_file(exe).unwrap().0;
        let work = dir.join("cache").join("ghidra-v2").join(&sha);
        std::fs::create_dir_all(work.join("project")).unwrap();
        let version = makingrest_static::ghidra::GHIDRA_CACHE_VERSION;
        std::fs::write(
            work.join("functions.json"),
            json!({"cache_version": version, "functions": functions}).to_string(),
        )
        .unwrap();
        std::fs::write(
            work.join("meta.json"),
            json!({"cache_version": version, "program": "game.exe", "sha256": sha, "binary_len": 0, "imported_at": 0})
                .to_string(),
        )
        .unwrap();
        let timeout = Duration::from_secs(30);
        let session = GhidraSession::new(
            makingrest_static::GhidraTool {
                headless,
                java_home: None,
                script_dir: dir.to_path_buf(),
            },
            dir.join("cache"),
            timeout,
            timeout,
            timeout,
        );
        DirectAnalysis::with_parts(
            AnalysisTools::default(),
            Some(GhidraAnalysis::new(Arc::new(session))),
            DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1)),
        )
    }

    #[test]
    fn procedure_hits_give_the_va_from_the_image_base() {
        let dir = tempfile::tempdir().unwrap();
        let functions = json!([
            {"name": "player_update", "entry_rva": 0x1020, "end_rva": 0x1030, "callees": []},
        ]);
        let search = |name: &str, bytes: Vec<u8>| {
            let file = dir.path().join(name);
            std::fs::write(&file, bytes).unwrap();
            // It must exist, but the cached index means it is never run.
            let headless = dir.path().join("unused.bat");
            std::fs::write(&headless, "").unwrap();
            with_cached_index(dir.path(), &file, headless, functions.clone())
                .search(&file, "procedures", "player", None, &never)
                .unwrap()
        };
        let pe = search("game.exe", tiny_pe(false));
        assert_eq!(pe["procedures"][0]["rva"], "0x1020", "{pe}");
        assert_eq!(pe["procedures"][0]["va"], "0x140001020", "{pe}");
        // The image base of a file that is not a PE is not known here.
        let other = search("game.bin", b"not a PE image".to_vec());
        assert_eq!(other["procedures"][0]["rva"], "0x1020", "{other}");
        assert!(other["procedures"][0].get("va").is_none(), "{other}");
    }

    /// Counts Ghidra-only notation: what a reader has to know Ghidra to understand.
    fn noise(code: &str) -> usize {
        code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|w| w.starts_with("undefined") || w.contains("Ram0"))
            .count()
    }

    #[test]
    fn pseudocode_drops_ghidra_only_notation() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let headless = dir.path().join("unused.bat");
        std::fs::write(&headless, "").unwrap();
        // As Ghidra 12.2 prints a 16-byte copy into a global split in two.
        let before = "undefined8 FUN_140001020(undefined4 *param_1)\n\n{\n  undefined1 local_18 [16];\n  \n  _DAT_140002d80 = *(undefined8 *)param_1;\n  uRam0000000140002d88 = *(undefined8 *)(param_1 + 2);\n  PTR_vftable_140002000 = (undefined *)Entity::vftable;\n  return 0;\n}\n";
        let after = "_QWORD FUN_140001020(_DWORD *param_1)\n\n{\n  _BYTE local_18 [16];\n  \n  _DAT_140002d80 = *(_QWORD *)param_1;\n  DAT_140002d88 = *(_QWORD *)(param_1 + 2);\n  PTR_vftable_140002000 = (_BYTE *)Entity::vftable;\n  return 0;\n}\n";
        let function = json!({
            "name": "FUN_140001020", "entry_rva": 0x1020, "end_rva": 0x1030,
            "signature": "undefined8 FUN_140001020(undefined4 *param_1)",
            "pseudo_c": before,
        });
        let engine = with_cached_index(dir.path(), &exe, headless, json!([function]));
        let sha = makingrest_wbcore::BinaryId::of_file(&exe).unwrap().0;
        let cached = dir.path().join("cache/ghidra-v2").join(sha);
        std::fs::create_dir_all(cached.join("functions")).unwrap();
        std::fs::write(
            cached.join("functions/0000000000001020.json"),
            json!({"functions": [function]}).to_string(),
        )
        .unwrap();
        let out = engine
            .decompile(&miss_request(&exe, 0x1020, "pseudocode"), &never)
            .unwrap();
        assert_eq!(out["pseudocode"], after);
        assert_eq!(out["signature"], "_QWORD FUN_140001020(_DWORD *param_1)");
        assert_eq!((noise(before), noise(after)), (7, 0));
    }

    #[cfg(windows)]
    #[test]
    fn pseudocode_is_ghidras_unless_restdecomp_is_chosen_for_x64() {
        let dir = tempfile::tempdir().unwrap();
        let answer = json!({"functions": [{
            "name": "sub_1020", "entry_rva": 0x1020, "end_rva": 0x1030, "calls": [], "disassembly": [],
            "pseudo_c": "void Sleep(DWORD dwMilliseconds);\n\ni32 sub_1020(i32* param_1) {\n    return *param_1;\n}\n",
        }]});
        std::fs::write(dir.path().join("answer.json"), answer.to_string()).unwrap();
        let works = dir.path().join("works.bat");
        std::fs::write(&works, "@type \"%~dp0answer.json\"\r\n").unwrap();
        let fails = dir.path().join("fails.bat");
        std::fs::write(&fails, "@exit /b 1\r\n").unwrap();
        let headless = dir.path().join("unused.bat");
        std::fs::write(&headless, "").unwrap();

        // Ghidra has both functions in its cache, so it could answer for either file.
        let function = json!({
            "name": "FUN_140001020", "entry_rva": 0x1020, "end_rva": 0x1030,
            "signature": "int FUN_140001020(void)", "pseudo_c": "int FUN_140001020(void) {}",
        });
        let decompile = |name: &str, machine: u16, restdecomp: Option<&Path>| {
            let exe = dir.path().join(name);
            let mut bytes = tiny_pe(false);
            let header = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
            bytes[header + 4..header + 6].copy_from_slice(&machine.to_le_bytes());
            std::fs::write(&exe, bytes).unwrap();
            let mut engine =
                with_cached_index(dir.path(), &exe, headless.clone(), json!([function]));
            engine.restdecomp =
                restdecomp.map(|exe| RestDecomp::new(exe.into(), RESTDECOMP_TIMEOUT));
            let sha = makingrest_wbcore::BinaryId::of_file(&exe).unwrap().0;
            let cached = dir
                .path()
                .join("cache/ghidra-v2")
                .join(sha)
                .join("functions");
            std::fs::create_dir_all(&cached).unwrap();
            std::fs::write(
                cached.join("0000000000001020.json"),
                json!({"functions": [function]}).to_string(),
            )
            .unwrap();
            engine
                .decompile(&miss_request(&exe, 0x1020, "pseudocode"), &never)
                .unwrap()
        };

        let x64 = decompile("x64.exe", 0x8664, Some(&works));
        assert_eq!(x64["source"], "restdecomp", "{x64}");
        assert_eq!(x64["signature"], "i32 sub_1020(i32* param_1)");
        assert!(x64["pseudocode"].as_str().unwrap().contains("*param_1;"));
        for other in [
            // The default.
            decompile("default.exe", 0x8664, None),
            decompile("arm64.exe", 0xaa64, Some(&works)),
            // RestDecomp cannot read this one after all.
            decompile("odd.exe", 0x8664, Some(&fails)),
        ] {
            assert_eq!(other["signature"], "int FUN_140001020(void)", "{other}");
            assert!(other.get("source").is_none(), "{other}");
        }
    }

    /// `tiny_pe` as a 32-bit x86 file at 0x400000.
    #[cfg(windows)]
    fn tiny_x86() -> Vec<u8> {
        let mut f = tiny_pe(false);
        f[0x84..0x86].copy_from_slice(&0x14cu16.to_le_bytes());
        let opt = 0x98;
        f[opt..opt + 2].copy_from_slice(&0x10bu16.to_le_bytes());
        f[opt + 28..opt + 32].copy_from_slice(&0x40_0000u32.to_le_bytes());
        // The directories come 16 bytes earlier than in a 64-bit file.
        f.copy_within(opt + 108..opt + 240, opt + 92);
        f
    }

    /// An x86 file, an engine whose RestDecomp prints the `answers` by command and fails at any
    /// other, and a file that is there once Ghidra ran.
    #[cfg(windows)]
    fn x86_engine(dir: &Path, answers: &[(&str, Value)]) -> (PathBuf, DirectAnalysis, PathBuf) {
        let exe = dir.join("game.exe");
        std::fs::write(&exe, tiny_x86()).unwrap();
        for (command, answer) in answers {
            std::fs::write(dir.join(format!("{command}.json")), answer.to_string()).unwrap();
        }
        let restdecomp = dir.join("restdecomp.bat");
        std::fs::write(
            &restdecomp,
            "@if not exist \"%~dp0%~1.json\" exit /b 2\r\n@type \"%~dp0%~1.json\"\r\n",
        )
        .unwrap();
        let headless = dir.join("headless.bat");
        std::fs::write(&headless, "@echo ran>\"%~dp0ghidra-ran\"\r\n@exit /b 1\r\n").unwrap();
        let timeout = Duration::from_secs(30);
        let session = GhidraSession::new(
            makingrest_static::GhidraTool {
                headless,
                java_home: None,
                script_dir: dir.to_path_buf(),
            },
            dir.join("cache"),
            timeout,
            timeout,
            timeout,
        );
        let mut engine = DirectAnalysis::with_parts(
            AnalysisTools::default(),
            Some(GhidraAnalysis::new(Arc::new(session))),
            DotnetAnalysis::new(None, dir.to_path_buf(), Duration::from_secs(1)),
        );
        engine.restdecomp = Some(RestDecomp::new(restdecomp, RESTDECOMP_TIMEOUT));
        (exe, engine, dir.join("ghidra-ran"))
    }

    #[cfg(windows)]
    fn x86_answers() -> Vec<(&'static str, Value)> {
        let place = json!({"places": [{
            "rva": 0x1012, "section": ".text", "function": "UpdateTick", "function_rva": 0x1010,
            "function_end_rva": 0x1016, "bounds": "scan", "import": null, "vtable": null, "text": null,
        }]});
        let call = json!({
            "from_rva": 0x1030, "to_rva": 0x1010, "kind": "call", "function_rva": 0x1020,
            "function": "sub_1020", "text": "call 0x1010",
        });
        let node = |rva: u64, name: &str, depth: u64, parent: Value| json!({"rva": rva, "name": name, "depth": depth, "parent": parent, "is_import": false});
        vec![
            ("locate", place),
            (
                "disasm",
                json!({"instructions": [
                    {"rva": 0x1010, "bytes": "e80b000000", "text": "call 0x401020", "note": null},
                    {"rva": 0x1015, "bytes": "c3", "text": "ret", "note": null},
                ]}),
            ),
            ("xrefs", json!({"refs": [call], "more": false})),
            (
                "graph",
                json!({
                    "nodes": [node(0x1010, "UpdateTick", 0, Value::Null), node(0x1020, "sub_1020", 1, json!(0x1010))],
                    "edges": [{"from_rva": 0x1010, "to_rva": 0x1020}], "found": true, "truncated": false,
                }),
            ),
            (
                "find",
                json!({"matches": [{"kind": "export", "rva": 0x1010, "text": "UpdateTick"}], "refs": [call], "more": false}),
            ),
            (
                "strings",
                json!({"strings": [{"rva": 0x1380, "text": "from restdecomp", "utf16": false}], "more": false}),
            ),
            (
                "exports",
                json!({"exports": [{"name": "FromRestDecomp", "ordinal": 1, "rva": 0x1010, "forwarder": null}]}),
            ),
            (
                "imports",
                json!({"imports": [{"dll": "restdecomp.dll", "delayed": false, "functions": []}]}),
            ),
        ]
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_import_is_not_started_again_by_the_same_request() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, engine, ghidra_ran) = x86_engine(dir.path(), &[]);
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let headless = "@echo ran>>\"%~dp0ghidra-ran\"\r\n@exit /b 1\r\n";
        std::fs::write(dir.path().join("headless.bat"), headless).unwrap();
        for view in ["pseudocode", "callers", "callees"] {
            let _ = std::fs::remove_file(&ghidra_ran);
            let out = engine.decompile(&miss_request(&exe, 0x1020, view), &never);
            let runs = std::fs::read_to_string(&ghidra_ran).unwrap();
            assert_eq!(runs.lines().count(), 1, "{view}: {out:?}");
            let shown = format!("{out:?}");
            assert!(shown.contains("ghidra.log"), "{view}: {shown}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn x86_tables_code_and_callees_come_from_restdecomp_without_ghidra() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, engine, ghidra_ran) = x86_engine(dir.path(), &x86_answers());
        let done = |out: Value| {
            assert!(!ghidra_ran.exists(), "Ghidra ran for {out}");
            out
        };
        let inspect = |view| done(engine.inspect(&exe, view, None, None, &never).unwrap());
        assert_eq!(inspect("exports")["exports"][0]["name"], "FromRestDecomp");
        assert_eq!(inspect("imports")["imports"][0]["dll"], "restdecomp.dll");
        assert!(inspect("strings").to_string().contains("from restdecomp"));
        let search = |kind| done(engine.search(&exe, kind, "tick", None, &never).unwrap());
        assert!(search("strings").to_string().contains("from restdecomp"));
        assert_eq!(search("procedures")["procedures"][0]["rva"], "0x1010");

        // An address inside the function is enough.
        let read = |view| {
            let req = miss_request(&exe, 0x40_1012, view);
            done(engine.decompile(&req, &never).unwrap())
        };
        let assembly = read("assembly");
        assert_eq!(assembly["function"], "UpdateTick", "{assembly}");
        assert_eq!(assembly["start_rva"], "0x1010");
        assert_eq!(assembly["end_rva"], "0x1016");
        assert_eq!(assembly["instructions"][0]["text"], "call 0x401020");
        let callers = read("callers");
        assert_eq!(callers["callers"][0]["source"], "restdecomp", "{callers}");
        assert_eq!(callers["callers"][0]["function"], "sub_1020");
        let callees = read("callees");
        assert_eq!(callees["count"], 1, "{callees}");
        assert_eq!(callees["callees"][0]["source"], "restdecomp");
        assert_eq!(callees["callees"][0]["va"], "0x401020");

        let trace = |mode: &str| {
            let req = TraceRequest {
                path: exe.clone(),
                mode: mode.into(),
                start: Some("UpdateTick".into()),
                goal: Some("sub_1020".into()),
                query: Some("tick".into()),
                direction: (mode == "call_graph").then(|| "callees".into()),
                ..TraceRequest::default()
            };
            done(engine.trace(&req, &never).unwrap())
        };
        for mode in ["call_graph", "path", "feature"] {
            let out = trace(mode);
            assert_eq!(out["source"], "restdecomp", "{out}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn x86_pseudocode_and_what_restdecomp_cannot_answer_go_to_ghidra() {
        let answers = x86_answers();
        let runs_ghidra = |answers: &[(&str, Value)], ask: &dyn Fn(&DirectAnalysis, &Path)| {
            let dir = tempfile::tempdir().unwrap();
            let (exe, engine, ghidra_ran) = x86_engine(dir.path(), answers);
            ask(&engine, &exe);
            ghidra_ran.exists()
        };
        assert!(runs_ghidra(&answers, &|engine, exe| {
            let req = miss_request(exe, 0x1010, "pseudocode");
            engine.decompile(&req, &never).unwrap_err();
        }));
        // Callers are the default direction.
        assert!(runs_ghidra(&answers, &|engine, exe| {
            let req = TraceRequest {
                path: exe.to_path_buf(),
                mode: "call_graph".into(),
                start: Some("UpdateTick".into()),
                ..TraceRequest::default()
            };
            engine.trace(&req, &never).unwrap_err();
        }));
        // RestDecomp fails at each command. The local scan still answers when Ghidra fails too.
        for view in ["callers", "callees"] {
            assert!(runs_ghidra(&[], &|engine, exe| {
                let req = miss_request(exe, 0x1010, view);
                engine.decompile(&req, &never).unwrap();
            }));
        }
    }

    #[cfg(windows)]
    #[test]
    fn x86_pseudocode_is_ghidras() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_x86()).unwrap();
        let headless = dir.path().join("unused.bat");
        std::fs::write(&headless, "").unwrap();
        let function = json!({
            "name": "FUN_00401010", "entry_rva": 0x1010, "end_rva": 0x1016,
            "signature": "int FUN_00401010(void)", "pseudo_c": "int FUN_00401010(void) {}",
        });
        let mut engine = with_cached_index(dir.path(), &exe, headless, json!([function]));
        let missing = dir.path().join("none.exe");
        engine.restdecomp = Some(RestDecomp::new(missing, RESTDECOMP_TIMEOUT));
        let sha = makingrest_wbcore::BinaryId::of_file(&exe).unwrap().0;
        let cached = dir.path().join("cache/ghidra-v2").join(sha);
        std::fs::create_dir_all(cached.join("functions")).unwrap();
        std::fs::write(
            cached.join("functions/0000000000001010.json"),
            json!({"functions": [function]}).to_string(),
        )
        .unwrap();
        let out = engine
            .decompile(&miss_request(&exe, 0x40_1010, "pseudocode"), &never)
            .unwrap();
        assert_eq!(out["pseudocode"], "int FUN_00401010(void) {}", "{out}");
        assert!(out.get("source").is_none(), "{out}");
    }

    #[test]
    fn readable_c_only_touches_whole_type_and_address_words() {
        for same in [
            // Text the program holds, and Ghidra's comments.
            r#"puts("undefined8 \" undefined4 é uRam00401000");"#,
            "c = '\"'; /* undefined4 */ d = '\\''; // undefined4",
            // Sizes without a C word, other identifiers, and a return type nobody knows.
            "undefined7 extraout_var; undefined5 a; my_undefined4 b; undefined8_t c;",
            "undefined FUN_00401000(void)",
            "DiskRam00401000 = uRam0040; Ram00401000 = uRam0040100g0040100g;",
            "/* unterminated",
            "\"unterminated \\",
        ] {
            assert_eq!(readable_c(same), same);
        }
        for (from, to) in [
            ("undefined **p;undefined16 v;", "_BYTE **p;_OWORD v;"),
            (
                "(undefined1 (*) [16])\"undefined1\"",
                "(_BYTE (*) [16])\"undefined1\"",
            ),
            (
                "pcRam00401000 = a / undefined2;",
                "DAT_00401000 = a / _WORD;",
            ),
            ("é/*é*/undefined4 'é'", "é/*é*/_DWORD 'é'"),
        ] {
            assert_eq!(readable_c(from), to);
        }
    }

    #[test]
    fn readable_c_replaces_concat_only_where_plain_c_says_the_same() {
        for (from, to) in [
            (
                "return CONCAT71((int7)((ulonglong)uVar2 >> 8),1);",
                "return ((ulonglong)uVar2 & 0xffffffffffffff00 | 1);",
            ),
            (
                "x = CONCAT71((int7)(uVar3 >> 8),cVar1);",
                "x = (uVar3 & 0xffffffffffffff00 | (byte)cVar1);",
            ),
            (
                "f(CONCAT31((int3)((uint)iVar2 >> 8),a == b),0);",
                "f(((uint)iVar2 & 0xffffff00 | (byte)(a == b)),0);",
            ),
            // `+` and an earlier shift bind at least as tightly as the shift that goes.
            (
                "CONCAT71((int7)(a + (b & 3) >> 4 >> 8),0x2d)",
                "(a + (b & 3) >> 4 & 0xffffffffffffff00 | 0x2d)",
            ),
            // Text and brackets in a literal are not C, and what is inside is rewritten too.
            (
                "CONCAT71((int7)((ulonglong)f(\")\",',') >> 8),*(undefined1 *)p)",
                "((ulonglong)f(\")\",',') & 0xffffffffffffff00 | (byte)(*(_BYTE *)p))",
            ),
            (
                "  undefined4 uStack_82;\n  y = CONCAT22(uStack_82._2_2_,(ushort)uStack_82);",
                "  _DWORD uStack_82;\n  y = uStack_82;",
            ),
            (
                "  uint u;\n  y = CONCAT13(u._1_3_,(undefined1)u) + CONCAT13(u._3_1_,(int3)u);",
                "  uint u;\n  y = CONCAT13(u._1_3_,(_BYTE)u) + CONCAT13(u._3_1_,(int3)u);",
            ),
        ] {
            assert_eq!(readable_c(from), to);
        }
        for same in [
            // Two values with nothing in common, or a high part nobody can name.
            "CONCAT71(extraout_var,bVar1) != 0",
            "CONCAT44(uVar4,uVar1)",
            // A cast to a number would change a float.
            "CONCAT44((int)((ulonglong)dVar3 >> 0x20),(float)dVar6)",
            // The shift takes only part of these, or moves by something else.
            "CONCAT71((int7)(a & b >> 8),1)",
            "CONCAT71((int7)((ulonglong)a >> 0x10),1)",
            "CONCAT71((int3)((ulonglong)a >> 8),1)",
            // Halves in the wrong order, of two values, of a signed one, or of unknown size.
            "  uint u;\n  y = CONCAT22((ushort)u,u._2_2_);",
            "  uint u;\n  uint v;\n  y = CONCAT22(u._2_2_,(ushort)v);",
            "  int i;\n  y = CONCAT22(i._2_2_,(ushort)i);",
            "y = CONCAT22(u._2_2_,(ushort)u);",
            "  ulonglong u;\n  y = CONCAT22(u._2_2_,(ushort)u);",
            // Not calls, or cut short.
            "CONCAT71",
            "CONCAT71(",
            "CONCAT71((int7)(a >> 8)",
            "CONCAT71((int7)(a >> 8),\"",
            "/* CONCAT71((int7)(a >> 8),1) */",
        ] {
            assert_eq!(readable_c(same), same);
        }
    }

    #[test]
    fn a_method_resolves_without_its_class_only_when_one_class_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let pe = PeFile::open(&exe).unwrap();
        let index: GhidraIndex = serde_json::from_value(json!({
            "cache_version": makingrest_static::ghidra::GHIDRA_CACHE_VERSION,
            "functions": [
                {"name": "Entity::vfunc_0", "entry_rva": 0x1000, "callees": []},
                {"name": "Player::vfunc_0", "entry_rva": 0x1010, "callees": []},
                {"name": "game::Player::Respawn", "entry_rva": 0x1020, "callees": []},
            ],
        }))
        .unwrap();
        let resolve = |name| resolve_target_rva(&pe, &exe, name, Some(&index));
        assert_eq!(resolve("Player::vfunc_0"), Ok(0x1010));
        assert_eq!(resolve("Respawn"), Ok(0x1020));
        assert_eq!(resolve("Player::Respawn"), Ok(0x1020));
        assert!(resolve("spawn").is_err());
        let err = resolve("vfunc_0").unwrap_err();
        assert!(err.contains("Entity::vfunc_0"), "{err}");
        assert!(err.contains("Player::vfunc_0"), "{err}");
    }
    #[test]
    fn callers_and_references_are_in_address_order_before_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let mut bytes = tiny_pe(false);
        // Map .text (file offset 0x200) at 0xff00, so its call sites span 0x10000.
        let header = bytes.windows(5).position(|w| w == b".text").unwrap();
        bytes[header + 12..header + 16].copy_from_slice(&0xff00u32.to_le_bytes());
        let target = 0xff80u32;
        let sites = [0xff20u32, 0xff30, 0xff40, 0xff50, 0x10020];
        for site in sites {
            let at = (site - 0xff00 + 0x200) as usize;
            bytes[at] = 0xe8;
            bytes[at + 1..at + 5].copy_from_slice(&target.wrapping_sub(site + 5).to_le_bytes());
        }
        std::fs::write(&exe, bytes).unwrap();
        let engine = local_only();
        let froms = |rows: &Value| -> Vec<String> {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|r| r["from_rva"].as_str().unwrap().to_string())
                .collect()
        };

        let mut req = miss_request(&exe, target as u64, "callers");
        let all = engine.decompile(&req, &never).unwrap();
        assert_eq!(
            froms(&all["callers"]),
            ["0xff20", "0xff30", "0xff40", "0xff50", "0x10020"]
        );
        req.limit = Some(1);
        let first = engine.decompile(&req, &never).unwrap();
        assert_eq!(froms(&first["callers"]), ["0xff20"]);

        let index: GhidraIndex = serde_json::from_value(json!({
            "cache_version": makingrest_static::ghidra::GHIDRA_CACHE_VERSION,
            "functions": [
                {"name": "damage_player", "entry_rva": target, "end_rva": target + 16, "callees": []},
            ],
        }))
        .unwrap();
        let trace = TraceRequest {
            path: exe.clone(),
            query: Some("damage_player".into()),
            // A feature trace keeps four references for each match allowed.
            limit: Some(1),
            ..TraceRequest::default()
        };
        let pe = PeFile::open(&exe).unwrap();
        let out = engine.trace_feature(&pe, &index, &trace, &never).unwrap();
        assert_eq!(
            froms(&out["references"]),
            ["0xff20", "0xff30", "0xff40", "0xff50"]
        );

        // Ghidra's rows go through the same ordering, by target and then by site.
        let mut rows: Vec<Value> = [(0x10000, 0x10), (0x2000, 0x10000), (0x2000, 0x3000)]
            .map(|(to, from)| json!({"to_rva": hex_num(to), "from_rva": hex_num(from)}))
            .to_vec();
        sort_by_rva(&mut rows, &["to_rva", "from_rva"]);
        assert_eq!(froms(&json!(rows)), ["0x3000", "0x10000", "0x10"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_ghidra_export_without_the_function_reports_the_miss() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let headless = dir.path().join("headless.bat");
        // The export path is the tenth argument, one past what a batch file can name.
        std::fs::write(
            &headless,
            "@echo off\r\nshift\r\n>%9 echo {\"functions\":[]}\r\n",
        )
        .unwrap();
        let engine = with_cached_index(dir.path(), &exe, headless, json!([]));
        for (address, expected) in [
            (0x7ff6_1234_1000, "outside this module"),
            (0x500, "unmapped but in the module"),
            (0x1020, "outside the analysed range"),
        ] {
            let err = engine
                .decompile(&miss_request(&exe, address, "pseudocode"), &never)
                .unwrap_err();
            assert!(err.contains(expected), "{err}");
            assert!(err.contains("Next call re_"), "{err}");
        }
    }

    #[test]
    fn a_symbol_offset_is_counted_from_the_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let engine = local_only();
        let at = |function: &str| {
            let req = DecompileRequest {
                path: exe.clone(),
                address: None,
                function: Some(function.into()),
                view: "callers".into(),
                limit: None,
            };
            engine.decompile(&req, &never)
        };
        for (text, rva) in [
            ("UpdateTick+0x10", "0x1020"),
            ("0x140001010+0x10", "0x1020"),
            // After a module name the number is already the RVA.
            ("game.exe+0x1010", "0x1010"),
            ("GAME+0x1010", "0x1010"),
            ("renamed.dll+0x1010", "0x1010"),
            ("+0x1010", "0x1010"),
        ] {
            let out = at(text).unwrap();
            assert_eq!(out["rva"], rva, "{text}: {out}");
        }
        let err = at("Missing+0x1010").unwrap_err();
        assert!(
            err.contains("no function or export named `Missing`"),
            "{err}"
        );
    }

    #[test]
    fn a_trace_from_inside_a_function_uses_that_functions_calls() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let index: GhidraIndex = serde_json::from_value(json!({
            "cache_version": makingrest_static::ghidra::GHIDRA_CACHE_VERSION,
            "functions": [
                {"name": "caller", "entry_rva": 0x1000, "end_rva": 0x1010, "callees": [0x1020]},
                {"name": "callee", "entry_rva": 0x1020, "end_rva": 0x1030, "callees": []},
            ],
        }))
        .unwrap();
        let pe = PeFile::open(&exe).unwrap();
        let engine = local_only();
        let req = |start: &str, goal: Option<&str>| TraceRequest {
            path: exe.clone(),
            start: Some(start.into()),
            goal: goal.map(str::to_string),
            direction: Some("callees".into()),
            ..TraceRequest::default()
        };
        for start in ["0x1000", "0x1008", "caller+0x8"] {
            let graph = engine
                .trace_call_graph(&pe, &index, &req(start, None), &never)
                .unwrap();
            assert_eq!(graph["start"]["name"], "caller", "{graph}");
            assert_eq!(graph["start"]["rva"], "0x1000", "{graph}");
            assert_eq!(graph["edges"][0]["to_rva"], "0x1020", "{graph}");
            let path = engine
                .trace_path(&pe, &index, &req(start, Some("0x1024")), &never)
                .unwrap();
            assert_eq!(path["found"], true, "{path}");
            assert_eq!(path["length"], 1, "{path}");
        }
    }

    #[test]
    fn a_stopped_run_starts_no_analysis() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let engine = local_only();
        let stopped = || true;
        let trace = TraceRequest {
            path: exe.clone(),
            mode: "call_graph".into(),
            start: Some("0x1000".into()),
            goal: None,
            direction: None,
            depth: None,
            limit: None,
            query: None,
        };
        for result in [
            engine.inspect(&exe, "summary", None, None, &stopped),
            engine.search(&exe, "strings", "hello", None, &stopped),
            engine.decompile(&miss_request(&exe, 0x1000, "assembly"), &stopped),
            engine.trace(&trace, &stopped),
        ] {
            let err = result.unwrap_err();
            assert!(err.contains("cancelled"), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn stopping_the_run_ends_a_ghidra_process_under_way() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        // A launcher whose own child does the waiting, as analyzeHeadless.bat has Java do.
        let headless = dir.path().join("headless.bat");
        let started = dir.path().join("started.txt");
        std::fs::write(
            &headless,
            format!(
                "@echo off\r\necho x > \"{}\"\r\nping -n 60 127.0.0.1 >nul\r\n",
                started.display()
            ),
        )
        .unwrap();
        let timeout = Duration::from_secs(50);
        let session = GhidraSession::new(
            makingrest_static::GhidraTool {
                headless,
                java_home: None,
                script_dir: dir.path().to_path_buf(),
            },
            dir.path().join("cache"),
            timeout,
            timeout,
            timeout,
        );
        let engine = DirectAnalysis::with_parts(
            AnalysisTools::default(),
            Some(GhidraAnalysis::new(Arc::new(session))),
            DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1)),
        );
        // The stop comes only once the process runs. The second call would wait for the
        // project lock if the first had left it held.
        for _ in 0..2 {
            let _ = std::fs::remove_file(&started);
            let began = std::time::Instant::now();
            let err = engine
                .decompile(&miss_request(&exe, 0x1000, "pseudocode"), &|| {
                    started.is_file()
                })
                .unwrap_err();
            assert!(err.contains("cancelled"), "{err}");
            assert!(started.is_file(), "the process had started");
            assert!(began.elapsed() < Duration::from_secs(30), "{err}");
        }
    }
}
