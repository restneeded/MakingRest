//! Direct binary analysis on bundled tools: local PE inspection, capstone disassembly and
//! patterns, Zword for native pseudocode, functions, callers and callees, dnSpyEx for managed
//! types/C#/IL, and Detect It Easy for non-PE summaries. Without Zword, callers and callees
//! come from local scans of direct references.
//!
//! The `Analysis` trait keeps the tool routing injectable: the tests and the offline
//! eval supply a deterministic fake engine, while runs use `DirectAnalysis`.

use crate::backends::AnalysisTools;
use crate::bindiff::{self, BinaryDiffRequest};
use crate::crash::Site;
use crate::dotnet::DotnetAnalysis;
use crate::managed_log::{LogFrame, LogSymbols};
use crate::probe::{self};
use crate::recovered::{self, Fallback, RecoveredIl, Wanted};
use crate::spill::DEFAULT_CAP_BYTES;
use crate::symbols::{self, ManagedSymbols, Native};
use crate::zword::ZwordAnalysis;
use crate::{AnalysisCounters, ReConfig};
use makingrest_static::pe::{LIST_CAP, PeSection};
use makingrest_static::{
    PeFile, Xref, direct_call_xrefs, disasm, find_all, parse_pattern, rip_relative_xrefs, run_die,
};
use makingrest_wbcore::TypedFailure;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The Zword store under the cache folder. Its layout belongs to one Zword version.
const ZWORD_STORE: &str = "zword-v0.2.7";

/// A decompile request after the router has parsed its arguments.
#[derive(Debug, Clone)]
pub struct DecompileRequest {
    pub path: PathBuf,
    pub address: Option<u64>,
    pub function: Option<String>,
    pub view: String,
    pub limit: Option<usize>,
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
    /// Compares the functions of two native builds.
    fn binary_diff(
        &self,
        _req: &BinaryDiffRequest,
        _cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        Err(bindiff::unavailable(
            "this analysis engine compares no binaries",
        ))
    }
    /// The managed methods in `library`, a local copy of the IL2CPP library that crashed, if
    /// it is the same build. `crashed` is any place in the crashed one.
    fn managed_symbols(&self, _library: &Path, _crashed: &Site) -> Result<ManagedSymbols, Native> {
        Err(Native::new(
            "unavailable",
            "this analysis engine reads no IL2CPP maps",
        ))
    }
    /// The methods that the frames of a log name, from the map of `library`, the IL2CPP
    /// library the log leads to, or else from the only map that fits. The build is never
    /// certain.
    fn log_symbols(
        &self,
        _library: Option<&Path>,
        _frames: &[&LogFrame],
    ) -> Result<LogSymbols, Native> {
        Err(Native::new(
            "unavailable",
            "this analysis engine reads no IL2CPP maps",
        ))
    }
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

fn symbol_rva(pe: &PeFile, name: &str) -> Option<u64> {
    pe.export_details()
        .into_iter()
        .find(|e| e.name == name || e.name.eq_ignore_ascii_case(name))
        .map(|e| e.rva as u64)
        .or_else(|| placeholder_rva(pe, name))
}

/// The address in `sub_12a40`, which is what a function without a name is called here.
fn placeholder_rva(pe: &PeFile, name: &str) -> Option<u64> {
    let rva = u64::from_str_radix(name.strip_prefix("sub_")?, 16).ok()?;
    pe.section_of(rva)
        .is_some_and(section_executable)
        .then_some(rva)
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
fn resolve_target_rva(pe: &PeFile, path: &Path, text: &str) -> Result<u64, String> {
    let mut text = text.trim();
    if let Some((base, number)) = text.rsplit_once('+')
        && let Some(number) = parse_hex_text(number)
    {
        let base = base.trim();
        if let Some(start) = symbol_rva(pe, base).or_else(|| parse_hex_text(base)) {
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
    symbol_rva(pe, text).ok_or_else(|| {
        format!(
            "no function or export named `{text}`. A hex address (0x...) is also accepted; use re_search kind=symbols to find one"
        )
    })
}

/// The error for a native view or search that needs Zword when it is not installed.
fn native_unavailable(what: &str, instead: &str) -> String {
    format!(
        "{what} is not available for native code: the Zword decompiler was not found; reinstall MakingRest. {instead}"
    )
}

/// Why `re_decompile` found no section at `rva`, with the call to make next.
fn unmapped_address(pe: &PeFile, rva: u64) -> String {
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
    format!(
        "rva {rva:#x} is unmapped but in the module: it falls in the headers or a gap between sections, so no code is there. Next call re_inspect with view=sections and pick an address inside an executable section"
    )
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
            return Err(unmapped_address(pe, start_rva));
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

/// Direct calls and jumps to `target_rva` and RIP-relative uses of it, in address order.
fn local_pe_xrefs(pe: &PeFile, target_rva: u64) -> Vec<Xref> {
    let mut rows = direct_call_xrefs(pe, target_rva);
    rows.extend(rip_relative_xrefs(pe, target_rva));
    rows.sort_by_key(|x| x.from_rva);
    rows.dedup_by_key(|x| x.from_rva);
    rows
}

/// Bytes read from an address for the assembly and callees views: where a native function
/// ends is not known.
const CODE_WINDOW: u64 = 256;
/// The bundled-tool analysis engine used by runs.
#[derive(Debug)]
pub struct DirectAnalysis {
    tools: AnalysisTools,
    local: LocalAnalysis,
    dotnet: DotnetAnalysis,
    zword: ZwordAnalysis,
    recovered: RecoveredIl,
}

/// Where the code of an IL2CPP method was found.
enum Il2cpp {
    /// The result made from recovered IL.
    Recovered(Value),
    /// What to read instead, and why.
    Native(DecompileRequest, Fallback),
}

impl DirectAnalysis {
    pub fn from_config(cfg: &ReConfig) -> Self {
        let tools = AnalysisTools::detect();
        let local = LocalAnalysis {
            die: tools.die.clone(),
        };
        let dotnet = DotnetAnalysis::with_timeouts(
            tools.dnspy.clone(),
            cfg.cache_dir.clone(),
            cfg.open_timeout,
            cfg.call_timeout,
        );
        let zword = ZwordAnalysis::new(
            tools.zword_mcp.clone(),
            cfg.cache_dir.join(ZWORD_STORE),
            cfg.open_timeout,
            cfg.max_output_bytes,
        );
        Self {
            tools,
            local,
            dotnet,
            zword,
            recovered: RecoveredIl::new(Some(cfg.dumps_dir.clone())),
        }
    }

    pub fn with_parts(tools: AnalysisTools, dotnet: DotnetAnalysis) -> Self {
        let local = LocalAnalysis {
            die: tools.die.clone(),
        };
        let zword = ZwordAnalysis::new(
            tools.zword_mcp.clone(),
            dotnet.cache_dir().join(ZWORD_STORE),
            Duration::from_secs(600),
            DEFAULT_CAP_BYTES,
        );
        Self {
            tools,
            local,
            dotnet,
            zword,
            recovered: RecoveredIl::default(),
        }
    }

    /// Looks for recovered IL in this folder of dumps. `with_parts` alone looks nowhere.
    pub fn with_dumps(mut self, dumps: impl Into<PathBuf>) -> Self {
        self.recovered = RecoveredIl::new(Some(dumps.into()));
        self
    }

    pub fn tools(&self) -> &AnalysisTools {
        &self.tools
    }

    pub fn dotnet(&self) -> &DotnetAnalysis {
        &self.dotnet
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
        check_cancel(cancel)?;
        hits.dedup();
        hits.truncate(limit);
        Ok(json!({"symbols": hits, "count": hits.len()}))
    }

    /// Methods of a managed target from dnSpyEx, or functions of a native one from Zword.
    fn procedures_search(
        &self,
        path: &Path,
        query: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let Some(assembly) = self.dotnet_assembly(path) else {
            if self.tools.zword_mcp.is_none() {
                return Err(native_unavailable(
                    "re_search kind=procedures",
                    "Use re_search kind=symbols for exports and imports, or kind=strings, instructions, or bytes",
                ));
            }
            return self.zword.procedures(path, query, Some(limit), cancel);
        };
        let found = self
            .dotnet
            .search_procedures_with_cancel(&assembly, query, limit, cancel);
        check_cancel(cancel)?;
        let mut rows = found.map_err(|e| format!("dnSpyEx: {e}"))?;
        rows.truncate(limit);
        Ok(json!({"procedures": rows, "count": rows.len()}))
    }

    /// Native code: pseudocode, callers, and callees from Zword, and assembly from capstone.
    /// Callers and callees come from the local scans when Zword cannot answer.
    fn decompile_native(
        &self,
        req: &DecompileRequest,
        view: &str,
        pe: &PeFile,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let has_zword = self.tools.zword_mcp.is_some();
        if view == "pseudocode" && !has_zword {
            return Err(native_unavailable(
                "re_decompile view=pseudocode",
                "Use view=assembly, callers, or callees",
            ));
        }
        let rva = match (req.address, &req.function) {
            (Some(address), _) => Ok(normalize_rva(pe, address)),
            (None, Some(function)) => resolve_target_rva(pe, &req.path, function),
            (None, None) => return Err("re_decompile needs `address` or `function`".into()),
        };
        // Zword also knows names that are not exports, so it gets a name that has no address here.
        let va = rva
            .as_ref()
            .ok()
            .map(|rva| pe.image_base.wrapping_add(*rva));
        let function = req.function.as_deref();
        if view == "pseudocode" {
            return self
                .zword
                .decompile(&req.path, va, function, req.limit, cancel);
        }
        let mut zword_error = None;
        if has_zword && matches!(view, "callers" | "callees") {
            match self
                .zword
                .references(&req.path, va, function, view, req.limit, cancel)
            {
                Ok(value) => return Ok(value),
                Err(e) => {
                    check_cancel(cancel)?;
                    zword_error = Some(e);
                }
            }
        }
        let rva = rva.map_err(|e| match &zword_error {
            Some(zword) => format!("{e}; {zword}"),
            None => e,
        })?;
        let cap = req.limit.unwrap_or(200).clamp(1, 2000);
        let export_at = |rva: u64| {
            pe.export_details()
                .into_iter()
                .find(|e| e.rva as u64 == rva)
                .map(|e| e.name)
        };
        let name = req
            .function
            .clone()
            .or_else(|| export_at(rva))
            .unwrap_or_else(|| format!("sub_{rva:x}"));
        let mut out = json!({
            "function": name,
            "address": hex_num(pe.image_base + rva),
            "rva": hex_num(rva),
        });
        if let Some(e) = zword_error {
            out["zword_error"] = json!(e);
        }
        let rows = match view {
            "assembly" => {
                let rows = self.local.disasm_range(pe, rva, rva + CODE_WINDOW, cap)?;
                out["count"] = json!(rows.len());
                out["instructions"] = json!(rows);
                return Ok(out);
            }
            "callers" => {
                let refs = local_pe_xrefs(pe, rva);
                check_cancel(cancel)?;
                refs.into_iter()
                    .take(cap)
                    .map(|r| {
                        json!({
                            "from_rva": hex_num(r.from_rva),
                            "from_va": hex_num(pe.image_base + r.from_rva),
                            "function": export_at(r.from_rva),
                            "kind": r.kind,
                            "source": "local-pe",
                        })
                    })
                    .collect::<Vec<Value>>()
            }
            "callees" => {
                out["note"] = json!(format!(
                    "from the direct calls in the {CODE_WINDOW} bytes at this address, which can reach past the end of the function; indirect calls are not listed"
                ));
                self.local_callees(pe, rva, cap)
            }
            other => {
                return Err(format!(
                    "unknown view `{other}`; use pseudocode, assembly, callers, or callees for native code"
                ));
            }
        };
        out["count"] = json!(rows.len());
        out[view] = json!(rows);
        Ok(out)
    }

    /// The targets of the direct calls capstone finds in the code at `rva`.
    fn local_callees(&self, pe: &PeFile, rva: u64, cap: usize) -> Vec<Value> {
        let mut rows: Vec<Value> = Vec::new();
        let instructions = self
            .local
            .disasm_range(pe, rva, rva + CODE_WINDOW, 512)
            .unwrap_or_default();
        for insn in instructions {
            let text = insn["text"].as_str().unwrap_or("");
            let Some(target_va) = text
                .strip_prefix("call ")
                .and_then(|args| args.split_whitespace().next())
                .and_then(parse_hex_text)
            else {
                continue;
            };
            let Some(target) = target_va.checked_sub(pe.image_base) else {
                continue;
            };
            if target == rva || rows.iter().any(|r| r["rva"] == hex_num(target)) {
                continue;
            }
            let name = pe
                .nearest_export(target as u32)
                .unwrap_or_else(|| format!("sub_{target:x}"));
            rows.push(json!({
                "rva": hex_num(target),
                "va": hex_num(target_va),
                "name": name,
                "source": "capstone",
            }));
        }
        rows.truncate(cap);
        rows
    }

    /// Reads a method of an IL2CPP game from recovered IL, or says what native code to read
    /// instead. None when the request is not about such a game, or needs no recovered IL.
    fn il2cpp(
        &self,
        req: &DecompileRequest,
        view: &str,
        pe: &PeFile,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Il2cpp>, String> {
        let Some(library) = self.recovered.library(&req.path, pe) else {
            return Ok(None);
        };
        let rva = match (req.address, &req.function) {
            (Some(address), _) => Some(normalize_rva(pe, address)),
            (None, Some(function)) => resolve_target_rva(pe, &req.path, function).ok(),
            (None, None) => None,
        };
        // An address in the player's exe is not one in the library.
        if rva.is_some() && (view != "pseudocode" || library != req.path) {
            return Ok(None);
        }
        let wanted = Wanted {
            rva,
            name: req.function.as_deref(),
        };
        let found = self.recovered.find(&library, &req.path, &wanted);
        check_cancel(cancel)?;
        let result = match found {
            Ok((_, method)) if view != "pseudocode" => Err(recovered::native_view(&method, view)),
            Ok(found) => {
                let image_base = match library == req.path {
                    true => pe.image_base,
                    false => PeFile::open(&library)?.image_base,
                };
                self.recovered
                    .decompile(&self.dotnet, &found, image_base, cancel)
            }
            Err(fallback) => Err(fallback),
        };
        check_cancel(cancel)?;
        Ok(Some(match result {
            Ok(value) => Il2cpp::Recovered(value),
            Err(fallback) => {
                let mut native = req.clone();
                // The native analysis knows no managed names, but the map has the address.
                if let (None, Some(rva)) = (rva, fallback.rva) {
                    native.path = library;
                    native.address = Some(rva);
                }
                Il2cpp::Native(native, fallback)
            }
        }))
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
            other => self.local.inspect(path, other, filter, limit),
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
            "strings" => self
                .local
                .strings_view(path, Some(query), limit.unwrap_or(200)),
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
        let mut managed_error = None;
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
                // Without Zword only dnSpyEx makes pseudocode, so its error is the one that says
                // what is wrong.
                Err(e)
                    if is_direct_assembly
                        || view == "pseudocode" && self.tools.zword_mcp.is_none() =>
                {
                    return Err(e);
                }
                // Unity Mono game exe: the name may be of native code.
                Err(e) => managed_error = Some(e),
            }
        }
        check_cancel(cancel)?;
        let pe = pe.ok_or_else(|| {
            format!(
                "re_decompile reads PE/.NET files; {} is not a readable PE image",
                req.path.display()
            )
        })?;
        if assembly.is_none() {
            match self.il2cpp(req, view, &pe, cancel)? {
                None => {}
                Some(Il2cpp::Recovered(value)) => return Ok(value),
                Some(Il2cpp::Native(native, fallback)) => {
                    let library = match native.path == req.path {
                        true => pe,
                        false => PeFile::open(&native.path)?,
                    };
                    return match self.decompile_native(&native, view, &library, cancel) {
                        Ok(mut value) => {
                            value["recovered_il"] = fallback.to_json();
                            Ok(value)
                        }
                        Err(e) => {
                            check_cancel(cancel)?;
                            Err(format!(
                                "{e}; recovered IL was not used ({}): {}",
                                fallback.status, fallback.reason
                            ))
                        }
                    };
                }
            }
        }
        self.decompile_native(req, view, &pe, cancel)
            .map_err(|e| match managed_error {
                Some(managed) if view == "pseudocode" => format!("{managed}; native code: {e}"),
                _ => e,
            })
    }

    fn binary_diff(
        &self,
        req: &BinaryDiffRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        check_cancel(cancel)?;
        self.zword.binary_diff(req, cancel)
    }

    fn log_symbols(
        &self,
        library: Option<&Path>,
        frames: &[&LogFrame],
    ) -> Result<LogSymbols, Native> {
        self.recovered.log_symbols(library, frames)
    }

    fn managed_symbols(&self, library: &Path, crashed: &Site) -> Result<ManagedSymbols, Native> {
        symbols::same_build(library, crashed)?;
        self.recovered.symbols(library)
    }

    fn counters(&self) -> AnalysisCounters {
        self.dotnet.counters()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::tests::tiny_pe;

    fn never() -> bool {
        false
    }

    fn local_only() -> DirectAnalysis {
        let tools = AnalysisTools::default();
        let dotnet = DotnetAnalysis::new(None, std::env::temp_dir(), Duration::from_secs(1));
        DirectAnalysis::with_parts(tools, dotnet)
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
    fn symbols_assembly_and_callers_are_local_and_the_rest_is_not_available() {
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
            path: exe.clone(),
            address: Some(0x1010),
            function: None,
            view: "pseudocode".into(),
            limit: None,
        };
        let err = engine.decompile(&pseudocode, &never).unwrap_err();
        assert!(err.contains("not available for native code"), "{err}");
        let err = engine
            .search(&exe, "procedures", "tick", None, &never)
            .unwrap_err();
        assert!(err.contains("not available for native code"), "{err}");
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
    }

    #[test]
    fn callees_are_the_direct_calls_at_the_address() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let mut bytes = tiny_pe(false);
        // `call 0x1010; ret` at RVA 0x1020 (file offset 0x220).
        bytes[0x220..0x226].copy_from_slice(&[0xe8, 0xeb, 0xff, 0xff, 0xff, 0xc3]);
        std::fs::write(&exe, bytes).unwrap();
        let out = local_only()
            .decompile(&miss_request(&exe, 0x1020, "callees"), &never)
            .unwrap();
        assert_eq!(out["callees"][0]["rva"], "0x1010", "{out}");
        assert_eq!(out["callees"][0]["source"], "capstone", "{out}");
    }
    #[test]
    fn callers_are_in_address_order_before_the_limit() {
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
    fn a_stopped_run_starts_no_analysis() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let engine = local_only();
        let stopped = || true;
        for result in [
            engine.inspect(&exe, "summary", None, None, &stopped),
            engine.search(&exe, "strings", "hello", None, &stopped),
            engine.decompile(&miss_request(&exe, 0x1000, "assembly"), &stopped),
        ] {
            let err = result.unwrap_err();
            assert!(err.contains("cancelled"), "{err}");
        }
    }
}
