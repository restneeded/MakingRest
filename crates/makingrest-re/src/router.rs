//! The model-facing analysis tools and how each is answered by the direct engine.

mod case;
mod compose;

use crate::analysis::{Analysis, DecompileRequest, DirectAnalysis};
use crate::bindiff::{self, DiffBuild};
use crate::crash::{self, CrashAnalysis, Site};
use crate::crashlogs::{self, LogQuery};
use crate::managed_log::{self, ManagedLog};
use crate::probe::{self, Probe, TargetKind};
use crate::query::{self, Query};
use crate::spill::{self, Spill};
use crate::symbols::{self, Native};
use crate::{ReConfig, clip};
use makingrest_memory::{
    FactOutcome, FixStatus, NewCrash, NewFact, ReFactKind, ReStatus, ReTarget, SqliteStore,
};
use makingrest_static::PeFile;
use makingrest_wbcore::{Capability, ToolProfile};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Every analysis tool the toolpack offers, in the order the model sees them.
pub const TOOL_NAMES: [&str; 15] = [
    "re_probe",
    "re_inspect",
    "re_search",
    "re_decompile",
    "re_binary_diff",
    "re_evidence",
    "re_evidence_query",
    "re_crash_analyze",
    "re_crash_logs",
    "re_crash_correlate",
    "re_analysis_case",
    "re_analysis_schema",
    "re_analysis_compose",
    "re_analysis_start",
    "re_analysis_collect",
];

/// A tool definition, independent of the agent's own tool types.
#[derive(Debug, Clone, PartialEq)]
pub struct ReSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

/// What a call hands back to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReOutput {
    pub ok: bool,
    pub content: String,
}

impl ReOutput {
    fn ok(value: Value) -> Self {
        Self {
            ok: true,
            content: value.to_string(),
        }
    }

    fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            content: message.into(),
        }
    }

    /// Whether an error is already in the envelope tools answer with, and not plain text.
    /// A composition that stopped is, since it also carries what succeeded.
    pub fn is_envelope(&self) -> bool {
        !self.ok && self.content.starts_with('{')
    }
}

/// Counters for the eval and the run's debrief.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReStats {
    /// dnSpy analysis runs started.
    pub analysis_runs: u32,
    /// Cache hits served from disk without a new analysis run.
    pub cache_hits: u32,
    /// Results written to scratch instead of sent whole.
    pub spilled: u32,
    /// Bytes kept out of the conversation by spilling.
    pub bytes_kept_out: u64,
}

fn object(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

const INSPECT_VIEWS_NATIVE: [&str; 8] = [
    "summary",
    "sections",
    "imports",
    "exports",
    "strings",
    "load_config",
    "resources",
    "entropy",
];
const INSPECT_VIEWS_DOTNET: [&str; 10] = [
    "summary",
    "sections",
    "imports",
    "exports",
    "strings",
    "load_config",
    "resources",
    "entropy",
    "types",
    "native",
];

const INSPECT_DESC_NATIVE: &str = "Read binary structure locally. PE views: summary (timestamp, image base, entry RVA, subsystem, .NET flag, overlay, Detect It Easy packer/compiler), sections, imports/exports (incl. delay-load, ordinal, forwarded), strings, load_config (TLS callbacks, CFG, security cookie, SafeSEH), resources, entropy (file, sections, runs).";
const INSPECT_DESC_DOTNET: &str = "Read binary structure. types: .NET types with base, interfaces, members, enums, constants, and Unity Mono field offsets; native: P/Invoke and interop structs. Falls back to dnSpyEx when metadata is unreadable. PE views (all others) read locally.";
const INSPECT_DESC_BOTH: &str = "Read binary structure. PE views (all but types and native) read locally. On managed targets, types: .NET types with base, interfaces, members, enums, constants, and Unity Mono field offsets; native: P/Invoke and interop structs.";

const DECOMPILE_DESC_NATIVE: &str = "Read one native PE function: Zword C pseudocode, capstone assembly, callers, or callees. Without Zword, assembly still works and callers/callees use a local scan of direct calls and references. Give address or function; re_search kind=procedures finds one.";
const DECOMPILE_DESC_DOTNET: &str = "Read one .NET method with dnSpyEx: C# pseudocode, IL assembly, callers, or callees, with the calls it makes and fields it uses. Give function as Type.Method, Namespace.Type::Method, or a type name. callers of Type.field lists its reads and writes.";
const DECOMPILE_DESC_BOTH: &str = "Read one function by address or name. .NET: dnSpyEx C# and IL. Native: Zword C pseudocode, callers, and callees, and capstone assembly; without Zword, assembly still works and callers/callees use a local scan of direct calls and references.";

/// The full specification, independent of a run's profile.
pub fn specs() -> Vec<ReSpec> {
    let mut all = operation_specs();
    all.extend(compose::tool_specs());
    all.extend(compose::job::specs());
    all
}

/// The specification of each tool that does one operation.
fn operation_specs() -> Vec<ReSpec> {
    let path = json!({"type": "string", "description": "File or folder, absolute or relative to the working directory."});
    let limit = json!({"type": "integer", "description": "Max items."});
    let view_all: Vec<&str> = INSPECT_VIEWS_DOTNET.to_vec();
    vec![
        ReSpec {
            name: "re_probe",
            description: "Call first (free, never runs the target): format (PE, .NET, ELF, Mach-O, minidump), architecture, SHA-256, PE sections and imported DLLs, ready tools (Zword, dnSpyEx, Detect It Easy), and findings from earlier runs.",
            parameters: object(json!({"path": path}), &["path"]),
        },
        ReSpec {
            name: "re_inspect",
            description: INSPECT_DESC_BOTH,
            parameters: object(
                json!({
                    "path": path,
                    "view": {"type": "string", "enum": view_all, "description": "Default summary."},
                    "filter": {"type": "string", "description": "Only entries containing this."},
                    "limit": limit,
                }),
                &["path"],
            ),
        },
        ReSpec {
            name: "re_search",
            description: "Search strings; symbols (PE exports/imports, .NET type/method names); procedures (native functions via Zword, .NET methods by name); instructions (capstone disassembly text) and bytes (IDA-style pattern, `48 8B ?? 05`), both over executable sections.",
            parameters: object(
                json!({
                    "path": path,
                    "query": {"type": "string"},
                    "kind": {"type": "string", "enum": ["strings", "symbols", "procedures", "instructions", "bytes"], "description": "Default strings."},
                    "limit": limit,
                }),
                &["path", "query"],
            ),
        },
        ReSpec {
            name: "re_decompile",
            description: DECOMPILE_DESC_BOTH,
            parameters: object(
                json!({
                    "path": path,
                    "address": {"type": "string", "description": "VA or RVA, such as 0x140012a40 or 0x12a40."},
                    "function": {"type": "string", "description": "Name, if no address; .NET, IL2CPP: Type.Method."},
                    "view": {"type": "string", "enum": ["pseudocode", "assembly", "callers", "callees"], "description": "Default pseudocode."},
                    "limit": limit,
                }),
                &["path"],
            ),
        },
        ReSpec {
            name: "re_binary_diff",
            description: "Compare the functions of two native builds (Zword, static). summary: counts and most changed; unmatched: several equal candidates; pair: one function's code and pseudocode changes. Rows have names, RVAs, stable ids, basis, similarity, and confidence. Matches are inferred; `partial` says what was missed.",
            parameters: object(
                json!({
                    "old_path": {"type": "string"},
                    "new_path": {"type": "string"},
                    "old_sha256": {"type": "string", "description": "Refuse any other file."},
                    "new_sha256": {"type": "string"},
                    "view": {"type": "string", "enum": bindiff::VIEWS},
                    "function": {"type": "string", "description": "For pair: name, VA, RVA, or a row's id."},
                    "side": {"type": "string", "enum": ["old", "new"], "description": "Build of function, from, and to. Default old; new for added."},
                    "name_contains": {"type": "string"},
                    "from": {"type": "string", "description": "VA or RVA."},
                    "to": {"type": "string"},
                    "detail": {"type": "string", "enum": ["brief", "full"]},
                    "offset": {"type": "integer", "description": "From next_offset."},
                    "limit": {"type": "integer", "description": "Default 32, max 256."},
                }),
                &["old_path", "new_path"],
            ),
        },
        ReSpec {
            name: "re_evidence",
            description: "Evidence store. handle (rs_...): read back a large result by line page or grep. evidence_id (ev_...): resolve a legacy handle or show the saved row. path + record: save findings about that binary (kept across compactions, executors, and runs). path alone: list its findings and result handles, filtered by kind and query.",
            parameters: object(
                json!({
                    "handle": {"type": "string"},
                    "evidence_id": {"type": "string"},
                    "path": {"type": "string", "description": "Target binary."},
                    "record": {
                        "type": "array",
                        "description": "Findings to save.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": {"type": "string", "enum": ["symbol", "struct", "offset", "finding", "note", "crash"]},
                                "key": {"type": "string", "description": "Address, struct/field name, topic, or crash signature."},
                                "value": {"type": "string", "description": "Name, layout, offset, conclusion, or root cause."},
                                "status": {"type": "string", "enum": ["observed", "inferred", "confirmed", "refuted", "diagnosed", "fixed", "wontfix"]},
                                "evidence_id": {"type": "string"}
                            },
                            "required": ["kind", "key", "value"]
                        }
                    },
                    "kind": {"type": "string", "enum": ["symbol", "struct", "offset", "finding", "note"], "description": "Listing: only this kind."},
                    "query": {"type": "string", "description": "Listing: key or value contains this."},
                    "offset": {"type": "integer", "description": "First line, from 0."},
                    "limit": {"type": "integer", "description": "Lines or findings, max 200."},
                    "grep": {"type": "string", "description": "Only lines containing this."},
                }),
                &[],
            ),
        },
        ReSpec {
            name: "re_evidence_query",
            description: "Query a stored JSON result (rs_... handle from any re_* tool or a workbench overflow) instead of reading it by line: filter, join or diff with another stored result by a stable key, sort, top, distinct, or count by group. Returns matching rows, each row's source path in at, and the total. Paths: frames[*].actors[0].name, [\"odd.key\"].",
            parameters: object(
                json!({
                    "handle": {"type": "string"},
                    "path": {"type": "string", "description": "Rows, usually ending in [*]. Default $, the whole result."},
                    "select": {"type": "array", "items": {"type": "string"}, "description": "Fields to return, as paths inside a row. Default all."},
                    "where": {
                        "type": "array",
                        "description": "Filters that must all pass. Give eq, or null: true for null or absent, false for set.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "eq": {"anyOf": [{"type": "string"}, {"type": "number"}, {"type": "boolean"}]},
                                "null": {"type": "boolean"}
                            },
                            "required": ["path"]
                        }
                    },
                    "join": {
                        "type": "object",
                        "description": "Pair each row left by where with rows of another stored result whose key is equal. Then select, sort, and group paths start with left. or right., and right_at gives the right source path. Whole numbers match exactly and equal their 0x text; other text matches as it is, so \"42\" is not 42. Null, absent, array, and object keys never match. To filter the right side, save a filtered query and join that handle.",
                        "properties": {
                            "handle": {"type": "string", "description": "The right result."},
                            "path": {"type": "string", "description": "The right rows, such as rows[*]."},
                            "on": {"type": "string", "description": "Key path inside both rows, or give left_key and right_key."},
                            "left_key": {"type": "string"},
                            "right_key": {"type": "string"},
                            "kind": {"type": "string", "enum": ["inner", "left"], "description": "Default inner. left keeps unmatched rows, with right null."},
                            "many": {"type": "boolean", "description": "Allow repeated right keys and return every match. Default false: a repeat is an error."}
                        },
                        "required": ["handle", "path"]
                    },
                    "diff": {
                        "type": "object",
                        "description": "Compare these rows (before) with rows of another stored result (after) by a key unique on both sides; keys match as in join. Each record has diff (added, removed, changed, unchanged), key, and changes ({path, before, after}) or the whole after or before row. Counts of all four come in diff. where, select, sort, and group then read records: paths start with diff, key, changes, before., or after. Rows without a usable key count as removed or added. Not with join.",
                        "properties": {
                            "handle": {"type": "string", "description": "The after result; may be the same handle with another path."},
                            "path": {"type": "string", "description": "The after rows."},
                            "on": {"type": "string", "description": "Key path inside both rows, or give left_key (before) and right_key (after)."},
                            "left_key": {"type": "string"},
                            "right_key": {"type": "string"},
                            "compare": {"type": "array", "items": {"type": "string"}, "description": "Compare only these paths. Default the whole row."},
                            "ignore": {"type": "array", "items": {"type": "string"}, "description": "Or compare all but these; * is allowed."},
                            "kinds": {"type": "array", "items": {"type": "string", "enum": ["added", "removed", "changed", "unchanged"]}, "description": "Records to return. Default all."}
                        },
                        "required": ["handle", "path"]
                    },
                    "sort": {
                        "type": "array",
                        "description": "Order, first key first, max 4. Numbers, then 0x addresses, text, booleans, arrays, objects; null and absent always last. Ties keep source order. With group, path is key or count.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "order": {"type": "string", "enum": ["asc", "desc"]}
                            },
                            "required": ["path", "order"]
                        }
                    },
                    "top": {"type": "integer", "description": "Keep only the first N rows or groups, still paged. Needs sort or group."},
                    "distinct": {"type": "boolean", "description": "Each selected value once, with how many rows hold it in counts."},
                    "group": {"type": "string", "description": "Path inside a row. Returns {key, count} per value, or {missing, count} where absent, largest first. Not with select or distinct."},
                    "limit": {"type": "integer", "description": "Rows, default 20, max 200."},
                    "cursor": {"type": "string", "description": "next_cursor of the last page; change nothing else but limit."},
                    "save": {"type": "boolean", "description": "Also keep the whole answer as a new handle, under rows[*]."},
                }),
                &["handle"],
            ),
        },
        ReSpec {
            name: "re_crash_analyze",
            description: "Read a Windows minidump locally: exception, faulting module, base, RVA, thread, top frames as module+RVA (IL2CPP: method), registers, main modules; full stack walk and module list via handle. Saves the signature, so repeats show earlier diagnoses.",
            parameters: object(
                json!({
                    "path": {"type": "string", "description": "The .dmp file."},
                    "frames": {"type": "integer", "description": "Top frames, default 12."},
                    "modules": {"type": "integer", "description": "Default 12."},
                }),
                &["path"],
            ),
        },
        ReSpec {
            name: "re_crash_logs",
            description: "Find recent crashes, newest first: Event Log Application Error (1000), WER (1001), and .NET (1026) with module+offset and exception code; WER, CrashDumps, engine dump files; recent log errors, exit codes, managed stacks.",
            parameters: object(
                json!({
                    "process": {"type": "string", "description": "Only this program, e.g. game.exe."},
                    "sources": {"type": "array", "items": {"type": "string", "enum": ["events", "dumps", "logs"]}, "description": "Default all."},
                    "since_hours": {"type": "integer"},
                    "dirs": {"type": "array", "items": {"type": "string"}, "description": "Extra log folders."},
                    "limit": {"type": "integer", "description": "Per source, default 6."},
                }),
                &[],
            ),
        },
        ReSpec {
            name: "re_crash_correlate",
            description: "Explain a crash site: Zword decompilation of the faulting function and next frames in that module from the local binary, assembly around the fault, callers, and struct layouts, offsets, and earlier diagnoses from the evidence store. Give dump, or module and rva.",
            parameters: object(
                json!({
                    "dump": {"type": "string", "description": "A .dmp file."},
                    "module": {"type": "string", "description": "Without dump: module, e.g. game.dll."},
                    "rva": {"type": "string", "description": "Without dump: RVA, e.g. 0x1a2b3c."},
                    "binary": {"type": "string", "description": "Local module copy, if not at the crashed process's load path."},
                    "frames": {"type": "integer", "description": "Frames in that module, default 3."},
                }),
                &[],
            ),
        },
        case::spec(),
    ]
}

/// The profile-filtered tool specification shown to one run.
pub fn specs_for(profile: &ToolProfile) -> Vec<ReSpec> {
    let has_native = profile.capabilities.contains(&Capability::AnalysisNative);
    let has_dotnet = profile.capabilities.contains(&Capability::AnalysisDotnet);
    let views: Vec<&str> = if has_dotnet {
        INSPECT_VIEWS_DOTNET.to_vec()
    } else {
        INSPECT_VIEWS_NATIVE.to_vec()
    };
    let mut out = Vec::new();
    for mut spec in specs() {
        match spec.name {
            "re_inspect" => {
                spec.description = match (has_native, has_dotnet) {
                    (true, true) => INSPECT_DESC_BOTH,
                    (false, true) => INSPECT_DESC_DOTNET,
                    _ => INSPECT_DESC_NATIVE,
                };
                if let Some(view) = spec
                    .parameters
                    .get_mut("properties")
                    .and_then(|p| p.get_mut("view"))
                {
                    view["enum"] = json!(views);
                }
            }
            "re_decompile" => {
                spec.description = match (has_native, has_dotnet) {
                    (true, true) => DECOMPILE_DESC_BOTH,
                    (false, true) => DECOMPILE_DESC_DOTNET,
                    _ => DECOMPILE_DESC_NATIVE,
                };
            }
            _ => {}
        }
        out.push(spec);
    }
    out
}

/// The toolpack for one run.
pub struct ReToolkit {
    cfg: ReConfig,
    spill: Spill,
    engine: Arc<dyn Analysis>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    probes: HashMap<PathBuf, Probe>,
    last_target: Option<PathBuf>,
    /// The hash of the target the current call is about, for indexing its evidence.
    current: Option<String>,
    /// What the current call asked for, kept with a saved result.
    asked: String,
    /// The run the current call's findings are recorded under, when not the toolkit's own.
    finder: Option<String>,
    store: Option<SqliteStore>,
    store_failed: bool,
    /// Spill counters; analysis counters come from the engine.
    spilled: u32,
    bytes_kept_out: u64,
    /// Analysed dumps, by path, so correlation does not parse them again.
    crashes: HashMap<PathBuf, CrashAnalysis>,
    /// A smaller output cap for the parts of a combined answer.
    budget: Option<usize>,
}

impl std::fmt::Debug for ReToolkit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReToolkit")
            .field("scratch", &self.cfg.scratch_dir)
            .field("cache", &self.cfg.cache_dir)
            .finish()
    }
}

impl ReToolkit {
    pub fn new(cfg: ReConfig) -> Self {
        let engine = Arc::new(DirectAnalysis::from_config(&cfg));
        Self::with_analysis(cfg, engine)
    }

    /// A toolkit on an injected engine, used by tests and the offline eval.
    pub fn with_analysis(cfg: ReConfig, engine: Arc<dyn Analysis>) -> Self {
        let spill = Spill::new(cfg.scratch_dir.clone(), cfg.max_output_bytes);
        Self {
            cfg,
            spill,
            engine,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn config(&self) -> &ReConfig {
        &self.cfg
    }

    pub fn stats(&self) -> ReStats {
        let inner = self.lock();
        let c = self.engine.counters();
        ReStats {
            analysis_runs: c.analysis_runs,
            cache_hits: c.cache_hits,
            spilled: inner.spilled,
            bytes_kept_out: inner.bytes_kept_out,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs a tool. `workdir` resolves relative paths; `cancel` cuts a slow call short
    /// when the run is stopped.
    pub fn call(
        &self,
        name: &str,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> ReOutput {
        self.call_for(None, name, args, workdir, cancel)
    }

    /// `call` for an executor that shares its planner's toolkit: findings it records are
    /// its own. Targets and crashes stay with the toolkit's run, which goes on with them.
    pub fn call_for(
        &self,
        finder: Option<&str>,
        name: &str,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> ReOutput {
        if name == compose::COMPOSE {
            return self.compose(finder, args, workdir, cancel);
        }
        if name == compose::job::START {
            return self.start_job(finder, args, workdir, cancel);
        }
        if name == compose::job::COLLECT {
            return self.collect_job(finder, args, cancel);
        }
        match self.run(finder, name, args, workdir, cancel).0 {
            Ok(value) => ReOutput::ok(value),
            Err(message) => ReOutput::err(message),
        }
    }

    /// Runs one operation. Also gives the hash of the target it was about.
    fn run(
        &self,
        finder: Option<&str>,
        name: &str,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> (Result<Value, String>, Option<String>) {
        let mut inner = self.lock();
        inner.finder = finder.map(str::to_string);
        inner.current = None;
        inner.asked = asked_for(args);
        let result = match name {
            "re_probe" => self.re_probe(&mut inner, args, workdir),
            "re_inspect" => self.re_inspect(&mut inner, args, workdir, cancel),
            "re_search" => self.re_search(&mut inner, args, workdir, cancel),
            "re_decompile" => self.re_decompile(&mut inner, args, workdir, cancel),
            "re_binary_diff" => self.re_binary_diff(&mut inner, args, workdir, cancel),
            "re_evidence" => self.re_evidence(&mut inner, args, workdir),
            "re_evidence_query" => self.re_evidence_query(&mut inner, args),
            "re_crash_analyze" => self.re_crash_analyze(&mut inner, args, workdir),
            "re_crash_logs" => self.re_crash_logs(&mut inner, args, workdir),
            "re_crash_correlate" => self.re_crash_correlate(&mut inner, args, workdir, cancel),
            case::CASE => self.re_analysis_case(&mut inner, args, workdir),
            compose::SCHEMA => compose::schema(args),
            other => Err(format!("unknown reverse engineering tool `{other}`")),
        };
        (result, inner.current.take())
    }

    fn probe_target(
        &self,
        inner: &mut Inner,
        workdir: &Path,
        path_arg: &str,
    ) -> Result<(PathBuf, PathBuf, Probe), String> {
        let path = resolve(workdir, path_arg);
        let probe = match inner.probes.get(&path) {
            Some(p) => p.clone(),
            None => {
                let p = probe::probe(&path)?;
                inner.probes.insert(path.clone(), p.clone());
                p
            }
        };
        let target = probe.main_binary.clone().unwrap_or_else(|| path.clone());
        inner.last_target = Some(path.clone());
        Ok((path, target, probe))
    }

    // ---- analysis tools ------------------------------------------------------------

    fn re_probe(&self, inner: &mut Inner, args: &Value, workdir: &Path) -> Result<Value, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let probe = probe::probe(&path)?;
        let tools = self.engine.tools();
        inner.last_target = Some(path.clone());
        let mut out = json!({
            "target": {
                "path": probe.path.display().to_string(),
                "kind": probe.kind,
                "arch": probe.arch,
                "size": probe.size,
                "sha256": probe.short_hash(),
            },
        });
        if !probe.notes.is_empty() {
            out["notes"] = json!(probe.notes);
        }
        if let Some(main) = &probe.main_binary {
            out["target"]["main_binary"] = json!(main.display().to_string());
        }
        let binary = probe.main_binary.clone().unwrap_or(path.clone());
        if matches!(
            probe.kind,
            TargetKind::Pe
                | TargetKind::DotnetAssembly
                | TargetKind::UnityMono
                | TargetKind::UnityIl2Cpp
        ) && let Ok(pe) = PeFile::open(&binary)
        {
            let imports = pe.imports();
            out["pe"] = json!({
                "image_base": format!("{:#x}", pe.image_base),
                "entry_rva": format!("{:#x}", pe.entry_rva),
                "sections": pe.sections.iter().map(|s| format!("{} {} {:#x}", s.name, s.flags(), s.rva)).collect::<Vec<_>>(),
                "imports": imports.iter().take(40).map(|(dll, f)| format!("{dll} ({})", f.len())).collect::<Vec<_>>(),
                "exports": pe.exports().len(),
            });
        }
        out["backends"] = tools.clone();
        out["next"] = json!(next_steps(&probe, &tools));
        inner.current = Some(probe.sha256.clone());
        if let Some(known) = self.remember_target(inner, &probe) {
            out["known"] = known;
        }
        inner.probes.insert(path, probe);
        Ok(out)
    }

    fn re_inspect(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let (_, target, probe) = self.probe_target(inner, workdir, str_arg(args, "path")?)?;
        let view = args["view"].as_str().unwrap_or("summary");
        let filter = args["filter"].as_str().filter(|f| !f.is_empty());
        let limit = args["limit"].as_u64().map(|n| n as usize);
        inner.current = Some(probe.sha256.clone());
        let value = self.engine.inspect(&target, view, filter, limit, cancel)?;
        Ok(self.spilled(inner, "re_inspect", &value))
    }

    fn re_search(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let (_, target, probe) = self.probe_target(inner, workdir, str_arg(args, "path")?)?;
        let query = str_arg(args, "query")?;
        let kind = args["kind"].as_str().unwrap_or("strings");
        let limit = args["limit"].as_u64().map(|n| n as usize);
        inner.current = Some(probe.sha256.clone());
        let value = self.engine.search(&target, kind, query, limit, cancel)?;
        Ok(self.spilled(inner, "re_search", &value))
    }

    fn re_decompile(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let (_, target, probe) = self.probe_target(inner, workdir, str_arg(args, "path")?)?;
        let view = args["view"].as_str().unwrap_or("pseudocode");
        if !matches!(view, "pseudocode" | "assembly" | "callers" | "callees") {
            return Err(format!(
                "unknown view `{view}`; use pseudocode, assembly, callers, or callees"
            ));
        }
        let address = match args["address"].as_str().filter(|a| !a.trim().is_empty()) {
            Some(text) => Some(parse_address(text)?),
            None => None,
        };
        let function = args["function"]
            .as_str()
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(str::to_string);
        if address.is_none() && function.is_none() {
            return Err("re_decompile needs `address` or `function`".into());
        }
        let limit = args["limit"].as_u64().map(|n| n as usize);
        inner.current = Some(probe.sha256.clone());
        let req = DecompileRequest {
            path: target,
            address,
            function,
            view: view.to_string(),
            limit,
        };
        let value = self.engine.decompile(&req, cancel)?;
        Ok(self.spilled(inner, "re_decompile", &value))
    }

    fn re_binary_diff(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        bindiff::check(args)?;
        let mut notes = Vec::new();
        let mut build = |side: &str| -> Result<DiffBuild, String> {
            // Hashed on every call: a page must be about the same bytes as the one before.
            let path = resolve(workdir, str_arg(args, &format!("{side}_path"))?);
            inner.probes.remove(&path);
            let (_, target, probe) = self.probe_target(inner, workdir, &path.to_string_lossy())?;
            if probe.kind == TargetKind::DotnetAssembly {
                notes.push(format!(
                    "{side} is a .NET assembly: only its native code is compared, not its IL methods"
                ));
            }
            inner.current = Some(probe.sha256.clone());
            Ok(DiffBuild::new(target, &probe.sha256))
        };
        let old = build("old")?;
        let new = build("new")?;
        let req = bindiff::request(args, old, new)?;
        let mut value = self.engine.binary_diff(&req, cancel)?;
        if !notes.is_empty() {
            value["notes"] = json!(notes);
        }
        // An outline may leave out where the page is, so it is put beside the preview.
        let page = bindiff::page(&value);
        let given = inner.budget;
        let cap = given.unwrap_or(self.spill.cap());
        inner.budget = Some(cap.saturating_sub(page.to_string().len() + 8));
        let (mut out, capped) = self.spilled_with(inner, "re_binary_diff", &value);
        inner.budget = given;
        if capped.handle.is_some() {
            out["result"]["page"] = page;
        }
        Ok(out)
    }

    fn re_evidence(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
    ) -> Result<Value, String> {
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(80) as usize;
        let grep = args["grep"].as_str();
        if let Some(handle) = args["handle"].as_str() {
            let path = self.find_spill(inner, handle).ok_or_else(|| {
                format!("no stored result `{handle}`. Handles look like rs_ and 12 hex digits")
            })?;
            return spill::read_lines(&path, offset, limit, grep, self.spill.cap());
        }
        if let Some(target) = args["path"]
            .as_str()
            .filter(|_| args["evidence_id"].is_null())
        {
            let path = resolve(workdir, target);
            let hash = self
                .target_hash(inner, &path)
                .ok_or_else(|| format!("could not read {}", path.display()))?;
            return match args["record"].as_array() {
                Some(items) => self.record_findings(inner, &hash, items),
                None => self.list_findings(inner, &hash, args),
            };
        }
        let Some(id) = args["evidence_id"].as_str() else {
            return Err("re_evidence needs `handle`, `evidence_id`, or `path`".into());
        };
        let row = self
            .store(inner)
            .and_then(|s| s.re_find_evidence(id).ok().flatten());
        let Some(row) = row else {
            return Err(format!(
                "no stored evidence `{id}`; legacy evidence rows are readable when the memory database is configured"
            ));
        };
        if let Some(handle) = &row.handle
            && let Some(path) = self.find_spill(inner, handle)
        {
            let mut page = spill::read_lines(&path, offset, limit, grep, self.spill.cap())?;
            page["handle"] = json!(handle);
            return Ok(page);
        }
        Ok(json!({
            "evidence_id": row.evidence_id,
            "tool": row.tool,
            "summary": row.summary,
            "handle": row.handle,
            "run_id": row.run_id,
            "note": "legacy evidence row; the full payload is available only from a cached rs_... handle",
        }))
    }

    /// Answers a structured query over a stored result. The source is never changed; a
    /// saved answer is a new result that names the one it came from.
    fn re_evidence_query(&self, inner: &mut Inner, args: &Value) -> Result<Value, String> {
        let handle = str_arg(args, "handle")?.trim();
        let query = Query::parse(handle, args)?;
        let (data, source, target) = self.stored_json(inner, handle)?;
        // A result joined to or compared with itself is read once.
        let other = match query.right_handle() {
            Some(right) if right != handle => Some(self.stored_json(inner, right)?),
            _ => None,
        };
        let mut head = Map::new();
        if query.right_handle().is_some() {
            let right = other.as_ref().map_or(&source, |(_, source, _)| source);
            head.insert("right_source".into(), right.clone());
        }
        head.insert("source".into(), source);
        // A saved join or diff belongs to the target of its left side.
        if target.is_some() {
            inner.current = target;
        }
        let right = other.as_ref().map_or(&data, |(data, _, _)| data);
        let found = query.run(&data, Some(right))?;
        if query.save {
            let derived = query.derived(handle, &found)?;
            let (saved, file, bytes) = self.spill.keep("re_evidence_query", &derived)?;
            inner.asked = clip(&query.path_text(), 60);
            self.note_spill(inner, &saved, &file, "re_evidence_query", bytes, bytes);
            head.insert("saved".into(), json!({"handle": saved, "bytes": bytes}));
        }
        Ok(query.page(head, &found, self.spill.cap().min(query::MAX_INLINE_BYTES)))
    }

    /// A stored result as JSON, what an answer says of it, and the target it is about.
    fn stored_json(
        &self,
        inner: &mut Inner,
        handle: &str,
    ) -> Result<(Value, Value, Option<String>), String> {
        let path = self.find_spill(inner, handle).ok_or_else(|| {
            format!(
                "no stored result `{}`. Handles look like rs_ and 12 hex digits",
                clip(handle, 80)
            )
        })?;
        let data = query::load(handle, &path)?;
        let known = self
            .store(inner)
            .and_then(|s| s.re_spill(handle).ok().flatten());
        let mut source = json!({"handle": handle});
        // Without an index row, the note beside the file still names the tool.
        if let Some(tool) = known
            .as_ref()
            .map(|k| k.tool.clone())
            .or_else(|| std::fs::read_to_string(path.with_extension("tool")).ok())
        {
            source["tool"] = json!(clip(&tool, 100));
        }
        let target = known.and_then(|k| k.target_hash);
        if let Some(hash) = &target {
            source["target"] = json!(clip(hash, 17));
        }
        let from = &data["derived_from"];
        for (name, from) in [
            ("derived_from", &from["handle"]),
            ("derived_from_right", &from["join"]["handle"]),
            ("derived_from_right", &from["diff"]["handle"]),
        ] {
            if let Some(from) = from.as_str().filter(|from| spill::valid_handle(from)) {
                source[name] = json!(from);
            }
        }
        Ok((data, source, target))
    }

    // ---- crash diagnosis -----------------------------------------------------------

    /// Reads a minidump, naming the managed methods of an IL2CPP game whose library is found.
    fn read_dump(
        &self,
        path: &Path,
        workdir: &Path,
        frames: usize,
        modules: usize,
    ) -> Result<CrashAnalysis, String> {
        crash::analyze_with(path, frames, modules, &|site| {
            let library = locate_binary(site, workdir, path.parent());
            self.managed_symbols(library.as_deref(), site)
        })
    }

    fn managed_symbols(
        &self,
        library: Option<&Path>,
        site: &Site,
    ) -> Result<symbols::ManagedSymbols, Native> {
        let library = library.ok_or_else(|| {
            Native::new(
                "missing_library",
                format!("{} was not found on this machine", site.name),
            )
        })?;
        self.engine.managed_symbols(library, site)
    }

    fn re_crash_analyze(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
    ) -> Result<Value, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let frames = args["frames"].as_u64().unwrap_or(12).clamp(1, 64) as usize;
        let modules = args["modules"].as_u64().unwrap_or(12).clamp(1, 200) as usize;
        let analysis = self.read_dump(&path, workdir, frames, modules)?;
        let mut out = analysis.summary.clone();

        // The full stack walk is always kept, however small the summary.
        match self.spill.keep("re_crash_analyze", &analysis.full) {
            Ok((handle, file, bytes)) => {
                self.note_spill(inner, &handle, &file, "re_crash_analyze", bytes, bytes);
                out["full"] = json!({
                    "handle": handle,
                    "has": "every thread's stack and every module with version and debug id",
                    "read": format!("re_evidence {{\"handle\": \"{handle}\", \"grep\": \"...\"}}"),
                });
            }
            Err(e) => out["full"] = json!(format!("not saved: {e}")),
        }

        let blamed = analysis.blamed.clone();
        let local = blamed
            .as_ref()
            .map(|b| PathBuf::from(&b.path))
            .filter(|p| p.is_file());
        if let Some(signature) = &analysis.signature {
            let target = local.as_ref().and_then(|p| self.target_hash(inner, p));
            let run_id = self.cfg.run_id.clone();
            let dump = path.display().to_string();
            if let Some(store) = self.store(inner) {
                match store.re_record_crash(&NewCrash {
                    signature,
                    exception_name: &analysis.exception_name,
                    target_hash: target.as_deref(),
                    dump_path: Some(&dump),
                    run_id: run_id.as_deref(),
                }) {
                    Ok(record) if record.count > 1 || record.root_cause.is_some() => {
                        out["known"] = json!({
                            "seen": record.count,
                            "status": record.fix_status,
                            "root_cause": record.root_cause,
                        });
                    }
                    Ok(_) => out["saved"] = json!("new signature, recorded"),
                    Err(e) => out["saved"] = json!(format!("not recorded: {e}")),
                }
            }
        }

        let mut next = Vec::new();
        if let Some(b) = &blamed {
            if local.is_some() {
                next.push(format!(
                    "re_crash_correlate {{\"dump\": \"{}\"}} decompiles {} and its callers",
                    path.display(),
                    b.label()
                ));
            } else {
                next.push(format!(
                    "re_crash_correlate {{\"dump\": \"{}\", \"binary\": \"<local copy of {}>\"}}: {} is not on this machine",
                    path.display(),
                    b.name,
                    b.path
                ));
            }
        }
        if analysis.signature.is_some() {
            next.push("when the cause is found, save it: re_evidence record kind=crash key=<signature> status=diagnosed".into());
        }
        out["next"] = json!(next);
        inner.crashes.insert(path, analysis);
        // Large frame or module counts were asked for; past twice the cap, spill.
        inner.budget = Some(self.cfg.max_output_bytes * 2);
        let value = self.spilled_raw(inner, "re_crash_analyze", &out);
        inner.budget = None;
        Ok(value)
    }

    fn re_crash_logs(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
    ) -> Result<Value, String> {
        let mut query = LogQuery {
            process: args["process"]
                .as_str()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
            limit: args["limit"].as_u64().unwrap_or(6).clamp(1, 50) as usize,
            since_hours: args["since_hours"].as_u64(),
            dirs: args["dirs"]
                .as_array()
                .map(|d| {
                    d.iter()
                        .filter_map(Value::as_str)
                        .map(|p| resolve(workdir, p))
                        .collect()
                })
                .unwrap_or_default(),
            ..LogQuery::default()
        };
        if let Some(sources) = args["sources"].as_array() {
            let has = |s: &str| sources.iter().any(|v| v.as_str() == Some(s));
            query.events = has("events");
            query.dumps = has("dumps");
            query.logs = has("logs");
        }
        let found = crashlogs::collect(&query, &self.cfg.log_dirs);

        let store = self.store(inner);
        let events: Vec<String> = found
            .events
            .iter()
            .map(|e| {
                let mut line = e.line();
                if let Some(sig) = e.signature()
                    && let Some(store) = store
                    && let Ok(Some(known)) = store.re_crash(&sig.key())
                {
                    line.push_str(&format!(" [known: {}]", known.line()));
                }
                line
            })
            .collect();
        let newest_dump = found.dumps.iter().find_map(|d| d.dump.clone()).or_else(|| {
            found
                .events
                .iter()
                .flat_map(|e| e.files.iter())
                .map(PathBuf::from)
                .find(|p| p.is_file() && p.extension().is_some_and(|x| x != "xml"))
        });
        let mut out = json!({});
        if query.events {
            out["events"] = json!(events);
        }
        if query.dumps {
            out["dumps"] = json!(found.dumps.iter().map(|d| d.line()).collect::<Vec<_>>());
        }
        if query.logs {
            let mut full = Vec::new();
            out["logs"] = json!(
                found
                    .logs
                    .iter()
                    .map(|l| {
                        let mut v = json!({
                            "file": l.path.display().to_string(),
                            "time": crash::iso_secs(l.time),
                            "lines": l.lines,
                        });
                        if !l.exit_codes.is_empty() {
                            v["exit_codes"] = json!(l.exit_codes);
                        }
                        if !l.managed.groups.is_empty() {
                            let found = self.log_symbols(&l.managed);
                            let status = managed_log::status_json(&found);
                            full.push(json!({
                                "file": l.path.display().to_string(),
                                "tail_only": l.tail_only,
                                "groups_omitted": l.managed.omitted,
                                "managed_symbols": status,
                                "exceptions": managed_log::full_json(&l.managed, &found),
                            }));
                            let shown = managed_log::short_json(&l.managed, &found);
                            let more = l.managed.groups.len() + l.managed.omitted
                                - shown.as_array().map_or(0, Vec::len);
                            v["exceptions"] = shown;
                            if more > 0 {
                                v["more_exceptions"] = json!(more);
                            }
                            if l.tail_only {
                                v["tail_only"] = json!(true);
                            }
                            v["managed_symbols"] = status;
                        }
                        v
                    })
                    .collect::<Vec<_>>()
            );
            if !full.is_empty() {
                // The parsed frames are always kept, however short the answer.
                out["full_exceptions"] = match self.spill.keep("re_crash_logs", &json!(full)) {
                    Ok((handle, file, bytes)) => {
                        self.note_spill(inner, &handle, &file, "re_crash_logs", bytes, bytes);
                        json!({"handle": handle, "has": "every kept exception with parsed frames and the methods they match"})
                    }
                    Err(e) => json!(format!("not saved: {e}")),
                };
            }
        }
        if !found.notes.is_empty() {
            out["notes"] = json!(found.notes);
        }
        if let Some(dump) = newest_dump {
            out["next"] = json!(format!(
                "re_crash_analyze {{\"path\": \"{}\"}}",
                dump.display()
            ));
        }
        Ok(self.spilled_raw(inner, "re_crash_logs", &out))
    }

    /// The methods that the stacks of a log name, when a map can be tied to it.
    fn log_symbols(&self, log: &ManagedLog) -> managed_log::Resolution {
        if log.runtime.mono {
            return Err(Native::new(
                "mono_runtime",
                "the game runs on Mono, so its methods are read by name from its own assemblies with re_decompile",
            ));
        }
        let frames: Vec<_> = log.groups.iter().flat_map(|group| group.frames()).collect();
        self.engine
            .log_symbols(log.runtime.library.as_deref(), &frames)
    }

    fn re_crash_correlate(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let depth = args["frames"].as_u64().unwrap_or(3).clamp(1, 8) as usize;
        let mut out = json!({});
        let mut dump_dir = None;
        let mut signature = None;
        let mut sites: Vec<Site> = if let Some(dump) =
            args["dump"].as_str().filter(|d| !d.is_empty())
        {
            let path = resolve(workdir, dump);
            dump_dir = path.parent().map(Path::to_path_buf);
            let analysis = match inner.crashes.get(&path) {
                Some(a) => a.clone(),
                None => {
                    let a = self.read_dump(&path, workdir, 12, 12)?;
                    inner.crashes.insert(path.clone(), a.clone());
                    a
                }
            };
            let blamed = analysis.blamed.clone().ok_or(
                "the dump has no faulting module to correlate (a snapshot dump, or a fault outside every module); read its threads with re_crash_analyze",
            )?;
            signature = analysis.signature.as_ref().map(|s| s.key());
            out["signature"] = json!(signature);
            out["exception"] = analysis.summary["exception"].clone();
            // The blamed frame, then the frames below it in the same module: its callers.
            let mut sites = vec![blamed.clone()];
            let start = analysis
                .frames
                .iter()
                .position(|f| f.address == blamed.address)
                .map_or(0, |i| i + 1);
            for frame in &analysis.frames[start.min(analysis.frames.len())..] {
                if sites.len() >= depth {
                    break;
                }
                if frame.name == blamed.name && !sites.iter().any(|s| s.rva == frame.rva) {
                    sites.push(frame.clone());
                }
            }
            let others: Vec<String> = analysis
                .frames
                .iter()
                .filter(|f| f.name != blamed.name && !f.system)
                .take(4)
                .map(Site::described)
                .collect();
            if !others.is_empty() {
                out["other_modules_on_stack"] = json!(others);
            }
            sites
        } else {
            let module =
                str_arg(args, "module").map_err(|_| "give dump, or module and rva".to_string())?;
            let rva = parse_address(str_arg(args, "rva")?)?;
            vec![Site {
                path: module.to_string(),
                name: crash::file_name(module),
                base: 0,
                size: 0,
                rva,
                address: 0,
                timestamp: 0,
                system: false,
                managed: None,
            }]
        };
        let blamed = sites[0].clone();

        // The local copy of the module.
        let binary = args["binary"]
            .as_str()
            .filter(|b| !b.is_empty())
            .map(|b| resolve(workdir, b))
            .or_else(|| locate_binary(&blamed, workdir, dump_dir.as_deref()));
        let mut unknowns: Vec<String> = Vec::new();
        let pe = binary.as_ref().and_then(|b| PeFile::open(b).ok());
        match (&binary, &pe) {
            (Some(b), Some(pe)) => {
                out["binary"] = json!(b.display().to_string());
                if blamed.timestamp != 0 && pe.timestamp != blamed.timestamp {
                    unknowns.push(format!(
                        "{} has PE timestamp {:08x} but the crashed module had {:08x}: a different build, so these addresses may not match",
                        b.display(),
                        pe.timestamp,
                        blamed.timestamp
                    ));
                }
            }
            (Some(b), None) => unknowns.push(format!("{} is not a readable PE file", b.display())),
            (None, _) => unknowns.push(format!(
                "{} was not found on this machine; pass binary=<path to the same build>",
                blamed.name
            )),
        }

        // The names must come from the binary read here, which can be another than the one
        // found when the dump was analysed.
        if symbols::is_library(&blamed) {
            let found = self.managed_symbols(binary.as_deref(), &blamed);
            for site in &mut sites {
                site.managed = found.as_ref().ok().and_then(|f| f.at(site.rva));
            }
            out["managed_symbols"] = symbols::status_json(&found);
        }

        let mut site_values: Vec<Value> = sites
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut v = json!({
                    "frame": if i == 0 { "fault" } else { "caller" },
                    "at": s.label(),
                });
                if let Some(managed) = &s.managed {
                    v["managed"] = managed.to_json();
                }
                if let Some(pe) = &pe {
                    v["va"] = json!(format!("{:#x}", pe.image_base + s.rva));
                    if let Some(section) = pe.section_of(s.rva) {
                        v["section"] = json!(section.name);
                    }
                    if let Some(export) =
                        u32::try_from(s.rva).ok().and_then(|r| pe.nearest_export(r))
                    {
                        v["nearest_export"] = json!(export);
                    }
                }
                v
            })
            .collect();

        // What earlier runs and the other executors learned.
        let hash = match (&binary, &pe) {
            (Some(b), Some(_)) => self.target_hash(inner, b),
            _ => None,
        };
        let words: Vec<String> = site_values
            .iter()
            .filter_map(|v| v["nearest_export"].as_str())
            .filter_map(|e| e.split('+').next().map(str::to_string))
            .chain(sites.iter().map(|s| format!("{:#x}", s.rva)))
            .collect();
        let known = self.crash_knowledge(
            inner,
            hash.as_deref(),
            &blamed.name,
            signature.as_deref(),
            &words,
        );
        if !known.as_object().is_some_and(|m| m.is_empty()) {
            out["known"] = known;
        }

        // Direct analysis: the code at each site.
        if let (Some(b), Some(pe)) = (&binary, &pe) {
            let cap = self.cfg.max_output_bytes;
            'sites: for (i, s) in sites.iter().enumerate() {
                let va = pe.image_base + s.rva;
                // A calling site's assembly is read only when it has no pseudocode.
                let views: &[(&str, usize, Option<usize>)] = if i == 0 {
                    &[
                        ("pseudocode", cap / 3, None),
                        ("assembly", cap / 4, Some(400)),
                        ("callers", cap / 6, None),
                    ]
                } else {
                    &[
                        ("pseudocode", cap / 6, None),
                        ("assembly", cap / 6, Some(400)),
                    ]
                };
                for (view, budget, limit) in views {
                    let mut done = false;
                    if cancel() {
                        break 'sites;
                    }
                    inner.budget = Some(*budget);
                    let req = DecompileRequest {
                        path: b.clone(),
                        address: Some(va),
                        function: None,
                        view: (*view).to_string(),
                        limit: *limit,
                    };
                    let result = self.engine.decompile(&req, cancel);
                    match result {
                        Ok(v) => {
                            let capped = self.spilled_with(inner, "re_crash_correlate", &v).0;
                            let mut value = capped["result"].clone();
                            if *view == "assembly"
                                && let Some(lines) = self.around_instructions(
                                    inner,
                                    &value,
                                    pe.image_base + s.rva,
                                    s.rva,
                                )
                            {
                                value["around_fault"] = json!(lines);
                            }
                            site_values[i][*view] = value;
                            done = i > 0;
                        }
                        Err(e) => {
                            site_values[i][*view] = json!(format!("failed: {}", clip(&e, 300)));
                            if e.contains("not available") || e.contains("not found") {
                                unknowns.push(format!(
                                    "{view} decompilation failed at {}: {}",
                                    s.label(),
                                    clip(&e, 200)
                                ));
                                // The local views do not need the decompiler.
                                done = *view != "pseudocode";
                            }
                        }
                    }
                    inner.budget = None;
                    if done {
                        break;
                    }
                }
            }
        }

        out["sites"] = json!(site_values);
        if !unknowns.is_empty() {
            out["unknowns"] = json!(unknowns);
        }
        if let Some(sig) = &signature {
            out["next"] = json!(format!(
                "state the cause as observation, inference, or unknown, citing rs_... handles or saved facts; then re_evidence {{\"path\": \"{}\", \"record\": [{{\"kind\": \"crash\", \"key\": \"{sig}\", \"value\": \"<root cause>\", \"status\": \"diagnosed\"}}]}}",
                binary
                    .as_ref()
                    .map(|b| b.display().to_string())
                    .unwrap_or_else(|| blamed.name.clone())
            ));
        }
        // The parts were capped one by one; the whole gets twice the usual room.
        inner.budget = Some(self.cfg.max_output_bytes * 2);
        let value = self.spilled_raw(inner, "re_crash_correlate", &out);
        inner.budget = None;
        Ok(value)
    }

    /// The lines of disassembly around the faulting instruction, so it is visible
    /// without reading the whole function.
    fn around_instructions(
        &self,
        inner: &mut Inner,
        value: &Value,
        fault_va: u64,
        fault_rva: u64,
    ) -> Option<Vec<String>> {
        let mut instructions: Option<Vec<Value>> = value
            .get("instructions")
            .and_then(|v| v.as_array())
            .cloned();
        if instructions.is_none()
            && let Some(handle) = value.get("handle").and_then(Value::as_str)
            && let Some(path) = self.find_spill(inner, handle)
            && let Ok(text) = std::fs::read_to_string(path)
            && let Ok(parsed) = serde_json::from_str::<Value>(&text)
        {
            instructions = parsed
                .get("instructions")
                .and_then(|v| v.as_array())
                .cloned();
            if instructions.is_none()
                && let Some(lines) = parsed.get("lines")
                && let Some(text) = lines.as_str()
            {
                let lines: Vec<&str> = text.lines().collect();
                let needle = format!("{fault_va:x}");
                let at = lines
                    .iter()
                    .position(|l| l.to_ascii_lowercase().contains(&needle))?;
                let from = at.saturating_sub(8);
                let to = (at + 9).min(lines.len());
                return Some(
                    lines[from..to]
                        .iter()
                        .enumerate()
                        .map(|(i, l)| {
                            let mark = if from + i == at { "=> " } else { "   " };
                            format!("{mark}{}", clip(l.trim(), 160))
                        })
                        .collect(),
                );
            }
        }
        let instructions = instructions?;
        let rva_of = |insn: &Value| -> Option<u64> {
            let s = insn.get("rva")?.as_str()?;
            parse_hex_text(s)
        };
        let mut at = instructions
            .iter()
            .position(|insn| rva_of(insn) == Some(fault_rva));
        if at.is_none() {
            at = instructions
                .iter()
                .enumerate()
                .filter_map(|(i, insn)| rva_of(insn).map(|r| (i, r.abs_diff(fault_rva))))
                .min_by_key(|(_, d)| *d)
                .map(|(i, _)| i);
        }
        let at = at?;
        let from = at.saturating_sub(8);
        let to = (at + 9).min(instructions.len());
        let mut lines = Vec::new();
        for (i, insn) in instructions.iter().enumerate().take(to).skip(from) {
            let text = insn["text"].as_str().unwrap_or("");
            let rva = insn["rva"].as_str().unwrap_or("");
            let mark = if i == at { "=> " } else { "   " };
            lines.push(format!("{mark}{rva} {text}").trim_end().to_string());
        }
        Some(lines)
    }

    /// Stored knowledge relevant to a crash: this signature's diagnosis, earlier crashes
    /// in the same module, and the struct layouts, offsets, and symbols saved for it.
    fn crash_knowledge(
        &self,
        inner: &mut Inner,
        hash: Option<&str>,
        module: &str,
        signature: Option<&str>,
        words: &[String],
    ) -> Value {
        let Some(store) = self.store(inner) else {
            return json!({});
        };
        let mut known = json!({});
        // This build's own record first: a fix for another build is not a fix for this one.
        if let Some(sig) = signature
            && let Some(record) = store
                .re_crash_for_target(sig, hash)
                .ok()
                .flatten()
                .or_else(|| store.re_crash(sig).ok().flatten())
        {
            known["this_crash"] = json!({
                "seen": record.count,
                "status": record.fix_status,
                "root_cause": record.root_cause,
            });
            if record.target_hash.is_some() && record.target_hash.as_deref() != hash {
                known["this_crash"]["seen_on"] = json!("another build");
            }
        }
        let prior: Vec<String> = store
            .re_crashes(None, Some(module), 6)
            .unwrap_or_default()
            .iter()
            .filter(|c| Some(c.signature.as_str()) != signature)
            .map(|c| c.line())
            .collect();
        if !prior.is_empty() {
            known["other_crashes_in_module"] = json!(prior);
        }
        if let Some(hash) = hash {
            let mut facts: Vec<String> = Vec::new();
            let mut add = |list: Vec<makingrest_memory::ReFact>| {
                for fact in list {
                    let line = fact.line();
                    if !facts.contains(&line) {
                        facts.push(line);
                    }
                }
            };
            for word in words {
                add(store
                    .re_facts(hash, None, Some(word), 4)
                    .unwrap_or_default());
            }
            add(store
                .re_facts(hash, Some(ReFactKind::Struct), None, 6)
                .unwrap_or_default());
            add(store
                .re_facts(hash, Some(ReFactKind::Offset), None, 6)
                .unwrap_or_default());
            add(store
                .re_facts(hash, Some(ReFactKind::Finding), None, 4)
                .unwrap_or_default());
            facts.truncate(16);
            if !facts.is_empty() {
                known["facts"] = json!(facts);
            }
        }
        known
    }

    // ---- spilling, evidence store, and probes --------------------------------------

    /// Caps a value for the model, counting what was kept out.
    fn spilled(&self, inner: &mut Inner, label: &str, value: &Value) -> Value {
        self.spilled_with(inner, label, value).0
    }

    fn spilled_raw(&self, inner: &mut Inner, label: &str, value: &Value) -> Value {
        self.spilled_with(inner, label, value).0["result"].clone()
    }

    fn spilled_with(
        &self,
        inner: &mut Inner,
        label: &str,
        value: &Value,
    ) -> (Value, spill::Capped) {
        let capped = match inner.budget {
            Some(cap) => Spill::new(self.spill.dir(), cap).cap_value(label, value),
            None => self.spill.cap_value(label, value),
        };
        if let (Some(handle), Some(path)) = (&capped.handle, &capped.path) {
            let kept = capped.bytes.saturating_sub(capped.value.to_string().len());
            self.note_spill(inner, handle, path, label, capped.bytes, kept);
        }
        let mut out = json!({"result": capped.value});
        if !capped.evidence_ids.is_empty() && capped.handle.is_none() {
            out["evidence_ids"] = json!(capped.evidence_ids.iter().take(12).collect::<Vec<_>>());
        }
        (out, capped)
    }

    /// Counts a spilled result and indexes its file, so other executors can read it.
    fn note_spill(
        &self,
        inner: &mut Inner,
        handle: &str,
        path: &Path,
        label: &str,
        bytes: usize,
        kept_out: usize,
    ) {
        inner.spilled += 1;
        inner.bytes_kept_out += kept_out as u64;
        let target = inner.current.clone();
        // The tool alone does not say which of many results a handle is.
        let made_by = format!("{label} {}", inner.asked);
        if let Some(store) = self.store(inner) {
            let _ = store.re_record_spill(
                handle,
                &path.display().to_string(),
                made_by.trim_end(),
                target.as_deref(),
                bytes,
            );
        }
    }

    /// A spilled result's file: this run's own, or one another run sharing the evidence
    /// store wrote (a parallel executor's, say).
    fn find_spill(&self, inner: &mut Inner, handle: &str) -> Option<PathBuf> {
        if let Some(path) = self.spill.find(handle) {
            return Some(path);
        }
        if !spill::valid_handle(handle) {
            return None;
        }
        self.store(inner)
            .and_then(|s| s.re_spill_path(handle).ok().flatten())
            .map(PathBuf::from)
            .filter(|p| p.is_file())
    }

    /// The shared evidence store, opened on first use. Without a configured database the
    /// tools work as before and simply remember nothing.
    fn store<'a>(&self, inner: &'a mut Inner) -> Option<&'a SqliteStore> {
        if inner.store.is_none() && !inner.store_failed {
            match self.cfg.memory_db.as_ref().map(SqliteStore::open) {
                Some(Ok(store)) => inner.store = Some(store),
                _ => inner.store_failed = true,
            }
        }
        inner.store.as_ref()
    }

    /// The SHA-256 of a target, probing it the first time.
    fn target_hash(&self, inner: &mut Inner, path: &Path) -> Option<String> {
        if let Some(p) = inner.probes.get(path) {
            return Some(p.sha256.clone());
        }
        let probe = probe::probe(path).ok()?;
        let hash = probe.sha256.clone();
        self.remember_target(inner, &probe);
        inner.probes.insert(path.to_path_buf(), probe);
        Some(hash)
    }

    /// Stores a probed target and returns what earlier runs learned about it.
    fn remember_target(&self, inner: &mut Inner, probe: &Probe) -> Option<Value> {
        let run_id = self.cfg.run_id.clone();
        let active_run = inner.finder.clone().or_else(|| run_id.clone());
        let store = self.store(inner)?;
        let kind = serde_json::to_value(probe.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let link = store
            .re_upsert_target_linked(
                &ReTarget {
                    hash: probe.sha256.clone(),
                    path: probe.path.display().to_string(),
                    kind,
                    arch: probe.arch.clone(),
                    size: probe.size,
                },
                run_id.as_deref(),
            )
            .ok()?;
        let summary = store.re_target_summary(&probe.sha256).ok()?;
        let mut out = serde_json::Map::new();
        if let Some(game_id) = &link.game_id {
            out.insert("game_id".into(), json!(game_id));
            out.insert("game".into(), json!(link.game_name));
            if link.new_version {
                out.insert("new_version".into(), json!(true));
            }
            if link.stale_facts > 0 {
                out.insert("stale_facts".into(), json!(link.stale_facts));
                out.insert(
                    "version_note".into(),
                    json!(format!(
                        "new version, {} facts need verification",
                        link.stale_facts
                    )),
                );
            }
        }
        if let Some((case, others)) = store
            .re_active_case(&probe.sha256, active_run.as_deref())
            .ok()?
        {
            let mut outline = case::outline(&case);
            if let Ok(Some(job)) = store.re_unfinished_job(&case.case_id) {
                outline["job"] = compose::job::outline(&job);
            }
            out.insert("case".into(), outline);
            out.insert("other_cases".into(), json!(others));
        }
        if summary.facts == 0 && summary.evidence == 0 && summary.crashes == 0 {
            return (!out.is_empty()).then_some(Value::Object(out));
        }
        let facts: Vec<String> = store
            .re_facts(&probe.sha256, None, None, 8)
            .ok()?
            .iter()
            .map(|f| f.line())
            .collect();
        let crashes: Vec<String> = store
            .re_crashes(Some(&probe.sha256), None, 3)
            .ok()?
            .iter()
            .map(|c| c.line())
            .collect();
        out.insert("facts".into(), json!(summary.facts));
        out.insert("confirmed".into(), json!(summary.confirmed));
        out.insert("evidence_ids".into(), json!(summary.evidence));
        out.insert("open_crashes".into(), json!(summary.open_crashes));
        out.insert("top".into(), json!(facts));
        out.insert("crashes".into(), json!(crashes));
        out.insert(
            "more".into(),
            json!("re_evidence {\"path\": ..., \"query\": ...} lists the rest"),
        );
        Some(Value::Object(out))
    }

    fn record_findings(
        &self,
        inner: &mut Inner,
        hash: &str,
        items: &[Value],
    ) -> Result<Value, String> {
        let run_id = inner.finder.clone().or_else(|| self.cfg.run_id.clone());
        let store = self
            .store(inner)
            .ok_or("no evidence store is configured for this run, so findings cannot be saved")?;
        let mut results = Vec::new();
        for (i, item) in items.iter().enumerate().take(100) {
            let field = |k: &str| item[k].as_str().map(str::trim).filter(|v| !v.is_empty());
            let (Some(kind), Some(key), Some(value)) =
                (field("kind"), field("key"), field("value"))
            else {
                results.push(json!({"item": i, "error": "needs kind, key, and value"}));
                continue;
            };
            let status = field("status").unwrap_or("observed");
            if kind == "crash" {
                let fix = match status {
                    "fixed" => FixStatus::Fixed,
                    "wontfix" => FixStatus::WontFix,
                    "open" => FixStatus::Open,
                    _ => FixStatus::Diagnosed,
                };
                let known = store
                    .re_set_crash_diagnosis(key, Some(hash), Some(value), fix)
                    .map_err(|e| e.to_string())?;
                results.push(if known {
                    json!({"item": i, "crash": key, "status": fix.as_str()})
                } else {
                    json!({"item": i, "error": format!("no crash with signature {key} on this binary; run re_crash_analyze first, and give the path of the module that crashed")})
                });
                continue;
            }
            let Some(kind) = ReFactKind::parse(kind) else {
                results.push(json!({"item": i, "error": format!("unknown kind {kind}")}));
                continue;
            };
            let Some(status) = ReStatus::parse(status) else {
                results.push(json!({"item": i, "error": format!("unknown status {status}")}));
                continue;
            };
            let outcome = store
                .re_note_fact(&NewFact {
                    target_hash: hash,
                    kind,
                    key,
                    value,
                    status,
                    evidence_id: field("evidence_id"),
                    run_id: run_id.as_deref(),
                })
                .map(|(_, o)| o);
            results.push(match outcome {
                Ok(FactOutcome::Kept) => {
                    json!({"item": i, "kept": "a confirmed, refuted, or identical fact already stands; a refuted one returns only as confirmed with a new evidence_id"})
                }
                Ok(FactOutcome::Conflict) => {
                    json!({"item": i, "conflict": "contradicts a confirmed or refuted fact; both are kept. List the path to compare them and record the wrong value as refuted; a refuted one returns only as confirmed with a new evidence_id"})
                }
                Ok(o) => json!({"item": i, "saved": o}),
                Err(e) => json!({"item": i, "error": e.to_string()}),
            });
        }
        Ok(json!({"target": &hash[..16], "results": results}))
    }

    fn list_findings(&self, inner: &mut Inner, hash: &str, args: &Value) -> Result<Value, String> {
        let store = self
            .store(inner)
            .ok_or("no evidence store is configured for this run")?;
        let kind = args["kind"].as_str().and_then(ReFactKind::parse);
        let query = args["query"].as_str().filter(|q| !q.is_empty());
        let limit = args["limit"].as_u64().unwrap_or(60).clamp(1, 500) as usize;
        let found = store
            .re_facts(hash, kind, query, limit)
            .map_err(|e| e.to_string())?;
        let facts: Vec<String> = found.iter().map(|f| f.line()).collect();
        let mut conflicts = Vec::new();
        for fact in found.iter().filter(|f| f.conflict) {
            let claims: Vec<String> = store
                .re_fact_history(fact.id)
                .map_err(|e| e.to_string())?
                .iter()
                .map(|r| r.line())
                .collect();
            conflicts.push(
                json!({"fact": format!("{} {}", fact.kind, fact.key), "claims_oldest_first": claims}),
            );
        }
        let crashes: Vec<String> = store
            .re_crashes(Some(hash), None, 20)
            .map_err(|e| e.to_string())?
            .iter()
            .map(|c| c.line())
            .collect();
        let evidence: Vec<String> = store
            .re_evidence_for(hash, 20)
            .map_err(|e| e.to_string())?
            .iter()
            .map(|e| {
                let handle = e.handle.as_deref().map(|h| format!(" [{h}]"));
                format!(
                    "{} {} {}{}",
                    e.evidence_id,
                    e.tool,
                    clip(&e.summary, 100),
                    handle.unwrap_or_default()
                )
            })
            .collect();
        let saved: Vec<String> = store
            .re_spills_for(hash, 20)
            .map_err(|e| e.to_string())?
            .iter()
            .map(|s| s.line())
            .collect();
        let mut value = json!({"target": &hash[..16], "facts": facts, "crashes": crashes, "recent_evidence": evidence});
        if !saved.is_empty() {
            value["handles"] = json!(saved);
        }
        if !conflicts.is_empty() {
            value["conflicts"] = json!(conflicts);
        }
        Ok(self.spilled(inner, "re_evidence", &value))
    }
}

/// What a call asked for, in a few words, to tell its saved result from others.
fn asked_for(args: &Value) -> String {
    let words: Vec<&str> = ["view", "kind", "function", "address", "query", "filter"]
        .iter()
        .filter_map(|key| args[*key].as_str())
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect();
    clip(&words.join(" "), 60)
}

/// What to do next, by target kind and tool availability.
fn next_steps(probe: &Probe, tools: &Value) -> Vec<String> {
    let has = |tool: &str| tools.get(tool).is_some_and(|path| !path.is_null());
    let mut steps: Vec<String> = Vec::new();
    match probe.kind {
        TargetKind::Minidump => steps.push(
            "re_crash_analyze {\"path\": ...} for the faulting module, RVA, and stack".into(),
        ),
        TargetKind::Pe
        | TargetKind::DotnetAssembly
        | TargetKind::UnityMono
        | TargetKind::UnityIl2Cpp => {
            steps.push("re_inspect view=summary|sections|imports|exports|strings is local and free".into());
            if probe.kind == TargetKind::DotnetAssembly {
                steps.push("re_inspect view=types|native uses dnSpyEx C# metadata; re_decompile takes C# pseudocode and IL assembly by Type.Method".into());
            } else {
                steps.push("re_search kind=strings|symbols|instructions|bytes and re_decompile view=assembly are local".into());
                steps.push(if has("zword") {
                    "Zword reads native code: re_search kind=procedures finds functions, and re_decompile gives C pseudocode (the default view), callers, and callees".into()
                } else {
                    "Zword is not available: native pseudocode and re_search kind=procedures need it; use re_decompile view=assembly, or view=callers|callees from a local scan of direct calls and references".into()
                });
            }
        }
        _ => steps.push(
            "re_inspect view=summary shows the format and Detect It Easy summary; other formats are best-effort".into(),
        ),
    }
    if probe.kind == TargetKind::DotnetAssembly && !has("dnspy") {
        steps.push("dnSpyEx is not available: C# pseudocode and IL assembly need it; local PE views and searches still work".into());
    }
    steps.push("save confirmed findings with re_evidence {path, record: [...]}; large results come back as rs_... handles".into());
    steps.push("independent functions or subsystems can go to parallel executors; they share this evidence store".into());
    steps
}

/// A hex address, with or without `0x`.
fn parse_address(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let digits = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    u64::from_str_radix(digits, 16).map_err(|_| format!("`{text}` is not a hex address"))
}

fn parse_hex_text(text: &str) -> Option<u64> {
    let t = text.trim();
    let digits = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

/// The local copy of a crashed module: where the process loaded it from, or by name in
/// the working directory or next to the dump.
fn locate_binary(site: &Site, workdir: &Path, dump_dir: Option<&Path>) -> Option<PathBuf> {
    let original = PathBuf::from(&site.path);
    if original.is_file() {
        return Some(original);
    }
    let mut dirs = vec![workdir.to_path_buf()];
    dirs.extend(dump_dir.map(Path::to_path_buf));
    for dir in &dirs {
        let candidate = dir.join(&site.name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let mut found = None;
    let mut budget = 6000;
    crashlogs::walk(workdir, 4, &mut budget, &mut |path, meta| {
        if found.is_none()
            && meta.is_file()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(&site.name))
        {
            found = Some(path.to_path_buf());
        }
    });
    found
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing string argument `{key}`"))
}

fn resolve(workdir: &Path, path: &str) -> PathBuf {
    let p = Path::new(path.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workdir.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AnalysisCounters;
    use crate::backends::AnalysisTools;
    use crate::dotnet::DotnetAnalysis;
    use crate::probe::tests::tiny_pe;
    use makingrest_memory::ReEvidence;
    use makingrest_wbcore::{Mode, ProfileInputs, resolve as resolve_profile};
    use std::time::Duration;

    fn never() -> bool {
        false
    }

    /// The managed target of these tests; every other one is native.
    fn is_managed(path: &Path) -> bool {
        path.ends_with("managed.dll")
    }

    #[derive(Debug)]
    pub(super) struct FakeAnalysis {
        stats: Mutex<AnalysisCounters>,
        pub(super) calls: Mutex<Vec<String>>,
        fail_view: Option<&'static str>,
        /// Functions that cannot be read for now.
        pub(super) broken: Mutex<Vec<u64>>,
    }

    impl FakeAnalysis {
        fn new() -> Self {
            Self {
                stats: Mutex::new(AnalysisCounters::default()),
                calls: Mutex::new(Vec::new()),
                fail_view: None,
                broken: Mutex::default(),
            }
        }
    }

    impl Analysis for FakeAnalysis {
        fn tools(&self) -> Value {
            json!({
                "zword": "zword",
                "dnspy": "dnspy",
                "die": "die",
            })
        }

        fn inspect(
            &self,
            _path: &Path,
            view: &str,
            filter: Option<&str>,
            limit: Option<usize>,
            _cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            self.calls.lock().unwrap().push(format!("inspect:{view}"));
            match view {
                "rea" => Err("unknown view `rea`; use summary, sections, imports, exports, strings, load_config, resources, entropy, types, or native".into()),
                "summary" => Ok(json!({"machine":"x86_64","entry_rva":"0x1000","view":"summary"})),
                "imports" => Ok(json!({"imports":[{"dll":"KERNEL32.dll","functions":["CreateFileW"],"delay":false}]})),
                "types" => Ok(json!({"types":[{"name":"Game.Player","kind":"class","members":[{"kind":"method","name":"TakeDamage","signature":"void TakeDamage(int amount)"}]}]})),
                "native" => Ok(json!({"native":[{"method":"ReadMemory","dll":"kernel32.dll"}],"structs":[]})),
                other => Ok(json!({"view": other, "filter": filter, "limit": limit})),
            }
        }

        fn search(
            &self,
            path: &Path,
            kind: &str,
            query: &str,
            _limit: Option<usize>,
            _cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            self.calls.lock().unwrap().push(format!("search:{kind}"));
            // A test that needs a certain result gives it as the query.
            if kind == "procedures" && query.starts_with('{') {
                return Ok(serde_json::from_str(query).unwrap());
            }
            match kind {
                "strings" => Ok(json!({"count": 1, "strings": format!("0x00001010 {query}")})),
                "symbols" => Ok(json!({"symbols": ["export 0x00001010 UpdateTick"], "count": 1})),
                "procedures" if is_managed(path) => Ok(
                    json!({"procedures": [{"name":"Game.Player.TakeDamage","rva":null,"source":"dotnet"}], "count":1}),
                ),
                "procedures" => Ok(
                    json!({"procedures": [{"name":"take_damage","rva":"0x1010","source":"zword"}], "count":1}),
                ),
                "instructions" => Ok(
                    json!({"instructions": [{"rva":"0x1010","va":"0x140001010","text":"mov eax, 1"}], "count":1}),
                ),
                "bytes" => Ok(json!({"matches": [{"rva":"0x1010","va":"0x140001010"}], "count":1})),
                other => Err(format!("unknown search kind `{other}`")),
            }
        }

        fn decompile(
            &self,
            req: &DecompileRequest,
            _cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("decompile:{}", req.view));
            if self.fail_view == Some(req.view.as_str()) {
                return Err(format!("{} is not available", req.view));
            }
            let rva = req.address.unwrap_or(0x1010) & 0xffff;
            let rva_s = format!("{rva:#x}");
            if self.broken.lock().unwrap().contains(&rva) {
                return Err(format!("no procedure at {rva_s} was found"));
            }
            match rva {
                0xdead => return Err("no procedure at 0xdead was found".into()),
                0xcace => return Err("Zword analysis was cancelled".into()),
                _ => {}
            }
            match req.view.as_str() {
                "pseudocode" if is_managed(&req.path) => Ok(
                    json!({"function":"Game.Player.TakeDamage","pseudocode":"public int TakeDamage(int n) { return n; }"}),
                ),
                "pseudocode" => {
                    let body = if req.function.as_deref() == Some("big") {
                        "x".repeat(12_000)
                    } else {
                        "int take_damage(int n) { return n; }".to_string()
                    };
                    Ok(
                        json!({"function":"take_damage","rva":rva_s,"pseudocode":body,"source":"zword"}),
                    )
                }
                "assembly" => Ok(json!({
                    "function":"take_damage","rva":rva_s,
                    "instructions":[
                        {"rva":rva_s,"va":format!("{:#x}", 0x1_4000_0000u64 + rva),"text":"mov eax, 1"},
                        {"rva":format!("{:#x}", rva+2),"va":format!("{:#x}", 0x1_4000_0000u64 + rva + 2),"text":"ret"},
                    ],
                    "count":2
                })),
                "callers" => Ok(
                    json!({"function":"take_damage","rva":rva_s,"callers":[{"from_rva":"0x1020","from_va":"0x140001020","function":"other","kind":"call","source":"zword"}],"count":1}),
                ),
                "callees" => Ok(
                    json!({"function":"take_damage","rva":rva_s,"callees":[{"rva":"0x1030","va":"0x140001030","name":"helper","source":"zword"}],"count":1}),
                ),
                other => Err(format!("unknown view `{other}`")),
            }
        }

        /// Seventy equal functions, paged as Zword pages them.
        fn binary_diff(
            &self,
            req: &bindiff::BinaryDiffRequest,
            _cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("binary_diff:{}", req.view));
            let total = 70;
            let offset = req.args["offset"].as_u64().unwrap_or(0).min(total);
            let end = (offset + req.args["limit"].as_u64().unwrap_or(32)).min(total);
            let rows: Vec<Value> = (offset..end)
                .map(|i| {
                    let at = |base: u64| {
                        json!({"address": format!("{:#x}", 0x1_4000_0000 + base + i * 16), "name": format!("Keep{i}")})
                    };
                    json!({"basis": "name", "similarity": 1000, "confidence": 1000, "old": at(0x1000), "new": at(0x2000)})
                })
                .collect();
            bindiff::shape(
                req,
                json!({
                    "status": "partial",
                    "partial": ["old_function_index_partial: bounded"],
                    "old": {"binary_id": req.old.sha256},
                    "new": {"binary_id": req.new.sha256},
                    "total": total,
                    "offset": offset,
                    "next_offset": (end < total).then_some(end),
                    "rows": rows,
                }),
            )
        }

        fn counters(&self) -> AnalysisCounters {
            *self.stats.lock().unwrap()
        }
    }

    pub(super) struct Fixture {
        pub(super) dir: tempfile::TempDir,
        pub(super) kit: ReToolkit,
        exe: PathBuf,
        pub(super) fake: Arc<FakeAnalysis>,
    }

    pub(super) fn fixture(cap: usize) -> Fixture {
        fixture_with(cap, Arc::new(FakeAnalysis::new()))
    }

    fn fixture_with(cap: usize, fake: Arc<FakeAnalysis>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let mut cfg = ReConfig::new(dir.path().join("scratch"));
        cfg.cache_dir = dir.path().join("cache");
        cfg.max_output_bytes = cap;
        cfg.memory_db = Some(dir.path().join("memory.db"));
        cfg.run_id = Some("run-1".into());
        let kit = ReToolkit::with_analysis(cfg, fake.clone());
        Fixture {
            dir,
            kit,
            exe,
            fake,
        }
    }

    pub(super) fn call(f: &Fixture, name: &str, args: Value) -> (bool, Value) {
        let out = f.kit.call(name, &args, f.dir.path(), &never);
        let value = serde_json::from_str(&out.content).unwrap_or(Value::String(out.content));
        (out.ok, value)
    }

    #[test]
    fn probing_and_local_views_use_the_direct_engine() {
        let f = fixture(4096);
        let (ok, probe) = call(&f, "re_probe", json!({"path": "game.exe"}));
        assert!(ok, "{probe}");
        assert_eq!(probe["target"]["kind"], "pe");
        assert_eq!(probe["backends"]["zword"], "zword");
        assert!(probe["backends"].get("rea").is_none());
        assert!(probe["backends"].get("node").is_none());
        let next = probe["next"].to_string();
        assert!(
            next.contains("re_inspect")
                && next.contains("Zword reads native code")
                && next.contains("kind=procedures")
                && next.contains("re_evidence"),
            "{next}"
        );
        let (ok, imports) = call(
            &f,
            "re_inspect",
            json!({"path": "game.exe", "view": "imports"}),
        );
        assert!(ok, "{imports}");
        assert_eq!(
            imports["result"]["imports"][0]["functions"][0],
            "CreateFileW"
        );
        let (ok, symbols) = call(
            &f,
            "re_search",
            json!({"path": "game.exe", "query": "tick", "kind": "symbols"}),
        );
        assert!(ok);
        assert!(
            symbols["result"]["symbols"][0]
                .as_str()
                .unwrap()
                .contains("UpdateTick")
        );
        let (ok, out) = call(&f, "re_inspect", json!({"path": "game.exe", "view": "rea"}));
        assert!(!ok);
        assert!(out.as_str().unwrap().contains("unknown view"), "{out}");
        assert_eq!(f.kit.stats().analysis_runs, 0);
    }

    #[test]
    fn a_binary_diff_pages_and_spills_without_losing_its_place() {
        let f = fixture(64 * 1024);
        let mut newer = tiny_pe(false);
        *newer.last_mut().unwrap() ^= 1;
        std::fs::write(f.dir.path().join("new.exe"), newer).unwrap();
        let ask = |f: &Fixture, offset: u64, limit: u64| {
            let (ok, out) = call(
                f,
                "re_binary_diff",
                json!({"old_path": "game.exe", "new_path": "new.exe", "view": "identical",
                    "offset": offset, "limit": limit}),
            );
            assert!(ok, "{out}");
            out["result"].clone()
        };
        let (mut offset, mut sizes, mut ids) = (0, Vec::new(), std::collections::HashSet::new());
        loop {
            let page = ask(&f, offset, 32);
            let rows = page["rows"].as_array().unwrap();
            sizes.push(rows.len());
            ids.extend(
                rows.iter()
                    .map(|r| r["old"]["id"].as_str().unwrap().to_string()),
            );
            assert_ne!(page["old"]["binary_id"], page["new"]["binary_id"]);
            match page["next_offset"].as_u64() {
                Some(next) => offset = next,
                None => break,
            }
        }
        assert_eq!(sizes, [32, 32, 6]);
        assert_eq!(ids.len(), 70);
        // A page that ends exactly at the last row names no next one.
        assert!(ask(&f, 0, 70)["next_offset"].is_null());
        assert!(ask(&f, 70, 32)["rows"].as_array().unwrap().is_empty());

        let small = fixture(2048);
        std::fs::write(small.dir.path().join("new.exe"), tiny_pe(false)).unwrap();
        let out = small.kit.call(
            "re_binary_diff",
            &json!({"old_path": "game.exe", "new_path": "new.exe", "view": "identical"}),
            small.dir.path(),
            &never,
        );
        assert!(out.ok && out.content.len() <= 2048, "{}", out.content);
        let value: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(value["result"]["page"]["next_offset"], 32, "{value}");
        assert_eq!(value["result"]["page"]["status"], "partial");
        assert!(out.content.contains("rs_"), "{}", out.content);
    }

    #[test]
    fn unity_programs_keep_native_pe_metadata_and_steps() {
        for (sibling, kind) in [
            ("game_Data/Managed/Assembly-CSharp.dll", "unity_mono"),
            ("GameAssembly.dll", "unity_il2cpp"),
        ] {
            let f = fixture(4096);
            let (ok, plain) = call(&f, "re_probe", json!({"path": "game.exe"}));
            assert!(ok, "{plain}");
            assert_eq!(plain["target"]["kind"], "pe");
            let sibling = f.dir.path().join(sibling);
            std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
            std::fs::write(sibling, tiny_pe(false)).unwrap();
            let (ok, unity) = call(&f, "re_probe", json!({"path": "game.exe"}));
            assert!(ok, "{unity}");
            assert_eq!(unity["target"]["kind"], kind);
            assert_eq!(unity["pe"]["imports"][0], "KERNEL32.dll (1)");
            // Same metadata and guidance as the plain native program, so no C# steps.
            assert_eq!(unity["pe"], plain["pe"]);
            assert_eq!(unity["next"], plain["next"]);
            assert!(!unity["next"].to_string().contains("dnSpyEx"), "{unity}");
        }
    }

    #[test]
    fn decompile_and_search_route_through_the_engine() {
        let f = fixture(4096);
        std::fs::write(f.dir.path().join("managed.dll"), tiny_pe(true)).unwrap();
        // The default view is pseudocode, for .NET and native code alike.
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "managed.dll", "function": "Game.Player.TakeDamage"}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"]["function"], "Game.Player.TakeDamage");
        assert!(
            out["result"]["pseudocode"]
                .as_str()
                .unwrap()
                .contains("TakeDamage")
        );
        assert!(out.get("via").is_none());
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x140001010"}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"]["rva"], "0x1010");
        assert_eq!(out["result"]["source"], "zword");
        assert!(
            out["result"]["pseudocode"]
                .as_str()
                .unwrap()
                .contains("take_damage")
        );
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x140001010", "view": "assembly"}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"]["instructions"].as_array().unwrap().len(), 2);
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x1010", "view": "callers"}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"]["callers"][0]["function"], "other");
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x1010", "view": "callees"}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"]["callees"][0]["name"], "helper");
        let (ok, err) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x1010", "view": "bogus"}),
        );
        assert!(!ok);
        assert!(err.as_str().unwrap().contains("unknown view"));
        let (ok, err) = call(&f, "re_decompile", json!({"path": "game.exe"}));
        assert!(!ok);
        assert!(
            err.as_str().unwrap().contains("address") || err.as_str().unwrap().contains("function")
        );

        let (ok, _) = call(
            &f,
            "re_search",
            json!({"path": "game.exe", "query": "tick", "kind": "symbols"}),
        );
        assert!(ok);
        for (path, name, source) in [
            ("game.exe", "take_damage", "zword"),
            ("managed.dll", "Game.Player.TakeDamage", "dotnet"),
        ] {
            let (ok, out) = call(
                &f,
                "re_search",
                json!({"path": path, "query": "damage", "kind": "procedures"}),
            );
            assert!(ok, "{out}");
            assert_eq!(out["result"]["procedures"][0]["name"], name);
            assert_eq!(out["result"]["procedures"][0]["source"], source);
        }
        let calls = f.fake.calls.lock().unwrap().clone();
        assert!(calls.contains(&"decompile:callees".to_string()));
        assert!(calls.contains(&"search:symbols".to_string()));
    }

    #[test]
    fn profile_filtered_specs_reflect_engine_and_choices() {
        let native = resolve_profile(&ProfileInputs {
            mode: Mode::External,
            ..ProfileInputs::default()
        });
        let native_specs = specs_for(&native);
        assert_eq!(
            native_specs.iter().map(|s| s.name).collect::<Vec<_>>(),
            TOOL_NAMES
        );
        let inspect_native = native_specs
            .iter()
            .find(|s| s.name == "re_inspect")
            .unwrap();
        let views = inspect_native.parameters["properties"]["view"]["enum"]
            .as_array()
            .unwrap();
        assert!(views.iter().any(|v| v == "exports"));
        assert!(!views.iter().any(|v| v == "types"));
        let decompile_native = native_specs
            .iter()
            .find(|s| s.name == "re_decompile")
            .unwrap();
        assert!(decompile_native.description.contains("Zword C pseudocode"));
        assert!(decompile_native.description.contains("capstone"));
        assert!(!decompile_native.description.contains("dnSpyEx"));

        let dotnet = resolve_profile(&ProfileInputs {
            mode: Mode::External,
            engine: Some(makingrest_wbcore::EngineFamily::DotNet),
            ..ProfileInputs::default()
        });
        let dotnet_specs = specs_for(&dotnet);
        assert_eq!(
            dotnet_specs.iter().map(|s| s.name).collect::<Vec<_>>(),
            TOOL_NAMES
        );
        let inspect_dotnet = dotnet_specs
            .iter()
            .find(|s| s.name == "re_inspect")
            .unwrap();
        let views = inspect_dotnet.parameters["properties"]["view"]["enum"]
            .as_array()
            .unwrap();
        assert!(views.iter().any(|v| v == "types"));
        assert!(views.iter().any(|v| v == "native"));
        let decompile_dotnet = dotnet_specs
            .iter()
            .find(|s| s.name == "re_decompile")
            .unwrap();
        assert!(decompile_dotnet.description.contains("dnSpyEx"));
        assert!(!decompile_dotnet.description.contains("Zword"));

        let dma_il2cpp = resolve_profile(&ProfileInputs {
            mode: Mode::Dma,
            engine: Some(makingrest_wbcore::EngineFamily::UnityIl2Cpp),
            ..ProfileInputs::default()
        });
        let dma_specs = specs_for(&dma_il2cpp);
        assert_eq!(
            dma_specs.iter().map(|s| s.name).collect::<Vec<_>>(),
            TOOL_NAMES
        );

        // The persisted string list is display/serialization compatibility, not a second
        // source of truth: capabilities alone shape the specs.
        let mut stale = native.clone();
        stale.re_tools.clear();
        assert_eq!(specs_for(&stale), native_specs);

        let full = specs();
        assert_eq!(
            specs().iter().map(|s| s.name).collect::<Vec<_>>(),
            TOOL_NAMES
        );
        assert_eq!(full, specs(), "byte identical across calls");
        let bytes: usize = full
            .iter()
            .map(|s| s.name.len() + s.description.len() + s.parameters.to_string().len())
            .sum();
        assert!(bytes < 15_500, "{bytes}");
    }

    #[test]
    fn large_results_spill_and_read_back_by_handle() {
        let f = fixture(2048);
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "function": "big"}),
        );
        assert!(ok, "{out}");
        let handle = out["result"]["handle"].as_str().unwrap().to_string();
        assert!(spill::valid_handle(&handle));
        assert_eq!(f.kit.stats().spilled, 1);
        assert!(f.kit.stats().bytes_kept_out > 8_000);
        let (ok, page) = call(
            &f,
            "re_evidence",
            json!({"handle": handle, "grep": "xxxx", "limit": 3}),
        );
        assert!(ok, "{page}");
        assert!(page["lines"].as_str().unwrap().contains("xxxx"));
        let (ok, missing) = call(&f, "re_evidence", json!({"handle": "rs_000000000000"}));
        assert!(!ok);
        assert!(missing.as_str().unwrap().contains("no stored result"));
    }

    #[test]
    fn evidence_and_findings_persist_for_the_next_run_and_other_executors() {
        let f = fixture(2048);
        call(&f, "re_probe", json!({"path": "game.exe"}));
        let (ok, saved) = call(
            &f,
            "re_evidence",
            json!({"path": "game.exe", "record": [
                {"kind": "symbol", "key": "0x1010", "value": "take_damage", "status": "confirmed"},
                {"kind": "struct", "key": "Player", "value": "+0x10 hp:f32", "status": "inferred"},
                {"kind": "bogus", "key": "x", "value": "y"},
            ]}),
        );
        assert!(ok, "{saved}");
        assert_eq!(saved["results"][0]["saved"], "inserted");
        assert!(saved["results"][2]["error"].is_string());
        let (ok, big) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "function": "big"}),
        );
        assert!(ok);
        let handle = big["result"]["handle"].as_str().unwrap().to_string();

        // The next run (another toolkit, no analysis needed) sees all of it.
        let mut cfg = ReConfig::new(f.dir.path().join("scratch-2"));
        cfg.cache_dir = f.dir.path().join("cache");
        cfg.memory_db = Some(f.dir.path().join("memory.db"));
        let next = ReToolkit::with_analysis(cfg, Arc::new(FakeAnalysis::new()));
        let run = |name: &str, args: Value| {
            let out = next.call(name, &args, f.dir.path(), &never);
            (
                out.ok,
                serde_json::from_str::<Value>(&out.content).unwrap_or(json!(out.content)),
            )
        };
        let (ok, probe) = run("re_probe", json!({"path": "game.exe"}));
        assert!(ok);
        assert_eq!(probe["known"]["confirmed"], 1);
        assert!(
            probe["known"]["top"][0]
                .as_str()
                .unwrap()
                .contains("take_damage")
        );
        let (ok, listed) = run(
            "re_evidence",
            json!({"path": "game.exe", "query": "player"}),
        );
        assert!(ok);
        assert_eq!(listed["result"]["facts"].as_array().unwrap().len(), 1);
        // Another run's spilled file is found through the store, by handle.
        let (ok, page) = run("re_evidence", json!({"handle": handle, "limit": 2}));
        assert!(ok, "{page}");
        assert_eq!(page["shown"], 2);
        // Peer executor evidence rows by legacy ev_ id still resolve.
        let store = SqliteStore::open(f.dir.path().join("memory.db")).unwrap();
        let hash = probe["target"]["sha256"].as_str().unwrap().to_string();
        let full_hash = probe::probe(&f.exe).unwrap().sha256;
        let _ = hash;
        store
            .re_add_evidence(&ReEvidence {
                target_hash: full_hash,
                evidence_id: format!("ev_{}", "a".repeat(64)),
                tool: "procedure_pseudo_code".into(),
                summary: "legacy record".into(),
                handle: Some(handle.clone()),
                run_id: Some("run-1".into()),
            })
            .unwrap();
        let (ok, by_id) = run(
            "re_evidence",
            json!({"evidence_id": format!("ev_{}", "a".repeat(64)), "limit": 2}),
        );
        assert!(ok, "{by_id}");
        assert_eq!(by_id["handle"], json!(handle));
        // Listing the target names the saved result and what it is, whoever made it.
        let (ok, listed) = run(
            "re_evidence",
            json!({"path": "game.exe", "query": "player"}),
        );
        assert!(ok, "{listed}");
        let saved = listed["result"]["handles"][0].as_str().unwrap();
        assert!(
            saved.starts_with(&format!("{handle} re_decompile big, ")),
            "{saved}"
        );
        let evidence = listed["result"]["recent_evidence"][0].as_str().unwrap();
        assert!(evidence.ends_with(&format!("[{handle}]")), "{evidence}");
        assert_eq!(next.stats().analysis_runs, 0);
    }

    #[test]
    fn stored_results_are_queried_saved_and_reused_across_runs() {
        let f = fixture(4096);
        let frames: Vec<Value> = (0..6)
            .map(|n| {
                json!({"frame": n, "actors": (0..40).map(|a| json!({
                    "id": n * 100 + a, "team": a % 4, "owner": if a % 2 == 0 { json!(null) } else { json!("p1") },
                    "pos": {"x": a, "y": n}, "name": format!("actor_{n}_{a}"),
                })).collect::<Vec<_>>()})
            })
            .collect();
        let (handle, file, bytes) = f
            .kit
            .spill
            .keep("re_inspect", &json!({"frames": frames}))
            .unwrap();
        let before = std::fs::read(&file).unwrap();
        let store = SqliteStore::open(f.dir.path().join("memory.db")).unwrap();
        store
            .re_record_spill(
                &handle,
                &file.display().to_string(),
                "re_inspect",
                Some(&"ab".repeat(32)),
                bytes,
            )
            .unwrap();
        let mut args = json!({
            "handle": handle, "path": "frames[*].actors[*]", "select": ["id", "pos.x"],
            "where": [{"path": "team", "eq": 2}, {"path": "owner", "null": true}],
            "limit": 25, "save": true,
        });
        let (ok, page) = call(&f, "re_evidence_query", args.clone());
        assert!(ok, "{page}");
        assert!(page.to_string().len() <= 4096);
        assert_eq!(page["source"]["handle"], json!(handle));
        assert_eq!(page["source"]["tool"], "re_inspect");
        assert!(
            page["source"]["target"]
                .as_str()
                .unwrap()
                .starts_with("abab")
        );
        assert_eq!(
            (&page["total"], &page["scanned"], &page["shown"]),
            (&json!(60), &json!(240), &json!(25))
        );
        assert_eq!(page["at"][0], "frames[0].actors[2]");
        assert_eq!(page["rows"][0], json!({"id": 2, "pos.x": 2}));
        args["cursor"] = page["next_cursor"].clone();
        let (ok, next) = call(&f, "re_evidence_query", args.clone());
        assert!(ok, "{next}");
        // Saving again names the same result, since it holds the same rows.
        assert_eq!(next["saved"], page["saved"]);
        assert_ne!(next["at"][0], page["at"][0]);
        assert_eq!(std::fs::read(&file).unwrap(), before);

        // Another run reads the saved rows by handle, and sees where they came from.
        let mut cfg = ReConfig::new(f.dir.path().join("scratch-2"));
        cfg.memory_db = Some(f.dir.path().join("memory.db"));
        let other = ReToolkit::with_analysis(cfg, Arc::new(FakeAnalysis::new()));
        let saved = page["saved"]["handle"].as_str().unwrap();
        let out = other.call(
            "re_evidence_query",
            &json!({"handle": saved, "path": "rows[*]", "where": [{"path": "id", "eq": 502}]}),
            f.dir.path(),
            &never,
        );
        assert!(out.ok, "{}", out.content);
        let out: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(out["rows"], json!([{"id": 502, "pos.x": 2}]));
        assert_eq!(out["source"]["derived_from"], json!(handle));
        // The index notes what was asked beside the tool.
        assert_eq!(
            out["source"]["tool"],
            "re_evidence_query frames[*].actors[*]"
        );
        assert!(out["source"]["target"].is_string());
    }

    #[test]
    fn saved_groups_and_sorted_rows_keep_their_query_and_are_queried_again() {
        let f = fixture(64 * 1024);
        let rows: Vec<Value> = (0..900u64)
            .map(|n| json!({"n": n, "at": u64::MAX - n % 300, "kind": if n % 5 == 0 { "a" } else { "b" }}))
            .collect();
        let (handle, _, _) = f
            .kit
            .spill
            .keep("re_inspect", &json!({"rows": rows}))
            .unwrap();
        let query = |args: Value| {
            let (ok, page) = call(&f, "re_evidence_query", args);
            assert!(ok, "{page}");
            // The query's own cap holds even where the run allows more.
            assert!(page.to_string().len() <= 4096);
            page
        };
        let sort = json!([{"path": "at", "order": "desc"}]);
        let top = query(
            json!({"handle": handle, "path": "rows[*]", "sort": sort, "top": 450, "save": true}),
        );
        assert_eq!(top["rows"][1]["n"], 300);
        let saved = top["saved"]["handle"].as_str().unwrap();
        let text = std::fs::read_to_string(f.kit.spill.find(saved).unwrap()).unwrap();
        let kept: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            kept["derived_from"],
            json!({"handle": handle, "path": "rows[*]", "select": [], "where": [],
                "sort": sort, "top": 450})
        );
        // All 450 are kept, not just the page, in the order asked for.
        assert_eq!(kept["rows"].as_array().unwrap().len(), 450);
        assert_eq!(
            (&kept["total"], &kept["before_top"]),
            (&json!(450), &json!(900))
        );
        assert_eq!(kept["rows"][1]["n"], 300);

        let groups =
            query(json!({"handle": saved, "path": "rows[*]", "group": "kind", "save": true}));
        assert_eq!(groups["source"]["derived_from"], json!(handle));
        assert_eq!(
            groups["rows"],
            json!([{"key": "b", "count": 360}, {"key": "a", "count": 90}])
        );
        let groups = groups["saved"]["handle"].as_str().unwrap();
        let again = query(
            json!({"handle": groups, "path": "rows[*]", "select": ["key"],
            "sort": [{"path": "count", "order": "asc"}]}),
        );
        assert_eq!(again["rows"], json!([{"key": "a"}, {"key": "b"}]));
        assert_eq!(again["source"]["derived_from"], json!(saved));
    }

    #[test]
    fn stored_results_are_joined_saved_and_reused() {
        let f = fixture(64 * 1024);
        let keep = |tool: &str, value: Value| f.kit.spill.keep(tool, &value).unwrap();
        let (actors, _, _) = keep(
            "re_inspect",
            json!({"actors": (0..400u64).map(|n| json!({
                "id": n, "vtable": format!("{:#X}", 0x7ff6_0000_0000u64 + n % 50 * 8),
            })).collect::<Vec<_>>()}),
        );
        // The odd vtables have no symbol.
        let (symbols, file, bytes) = keep(
            "re_search",
            json!({"symbols": (0..25u64).map(|n| json!({
                "address": 0x7ff6_0000_0000u64 + n * 16, "symbol": format!("Class{n}::vftable"),
            })).collect::<Vec<_>>()}),
        );
        let store = SqliteStore::open(f.dir.path().join("memory.db")).unwrap();
        let file = file.display().to_string();
        store
            .re_record_spill(&symbols, &file, "re_search", Some(&"cd".repeat(32)), bytes)
            .unwrap();
        let mut args = json!({
            "handle": actors, "path": "actors[*]", "select": ["left.id", "right.symbol"],
            "join": {"handle": symbols, "path": "symbols[*]", "left_key": "vtable",
                "right_key": "address", "kind": "left"},
            "sort": [{"path": "left.id", "order": "desc"}], "limit": 200, "save": true,
        });
        let (ok, page) = call(&f, "re_evidence_query", args.clone());
        assert!(ok, "{page}");
        assert!(page.to_string().len() <= 4096);
        assert_eq!(page["source"]["handle"], json!(actors));
        assert!(page["source"].get("target").is_none());
        assert_eq!(page["right_source"]["handle"], json!(symbols));
        assert_eq!(page["right_source"]["tool"], "re_search");
        assert!(page["right_source"]["target"].is_string());
        assert_eq!(page["total"], 400);
        assert_eq!(
            (&page["join"]["matched"], &page["join"]["unmatched"]),
            (&json!(200), &json!(200))
        );
        assert_eq!(page["rows"][0], json!({"left.id": 399, "right": null}));
        assert_eq!(
            page["rows"][1],
            json!({"left.id": 398, "right.symbol": "Class24::vftable"})
        );
        assert_eq!(page["right_at"][1], "symbols[24]");
        args["cursor"] = page["next_cursor"].clone();
        let (ok, next) = call(&f, "re_evidence_query", args.clone());
        assert!(ok, "{next}");
        assert_eq!(next["saved"], page["saved"]);
        args["join"]["kind"] = json!("inner");
        let (ok, out) = call(&f, "re_evidence_query", args.clone());
        assert!(
            !ok && out.as_str().unwrap().contains("another query"),
            "{out}"
        );

        // The saved join holds every pair, names both sources, and is queried and joined
        // like any other result.
        let saved = page["saved"]["handle"].as_str().unwrap();
        let text = std::fs::read_to_string(f.kit.spill.find(saved).unwrap()).unwrap();
        let kept: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(kept["derived_from"]["handle"], json!(actors));
        assert_eq!(
            kept["derived_from"]["join"],
            json!({"handle": symbols, "path": "symbols[*]", "left_key": "vtable",
                "right_key": "address", "kind": "left", "many": false})
        );
        assert_eq!(kept["rows"].as_array().unwrap().len(), 400);
        assert_eq!(kept["right_at"].as_array().unwrap().len(), 400);
        assert_eq!(kept["join"], page["join"]);
        let (ok, lost) = call(
            &f,
            "re_evidence_query",
            json!({"handle": saved, "path": "rows[*]",
                "where": [{"path": "[\"right.symbol\"]", "null": true}]}),
        );
        assert!(ok, "{lost}");
        assert_eq!(lost["total"], 200);
        assert_eq!(lost["source"]["derived_from"], json!(actors));
        assert_eq!(lost["source"]["derived_from_right"], json!(symbols));
        let (ok, again) = call(
            &f,
            "re_evidence_query",
            json!({"handle": actors, "path": "actors[*]", "select": ["left.id", "right.id"],
                "join": {"handle": actors, "path": "actors[*]", "on": "id"}}),
        );
        assert!(ok, "{again}");
        assert_eq!(again["join"]["matched"], 400);
        assert_eq!(again["right_source"], again["source"]);
    }

    #[test]
    fn a_bad_right_side_is_refused() {
        let f = fixture(4096);
        let (left, _, _) = f.kit.spill.keep("t", &json!([{"id": 1}])).unwrap();
        let (twice, _, _) = f
            .kit
            .spill
            .keep("t", &json!([{"id": 1}, {"id": 1}]))
            .unwrap();
        let text = f.kit.spill.cap_text("t", &"plain words\n".repeat(1000));
        for (right, wanted) in [
            ("rs_000000000000", "no stored result `rs_000000000000`"),
            ("../memory.db", "no stored result"),
            (text.handle.as_deref().unwrap(), "is not JSON"),
            (twice.as_str(), "join found a duplicate right key"),
        ] {
            let (ok, out) = call(
                &f,
                "re_evidence_query",
                json!({"handle": left, "path": "$[*]",
                    "join": {"handle": right, "path": "$[*]", "on": "id"}}),
            );
            assert!(!ok);
            assert!(out.as_str().unwrap().contains(wanted), "{out}");
        }
    }

    #[test]
    fn stored_results_are_compared_saved_and_reused() {
        let f = fixture(64 * 1024);
        let keep = |tool: &str, value: Value| f.kit.spill.keep(tool, &value).unwrap().0;
        let actors = |range: std::ops::Range<u64>, hurt: u64| {
            json!({"actors": range.map(|n| json!({
                "id": n, "hp": if n % 10 == 0 { 100 - hurt } else { 100 }, "pos": {"x": n, "tick": hurt},
            })).collect::<Vec<_>>()})
        };
        let before = keep("re_inspect", actors(0..400, 0));
        let after = keep("re_search", actors(50..450, 7));
        let mut args = json!({
            "handle": before, "path": "actors[*]", "limit": 200, "save": true,
            "diff": {"handle": after, "path": "actors[*]", "on": "id", "ignore": ["pos.tick"],
                "kinds": ["added", "removed", "changed"]},
        });
        let (ok, page) = call(&f, "re_evidence_query", args.clone());
        assert!(ok, "{page}");
        assert!(page.to_string().len() <= 4096);
        assert_eq!(
            page["diff"],
            json!({"added": 50, "removed": 50, "changed": 35, "unchanged": 315,
                "right_scanned": 400, "left_without_key": 0, "right_without_key": 0})
        );
        assert_eq!(page["total"], 135);
        assert_eq!(page["source"]["handle"], json!(before));
        assert_eq!(page["right_source"]["handle"], json!(after));
        assert_eq!(page["right_source"]["tool"], "re_search");
        args["cursor"] = page["next_cursor"].clone();
        let (ok, next) = call(&f, "re_evidence_query", args.clone());
        assert!(ok, "{next}");
        assert_eq!(next["saved"], page["saved"]);
        args["diff"]["ignore"] = json!([]);
        let (ok, out) = call(&f, "re_evidence_query", args);
        assert!(
            !ok && out.as_str().unwrap().contains("another query"),
            "{out}"
        );

        // The saved diff holds every record, and is queried like any other result.
        let saved = page["saved"]["handle"].as_str().unwrap();
        let text = std::fs::read_to_string(f.kit.spill.find(saved).unwrap()).unwrap();
        let kept: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            kept["derived_from"]["diff"],
            json!({"handle": after, "path": "actors[*]", "left_key": "id", "right_key": "id",
                "compare": [], "ignore": ["pos.tick"], "kinds": ["added", "removed", "changed"]})
        );
        assert_eq!(kept["diff"], page["diff"]);
        for list in ["rows", "at", "right_at"] {
            assert_eq!(kept[list].as_array().unwrap().len(), 135, "{list}");
        }
        let (ok, hurt) = call(
            &f,
            "re_evidence_query",
            json!({"handle": saved, "path": "rows[*]", "limit": 1,
                "where": [{"path": "diff", "eq": "changed"}]}),
        );
        assert!(ok, "{hurt}");
        assert_eq!(hurt["total"], 35);
        assert_eq!(
            hurt["rows"][0],
            json!({"diff": "changed", "key": 50,
                "changes": [{"path": "hp", "before": 100, "after": 93}]})
        );
        assert_eq!(hurt["source"]["derived_from"], json!(before));
        assert_eq!(hurt["source"]["derived_from_right"], json!(after));
        // Two parts of one result can be compared, and a saved diff is a side like any other.
        let (ok, again) = call(
            &f,
            "re_evidence_query",
            json!({"handle": saved, "path": "rows[*]", "diff": {"handle": saved,
                "path": "rows[*]", "on": "key"}}),
        );
        assert!(ok, "{again}");
        assert_eq!(again["diff"]["unchanged"], 135);
        assert_eq!(again["right_source"], again["source"]);
    }

    #[test]
    fn a_bad_side_of_a_diff_is_refused_and_nothing_is_saved() {
        let f = fixture(4096);
        let keep = |value: Value| f.kit.spill.keep("t", &value).unwrap().0;
        let one = keep(json!([{"id": 1}]));
        let twice = keep(json!([{"id": 1}, {"id": 1}]));
        let text = f.kit.spill.cap_text("t", &"plain words\n".repeat(1000));
        let text = text.handle.as_deref().unwrap();
        let none = "rs_000000000000";
        for (left, right, wanted) in [
            (one.as_str(), none, "no stored result `rs_000000000000`"),
            (none, one.as_str(), "no stored result `rs_000000000000`"),
            (&one, "../memory.db", "no stored result"),
            (&one, text, "is not JSON"),
            (text, &one, "is not JSON"),
            (&one, &twice, "diff found a duplicate right key"),
            (&twice, &one, "diff found a duplicate left key"),
        ] {
            let (ok, out) = call(
                &f,
                "re_evidence_query",
                json!({"handle": left, "path": "$[*]", "save": true,
                    "diff": {"handle": right, "path": "$[*]", "on": "id"}}),
            );
            assert!(!ok);
            assert!(out.as_str().unwrap().contains(wanted), "{out}");
        }
    }

    #[test]
    fn bad_queries_and_missing_handles_are_refused() {
        let f = fixture(4096);
        for (args, wanted) in [
            (json!({}), "handle"),
            (json!({"handle": "rs_000000000000"}), "no stored result"),
            (json!({"handle": "../memory.db"}), "no stored result"),
            (
                json!({"handle": "rs_000000000000", "path": "a[?]"}),
                "malformed JSON path",
            ),
        ] {
            let (ok, out) = call(&f, "re_evidence_query", args);
            assert!(!ok);
            assert!(out.as_str().unwrap().contains(wanted), "{out}");
        }
        let (handle, _, _) = f.kit.spill.keep("re_probe", &json!("just words")).unwrap();
        let (ok, out) = call(&f, "re_evidence_query", json!({"handle": handle}));
        // A stored text is one JSON string: a row, but with nothing inside to select.
        assert!(ok, "{out}");
        assert_eq!(out["rows"], json!(["just words"]));
    }

    fn dump(f: &Fixture, name: &str, code: u32, in_ntdll: bool) -> String {
        crate::crash::tests::write_dump(f.dir.path(), name, code, in_ntdll)
            .display()
            .to_string()
    }

    #[test]
    fn a_finding_is_recorded_under_the_run_that_made_it() {
        let f = fixture(4096);
        let record = |finder: Option<&str>, key: &str| {
            let args = json!({"path": "game.exe", "record": [
                {"kind": "offset", "key": key, "value": "+0x10", "status": "observed"}]});
            let out = f
                .kit
                .call_for(finder, "re_evidence", &args, f.dir.path(), &never);
            assert!(out.ok, "{}", out.content);
        };
        record(Some("run-1-x1"), "player.hp");
        record(None, "player.mana");
        let store = SqliteStore::open(f.dir.path().join("memory.db")).unwrap();
        for (run, key) in [("run-1-x1", "player.hp"), ("run-1", "player.mana")] {
            let facts = store.re_facts_for_run(run).unwrap();
            let keys: Vec<&str> = facts.iter().map(|f| f.key.as_str()).collect();
            assert_eq!(keys, [key], "{run}");
        }
        // The target stays with the toolkit's run, which goes on with it.
        assert!(store.re_latest_target_for_run("run-1").unwrap().is_some());
    }

    #[test]
    fn crash_analysis_saves_the_signature_and_recognises_a_repeat() {
        let f = fixture(6144);
        let path = dump(&f, "crash.dmp", 0xC000_0005, false);
        let (ok, out) = call(&f, "re_crash_analyze", json!({"path": path}));
        assert!(ok, "{out}");
        assert_eq!(out["signature"], "game.dll+0x1a2b3c:c0000005");
        assert_eq!(out["faulting"]["rva"], "0x1a2b3c");
        assert_eq!(out["saved"], "new signature, recorded");
        assert!(out.to_string().len() < 6144);
        // The full stack walk is behind a handle and reads back by grep.
        let handle = out["full"]["handle"].as_str().unwrap().to_string();
        let (ok, page) = call(
            &f,
            "re_evidence",
            json!({"handle": handle, "grep": "crashed"}),
        );
        assert!(ok, "{page}");
        assert!(
            page["lines"]
                .as_str()
                .unwrap()
                .contains("\"crashed\": true"),
            "{page}"
        );

        let (_, again) = call(&f, "re_crash_analyze", json!({"path": path}));
        assert_eq!(again["known"]["seen"], 2);
        let exe = f.exe.display().to_string();
        let (ok, saved) = call(
            &f,
            "re_evidence",
            json!({"path": exe, "record": [{"kind": "crash", "key": "game.dll+0x1a2b3c:c0000005", "value": "Player::inventory read before load", "status": "diagnosed"}]}),
        );
        assert!(ok, "{saved}");
        assert_eq!(saved["results"][0]["status"], "diagnosed");
        // A later run sharing the store sees the diagnosis on the next occurrence.
        let mut cfg = f.kit.config().clone();
        cfg.run_id = Some("run-2".into());
        let next = ReToolkit::with_analysis(cfg, Arc::new(FakeAnalysis::new()));
        let out = next.call(
            "re_crash_analyze",
            &json!({"path": path}),
            f.dir.path(),
            &never,
        );
        let out: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(out["known"]["seen"], 3);
        assert_eq!(
            out["known"]["root_cause"],
            "Player::inventory read before load"
        );
        assert_eq!(out["known"]["status"], "diagnosed");
    }

    #[test]
    fn a_crash_diagnosis_is_saved_for_the_given_binary_only() {
        let f = fixture(6144);
        let other = f.dir.path().join("other.exe");
        let mut bytes = std::fs::read(&f.exe).unwrap();
        bytes.push(0);
        std::fs::write(&other, bytes).unwrap();
        let hashes = [&f.exe, &other].map(|p| probe::probe(p).unwrap().sha256);
        let signature = makingrest_memory::CrashSignature {
            module: "game.exe".into(),
            rva: 0x1010,
            exception_code: 0xC000_0005,
        };
        let store = SqliteStore::open(f.dir.path().join("memory.db")).unwrap();
        for hash in &hashes {
            store
                .re_record_crash(&NewCrash {
                    signature: &signature,
                    exception_name: "ACCESS_VIOLATION",
                    target_hash: Some(hash),
                    dump_path: None,
                    run_id: None,
                })
                .unwrap();
        }
        let key = signature.key();
        let (ok, saved) = call(
            &f,
            "re_evidence",
            json!({"path": "game.exe", "record": [{"kind": "crash", "key": key, "value": "null player", "status": "fixed"}]}),
        );
        assert!(ok, "{saved}");
        assert_eq!(saved["results"][0]["status"], "fixed");
        let status = |hash: &str| {
            let found = store.re_crash_for_target(&key, Some(hash)).unwrap();
            found.unwrap().fix_status
        };
        assert_eq!(status(&hashes[0]), FixStatus::Fixed);
        assert_eq!(status(&hashes[1]), FixStatus::Open);
    }

    #[test]
    fn contradicting_confirmed_findings_are_reported_and_listed() {
        let f = fixture(6144);
        let record = |value: &str, status: &str, evidence: &str| {
            let (ok, out) = call(
                &f,
                "re_evidence",
                json!({"path": "game.exe", "record": [{"kind": "offset", "key": "Player.hp", "value": value, "status": status, "evidence_id": evidence}]}),
            );
            assert!(ok, "{out}");
            out["results"][0].clone()
        };
        record("+0x10", "confirmed", "rs_a");
        assert!(record("+0x14", "confirmed", "rs_b")["conflict"].is_string());
        let list = || call(&f, "re_evidence", json!({"path": "game.exe"})).1["result"].clone();
        assert_eq!(
            list()["conflicts"][0]["claims_oldest_first"],
            json!(["+0x10 (confirmed, rs_a)", "+0x14 (confirmed, rs_b)"])
        );
        assert_eq!(record("+0x10", "refuted", "rs_c")["saved"], "updated");
        let settled = list();
        assert!(settled.get("conflicts").is_none(), "{settled}");
        assert_eq!(
            settled["facts"],
            json!(["offset player.hp = +0x14 (confirmed, rs_b)"])
        );
    }

    #[test]
    fn correlation_maps_the_rva_brings_saved_layouts_and_decompiles_directly() {
        let f = fixture(6144);
        let exe = f.exe.display().to_string();
        let (ok, _) = call(
            &f,
            "re_evidence",
            json!({"path": exe, "record": [
                {"kind": "struct", "key": "Player", "value": "+0x18 Inventory* inventory", "status": "confirmed"},
                {"kind": "symbol", "key": "0x1010", "value": "UpdateTick: per-frame update", "status": "inferred"}
            ]}),
        );
        assert!(ok);
        let (ok, out) = call(
            &f,
            "re_crash_correlate",
            json!({"module": "game.exe", "rva": "0x1010", "binary": "game.exe"}),
        );
        assert!(ok, "{out}");
        let site = &out["sites"][0];
        assert_eq!(site["at"], "game.exe+0x1010");
        assert_eq!(site["va"], "0x140001010");
        assert_eq!(site["section"], ".text");
        assert_eq!(site["nearest_export"], "UpdateTick+0x0");
        assert_eq!(site["pseudocode"]["source"], "zword", "{site}");
        assert!(
            site["pseudocode"]["pseudocode"]
                .as_str()
                .unwrap()
                .contains("take_damage"),
            "{site}"
        );
        assert!(
            !site["assembly"]["instructions"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            !site["assembly"]["around_fault"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(site["callers"]["callers"][0]["function"], "other");
        let facts = out["known"]["facts"].to_string();
        assert!(facts.contains("Inventory* inventory"), "{out}");
        assert!(facts.contains("UpdateTick: per-frame update"), "{out}");
        assert!(out.get("unknowns").is_none(), "{out}");
        let (ok, err) = call(&f, "re_crash_correlate", json!({"rva": "0x10"}));
        assert!(!ok);
        assert!(
            err.as_str()
                .unwrap()
                .contains("give dump, or module and rva")
        );

        // With a dump: fault site gets pseudocode/assembly/callers, callers get pseudocode.
        let path = dump(&f, "crash.dmp", 0xC000_0005, false);
        let (ok, out) = call(
            &f,
            "re_crash_correlate",
            json!({"dump": path, "binary": "game.exe", "frames": 2}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["signature"], "game.dll+0x1a2b3c:c0000005");
        let sites = out["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 2, "{out}");
        for view in ["pseudocode", "assembly", "callers"] {
            assert!(sites[0][view].is_object(), "{view}: {out}");
        }
        assert_eq!(sites[1]["frame"], "caller");
        assert!(sites[1]["pseudocode"].is_object(), "{out}");
        assert!(sites[1].get("assembly").is_none(), "{out}");
        assert!(
            out.to_string().len() <= 2 * 6144 + 512,
            "{}",
            out.to_string().len()
        );
    }

    #[test]
    fn correlation_without_pseudocode_still_reads_the_code_locally() {
        let mut fake = FakeAnalysis::new();
        fake.fail_view = Some("pseudocode");
        let f = fixture_with(6144, Arc::new(fake));
        let path = dump(&f, "crash.dmp", 0xC000_0005, false);
        let (ok, out) = call(
            &f,
            "re_crash_correlate",
            json!({"dump": path, "binary": "game.exe", "frames": 2}),
        );
        assert!(ok, "{out}");
        let sites = out["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 2, "{out}");
        for site in sites {
            let failure = site["pseudocode"].as_str().unwrap();
            assert!(failure.starts_with("failed:"), "{site}");
            assert!(site["assembly"].is_object(), "{site}");
        }
        assert!(sites[0]["callers"].is_object(), "{out}");
        assert!(
            out["unknowns"]
                .to_string()
                .contains("pseudocode decompilation failed"),
            "{out}"
        );
    }

    #[test]
    fn correlation_reports_failed_disassembly_as_unknown() {
        let mut fake = FakeAnalysis::new();
        fake.fail_view = Some("assembly");
        let f = fixture_with(6144, Arc::new(fake));
        let (ok, out) = call(
            &f,
            "re_crash_correlate",
            json!({"module": "game.exe", "rva": "0x1010", "binary": "game.exe"}),
        );
        assert!(ok, "{out}");
        assert!(
            out["sites"][0]["assembly"]
                .as_str()
                .unwrap()
                .starts_with("failed:")
        );
        assert!(
            out["unknowns"]
                .to_string()
                .contains("assembly is not available"),
            "{out}"
        );
    }

    #[test]
    fn crash_logs_read_the_given_log_folders() {
        let f = fixture(6144);
        let logs = f.dir.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        std::fs::write(
            logs.join("app.log"),
            "start\nFATAL: device lost\nexit code 3\n",
        )
        .unwrap();
        let (ok, out) = call(
            &f,
            "re_crash_logs",
            json!({"sources": ["logs"], "dirs": ["logs"]}),
        );
        assert!(ok, "{out}");
        assert!(out.get("events").is_none());
        assert_eq!(
            out["logs"][0]["lines"],
            json!(["FATAL: device lost", "exit code 3"])
        );
        assert_eq!(out["logs"][0]["exit_codes"], json!(["3"]));
    }

    /// The real engine with no tools installed, on a native PE and a managed one.
    fn fixture_without_tools() -> Fixture {
        let mut f = fixture(6144);
        let mut bytes = tiny_pe(false);
        // `call 0x1010; ret` at RVA 0x1020 (file offset 0x220).
        bytes[0x220..0x226].copy_from_slice(&[0xe8, 0xeb, 0xff, 0xff, 0xff, 0xc3]);
        std::fs::write(&f.exe, bytes).unwrap();
        std::fs::write(f.dir.path().join("managed.dll"), tiny_pe(true)).unwrap();
        let dotnet = DotnetAnalysis::new(None, f.dir.path().join("cache"), Duration::from_secs(1));
        let engine = DirectAnalysis::with_parts(AnalysisTools::default(), dotnet);
        f.kit = ReToolkit::with_analysis(f.kit.config().clone(), Arc::new(engine));
        f
    }

    #[test]
    fn native_code_is_read_locally_without_any_tool() {
        let f = fixture_without_tools();
        let view = |address: &str, view: &str| {
            call(
                &f,
                "re_decompile",
                json!({"path": "game.exe", "address": address, "view": view, "limit": 4}),
            )
        };
        let (ok, out) = view("0x140001020", "assembly");
        assert!(ok, "{out}");
        let first = out["result"]["instructions"][0]["text"].as_str().unwrap();
        assert!(first.starts_with("call"), "{out}");
        let (ok, out) = view("0x1010", "callers");
        assert!(ok, "{out}");
        assert_eq!(out["result"]["callers"][0]["from_rva"], "0x1020", "{out}");
        assert_eq!(out["result"]["callers"][0]["source"], "local-pe");
        let (ok, out) = view("0x1020", "callees");
        assert!(ok, "{out}");
        assert_eq!(out["result"]["callees"][0]["rva"], "0x1010", "{out}");
        let (ok, err) = view("0x1010", "pseudocode");
        assert!(!ok);
        assert!(err.as_str().unwrap().contains("not available"), "{err}");
        let (ok, probe) = call(&f, "re_probe", json!({"path": "game.exe"}));
        assert!(ok, "{probe}");
        let next = probe["next"].to_string();
        assert!(
            next.contains("Zword is not available") && next.contains("view=assembly"),
            "{next}"
        );

        let (ok, out) = call(
            &f,
            "re_crash_correlate",
            json!({"module": "game.exe", "rva": "0x1010", "binary": "game.exe"}),
        );
        assert!(ok, "{out}");
        let site = &out["sites"][0];
        assert!(site["assembly"]["around_fault"].is_array(), "{out}");
        assert_eq!(site["callers"]["callers"][0]["from_rva"], "0x1020", "{out}");
        assert!(
            out["unknowns"][0].as_str().unwrap().contains("pseudocode"),
            "{out}"
        );
    }

    #[test]
    fn a_missing_dnspy_is_reported_plainly() {
        let f = fixture_without_tools();
        let (ok, probe) = call(&f, "re_probe", json!({"path": "managed.dll"}));
        assert!(ok, "{probe}");
        assert!(probe["backends"]["dnspy"].is_null());
        assert!(
            probe["next"]
                .to_string()
                .contains("dnSpyEx is not available"),
            "{probe}"
        );
        let (ok, err) = call(
            &f,
            "re_decompile",
            json!({"path": "managed.dll", "function": "Player.TakeDamage"}),
        );
        assert!(!ok);
        assert!(err.as_str().unwrap().contains("dnSpyEx"), "{err}");
        // A native target does not need it, so it is not mentioned.
        let (ok, probe) = call(&f, "re_probe", json!({"path": "game.exe"}));
        assert!(ok, "{probe}");
        assert!(!probe["next"].to_string().contains("dnSpyEx"), "{probe}");
    }
}
