//! The high level tools the model sees, and how each one is answered.

use crate::backends::Backends;
use crate::catalog::{Catalog, Family, ToolInfo, map_args};
use crate::crash::{self, CrashAnalysis, Site};
use crate::crashlogs::{self, LogQuery};
use crate::mcp::{McpClient, McpError, ServerCommand};
use crate::probe::{self, Pe, Probe, TargetKind};
use crate::spill::{self, Spill};
use crate::{ReConfig, clip};
use makingrest_memory::{
    FactOutcome, FixStatus, NewCrash, NewFact, ReEvidence, ReFactKind, ReStatus, ReTarget,
    SqliteStore,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Every tool the toolpack offers, in the order the model sees them.
pub const TOOL_NAMES: [&str; 10] = [
    "re_probe",
    "re_inspect",
    "re_search",
    "re_decompile",
    "re_evidence",
    "re_discover_tools",
    "re_call",
    "re_crash_analyze",
    "re_crash_logs",
    "re_crash_correlate",
];

const PSEUDOCODE_TOOLS: &[&str] = &[
    "procedure_pseudo_code",
    "decompile_function",
    "analyze_function",
];
/// Whether the REA tool decompiles or analyzes a function, and so gets the longer limit.
fn decompiles(tool: &str) -> bool {
    PSEUDOCODE_TOOLS.contains(&tool) || tool.contains("decompil") || tool.contains("pseudo")
}

const ASSEMBLY_TOOLS: &[&str] = &[
    "procedure_assembly",
    "read_function_instructions",
    "disassemble_function",
];
const CALLER_TOOLS: &[&str] = &["procedure_callers", "xrefs_to", "xrefs"];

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
}

/// Counters for the eval and the run's debrief.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReStats {
    /// Requests sent to the REA server, the handshake included.
    pub server_requests: u32,
    pub server_starts: u32,
    /// Results written to scratch instead of sent whole.
    pub spilled: u32,
    /// Bytes kept out of the conversation by spilling.
    pub bytes_kept_out: u64,
}

fn object(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

pub fn specs() -> Vec<ReSpec> {
    let path = json!({"type": "string", "description": "File or folder. Relative paths start at the working directory; absolute paths may point anywhere."});
    let limit = json!({"type": "integer", "description": "Most items to return."});
    vec![
        ReSpec {
            name: "re_probe",
            description: "Identify a target without running anything: format (PE, .NET, ELF, Mach-O, APK, Electron, Unity, JS, minidump), architecture, SHA-256, PE sections and imported DLLs, which analysis backends are ready, and what is already known about it from earlier runs. Call this first; it is free.",
            parameters: object(json!({"path": path}), &["path"]),
        },
        ReSpec {
            name: "re_inspect",
            description: "Read a binary's structure. PE sections, imports, exports, and strings are read locally (fast, no REA); other views and formats go to REA's artifact inspection.",
            parameters: object(
                json!({
                    "path": path,
                    "view": {"type": "string", "enum": ["summary", "sections", "imports", "exports", "strings", "rea"], "description": "Default summary."},
                    "filter": {"type": "string", "description": "Only entries containing this text."},
                    "limit": limit,
                }),
                &["path"],
            ),
        },
        ReSpec {
            name: "re_search",
            description: "Search a target. strings and symbols are local; procedures, instructions, and bytes use REA.",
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
            description: "Decompile one function with REA, or show its assembly, callers, or callees. Give an address (0x...) or a function name.",
            parameters: object(
                json!({
                    "path": path,
                    "address": {"type": "string", "description": "Function address, such as 0x140012a40."},
                    "function": {"type": "string", "description": "Function name, when there is no address."},
                    "view": {"type": "string", "enum": ["pseudocode", "assembly", "callers", "callees"], "description": "Default pseudocode."},
                    "limit": limit,
                }),
                &["path"],
            ),
        },
        ReSpec {
            name: "re_evidence",
            description: "The evidence store. With handle (rs_...): read a large result back a page of lines at a time or by grep. With evidence_id (ev_...): fetch a REA Evidence record. With path and record: save findings about that binary (kept across compactions, shared with parallel executors, and shown to later runs). With path alone: list what is known about it, optionally filtered by kind and query.",
            parameters: object(
                json!({
                    "handle": {"type": "string"},
                    "evidence_id": {"type": "string"},
                    "path": {"type": "string", "description": "The target binary the findings are about."},
                    "record": {
                        "type": "array",
                        "description": "Findings to save, in one call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": {"type": "string", "enum": ["symbol", "struct", "offset", "finding", "note", "crash"]},
                                "key": {"type": "string", "description": "Address, struct or field name, topic, or for crash the signature."},
                                "value": {"type": "string", "description": "The name, layout, offset, conclusion, or root cause."},
                                "status": {"type": "string", "enum": ["observed", "inferred", "confirmed", "refuted", "diagnosed", "fixed", "wontfix"]},
                                "evidence_id": {"type": "string"}
                            },
                            "required": ["kind", "key", "value"]
                        }
                    },
                    "kind": {"type": "string", "enum": ["symbol", "struct", "offset", "finding", "note"], "description": "When listing: only this kind."},
                    "query": {"type": "string", "description": "When listing: only entries whose key or value contains this."},
                    "offset": {"type": "integer", "description": "First line, from 0."},
                    "limit": {"type": "integer", "description": "Lines, at most 200."},
                    "grep": {"type": "string", "description": "Only lines containing this text."},
                }),
                &[],
            ),
        },
        ReSpec {
            name: "re_discover_tools",
            description: "List REA's specialised tools for a family, one line each, or with names get their full argument schemas. Tools listed here can then be used with re_call.",
            parameters: object(
                json!({
                    "family": {"type": "string", "enum": ["native", "dotnet", "javascript", "web", "android", "evidence", "core"]},
                    "query": {"type": "string", "description": "Words that must appear in the name or description."},
                    "names": {"type": "array", "items": {"type": "string"}, "description": "Tools to show in full."},
                    "limit": limit,
                }),
                &[],
            ),
        },
        ReSpec {
            name: "re_call",
            description: "Call one REA tool by name with its own arguments. Only tools in the probed target's families, or listed by re_discover_tools, can be called.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "tool": {"type": "string", "description": "The REA tool's exact name."},
                    "arguments": {"type": "object", "description": "The tool's own arguments as a JSON object, keyed as re_discover_tools shows them, such as {\"path\": \"game.exe\", \"address\": \"0x140001000\"}."},
                },
                "required": ["tool"],
            }),
        },
        ReSpec {
            name: "re_crash_analyze",
            description: "Read a Windows minidump locally (no REA): exception code and meaning, faulting module, base, RVA, thread, top frames as module+RVA, registers, main modules. The full stack walk and module list go behind a handle. The crash signature is saved, so a repeat is recognised with any earlier diagnosis.",
            parameters: object(
                json!({
                    "path": {"type": "string", "description": "The .dmp file."},
                    "frames": {"type": "integer", "description": "Top frames to show, default 12."},
                    "modules": {"type": "integer", "description": "Modules to show, default 12."},
                }),
                &["path"],
            ),
        },
        ReSpec {
            name: "re_crash_logs",
            description: "Find recent crashes in one call, newest first: Event Log Application Error (1000), WER (1001), and .NET (1026) entries with module+offset and exception code; dump files from WER, CrashDumps, and engine crash folders; recent log files with their error lines and exit codes.",
            parameters: object(
                json!({
                    "process": {"type": "string", "description": "Only this program, such as game.exe."},
                    "sources": {"type": "array", "items": {"type": "string", "enum": ["events", "dumps", "logs"]}, "description": "Default all."},
                    "since_hours": {"type": "integer"},
                    "dirs": {"type": "array", "items": {"type": "string"}, "description": "Extra log folders."},
                    "limit": {"type": "integer", "description": "Entries per source, default 6."},
                }),
                &[],
            ),
        },
        ReSpec {
            name: "re_crash_correlate",
            description: "Explain a crash site in one call: maps the faulting RVA and the next frames in that module to the local binary, decompiles each with REA, shows the disassembly around the faulting instruction and the callers, and adds struct layouts, offsets, and earlier diagnoses from the evidence store. Give dump, or module and rva.",
            parameters: object(
                json!({
                    "dump": {"type": "string", "description": "A .dmp file."},
                    "module": {"type": "string", "description": "Without a dump: the module, such as game.dll."},
                    "rva": {"type": "string", "description": "Without a dump: the RVA, such as 0x1a2b3c."},
                    "binary": {"type": "string", "description": "The local copy of the module, when it is not where the crashed process loaded it from."},
                    "frames": {"type": "integer", "description": "Frames of that module to explain, default 3."},
                }),
                &[],
            ),
        },
    ]
}

/// The toolpack for one run.
pub struct ReToolkit {
    cfg: ReConfig,
    spill: Spill,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    client: Option<McpClient>,
    catalog: Option<Catalog>,
    backends: Option<Backends>,
    /// Families the probed targets need.
    families: BTreeSet<Family>,
    /// Tools `re_discover_tools` listed, which `re_call` may use.
    enabled: BTreeSet<String>,
    probes: HashMap<PathBuf, Probe>,
    /// Targets REA has open in the current server, by path.
    opened: BTreeSet<PathBuf>,
    last_target: Option<PathBuf>,
    /// The hash of the target the current call is about, for indexing its evidence.
    current: Option<String>,
    store: Option<SqliteStore>,
    store_failed: bool,
    stats: ReStats,
    /// Analysed dumps, by path, so correlation does not parse them again.
    crashes: HashMap<PathBuf, CrashAnalysis>,
    /// A smaller output cap for the parts of a combined answer.
    budget: Option<usize>,
}

impl std::fmt::Debug for ReToolkit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReToolkit")
            .field("scratch", &self.cfg.scratch_dir)
            .finish()
    }
}

impl ReToolkit {
    pub fn new(cfg: ReConfig) -> Self {
        let spill = Spill::new(cfg.scratch_dir.clone(), cfg.max_output_bytes);
        Self {
            cfg,
            spill,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// A toolkit already connected to a server, such as the in-process mock. Used by the
    /// tests and the offline eval.
    #[doc(hidden)]
    pub fn connected(cfg: ReConfig, client: McpClient) -> Self {
        let kit = Self::new(cfg);
        kit.lock().client = Some(client);
        kit
    }

    pub fn config(&self) -> &ReConfig {
        &self.cfg
    }

    pub fn stats(&self) -> ReStats {
        self.lock().stats
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs a tool. `workdir` resolves relative paths; `cancel` cuts a slow REA call
    /// short when the run is stopped.
    pub fn call(
        &self,
        name: &str,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> ReOutput {
        let mut inner = self.lock();
        inner.current = None;
        let result = match name {
            "re_probe" => self.re_probe(&mut inner, args, workdir),
            "re_inspect" => self.re_inspect(&mut inner, args, workdir, cancel),
            "re_search" => self.re_search(&mut inner, args, workdir, cancel),
            "re_decompile" => self.re_decompile(&mut inner, args, workdir, cancel),
            "re_evidence" => self.re_evidence(&mut inner, args, workdir, cancel),
            "re_discover_tools" => self.re_discover_tools(&mut inner, args, cancel),
            "re_call" => self.re_call(&mut inner, args, workdir, cancel),
            "re_crash_analyze" => self.re_crash_analyze(&mut inner, args, workdir),
            "re_crash_logs" => self.re_crash_logs(&mut inner, args, workdir),
            "re_crash_correlate" => self.re_crash_correlate(&mut inner, args, workdir, cancel),
            other => Err(format!("unknown reverse engineering tool `{other}`")),
        };
        match result {
            Ok(value) => ReOutput::ok(value),
            Err(message) => ReOutput::err(message),
        }
    }

    /// Stops the REA server, if it is running.
    pub fn shutdown(&self) {
        let mut inner = self.lock();
        if let Some(mut client) = inner.client.take() {
            client.shutdown();
        }
        inner.opened.clear();
    }

    // ---- local tools ---------------------------------------------------------------

    fn re_probe(&self, inner: &mut Inner, args: &Value, workdir: &Path) -> Result<Value, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let probe = probe::probe(&path)?;
        let backends = inner
            .backends
            .get_or_insert_with(|| self.cfg.detect_backends())
            .clone();
        inner.families.extend(probe.families.iter().copied());
        inner.last_target = Some(path.clone());
        let mut out = json!({
            "target": {
                "path": probe.path.display().to_string(),
                "kind": probe.kind,
                "arch": probe.arch,
                "size": probe.size,
                "sha256": probe.short_hash(),
            },
            "families": probe.families.iter().map(|f| f.as_str()).collect::<Vec<_>>(),
        });
        if !probe.notes.is_empty() {
            out["notes"] = json!(probe.notes);
        }
        if let Some(main) = &probe.main_binary {
            out["target"]["main_binary"] = json!(main.display().to_string());
        }
        let binary = probe.main_binary.clone().unwrap_or(path.clone());
        if matches!(probe.kind, TargetKind::Pe | TargetKind::DotnetAssembly)
            && let Ok(pe) = Pe::open(&binary)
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
        let installed = self.server_ready();
        out["backends"] = json!({
            "node": backends.node_version,
            "rea": installed,
            "native_engine": backends.native_provider(),
        });
        out["next"] = json!(next_steps(
            &probe,
            installed.is_some(),
            backends.native_provider().is_some()
        ));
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
        let path = resolve(workdir, str_arg(args, "path")?);
        let view = args["view"].as_str().unwrap_or("summary");
        let filter = args["filter"].as_str().filter(|f| !f.is_empty());
        let limit = args["limit"].as_u64().map(|n| n as usize);
        if view == "strings" {
            return self.local_strings(&path, filter, limit.unwrap_or(400));
        }
        let pe = (view != "rea").then(|| Pe::open(&path).ok()).flatten();
        let Some(pe) = pe else {
            return self.via_rea(
                inner,
                "re_inspect",
                &["inspect_artifact", "binary_session"],
                &[
                    ("path", json!(path.display().to_string())),
                    ("detail", json!("summary")),
                ],
                Some(&path),
                cancel,
            );
        };
        let keep = |s: &str| {
            filter.is_none_or(|f| s.to_ascii_lowercase().contains(&f.to_ascii_lowercase()))
        };
        let value = match view {
            "imports" => {
                let rows: Vec<Value> = pe
                    .imports()
                    .into_iter()
                    .filter_map(|(dll, names)| {
                        let names: Vec<String> = names
                            .into_iter()
                            .filter(|n| keep(n) || keep(&dll))
                            .collect();
                        (!names.is_empty()).then(|| json!({"dll": dll, "functions": names}))
                    })
                    .collect();
                json!({"imports": rows})
            }
            "exports" => {
                let rows: Vec<String> = pe
                    .exports()
                    .into_iter()
                    .filter(|(n, _)| keep(n))
                    .take(limit.unwrap_or(probe::LIST_CAP))
                    .map(|(n, rva)| format!("{rva:#010x} {n}"))
                    .collect();
                json!({"exports": rows})
            }
            "sections" => json!({"sections": pe.summary()["sections"]}),
            _ => pe.summary(),
        };
        Ok(self.spilled(inner, "re_inspect", &value))
    }

    fn local_strings(
        &self,
        path: &Path,
        filter: Option<&str>,
        limit: usize,
    ) -> Result<Value, String> {
        let (found, more) = probe::strings(path, 6, filter, limit.clamp(1, 20_000))?;
        let text: String = found
            .iter()
            .map(|(at, s)| format!("{at:#010x} {s}\n"))
            .collect();
        let capped = self.spill.cap_text("strings", &text);
        Ok(json!({"count": found.len(), "more": more, "strings": capped.value}))
    }

    fn re_search(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let query = str_arg(args, "query")?;
        let limit = args["limit"].as_u64();
        match args["kind"].as_str().unwrap_or("strings") {
            "strings" => self.local_strings(&path, Some(query), limit.unwrap_or(200) as usize),
            "symbols" => {
                let pe =
                    Pe::open(&path).map_err(|e| format!("symbols are read from PE files: {e}"))?;
                let q = query.to_ascii_lowercase();
                let mut hits: Vec<String> = pe
                    .exports()
                    .into_iter()
                    .filter(|(n, _)| n.to_ascii_lowercase().contains(&q))
                    .map(|(n, rva)| format!("export {rva:#010x} {n}"))
                    .collect();
                for (dll, names) in pe.imports() {
                    hits.extend(
                        names
                            .into_iter()
                            .filter(|n| n.to_ascii_lowercase().contains(&q))
                            .map(|n| format!("import {dll}!{n}")),
                    );
                }
                hits.truncate(limit.unwrap_or(500) as usize);
                Ok(self.spilled(inner, "re_search", &json!({"symbols": hits})))
            }
            kind => {
                let tools: &[&str] = match kind {
                    "procedures" => &["search_procedures", "search_functions", "list_procedures"],
                    "instructions" => &["search_instructions"],
                    "bytes" => &["search_bytes"],
                    other => return Err(format!("unknown search kind `{other}`")),
                };
                self.via_rea(
                    inner,
                    "re_search",
                    tools,
                    &[
                        ("path", json!(path.display().to_string())),
                        ("query", json!(query)),
                        ("limit", json!(limit)),
                    ],
                    Some(&path),
                    cancel,
                )
            }
        }
    }

    fn re_decompile(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let mut address = args["address"].as_str().map(str::to_string);
        let mut function = args["function"].as_str().map(str::to_string);
        if address.is_none() && function.is_none() {
            return Err("re_decompile needs `address` or `function`".into());
        }
        // An exported name is turned into its address here, from the local export table:
        // no lookup round trip, and no ambiguity with an import stub of the same name.
        if address.is_none()
            && let Some(name) = &function
            && let Ok(pe) = Pe::open(&path)
            && let Some((_, rva)) = pe.exports().into_iter().find(|(n, _)| n == name)
        {
            address = Some(format!("{:#x}", pe.image_base + u64::from(rva)));
            function = None;
        }
        let tools: &[&str] = match args["view"].as_str().unwrap_or("pseudocode") {
            "pseudocode" => PSEUDOCODE_TOOLS,
            "assembly" => ASSEMBLY_TOOLS,
            "callers" => CALLER_TOOLS,
            "callees" => &["procedure_callees", "xrefs_from"],
            other => return Err(format!("unknown view `{other}`")),
        };
        self.via_rea(
            inner,
            "re_decompile",
            tools,
            &[
                ("path", json!(path.display().to_string())),
                ("address", json!(address)),
                ("function", json!(function)),
                ("limit", json!(args["limit"].as_u64())),
            ],
            Some(&path),
            cancel,
        )
    }

    fn re_evidence(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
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
        // Evidence an earlier call already spilled is read from disk, not fetched again.
        if let Some(handle) = self
            .store(inner)
            .and_then(|s| s.re_find_evidence(id).ok().flatten())
            .and_then(|e| e.handle)
            && let Some(path) = self.find_spill(inner, &handle)
        {
            let mut page = spill::read_lines(&path, offset, limit, grep, self.spill.cap())?;
            page["handle"] = json!(handle);
            return Ok(page);
        }
        let tool = self.pick(
            inner,
            &["get_evidence_bundle", "inspect_analysis_view"],
            cancel,
        )?;
        let arguments = if tool.name == "inspect_analysis_view" {
            json!({"source": {"kind": "retained-evidence", "evidence_id": id}, "view": {"offset": offset, "limit": limit.min(200)}})
        } else if tool.properties().contains(&"filters") {
            // REA 7 looks a record up by a filter rather than an argument of its own.
            json!({"filters": {"evidence_id": id}, "offset": offset, "limit": limit, "detail": "records"})
        } else {
            map_args(
                &tool,
                &[
                    ("evidence_id", json!(id)),
                    ("offset", json!(offset)),
                    ("limit", json!(limit)),
                ],
            )
            .0
        };
        self.call_tool(inner, "re_evidence", &tool, arguments, cancel)
    }

    fn re_discover_tools(
        &self,
        inner: &mut Inner,
        args: &Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        self.ensure_catalog(inner, cancel)?;
        let catalog = inner.catalog.clone().unwrap_or_default();
        if let Some(names) = args["names"].as_array().filter(|n| !n.is_empty()) {
            let mut shown = Vec::new();
            let mut missing = Vec::new();
            for name in names.iter().filter_map(Value::as_str) {
                match catalog.get(name) {
                    Some(tool) => {
                        inner.enabled.insert(tool.name.clone());
                        shown.push(json!({
                            "name": tool.name,
                            "family": tool.family.as_str(),
                            "description": clip(&tool.description, 600),
                            "arguments": tool.input_schema,
                        }));
                    }
                    None => missing.push(name.to_string()),
                }
            }
            let mut out = json!({"tools": shown});
            if !missing.is_empty() {
                out["unknown"] = json!(missing);
            }
            return Ok(self.spilled(inner, "re_discover_tools", &out));
        }
        let mut families = inner.families.clone();
        if let Some(f) = args["family"].as_str() {
            families = [Family::parse(f).ok_or_else(|| format!("unknown family `{f}`"))?].into();
        }
        let mut scope = if families.is_empty() {
            catalog.tools.iter().collect()
        } else {
            catalog.in_scope(&families)
        };
        if args["family"].is_string() {
            scope.retain(|t| families.contains(&t.family));
        }
        let matched = catalog.search(scope, args["query"].as_str().unwrap_or(""));
        let limit = args["limit"].as_u64().unwrap_or(40).clamp(1, 200) as usize;
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for t in &catalog.tools {
            *counts.entry(t.family.as_str()).or_default() += 1;
        }
        let lines: Vec<String> = matched.iter().take(limit).map(|t| t.line(100)).collect();
        for t in matched.iter().take(limit) {
            inner.enabled.insert(t.name.clone());
        }
        let out = json!({
            "families": families.iter().map(|f| f.as_str()).collect::<Vec<_>>(),
            "matched": matched.len(),
            "tools": lines,
            "all_families": counts,
            "hint": "args marked * are required; use re_discover_tools {\"names\": [..]} for full schemas, then re_call",
        });
        Ok(self.spilled(inner, "re_discover_tools", &out))
    }

    fn re_call(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let name = str_arg(args, "tool")?;
        self.ensure_catalog(inner, cancel)?;
        let Some(tool) = inner.catalog.as_ref().and_then(|c| c.get(name)).cloned() else {
            return Err(format!(
                "REA has no tool `{name}`. Use re_discover_tools to find one"
            ));
        };
        let allowed = inner.enabled.contains(&tool.name)
            || matches!(tool.family, Family::Core | Family::Evidence)
            || inner.families.contains(&tool.family);
        if !allowed {
            return Err(format!(
                "`{name}` is a {} tool, outside the probed target's families. List it first with re_discover_tools {{\"family\": \"{}\"}}",
                tool.family.as_str(),
                tool.family.as_str()
            ));
        }
        let mut arguments = call_arguments(args)?;
        // Relative paths in common path arguments start at the working directory.
        if let Some(map) = arguments.as_object_mut() {
            for key in ["path", "executable", "artifact_path", "binary_path", "file"] {
                if let Some(Value::String(p)) = map.get(key).cloned() {
                    map.insert(
                        key.into(),
                        json!(resolve(workdir, &p).display().to_string()),
                    );
                }
            }
        }
        // Evidence is filed under the binary the call names, or the last one probed.
        let named = ["path", "executable", "artifact_path", "binary_path", "file"]
            .iter()
            .find_map(|k| arguments[*k].as_str().map(PathBuf::from))
            .or_else(|| inner.last_target.clone());
        if let Some(path) = named.filter(|p| p.exists()) {
            inner.current = self.target_hash(inner, &path);
            // A native tool works on the program REA has open, so open it first, as the
            // other tools do. Without it REA has nothing loaded, and a call can sit until
            // the timeout. If opening fails, the call still goes, and REA says why.
            if tool.name != "open_binary" && matches!(tool.family, Family::Native | Family::Dotnet)
            {
                let _ = self.ensure_open(inner, &path, cancel);
            }
        }
        let opening = (tool.name == "open_binary")
            .then(|| arguments["path"].as_str().map(PathBuf::from))
            .flatten();
        let out = self.call_tool(inner, &format!("re_call:{name}"), &tool, arguments, cancel)?;
        if let Some(path) = opening {
            inner.opened.insert(path);
        }
        Ok(out)
    }

    // ---- REA plumbing --------------------------------------------------------------

    // ---- crash diagnosis -----------------------------------------------------------

    fn re_crash_analyze(
        &self,
        inner: &mut Inner,
        args: &Value,
        workdir: &Path,
    ) -> Result<Value, String> {
        let path = resolve(workdir, str_arg(args, "path")?);
        let frames = args["frames"].as_u64().unwrap_or(12).clamp(1, 64) as usize;
        let modules = args["modules"].as_u64().unwrap_or(12).clamp(1, 200) as usize;
        let analysis = crash::analyze(&path, frames, modules)?;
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
        let value = self.spilled(inner, "re_crash_analyze", &out);
        inner.budget = None;
        Ok(value["result"].clone())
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
                        v
                    })
                    .collect::<Vec<_>>()
            );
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
        Ok(self.spilled(inner, "re_crash_logs", &out)["result"].take())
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
        let sites: Vec<Site> = if let Some(dump) = args["dump"].as_str().filter(|d| !d.is_empty()) {
            let path = resolve(workdir, dump);
            dump_dir = path.parent().map(Path::to_path_buf);
            let analysis = match inner.crashes.get(&path) {
                Some(a) => a.clone(),
                None => {
                    let a = crash::analyze(&path, 12, 12)?;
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
                .map(Site::label)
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
        let pe = binary.as_ref().and_then(|b| Pe::open(b).ok());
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

        let mut site_values: Vec<Value> = sites
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut v = json!({
                    "frame": if i == 0 { "fault" } else { "caller" },
                    "at": s.label(),
                });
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

        // REA: the code at each site.
        match (&binary, &pe, self.server_ready()) {
            (Some(b), Some(pe), Some(_)) => {
                let cap = self.cfg.max_output_bytes;
                'sites: for (i, s) in sites.iter().enumerate() {
                    let va = format!("{:#x}", pe.image_base + s.rva);
                    let views: &[(&str, &[&str], usize)] = if i == 0 {
                        &[
                            ("pseudocode", PSEUDOCODE_TOOLS, cap / 3),
                            ("assembly", ASSEMBLY_TOOLS, cap / 4),
                            ("callers", CALLER_TOOLS, cap / 6),
                        ]
                    } else {
                        &[("pseudocode", PSEUDOCODE_TOOLS, cap / 6)]
                    };
                    for (view, tools, budget) in views {
                        if cancel() {
                            break 'sites;
                        }
                        inner.budget = Some(*budget);
                        let result = self.via_rea(
                            inner,
                            "re_crash_correlate",
                            tools,
                            &[
                                ("path", json!(b.display().to_string())),
                                ("address", json!(va)),
                                ("limit", json!(40)),
                            ],
                            Some(b),
                            cancel,
                        );
                        inner.budget = None;
                        match result {
                            Ok(mut v) => {
                                if *view == "assembly"
                                    && let Some(lines) = self.lines_around(inner, &v, pe.image_base + s.rva)
                                {
                                    v["around_fault"] = json!(lines);
                                }
                                site_values[i][*view] = v;
                            }
                            Err(e) => {
                                let fatal = e.starts_with("REA did not start")
                                    || e.contains("Node.js was not found")
                                    || e.contains("is not installed");
                                site_values[i][*view] = json!(format!("failed: {}", clip(&e, 300)));
                                if fatal {
                                    unknowns.push("REA could not start, so there is no decompilation".into());
                                    break 'sites;
                                }
                            }
                        }
                    }
                }
            }
            (Some(_), Some(_), None) => unknowns.push(
                "REA is not installed, so there is no decompilation; the location above is from the PE exports alone".into(),
            ),
            _ => {}
        }

        out["sites"] = json!(site_values);
        if !unknowns.is_empty() {
            out["unknowns"] = json!(unknowns);
        }
        if let Some(sig) = &signature {
            out["next"] = json!(format!(
                "state the cause as observation, inference, or unknown, citing ev_ ids; then re_evidence {{\"path\": \"{}\", \"record\": [{{\"kind\": \"crash\", \"key\": \"{sig}\", \"value\": \"<root cause>\", \"status\": \"diagnosed\"}}]}}",
                binary
                    .as_ref()
                    .map(|b| b.display().to_string())
                    .unwrap_or_else(|| blamed.name.clone())
            ));
        }
        // The parts were capped one by one; the whole gets twice the usual room.
        inner.budget = Some(self.cfg.max_output_bytes * 2);
        let value = self.spilled(inner, "re_crash_correlate", &out);
        inner.budget = None;
        Ok(value["result"].clone())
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
        if let Some(sig) = signature
            && let Ok(Some(record)) = store.re_crash(sig)
        {
            known["this_crash"] = json!({
                "seen": record.count,
                "status": record.fix_status,
                "root_cause": record.root_cause,
            });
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

    /// The lines of a spilled disassembly around one address, so the faulting
    /// instruction is visible without reading the whole function.
    fn lines_around(&self, inner: &mut Inner, value: &Value, address: u64) -> Option<Vec<String>> {
        let handle = value["result"]["handle"].as_str()?;
        let path = self.find_spill(inner, handle)?;
        let text = std::fs::read_to_string(path).ok()?.replace("\\n", "\n");
        let needle = format!("{address:x}");
        let lines: Vec<&str> = text.lines().collect();
        let at = lines
            .iter()
            .position(|l| l.to_ascii_lowercase().contains(&needle))?;
        let from = at.saturating_sub(8);
        let to = (at + 9).min(lines.len());
        Some(
            lines[from..to]
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let mark = if from + i == at { "=> " } else { "   " };
                    format!("{mark}{}", clip(l.trim(), 160))
                })
                .collect(),
        )
    }

    /// The installed REA version, or the custom command's name, when it can be started.
    fn server_ready(&self) -> Option<String> {
        if self.cfg.server.is_some() {
            return Some("custom".into());
        }
        self.cfg.rea_script().is_file().then(|| {
            self.cfg
                .installed_version()
                .unwrap_or_else(|| "installed".into())
        })
    }

    fn server_command(&self, inner: &mut Inner) -> Result<ServerCommand, String> {
        let backends = inner
            .backends
            .get_or_insert_with(|| self.cfg.detect_backends())
            .clone();
        let mut cmd = match &self.cfg.server {
            Some(cmd) => cmd.clone(),
            None => {
                let script = self.cfg.rea_script();
                if !script.is_file() {
                    return Err(format!(
                        "REA is not installed in {}. Install it from the app's Reverse engineering card or with `makingrest re install`",
                        self.cfg.install_dir.display()
                    ));
                }
                let node = backends.node.clone().ok_or(
                    "Node.js was not found. Install Node.js 20 or newer, or set [re] node in config.toml",
                )?;
                ServerCommand {
                    program: node,
                    args: vec![script.display().to_string(), "mcp".into()],
                    env: Vec::new(),
                    cwd: Some(self.cfg.install_dir.clone()),
                    stderr_log: None,
                }
            }
        };
        cmd.env.extend(backends.rea_env());
        // REA's own response cap, set well above ours so it does not cut evidence short.
        cmd.env.push((
            "REA_MCP_MAX_RESPONSE_BYTES".into(),
            (16 * 1024 * 1024).to_string(),
        ));
        if self.cfg.server_side_families && !inner.families.is_empty() {
            let mut families: Vec<&str> = inner.families.iter().map(|f| f.as_str()).collect();
            families.extend(["core", "evidence"]);
            cmd.env
                .push(("REA_MCP_TOOL_FAMILIES".into(), families.join(",")));
        }
        if cmd.stderr_log.is_none() {
            cmd.stderr_log = Some(self.cfg.scratch_dir.join("rea-server.log"));
        }
        Ok(cmd)
    }

    fn ensure_client(&self, inner: &mut Inner, cancel: &dyn Fn() -> bool) -> Result<(), String> {
        if let Some(client) = inner.client.as_mut() {
            if client.alive() {
                return Ok(());
            }
            inner.client = None;
            inner.opened.clear();
        }
        let cmd = self.server_command(inner)?;
        let mut client = McpClient::spawn(&cmd).map_err(|e| e.to_string())?;
        inner.stats.server_starts += 1;
        inner.stats.server_requests += 1;
        client
            .initialize(self.cfg.start_timeout, cancel)
            .map_err(|e| format!("REA did not start: {e}"))?;
        inner.client = Some(client);
        Ok(())
    }

    /// The tool list: from memory, then the disk cache for this REA version, then the
    /// server.
    fn ensure_catalog(&self, inner: &mut Inner, cancel: &dyn Fn() -> bool) -> Result<(), String> {
        let stale = inner.client.as_ref().is_some_and(|c| c.tools_changed);
        if inner.catalog.is_some() && !stale {
            return Ok(());
        }
        let version = self
            .cfg
            .server
            .as_ref()
            .map(|_| "custom".to_string())
            .or_else(|| self.cfg.installed_version());
        // A custom server's list is never trusted from disk: it may change at any time.
        if !stale
            && self.cfg.server.is_none()
            && let Some(v) = &version
            && let Some(cached) = Catalog::load(&Catalog::cache_file(&self.cfg.cache_dir(), v))
        {
            inner.catalog = Some(cached);
            return Ok(());
        }
        self.ensure_client(inner, cancel)?;
        let client = inner.client.as_mut().expect("client started");
        inner.stats.server_requests += 1;
        let raw = client
            .list_tools(self.cfg.start_timeout, cancel)
            .map_err(|e| e.to_string())?;
        let version = version.unwrap_or_else(|| "unknown".into());
        let catalog = Catalog::from_tools(&version, &raw);
        if self.cfg.server.is_none() {
            let _ = catalog.save(&Catalog::cache_file(&self.cfg.cache_dir(), &version));
        }
        inner.catalog = Some(catalog);
        Ok(())
    }

    /// The first of `names` REA offers.
    fn pick(
        &self,
        inner: &mut Inner,
        names: &[&str],
        cancel: &dyn Fn() -> bool,
    ) -> Result<ToolInfo, String> {
        self.ensure_catalog(inner, cancel)?;
        inner
            .catalog
            .as_ref()
            .and_then(|c| c.first_of(names))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "this REA version has none of {}. Use re_discover_tools to find an equivalent and re_call it",
                    names.join(", ")
                )
            })
    }

    /// Routes a high level call to the first REA tool available, opening the target first
    /// when REA has an `open_binary` tool.
    fn via_rea(
        &self,
        inner: &mut Inner,
        label: &str,
        names: &[&str],
        canonical: &[(&str, Value)],
        target: Option<&Path>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let tool = self.pick(inner, names, cancel)?;
        if let Some(path) = target {
            inner.current = self.target_hash(inner, path);
            self.ensure_open(inner, path, cancel)?;
        }
        let mut canonical = canonical.to_vec();
        // A tool that wants an address can still be reached with a name, by asking REA
        // for the address first.
        let has_address = canonical
            .iter()
            .any(|(k, v)| *k == "address" && !v.is_null());
        let name = canonical
            .iter()
            .find(|(k, v)| *k == "function" && !v.is_null())
            .map(|(_, v)| v.clone());
        let wants_address = tool.required().iter().any(|r| r.contains("address"));
        if wants_address
            && !has_address
            && let Some(name) = name
            && let Some(address) = self.lookup_address(inner, &name, cancel)
        {
            canonical.push(("address", json!(address)));
        }
        let (arguments, _) = map_args(&tool, &canonical);
        self.call_tool(inner, label, &tool, arguments, cancel)
    }

    fn lookup_address(
        &self,
        inner: &mut Inner,
        name: &Value,
        cancel: &dyn Fn() -> bool,
    ) -> Option<String> {
        let tool = inner.catalog.as_ref()?.get("procedure_address")?.clone();
        let (arguments, _) = map_args(&tool, &[("function", name.clone())]);
        let result = self.raw_call(inner, &tool.name, arguments, cancel).ok()?;
        find_key(&result, "address").and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => n.as_u64().map(|a| format!("{a:#x}")),
            _ => None,
        })
    }

    fn ensure_open(
        &self,
        inner: &mut Inner,
        path: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if inner.opened.contains(path) {
            return Ok(());
        }
        let Some(open) = inner
            .catalog
            .as_ref()
            .and_then(|c| c.get("open_binary"))
            .cloned()
        else {
            return Ok(());
        };
        let binary = inner
            .probes
            .get(path)
            .and_then(|p| p.main_binary.clone())
            .unwrap_or_else(|| path.to_path_buf());
        let (arguments, _) = map_args(
            &open,
            &[
                ("path", json!(binary.display().to_string())),
                ("provider", json!("auto")),
            ],
        );
        let result = self.raw_call(inner, &open.name, arguments, cancel)?;
        if result["isError"] == true {
            return Err(format!(
                "REA could not open {}: {}",
                binary.display(),
                error_text(&result)
            ));
        }
        inner.opened.insert(path.to_path_buf());
        Ok(())
    }

    /// Sends one `tools/call`, restarting the server once if it died.
    fn raw_call(
        &self,
        inner: &mut Inner,
        tool: &str,
        arguments: Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        // Opening analyzes the whole program, and decompiling one function can take
        // minutes too: each has a limit of its own.
        let timeout = if tool == "open_binary" {
            self.cfg.open_timeout
        } else if decompiles(tool) {
            self.cfg.decompile_timeout
        } else {
            self.cfg.call_timeout
        };
        for attempt in 0..2 {
            self.ensure_client(inner, cancel)?;
            let client = inner.client.as_mut().expect("client started");
            inner.stats.server_requests += 1;
            match client.call_tool(tool, arguments.clone(), timeout, cancel) {
                Ok(result) => return Ok(result),
                Err(McpError::Closed(tail)) if attempt == 0 => {
                    inner.client = None;
                    inner.opened.clear();
                    let _ = tail;
                }
                Err(McpError::Timeout { secs, .. }) => {
                    // REA is still working on the call it was given up on, and the next
                    // call would wait behind it and time out too. A fresh server answers.
                    inner.client = None;
                    inner.opened.clear();
                    let what = if tool == "open_binary" {
                        "Opening analyzes the whole program, and a large one can take longer: try again, and if it keeps timing out raise [re] open_timeout_secs."
                    } else if decompiles(tool) {
                        "It reopens the binary on the next call. A function this large or tangled may not decompile in time: read its assembly (view `assembly`) or its callees instead, or raise [re] decompile_timeout_secs."
                    } else {
                        "It reopens the binary on the next call. Ask for less at once (one function, a smaller range, less detail), or try again, or raise [re] call_timeout_secs."
                    };
                    return Err(format!(
                        "REA did not answer {tool} within {secs}s, so the REA server was restarted rather than left busy with it. {what}"
                    ));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("the REA server kept exiting".into())
    }

    /// Calls a REA tool and shapes its result for the model.
    fn call_tool(
        &self,
        inner: &mut Inner,
        label: &str,
        tool: &ToolInfo,
        arguments: Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let summary = clip(&format!("{label} {}", arguments), 200);
        let result = self.raw_call(inner, &tool.name, arguments, cancel)?;
        if result["isError"] == true {
            let text = error_text(&result);
            let hint = if text.contains("change_first") {
                " Change the arguments or provider before retrying."
            } else if text.contains("\"never\"") {
                " Retrying will not help."
            } else {
                ""
            };
            return Err(format!("{} failed: {}{hint}", tool.name, clip(&text, 1200)));
        }
        let payload = result_payload(&result);
        let (lean, trimmed) = lean_evidence(&payload);
        let (mut out, capped) = self.spilled_with(inner, label, &lean);
        // The provenance left out of the lean view stays on disk, a handle away.
        if trimmed
            && capped.handle.is_none()
            && let Ok((handle, path, bytes)) = self.spill.keep(label, &payload)
        {
            let kept = bytes.saturating_sub(lean.to_string().len());
            self.note_spill(inner, &handle, &path, label, bytes, kept);
            out["full"] = json!(handle);
        }
        if let Some(map) = out.as_object_mut() {
            map.insert("via".into(), json!(tool.name));
        }
        self.index_evidence(inner, &tool.name, &summary, &capped);
        Ok(out)
    }

    /// Indexes the evidence ids in a result under the current target.
    fn index_evidence(&self, inner: &mut Inner, tool: &str, summary: &str, capped: &spill::Capped) {
        if capped.evidence_ids.is_empty() {
            return;
        }
        let Some(target) = inner.current.clone() else {
            return;
        };
        let run_id = self.cfg.run_id.clone();
        let Some(store) = self.store(inner) else {
            return;
        };
        for id in &capped.evidence_ids {
            let _ = store.re_add_evidence(&ReEvidence {
                target_hash: target.clone(),
                evidence_id: id.clone(),
                tool: tool.to_string(),
                summary: summary.to_string(),
                handle: capped.handle.clone(),
                run_id: run_id.clone(),
            });
        }
    }

    /// Caps a value for the model, counting what was kept out.
    fn spilled(&self, inner: &mut Inner, label: &str, value: &Value) -> Value {
        self.spilled_with(inner, label, value).0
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
        inner.stats.spilled += 1;
        inner.stats.bytes_kept_out += kept_out as u64;
        let target = inner.current.clone();
        if let Some(store) = self.store(inner) {
            let _ = store.re_record_spill(
                handle,
                &path.display().to_string(),
                label,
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

    // ---- the evidence store --------------------------------------------------------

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
        inner.families.extend(probe.families.iter().copied());
        inner.probes.insert(path.to_path_buf(), probe);
        Some(hash)
    }

    /// Stores a probed target and returns what earlier runs learned about it.
    fn remember_target(&self, inner: &mut Inner, probe: &Probe) -> Option<Value> {
        let run_id = self.cfg.run_id.clone();
        let store = self.store(inner)?;
        let kind = serde_json::to_value(probe.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        store
            .re_upsert_target(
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
        if summary.facts == 0 && summary.evidence == 0 && summary.crashes == 0 {
            return None;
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
        Some(json!({
            "facts": summary.facts,
            "confirmed": summary.confirmed,
            "evidence_ids": summary.evidence,
            "open_crashes": summary.open_crashes,
            "top": facts,
            "crashes": crashes,
            "more": "re_evidence {\"path\": ..., \"query\": ...} lists the rest",
        }))
    }

    fn record_findings(
        &self,
        inner: &mut Inner,
        hash: &str,
        items: &[Value],
    ) -> Result<Value, String> {
        let run_id = self.cfg.run_id.clone();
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
                    .re_set_crash_diagnosis(key, Some(value), fix)
                    .map_err(|e| e.to_string())?;
                results.push(if known {
                    json!({"item": i, "crash": key, "status": fix.as_str()})
                } else {
                    json!({"item": i, "error": format!("no crash with signature {key}; run re_crash_analyze first")})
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
                    json!({"item": i, "kept": "a confirmed or identical fact already stands"})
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
        let facts: Vec<String> = store
            .re_facts(hash, kind, query, limit)
            .map_err(|e| e.to_string())?
            .iter()
            .map(|f| f.line())
            .collect();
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
            .map(|e| format!("{} {} {}", e.evidence_id, e.tool, clip(&e.summary, 100)))
            .collect();
        let value = json!({"target": &hash[..16], "facts": facts, "crashes": crashes, "recent_evidence": evidence});
        Ok(self.spilled(inner, "re_evidence", &value))
    }
}

impl Drop for ReToolkit {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// What to do next, by target kind.
fn next_steps(probe: &Probe, rea: bool, engine: bool) -> Vec<String> {
    let mut steps = Vec::new();
    match probe.kind {
        TargetKind::Minidump => steps.push(
            "re_crash_analyze {\"path\": ...} for the faulting module, RVA, and stack".into(),
        ),
        TargetKind::Pe | TargetKind::DotnetAssembly => {
            steps.push("re_inspect view=imports|exports|strings is local and free".into());
            if probe.families.contains(&Family::Dotnet) {
                steps.push("re_discover_tools family=dotnet for managed member analysis".into());
            }
        }
        _ => {}
    }
    if probe.families.contains(&Family::Javascript) {
        steps.push("re_discover_tools family=javascript for bundle and Electron analysis".into());
    }
    if !rea {
        steps.push("REA is not installed: decompilation and the REA tools are unavailable; local views still work".into());
    } else if probe.families.contains(&Family::Native) && !engine {
        steps
            .push("no Ghidra, IDA, Hopper, or Kuna found: REA decompilation may be limited".into());
    }
    steps.push("independent functions or subsystems can go to parallel executors; they share this evidence store".into());
    steps
}

/// The useful part of an MCP tool result: `structuredContent` when present, otherwise
/// the text content, parsed as JSON when it is JSON.
/// The parts of a REA Evidence record that answer the question. The rest (analysis
/// profile, provider selection, environment, evidence links) is provenance: often more
/// than half the record, the same on every call, and of no use for the next step.
const EVIDENCE_KEEP: &[&str] = &[
    "operation",
    "evidence_id",
    "confidence",
    "authority",
    "provider",
    "subject",
    "normalized_result",
    "raw_result",
    "limitations",
    "locations",
    "error",
];

/// A REA Evidence record without its provenance, and whether anything was left out.
/// Other values pass through unchanged.
fn lean_evidence(payload: &Value) -> (Value, bool) {
    let Some(map) = payload.as_object() else {
        return (payload.clone(), false);
    };
    if !map.contains_key("normalized_result") {
        return (payload.clone(), false);
    }
    let lean: serde_json::Map<String, Value> = map
        .iter()
        .filter(|(k, v)| EVIDENCE_KEEP.contains(&k.as_str()) && !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let trimmed = lean.len() < map.len();
    (Value::Object(lean), trimmed)
}

/// The REA tool's own arguments from a `re_call`: the `arguments` object, or the same
/// sent as JSON text, which models often do for an open object. Keys a model put beside
/// `tool` instead of inside `arguments` are taken in too, so they are not lost.
fn call_arguments(args: &Value) -> Result<Value, String> {
    let mut arguments = match args.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(Value::String(text)) if text.trim().is_empty() => json!({}),
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).map_err(|e| {
            format!("`arguments` must be an object of the tool's own arguments; the text sent is not JSON ({e})")
        })?,
        Some(other) => other.clone(),
    };
    let Some(map) = arguments.as_object_mut() else {
        return Err("`arguments` must be an object of the tool's own arguments".into());
    };
    if let Some(outer) = args.as_object() {
        for (key, value) in outer {
            if key != "tool" && key != "arguments" && !map.contains_key(key) {
                map.insert(key.clone(), value.clone());
            }
        }
    }
    Ok(arguments)
}

fn result_payload(result: &Value) -> Value {
    if let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return structured.clone();
    }
    let texts: Vec<&str> = result["content"]
        .as_array()
        .map(|items| items.iter().filter_map(|i| i["text"].as_str()).collect())
        .unwrap_or_default();
    if texts.len() == 1
        && let Ok(value) = serde_json::from_str::<Value>(texts[0])
    {
        return value;
    }
    Value::String(texts.join("\n"))
}

fn error_text(result: &Value) -> String {
    match result_payload(result) {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

/// The first value under `key` anywhere in `value`.
fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|v| find_key(v, key))),
        Value::Array(list) => list.iter().find_map(|v| find_key(v, key)),
        _ => None,
    }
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
    use crate::mock::MockServer;
    use crate::probe::tests::tiny_pe;
    use std::time::Duration;

    fn never() -> bool {
        false
    }

    struct Fixture {
        dir: tempfile::TempDir,
        kit: ReToolkit,
        exe: PathBuf,
    }

    fn fixture(connected: bool, cap: usize) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let mut cfg = ReConfig::new(dir.path().join("scratch"));
        cfg.install_dir = dir.path().join("no-rea");
        cfg.max_output_bytes = cap;
        cfg.memory_db = Some(dir.path().join("memory.db"));
        cfg.run_id = Some("run-1".into());
        let kit = if connected {
            cfg.server = Some(ServerCommand {
                program: dir.path().join("missing-server"),
                ..ServerCommand::default()
            });
            let mut client = MockServer::new(MockServer::sample_tools()).connect();
            client.initialize(Duration::from_secs(5), &never).unwrap();
            ReToolkit::connected(cfg, client)
        } else {
            ReToolkit::new(cfg)
        };
        Fixture { dir, kit, exe }
    }

    fn call(f: &Fixture, name: &str, args: Value) -> (bool, Value) {
        let out = f.kit.call(name, &args, f.dir.path(), &never);
        let value = serde_json::from_str(&out.content).unwrap_or(Value::String(out.content));
        (out.ok, value)
    }

    #[test]
    fn probing_and_local_views_need_no_server() {
        let f = fixture(false, 4096);
        let (ok, probe) = call(&f, "re_probe", json!({"path": "game.exe"}));
        assert!(ok, "{probe}");
        assert_eq!(probe["target"]["kind"], "pe");
        assert_eq!(probe["families"], json!(["native"]));
        assert_eq!(probe["backends"]["rea"], Value::Null);
        assert!(
            probe["pe"]["imports"][0]
                .as_str()
                .unwrap()
                .starts_with("KERNEL32.dll")
        );
        let (ok, imports) = call(
            &f,
            "re_inspect",
            json!({"path": "game.exe", "view": "imports"}),
        );
        assert!(ok);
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
        let (ok, message) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x1010"}),
        );
        assert!(!ok);
        assert!(
            message.as_str().unwrap().contains("not installed"),
            "{message}"
        );
        assert_eq!(f.kit.stats().server_requests, 0);
        let _ = f.exe;
    }

    #[test]
    fn evidence_records_lose_their_provenance_but_keep_it_on_disk() {
        let record = json!({
            "operation": "procedure_pseudo_code",
            "evidence_id": "ev_1",
            "normalized_result": "int f() { return 0; }",
            "analysis_profile": {"parameters": {"loader": "auto"}},
            "provider_selection": {"candidates": ["ghidra", "ida"]},
            "environment": null,
        });
        let (lean, trimmed) = lean_evidence(&record);
        assert!(trimmed);
        assert_eq!(
            lean,
            json!({"operation": "procedure_pseudo_code", "evidence_id": "ev_1", "normalized_result": "int f() { return 0; }"})
        );
        let plain = json!({"rows": [1, 2]});
        assert_eq!(lean_evidence(&plain), (plain.clone(), false));
    }

    #[test]
    fn an_exported_name_is_decompiled_by_its_local_address() {
        let f = fixture(true, 4096);
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "function": "UpdateTick"}),
        );
        assert!(ok, "{out}");
        assert_eq!(
            out["result"]["normalized_result"]["arguments"],
            json!({"procedure": "0x140001010"})
        );
    }

    #[test]
    fn decompile_opens_the_target_once_and_maps_arguments() {
        let f = fixture(true, 4096);
        call(&f, "re_probe", json!({"path": "game.exe"}));
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x140001010"}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["via"], "procedure_pseudo_code");
        assert_eq!(
            out["result"]["normalized_result"]["arguments"],
            json!({"procedure": "0x140001010"})
        );
        assert_eq!(out["evidence_ids"].as_array().unwrap().len(), 1);
        let after_first = f.kit.stats().server_requests;
        let (ok, callers) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x140001010", "view": "callers"}),
        );
        assert!(ok);
        assert_eq!(callers["via"], "procedure_callers");
        // list + open + call, then only the call: the target stays open.
        assert_eq!(f.kit.stats().server_requests, after_first + 1);
    }

    #[test]
    fn only_the_targets_families_are_in_scope_until_discovered() {
        let f = fixture(true, 8192);
        call(&f, "re_probe", json!({"path": "game.exe"}));
        let (ok, listed) = call(&f, "re_discover_tools", json!({}));
        assert!(ok);
        let lines = listed["result"]["tools"].as_array().unwrap();
        let text = lines
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("procedure_pseudo_code"));
        assert!(!text.contains("analyze_javascript_application"));
        let (ok, refused) = call(
            &f,
            "re_call",
            json!({"tool": "analyze_javascript_application", "arguments": {"path": "game.exe"}}),
        );
        assert!(!ok);
        assert!(refused.as_str().unwrap().contains("family"));
        let (ok, _) = call(&f, "re_discover_tools", json!({"family": "javascript"}));
        assert!(ok);
        let (ok, called) = call(
            &f,
            "re_call",
            json!({"tool": "analyze_javascript_application", "arguments": {"path": "game.exe"}}),
        );
        assert!(ok, "{called}");
        let path = called["result"]["normalized_result"]["arguments"]["path"]
            .as_str()
            .unwrap();
        assert!(Path::new(path).is_absolute(), "relative paths are resolved");
        let (ok, full) = call(
            &f,
            "re_discover_tools",
            json!({"names": ["open_binary", "nope"]}),
        );
        assert!(ok);
        assert_eq!(
            full["result"]["tools"][0]["arguments"]["required"],
            json!(["path"])
        );
        assert_eq!(full["result"]["unknown"], json!(["nope"]));
    }

    #[test]
    fn large_results_spill_and_read_back_by_handle() {
        let f = fixture(true, 2048);
        let (ok, out) = call(
            &f,
            "re_call",
            json!({"tool": "big", "arguments": {"items": 5000}}),
        );
        assert!(ok, "{out}");
        assert!(out.to_string().len() < 2300, "{}", out.to_string().len());
        let handle = out["result"]["handle"].as_str().unwrap().to_string();
        assert_eq!(
            out["result"]["evidence_ids"][0],
            crate::mock::mock_evidence_id("big")
        );
        assert_eq!(f.kit.stats().spilled, 1);
        assert!(f.kit.stats().bytes_kept_out > 300_000);
        let (ok, page) = call(
            &f,
            "re_evidence",
            json!({"handle": handle, "grep": "sub_1f3", "limit": 3}),
        );
        assert!(ok, "{page}");
        assert!(page["lines"].as_str().unwrap().contains("sub_1f3"));
        let (ok, missing) = call(&f, "re_evidence", json!({"handle": "rs_000000000000"}));
        assert!(!ok);
        assert!(missing.as_str().unwrap().contains("no stored result"));
    }

    #[test]
    fn re_call_takes_arguments_as_text_or_beside_the_tool_and_opens_the_binary_first() {
        let f = fixture(true, 8192);
        call(&f, "re_probe", json!({"path": "game.exe"}));
        // Arguments sent as JSON text, as models often do.
        let (ok, out) = call(
            &f,
            "re_call",
            json!({"tool": "procedure_pseudo_code", "arguments": "{\"path\": \"game.exe\", \"procedure\": \"0x140001010\"}"}),
        );
        assert!(ok, "{out}");
        let sent = &out["result"]["normalized_result"]["arguments"];
        assert_eq!(sent["procedure"], "0x140001010");
        assert!(Path::new(sent["path"].as_str().unwrap()).is_absolute());
        // REA had the program open before the call, as the other tools make sure.
        let opened = f.kit.lock().opened.clone();
        assert!(opened.iter().any(|p| p.ends_with("game.exe")), "{opened:?}");

        // Arguments put beside `tool` are not lost.
        let (ok, out) = call(
            &f,
            "re_call",
            json!({"tool": "procedure_pseudo_code", "path": "game.exe", "procedure": "0x140001020"}),
        );
        assert!(ok, "{out}");
        assert_eq!(
            out["result"]["normalized_result"]["arguments"]["procedure"],
            "0x140001020"
        );

        // Text that is not JSON gets a plain answer, not silence.
        let (ok, out) = call(
            &f,
            "re_call",
            json!({"tool": "echo", "arguments": "path=game.exe"}),
        );
        assert!(!ok);
        assert!(out.as_str().unwrap().contains("not JSON"), "{out}");
    }

    #[test]
    fn a_call_that_times_out_restarts_the_server_instead_of_queuing_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ReConfig::new(dir.path().join("scratch"));
        cfg.install_dir = dir.path().join("no-rea");
        cfg.call_timeout = Duration::from_millis(300);
        // Opening a binary gets far longer than any other call.
        assert_eq!(cfg.open_timeout, Duration::from_secs(1200));
        cfg.server = Some(ServerCommand {
            program: dir.path().join("missing-server"),
            ..ServerCommand::default()
        });
        let mut client = MockServer::new(MockServer::sample_tools()).connect();
        client.initialize(Duration::from_secs(5), &never).unwrap();
        let kit = ReToolkit::connected(cfg, client);
        kit.lock().opened.insert(dir.path().join("game.exe"));

        let out = kit.call(
            "re_call",
            &json!({"tool": "sleep", "arguments": {"ms": 3000}}),
            dir.path(),
            &never,
        );
        assert!(!out.ok);
        assert!(
            out.content.contains("did not answer sleep"),
            "{}",
            out.content
        );
        assert!(out.content.contains("restarted"), "{}", out.content);
        // The busy server is gone, so the next call starts a fresh one and opens the
        // binary again instead of waiting behind the abandoned call.
        let inner = kit.lock();
        assert!(inner.client.is_none());
        assert!(inner.opened.is_empty());
    }

    #[test]
    fn decompiling_gets_far_longer_than_other_calls() {
        let cfg = ReConfig::new("scratch");
        assert_eq!(cfg.decompile_timeout, Duration::from_secs(1800));
        assert_eq!(cfg.call_timeout, Duration::from_secs(600));
        for tool in [
            "procedure_pseudo_code",
            "decompile_function",
            "analyze_function",
            "get_pseudocode",
        ] {
            assert!(decompiles(tool), "{tool}");
        }
        for tool in [
            "procedure_assembly",
            "xrefs_to",
            "list_strings",
            "open_binary",
        ] {
            assert!(!decompiles(tool), "{tool}");
        }
    }

    #[test]
    fn tool_errors_come_back_with_a_retry_hint() {
        let f = fixture(true, 4096);
        let (ok, out) = call(&f, "re_call", json!({"tool": "fail"}));
        assert!(!ok);
        let text = out.as_str().unwrap();
        assert!(
            text.contains("provider unavailable") && text.contains("Change the arguments"),
            "{text}"
        );
        let (ok, out) = call(&f, "re_call", json!({"tool": "nope"}));
        assert!(!ok && out.as_str().unwrap().contains("re_discover_tools"));
        let (ok, _) = call(&f, "re_inspect", json!({"view": "imports"}));
        assert!(!ok, "a missing path is an error");
    }

    #[test]
    fn evidence_and_findings_persist_for_the_next_run_and_other_executors() {
        let f = fixture(true, 2048);
        call(&f, "re_probe", json!({"path": "game.exe"}));
        let (ok, out) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x140001010"}),
        );
        assert!(ok);
        let ev = out["evidence_ids"][0].as_str().unwrap().to_string();
        let (ok, saved) = call(
            &f,
            "re_evidence",
            json!({"path": "game.exe", "record": [
                {"kind": "symbol", "key": "0x140001010", "value": "UpdateTick", "status": "confirmed", "evidence_id": ev},
                {"kind": "struct", "key": "Player", "value": "+0x10 hp:f32", "status": "inferred"},
                {"kind": "bogus", "key": "x", "value": "y"},
            ]}),
        );
        assert!(ok, "{saved}");
        assert_eq!(saved["results"][0]["saved"], "inserted");
        assert!(saved["results"][2]["error"].is_string());
        // A big result is spilled and indexed by its evidence id.
        let (ok, big) = call(
            &f,
            "re_call",
            json!({"tool": "big", "arguments": {"items": 3000}}),
        );
        assert!(ok);
        let handle = big["result"]["handle"].as_str().unwrap().to_string();

        // The next run (another toolkit, no server at all) sees all of it.
        let mut cfg = ReConfig::new(f.dir.path().join("scratch-2"));
        cfg.install_dir = f.dir.path().join("no-rea");
        cfg.memory_db = Some(f.dir.path().join("memory.db"));
        let next = ReToolkit::new(cfg);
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
                .contains("UpdateTick")
        );
        let (ok, listed) = run(
            "re_evidence",
            json!({"path": "game.exe", "query": "player"}),
        );
        assert!(ok);
        assert_eq!(listed["result"]["facts"].as_array().unwrap().len(), 1);
        // Another run's spilled file is found through the store, by handle or evidence id.
        let (ok, page) = run("re_evidence", json!({"handle": handle, "limit": 2}));
        assert!(ok, "{page}");
        let (ok, by_id) = run(
            "re_evidence",
            json!({"evidence_id": crate::mock::mock_evidence_id("big"), "limit": 2}),
        );
        assert!(ok, "{by_id}");
        assert_eq!(by_id["handle"], json!(handle));
        assert_eq!(next.stats().server_requests, 0);
    }

    fn dump(f: &Fixture, name: &str, code: u32, in_ntdll: bool) -> String {
        crate::crash::tests::write_dump(f.dir.path(), name, code, in_ntdll)
            .display()
            .to_string()
    }

    #[test]
    fn crash_analysis_saves_the_signature_and_recognises_a_repeat() {
        let f = fixture(false, 6144);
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
        let next = ReToolkit::new(cfg);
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
    fn correlation_without_rea_still_maps_the_rva_and_brings_saved_layouts() {
        let f = fixture(false, 6144);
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
        let facts = out["known"]["facts"].to_string();
        assert!(facts.contains("Inventory* inventory"), "{out}");
        assert!(facts.contains("UpdateTick: per-frame update"), "{out}");
        assert!(
            out["unknowns"].to_string().contains("REA is not installed"),
            "{out}"
        );
        assert_eq!(f.kit.stats().server_requests, 0);
        let (ok, err) = call(&f, "re_crash_correlate", json!({"rva": "0x10"}));
        assert!(!ok);
        assert!(
            err.as_str()
                .unwrap()
                .contains("give dump, or module and rva")
        );
    }

    #[test]
    fn correlation_decompiles_the_fault_and_its_callers_in_one_call() {
        let f = fixture(true, 6144);
        let path = dump(&f, "crash.dmp", 0xC000_0005, false);
        let (ok, out) = call(
            &f,
            "re_crash_correlate",
            json!({"dump": path, "binary": "game.exe", "frames": 2}),
        );
        assert!(ok, "{out}");
        assert_eq!(out["signature"], "game.dll+0x1a2b3c:c0000005");
        assert_eq!(out["exception"]["name"], "EXCEPTION_ACCESS_VIOLATION");
        let sites = out["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 2, "{out}");
        assert_eq!(sites[0]["va"], "0x1401a2b3c");
        for view in ["pseudocode", "assembly", "callers"] {
            assert_eq!(
                sites[0][view]["result"]["normalized_result"]["arguments"]["procedure"],
                "0x1401a2b3c",
                "{view}: {out}"
            );
        }
        assert_eq!(sites[1]["frame"], "caller");
        assert_eq!(
            sites[1]["at"],
            format!("game.dll+{:#x}", 0x1a2b3c + 0x40 - 1)
        );
        assert!(sites[1]["pseudocode"]["via"].is_string());
        // The local copy is another build: said plainly rather than trusted.
        assert!(
            out["unknowns"].to_string().contains("a different build"),
            "{out}"
        );
        assert!(out.to_string().len() <= 2 * 6144 + 512);
        // Evidence from correlation is filed under the binary for later runs.
        let (_, listed) = call(&f, "re_evidence", json!({"path": "game.exe"}));
        assert!(
            listed.to_string().contains("re_crash_correlate"),
            "{listed}"
        );
    }

    #[test]
    fn crash_logs_read_the_given_log_folders() {
        let f = fixture(false, 6144);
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

    #[test]
    fn the_tool_definitions_are_small_and_fixed() {
        let specs = specs();
        assert_eq!(specs.iter().map(|s| s.name).collect::<Vec<_>>(), TOOL_NAMES);
        let bytes: usize = specs
            .iter()
            .map(|s| s.name.len() + s.description.len() + s.parameters.to_string().len())
            .sum();
        // Ten tools in under 11 KB, against REA's 200 KB compact tool list.
        assert!(bytes < 11_000, "{bytes}");
        assert_eq!(specs, super::specs(), "byte identical across calls");
    }
}
