//! The high level tools the model sees, and how each one is answered.

use crate::backends::{self, Backends};
use crate::catalog::{Catalog, Family, ToolInfo, map_args};
use crate::mcp::{McpClient, McpError, ServerCommand};
use crate::probe::{self, Pe, Probe, TargetKind};
use crate::spill::{self, Spill};
use crate::{ReConfig, clip};
use makingrest_memory::{
    FactOutcome, FixStatus, NewFact, ReEvidence, ReFactKind, ReStatus, ReTarget, SqliteStore,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Every tool the toolpack offers, in the order the model sees them.
pub const TOOL_NAMES: [&str; 7] = [
    "re_probe",
    "re_inspect",
    "re_search",
    "re_decompile",
    "re_evidence",
    "re_discover_tools",
    "re_call",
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
                    "tool": {"type": "string"},
                    "arguments": {"type": "object", "description": "The tool's own arguments, as re_discover_tools shows them."},
                },
                "required": ["tool"],
                "additionalProperties": false,
            }),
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
            .get_or_insert_with(|| backends::detect(&self.cfg.overrides))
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
        let address = args["address"].as_str().map(str::to_string);
        let function = args["function"].as_str().map(str::to_string);
        if address.is_none() && function.is_none() {
            return Err("re_decompile needs `address` or `function`".into());
        }
        let tools: &[&str] = match args["view"].as_str().unwrap_or("pseudocode") {
            "pseudocode" => &[
                "procedure_pseudo_code",
                "decompile_function",
                "analyze_function",
            ],
            "assembly" => &[
                "procedure_assembly",
                "read_function_instructions",
                "disassemble_function",
            ],
            "callers" => &["procedure_callers", "xrefs_to", "xrefs"],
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
        let mut arguments = args.get("arguments").cloned().unwrap_or(json!({}));
        if !arguments.is_object() {
            return Err("`arguments` must be an object".into());
        }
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
        }
        self.call_tool(inner, &format!("re_call:{name}"), &tool, arguments, cancel)
    }

    // ---- REA plumbing --------------------------------------------------------------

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
            .get_or_insert_with(|| backends::detect(&self.cfg.overrides))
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
        for attempt in 0..2 {
            self.ensure_client(inner, cancel)?;
            let client = inner.client.as_mut().expect("client started");
            inner.stats.server_requests += 1;
            match client.call_tool(tool, arguments.clone(), self.cfg.call_timeout, cancel) {
                Ok(result) => return Ok(result),
                Err(McpError::Closed(tail)) if attempt == 0 => {
                    inner.client = None;
                    inner.opened.clear();
                    let _ = tail;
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
        let (mut out, capped) = self.spilled_with(inner, label, &payload);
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
        let capped = self.spill.cap_value(label, value);
        if let (Some(handle), Some(path)) = (&capped.handle, &capped.path) {
            inner.stats.spilled += 1;
            inner.stats.bytes_kept_out +=
                capped.bytes.saturating_sub(capped.value.to_string().len()) as u64;
            let target = inner.current.clone();
            if let Some(store) = self.store(inner) {
                let _ = store.re_record_spill(
                    handle,
                    &path.display().to_string(),
                    label,
                    target.as_deref(),
                    capped.bytes,
                );
            }
        }
        let mut out = json!({"result": capped.value});
        if !capped.evidence_ids.is_empty() && capped.handle.is_none() {
            out["evidence_ids"] = json!(capped.evidence_ids.iter().take(12).collect::<Vec<_>>());
        }
        (out, capped)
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
            json!({"procedure_address": "0x140001010"})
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

    #[test]
    fn the_tool_definitions_are_small_and_fixed() {
        let specs = specs();
        assert_eq!(specs.iter().map(|s| s.name).collect::<Vec<_>>(), TOOL_NAMES);
        let bytes: usize = specs
            .iter()
            .map(|s| s.name.len() + s.description.len() + s.parameters.to_string().len())
            .sum();
        assert!(bytes < 8_000, "{bytes}");
        assert_eq!(specs, super::specs(), "byte identical across calls");
    }
}
