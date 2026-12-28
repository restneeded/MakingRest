//! Answers from RestDecomp for x64 and 32-bit x86 native code, in the shapes the `re_*`
//! tools already use. It needs no index and no Ghidra. When Ghidra has already indexed the file, its names for
//! functions are used, but a call here never starts an analysis.

use crate::analysis::{TraceRequest, c_token};
use makingrest_static::ghidra::{il2cpp_metadata_path, il2cpp_names};
use makingrest_static::restdecomp::{
    GraphQuery, NativeLine, NativeRef, RestDecompError, RestDecompResult,
};
use makingrest_static::unreal::{unreal_metadata_path, unreal_names};
use makingrest_static::{GhidraIndex, PeFile, RestDecomp, disasm};
use makingrest_wbcore::BinaryId;
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Functions a path search visits before it gives up.
const PATH_NODES: usize = 20_000;
/// Matches whose references a feature trace lists.
const FEATURE_TARGETS: usize = 64;
/// What RestDecomp calls an instruction it cannot name.
const UNNAMED: &str = "(unknown)";

const GRAPH_NOTE: &str = "edges are direct calls, tail calls and calls through import slots; calls through a register or a vtable are not listed";

const X86_GRAPH_NOTE: &str = "edges are direct calls to functions in this file; tail calls, calls of imports and calls through a register or a vtable are not listed";

/// How to read pseudocode that has names from IL2CPP metadata.
const IL2CPP_NOTE: &str = "names of methods, and the types and fields of parameters, come from the IL2CPP metadata of the game. Other types come from how the code uses each value, with offsets in bytes: also in objects that are read from a field. A function that several methods share is called sub_ and its address. view=assembly has names and strings beside each instruction";

/// The same for the metadata of an Unreal game.
const UNREAL_NOTE: &str = "names of script functions, and the fields of the object in Context, come from the imported dump of the Unreal game. A named function is the code that scripts call, which UE names exec and the function: Context is the object, Stack the script frame with the arguments, and Result the place for the result. The C++ method it calls has no name of its own. Other types come from how the code uses each value, with offsets in bytes. A function that several script functions share is called sub_ and its address. view=assembly has names and strings beside each instruction";

/// The engine that metadata is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    Il2Cpp,
    Unreal,
}

/// Why RestDecomp does not get the metadata there is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    /// Its methods are not where this file has functions, so its names are wrong here.
    OtherFile,
    /// This RestDecomp does not read it. Its names are still good.
    Unread,
}

/// One x64 or x86 file, and what is needed to ask about it.
pub(crate) struct Native<'a> {
    tool: &'a RestDecomp,
    path: &'a Path,
    pe: &'a PeFile,
    /// The names Ghidra found, by entry. Its placeholders are left out.
    names: HashMap<u64, &'a str>,
    /// Where imported IL2CPP and Unreal metadata is kept.
    cache_dir: &'a Path,
    /// RestDecomp with the metadata of this file, if that was imported.
    metadata: OnceCell<Option<(Engine, RestDecomp)>>,
    /// Set once RestDecomp failed with the metadata and not without it.
    refused: Cell<Option<Refused>>,
    /// The names RestDecomp does not know itself, by entry: the script functions of an Unreal game,
    /// the interface methods of a Source module, or the C# methods of an IL2CPP game whose metadata
    /// it does not read. Read when a name is first needed.
    managed: OnceCell<HashMap<u64, String>>,
    cancel: &'a dyn Fn() -> bool,
}

fn hex(v: u64) -> String {
    format!("{v:#x}")
}

/// Whether this is 32-bit x86 code. RestDecomp makes no pseudocode of it and no graph of callers.
pub(crate) fn is_x86(pe: &PeFile) -> bool {
    !pe.is_pe64() && pe.machine_name() == "x86"
}

/// Whether RestDecomp reads this file: x64 machine code, or some of what is asked about x86.
pub(crate) fn is_readable(pe: &PeFile) -> bool {
    let x64 = pe.is_pe64() && pe.machine_name() == "x86_64";
    (x64 || is_x86(pe)) && !pe.is_dotnet()
}

fn no_function(rva: u64) -> RestDecompError {
    RestDecompError::Failed(format!("RestDecomp knows no function at rva {rva:#x}"))
}

impl<'a> Native<'a> {
    pub fn new(
        tool: &'a RestDecomp,
        path: &'a Path,
        pe: &'a PeFile,
        index: Option<&'a GhidraIndex>,
        cache_dir: &'a Path,
        cancel: &'a dyn Fn() -> bool,
    ) -> Self {
        let names = index
            .iter()
            .flat_map(|index| &index.functions)
            .filter(|f| !f.name.starts_with("FUN_"))
            .map(|f| (f.entry_rva, f.name.as_str()))
            .collect();
        Self {
            tool,
            path,
            pe,
            names,
            cache_dir,
            metadata: OnceCell::new(),
            refused: Cell::new(None),
            managed: OnceCell::new(),
            cancel,
        }
    }

    /// RestDecomp with the IL2CPP or Unreal metadata of this file. None when there is none, or when
    /// RestDecomp refused it. The metadata is kept by the content of the file, so that of an older
    /// build is not found.
    fn with_metadata(&self) -> Option<&(Engine, RestDecomp)> {
        let find = || {
            let kept = |engine: &str| self.cache_dir.join(engine).is_dir();
            if is_x86(self.pe) || !(kept("il2cpp") || kept("unreal")) {
                return None;
            }
            let id = BinaryId::of_file(self.path).ok()?;
            let il2cpp = il2cpp_metadata_path(self.cache_dir, &id.0);
            if il2cpp.is_file() {
                return Some((Engine::Il2Cpp, self.tool.with_il2cpp(il2cpp)));
            }
            let unreal = unreal_metadata_path(self.cache_dir, &id.0);
            let there = unreal.is_file();
            there.then(|| (Engine::Unreal, self.tool.with_unreal(unreal)))
        };
        let tool = self.metadata.get_or_init(find).as_ref();
        tool.filter(|_| self.refused.get().is_none())
    }

    /// The answer to `question`, with the names of the metadata if RestDecomp reads it. If
    /// only that fails, nothing later is asked with it.
    fn ask<T>(&self, question: impl Fn(&RestDecomp) -> RestDecompResult<T>) -> RestDecompResult<T> {
        let Some((_, tool)) = self.with_metadata() else {
            return question(self.tool);
        };
        let failed = match question(tool) {
            Err(e @ RestDecompError::Failed(_)) => e,
            answer => return answer,
        };
        let plain = question(self.tool);
        if plain.is_ok() {
            self.refused.set(Some(if failed.is_other_metadata() {
                Refused::OtherFile
            } else {
                Refused::Unread
            }));
        }
        plain
    }

    fn va(&self, rva: u64) -> String {
        hex(self.pe.image_base + rva)
    }

    /// The methods of the interfaces a Source module registers, by entry. A function that is also
    /// in a slot with another name, or with none, is left out: nothing says which of them it is.
    fn source_names(&self) -> HashMap<u64, String> {
        if is_x86(self.pe) {
            return HashMap::new();
        }
        let exports = self.pe.exports();
        if !exports.iter().any(|(name, _)| name == "CreateInterface") {
            return HashMap::new();
        }
        let interfaces = self.tool.interfaces(self.path, self.cancel);
        let mut names: HashMap<u64, Option<String>> = HashMap::new();
        for method in interfaces
            .unwrap_or_default()
            .into_iter()
            .flat_map(|i| i.methods)
        {
            let known = names
                .entry(method.rva)
                .or_insert_with(|| method.name.clone());
            if *known != method.name {
                *known = None;
            }
        }
        // An export has a name of its own.
        for (_, rva) in exports {
            names.remove(&u64::from(rva));
        }
        let named = names.into_iter();
        named.filter_map(|(rva, name)| Some((rva, name?))).collect()
    }

    /// The C# method, Unreal function or Source method at `entry`, if one is known that RestDecomp
    /// did not get.
    fn managed(&self, entry: u64) -> Option<&str> {
        if self.with_metadata().is_some() {
            return None;
        }
        // Metadata of another file has wrong names too.
        let refused = self.metadata.get().and_then(Option::as_ref);
        let is_other = self.refused.get() == Some(Refused::OtherFile)
            && refused.is_some_and(|(engine, _)| *engine == Engine::Unreal);
        let read = || {
            // Each look for names reads the whole file for its hash.
            let mut names = if is_x86(self.pe) || self.refused.get() == Some(Refused::Unread) {
                il2cpp_names(self.cache_dir, self.path)
            } else {
                HashMap::new()
            };
            if names.is_empty() && !is_other {
                names = unreal_names(self.cache_dir, self.path);
            }
            if names.is_empty() {
                names = self.source_names();
            }
            names
        };
        let names = self.managed.get_or_init(read);
        names.get(&entry).map(String::as_str)
    }

    /// The name of the function at `entry`: that of `managed`, else Ghidra's, else RestDecomp's
    /// `own`. With metadata `own` comes first, unless it is a placeholder.
    fn name(&self, entry: u64, own: &str) -> String {
        if self.with_metadata().is_some() && !own.starts_with("sub_") && own != "?" {
            return own.to_string();
        }
        self.managed(entry)
            .or_else(|| self.names.get(&entry).copied())
            .unwrap_or(own)
            .to_string()
    }

    /// `code` with the names of `managed` in place of `sub_1234`. Literals and comments are
    /// copied as they are.
    fn with_managed_names(&self, code: &str) -> String {
        let mut out = String::with_capacity(code.len());
        let mut at = 0;
        while at < code.len() {
            let len = c_token(&code[at..]);
            let token = &code[at..at + len];
            at += len;
            let method = token
                .strip_prefix("sub_")
                .and_then(|rva| u64::from_str_radix(rva, 16).ok())
                .and_then(|rva| self.managed(rva));
            out.push_str(method.unwrap_or(token));
        }
        out
    }

    /// The address of an export or import called `name`, such as `Sleep` or `KERNEL32.dll!Sleep`, or
    /// of the only method with that name in the metadata. An import's address is that of its slot.
    pub fn symbol(&self, name: &str) -> Option<u64> {
        let place = self.ask(|tool| tool.locate(self.path, name, self.cancel));
        Some(place.ok()?.rva)
    }

    /// The start, end, name and instructions of the function around `rva`.
    fn listing(&self, rva: u64) -> RestDecompResult<(u64, u64, String, Vec<NativeLine>)> {
        if !is_x86(self.pe) {
            let f = self.ask(|tool| tool.function(self.path, rva, self.cancel))?;
            return Ok((f.entry_rva, f.end_rva, f.name, f.disassembly));
        }
        let place = self.tool.locate(self.path, &hex(rva), self.cancel)?;
        let (Some(entry), Some(end)) = (place.function_rva, place.function_end_rva) else {
            return Err(no_function(rva));
        };
        let lines = self
            .tool
            .disasm(self.path, entry, end - entry, self.cancel)?;
        let own = place.function.unwrap_or_else(|| format!("sub_{entry:x}"));
        Ok((entry, end, own, lines))
    }

    /// The listing of the whole function around `rva`: at most `cap` instructions, and always
    /// the one at `rva`.
    pub fn assembly(&self, rva: u64, cap: usize) -> RestDecompResult<Value> {
        let (entry, end, own, lines) = self.listing(rva)?;
        let asked = lines.partition_point(|line| line.rva <= rva).max(1) - 1;
        let first = if asked < cap { 0 } else { asked - cap / 2 };
        let shown = &lines[first..lines.len().min(first + cap)];
        let rows: Vec<Value> = shown
            .iter()
            .map(|line| {
                let mut row = json!({
                    "rva": hex(line.rva),
                    "va": self.va(line.rva),
                    "bytes": line.bytes,
                    "text": self.text_of(line.rva, &line.bytes, &line.text),
                });
                if let Some(note) = &line.note {
                    row["note"] = json!(note);
                }
                row
            })
            .collect();
        let mut out = json!({
            "function": self.name(entry, &own),
            "address": self.va(rva),
            "rva": hex(rva),
            "start_rva": hex(entry),
            "end_rva": hex(end),
            "instructions": rows,
            "count": rows.len(),
        });
        if shown.len() < lines.len() {
            out["truncated"] = json!(true);
            out["instruction_count"] = json!(lines.len());
        }
        Ok(out)
    }

    /// An instruction's text, from Capstone when RestDecomp has no name for it.
    fn text_of(&self, rva: u64, bytes: &str, text: &str) -> String {
        if text != UNNAMED {
            return text.to_string();
        }
        let code: Vec<u8> = (0..bytes.len() / 2)
            .filter_map(|i| u8::from_str_radix(bytes.get(i * 2..i * 2 + 2)?, 16).ok())
            .collect();
        disasm(&code, self.pe.image_base + rva, self.pe.is_pe64())
            .ok()
            .and_then(|report| report.instructions.into_iter().next())
            .map_or_else(|| text.to_string(), |i| i.text)
    }

    fn ref_row(&self, r: &NativeRef) -> Value {
        let function = r
            .function_rva
            .map(|entry| self.name(entry, r.function.as_deref().unwrap_or("?")));
        let mut row = json!({
            "from_rva": hex(r.from_rva),
            "from_va": self.va(r.from_rva),
            "function": function,
            "kind": r.kind,
            "source": "restdecomp",
        });
        if let Some(entry) = r.function_rva {
            row["function_rva"] = json!(hex(entry));
        }
        if !r.text.is_empty() {
            row["text"] = json!(r.text);
        }
        row
    }

    /// What refers to `rva`. Inside a function, that is what refers to the function, and to the
    /// address itself. Stubs that only jump there are followed to their own callers.
    pub fn callers(&self, rva: u64, cap: usize) -> RestDecompResult<Value> {
        let place = self.ask(|tool| tool.locate(self.path, &hex(rva), self.cancel))?;
        // In x86 code of no known function, what refers to the function it is in would be missed.
        if is_x86(self.pe)
            && place.function_rva.is_none()
            && self.pe.section_of(rva).is_some_and(|s| s.executable)
            && place.import.is_none()
        {
            return Err(no_function(rva));
        }
        let entry = place.function_rva.unwrap_or(rva);
        let mut targets = vec![entry];
        if entry != rva {
            targets.push(rva);
        }
        let found = self.ask(|tool| tool.xrefs(self.path, &targets, cap, self.cancel))?;
        let mut more = found.more;
        let mut rows: Vec<(u64, Value)> = Vec::new();
        let mut stubs: HashMap<u64, String> = HashMap::new();
        for r in &found.refs {
            let mut row = self.ref_row(r);
            if entry != rva {
                row["to_rva"] = json!(hex(r.to_rva));
            }
            rows.push((r.from_rva, row));
            if r.kind == "jump" && r.function_rva == Some(r.from_rva) && r.from_rva != entry {
                stubs.insert(r.from_rva, r.function.clone().unwrap_or_default());
            }
        }
        if !stubs.is_empty() && rows.len() < cap {
            let entries: Vec<u64> = stubs.keys().copied().collect();
            let found = self.ask(|tool| tool.xrefs(self.path, &entries, cap, self.cancel))?;
            more |= found.more;
            for r in &found.refs {
                let mut row = self.ref_row(r);
                row["through"] = json!(format!("{} at {}", stubs[&r.to_rva], hex(r.to_rva)));
                rows.push((r.from_rva, row));
            }
        }
        rows.sort_by_key(|(from, _)| *from);
        more |= rows.len() > cap;
        rows.truncate(cap);
        let name = match (&place.function, &place.import) {
            (Some(name), _) => self.name(entry, name),
            (None, Some(import)) => import.clone(),
            (None, None) => place
                .vtable
                .clone()
                .or_else(|| place.text.clone())
                .unwrap_or_else(|| format!("data_{rva:x}")),
        };
        let rows: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
        let mut out = json!({
            "function": name,
            "address": self.va(rva),
            "rva": hex(rva),
            "callers": rows,
            "count": rows.len(),
        });
        if entry != rva {
            out["start_rva"] = json!(hex(entry));
        }
        if more {
            out["truncated"] = json!(true);
        }
        Ok(out)
    }

    /// Each function and import that the function around `rva` calls, in the order of the calls.
    pub fn callees(&self, rva: u64, cap: usize) -> RestDecompResult<Value> {
        if is_x86(self.pe) {
            return self.callees_x86(rva, cap);
        }
        let function = self.ask(|tool| tool.function(self.path, rva, self.cancel))?;
        let mut order: Vec<(u64, String, bool)> = Vec::new();
        let mut sites: HashMap<u64, Vec<String>> = HashMap::new();
        for call in &function.calls {
            let from = sites.entry(call.to_rva).or_default();
            if from.is_empty() {
                order.push((call.to_rva, call.name.clone(), call.is_import));
            }
            from.push(hex(call.from_rva));
        }
        let total = order.len();
        let rows: Vec<Value> = order
            .into_iter()
            .take(cap)
            .map(|(to, name, is_import)| {
                let mut row = json!({
                    "rva": hex(to),
                    "va": self.va(to),
                    "name": self.name(to, &name),
                    "source": "restdecomp",
                    "sites": sites[&to],
                });
                if is_import {
                    row["import"] = json!(true);
                }
                row
            })
            .collect();
        let mut out = json!({
            "function": self.name(function.entry_rva, &function.name),
            "address": self.va(rva),
            "rva": hex(rva),
            "callees": rows,
            "count": rows.len(),
        });
        if total > rows.len() {
            out["truncated"] = json!(true);
        }
        Ok(out)
    }

    /// The functions that the x86 function around `rva` calls directly, in address order.
    fn callees_x86(&self, rva: u64, cap: usize) -> RestDecompResult<Value> {
        let query = GraphQuery {
            start: rva,
            callers: false,
            depth: 1,
            // The function itself is the first node.
            limit: cap + 1,
            goal: None,
        };
        let graph = self.tool.graph(self.path, &query, self.cancel)?;
        let (start, called) = graph.nodes.split_first().ok_or_else(|| no_function(rva))?;
        let rows: Vec<Value> = called
            .iter()
            .map(|node| {
                json!({
                    "rva": hex(node.rva),
                    "va": self.va(node.rva),
                    "name": self.name(node.rva, &node.name),
                    "source": "restdecomp",
                })
            })
            .collect();
        let mut out = json!({
            "function": self.name(start.rva, &start.name),
            "address": self.va(rva),
            "rva": hex(rva),
            "callees": rows,
            "count": rows.len(),
            "note": X86_GRAPH_NOTE,
        });
        if graph.truncated {
            out["truncated"] = json!(true);
        }
        Ok(out)
    }

    /// The C of the function around `rva`. `note` says how to read it without metadata.
    pub fn pseudocode(&self, rva: u64, note: &str) -> RestDecompResult<Value> {
        let function = self.ask(|tool| tool.function(self.path, rva, self.cancel))?;
        // RestDecomp names what it calls itself when it has the metadata.
        let (code, note) = match self.with_metadata() {
            Some((Engine::Il2Cpp, _)) => (function.pseudo_c, IL2CPP_NOTE),
            Some((Engine::Unreal, _)) => (function.pseudo_c, UNREAL_NOTE),
            None => (self.with_managed_names(&function.pseudo_c), note),
        };
        // Prototypes of the imports it calls stand before the definition, and end in `;`.
        let signature = code.lines().find_map(|line| line.strip_suffix(" {"));
        Ok(json!({
            "function": self.name(function.entry_rva, &function.name),
            "address": self.va(rva),
            "rva": hex(rva),
            "signature": signature,
            "pseudocode": code,
            "source": "restdecomp",
            "note": note,
        }))
    }

    /// `rva` with the entry and name of the function it is in.
    fn function_at(&self, rva: u64) -> RestDecompResult<(u64, String)> {
        let place = self.ask(|tool| tool.locate(self.path, &hex(rva), self.cancel))?;
        let entry = place.function_rva.unwrap_or(rva);
        let own = place
            .function
            .or(place.import)
            .unwrap_or_else(|| format!("sub_{entry:x}"));
        Ok((entry, self.name(entry, &own)))
    }

    fn end_point(&self, (rva, name): &(u64, String)) -> Value {
        json!({"rva": hex(*rva), "va": self.va(*rva), "name": name})
    }

    pub fn call_graph(&self, start: u64, req: &TraceRequest) -> RestDecompResult<Value> {
        let start = self.function_at(start)?;
        let direction = req.direction.as_deref().unwrap_or("callers");
        let depth = req.depth.unwrap_or(1).clamp(1, 4);
        let query = GraphQuery {
            start: start.0,
            callers: direction == "callers",
            depth,
            limit: req.limit.unwrap_or(100).clamp(1, 2000),
            goal: None,
        };
        let graph = self.ask(|tool| tool.graph(self.path, &query, self.cancel))?;
        let nodes: Vec<Value> = graph
            .nodes
            .iter()
            .map(|node| {
                let mut row = json!({
                    "rva": hex(node.rva),
                    "va": self.va(node.rva),
                    "name": self.name(node.rva, &node.name),
                    "depth": node.depth,
                    "resolved": true,
                });
                if node.is_import {
                    row["import"] = json!(true);
                }
                row
            })
            .collect();
        let shown = query.limit * 4;
        let edges: Vec<Value> = graph
            .edges
            .iter()
            .take(shown)
            .map(
                |e| json!({"from_rva": hex(e.from_rva), "to_rva": hex(e.to_rva), "resolved": true}),
            )
            .collect();
        Ok(json!({
            "mode": "call_graph",
            "start": self.end_point(&start),
            "direction": direction,
            "depth": depth,
            "nodes": nodes,
            "edges": edges,
            "truncated": graph.truncated || graph.edges.len() > shown,
            "source": "restdecomp",
            "note": if is_x86(self.pe) { X86_GRAPH_NOTE } else { GRAPH_NOTE },
        }))
    }

    pub fn call_path(&self, start: u64, goal: u64, req: &TraceRequest) -> RestDecompResult<Value> {
        let start = self.function_at(start)?;
        let goal = self.function_at(goal)?;
        let direction = req.direction.as_deref().unwrap_or("callees");
        let query = GraphQuery {
            start: start.0,
            callers: direction == "callers",
            depth: req.depth.unwrap_or(6).clamp(1, 8),
            limit: req
                .limit
                .map_or(PATH_NODES, |limit| limit.clamp(1, PATH_NODES)),
            goal: Some(goal.0),
        };
        let graph = self.ask(|tool| tool.graph(self.path, &query, self.cancel))?;
        let mut out = json!({
            "mode": "path",
            "from": self.end_point(&start),
            "to": self.end_point(&goal),
            "direction": direction,
            "found": graph.found,
            "source": "restdecomp",
        });
        if !graph.found {
            out["path"] = json!([]);
            out["unknown"] = json!(format!(
                "no path of direct calls within {} levels{}. {} not seen. Try the other direction, or re_trace feature",
                query.depth,
                if graph.truncated {
                    " in the functions visited, which reached the limit"
                } else {
                    ""
                },
                if is_x86(self.pe) {
                    "Tail calls, and calls through a register or a vtable, are"
                } else {
                    "A call through a register or a vtable is"
                }
            ));
            return Ok(out);
        }
        let nodes: HashMap<u64, _> = graph.nodes.iter().map(|n| (n.rva, n)).collect();
        let mut chain = Vec::new();
        let mut at = Some(goal.0);
        while let Some(node) = at.and_then(|rva| nodes.get(&rva)) {
            chain.push(*node);
            at = node.parent;
        }
        chain.reverse();
        let path: Vec<Value> = chain
            .iter()
            .enumerate()
            .map(|(step, node)| {
                let mut row = json!({
                    "rva": hex(node.rva),
                    "va": self.va(node.rva),
                    "name": self.name(node.rva, &node.name),
                    "step": step,
                });
                if let Some(next) = chain.get(step + 1) {
                    row["next_rva"] = json!(hex(next.rva));
                }
                row
            })
            .collect();
        out["path"] = json!(path);
        out["length"] = json!(chain.len().saturating_sub(1));
        Ok(out)
    }

    /// Functions Ghidra named that contain `text`.
    fn named_functions(&self, text: &str, limit: usize) -> Vec<(u64, String)> {
        let text = text.to_ascii_lowercase();
        let mut found: Vec<(u64, String)> = self
            .names
            .iter()
            .filter(|(_, name)| name.to_ascii_lowercase().contains(&text))
            .map(|(entry, name)| (*entry, name.to_string()))
            .collect();
        found.sort();
        found.truncate(limit);
        found
    }

    /// Names and strings that contain `text`, and what refers to them.
    pub fn feature(&self, text: &str, limit: usize) -> RestDecompResult<Value> {
        let named = self.named_functions(text, limit);
        let found = self.ask(|tool| tool.find(self.path, text, limit, self.cancel))?;
        let mut refs = found.refs;
        let mut more = found.more || found.matches.len() > FEATURE_TARGETS;
        if !named.is_empty() {
            let targets: Vec<u64> = named
                .iter()
                .map(|(rva, _)| *rva)
                .take(FEATURE_TARGETS)
                .collect();
            let known = self.ask(|tool| tool.xrefs(self.path, &targets, limit * 4, self.cancel))?;
            more |= known.more || named.len() > targets.len();
            refs.extend(known.refs);
        }
        let mut seen = BTreeSet::new();
        let matches: Vec<Value> = named
            .into_iter()
            .map(|(rva, name)| ("function".to_string(), rva, name))
            .chain(found.matches.into_iter().map(|m| (m.kind, m.rva, m.text)))
            .filter(|(_, rva, _)| seen.insert(*rva))
            .take(limit)
            .map(|(kind, rva, text)| {
                json!({"kind": kind, "rva": hex(rva), "va": self.va(rva), "text": text})
            })
            .collect();
        refs.sort_by_key(|r| (r.to_rva, r.from_rva));
        refs.dedup_by_key(|r| (r.to_rva, r.from_rva));
        more |= refs.len() > limit * 4;
        refs.truncate(limit * 4);
        let references: Vec<Value> = refs
            .iter()
            .map(|r| {
                let mut row = self.ref_row(r);
                row["to_rva"] = json!(hex(r.to_rva));
                // The key this mode has always used for the function.
                row["caller"] = row["function"].take();
                row.as_object_mut().map(|row| row.remove("function"));
                row
            })
            .collect();
        let mut out = json!({
            "mode": "feature",
            "query": text,
            "matches": matches,
            "references": references,
            "count": matches.len(),
            "reference_count": references.len(),
            "source": "restdecomp",
        });
        if more {
            out["truncated"] = json!(true);
        }
        Ok(out)
    }

    /// Functions that go by `text`: exports, methods in the metadata, those Ghidra named, and those
    /// that use an import or a string with it.
    pub fn procedures(&self, text: &str, limit: usize) -> RestDecompResult<Vec<Value>> {
        let found = self.ask(|tool| tool.find(self.path, text, limit, self.cancel))?;
        let mut seen = BTreeSet::new();
        let mut rows: Vec<Value> = Vec::new();
        for (rva, name) in self.named_functions(text, limit) {
            if seen.insert(rva) {
                rows.push(
                    json!({"name": name, "rva": hex(rva), "va": self.va(rva), "source": "ghidra"}),
                );
            }
        }
        let engine = match self.with_metadata() {
            Some((Engine::Unreal, _)) => "unreal",
            _ => "il2cpp",
        };
        let source = |kind: &str| match kind {
            "export" => Some("export"),
            "method" => Some(engine),
            _ => None,
        };
        for m in &found.matches {
            if let Some(source) = source(&m.kind)
                && seen.insert(m.rva)
            {
                rows.push(json!({"name": m.text, "rva": hex(m.rva), "va": self.va(m.rva), "source": source}));
            }
        }
        let texts: HashMap<u64, _> = found.matches.iter().map(|m| (m.rva, m)).collect();
        for r in &found.refs {
            let (Some(entry), Some(target)) = (r.function_rva, texts.get(&r.to_rva)) else {
                continue;
            };
            if source(&target.kind).is_some() || !seen.insert(entry) {
                continue;
            }
            rows.push(json!({
                "name": self.name(entry, r.function.as_deref().unwrap_or("?")),
                "rva": hex(entry),
                "va": self.va(entry),
                "source": "restdecomp",
                "uses": format!("{} {:?}", target.kind, target.text),
            }));
        }
        rows.truncate(limit);
        Ok(rows)
    }

    /// Strings in the data sections, one line each. None when there are none, since the text may
    /// still be elsewhere in the file.
    pub fn strings(&self, filter: Option<&str>, limit: usize) -> RestDecompResult<Option<Value>> {
        let limit = limit.clamp(1, 20_000);
        let found = self
            .tool
            .strings(self.path, filter, 6, limit, self.cancel)?;
        if found.strings.is_empty() {
            return Ok(None);
        }
        let lines: String = found
            .strings
            .iter()
            .map(|s| format!("{:#010x} {}\n", s.rva, one_line(&s.text)))
            .collect();
        Ok(Some(json!({
            "count": found.strings.len(),
            "more": found.more,
            "strings": lines,
        })))
    }

    pub fn exports(&self, filter: Option<&str>, limit: usize) -> RestDecompResult<Value> {
        let rows: Vec<Value> = self
            .tool
            .exports(self.path, self.cancel)?
            .into_iter()
            .filter(|e| {
                has(filter, &e.name) || e.forwarder.as_deref().is_some_and(|f| has(filter, f))
            })
            .take(limit)
            .map(|e| {
                let mut row = json!({
                    "name": e.name,
                    "ordinal": e.ordinal,
                    "rva": hex(e.rva),
                    "va": self.va(e.rva),
                });
                if let Some(forwarder) = e.forwarder {
                    row["forwarder"] = json!(forwarder);
                }
                row
            })
            .collect();
        Ok(json!({"exports": rows}))
    }

    pub fn imports(&self, filter: Option<&str>, limit: usize) -> RestDecompResult<Value> {
        let mut rows = Vec::new();
        let mut total = 0;
        for dll in self.tool.imports(self.path, self.cancel)? {
            let whole = has(filter, &dll.dll);
            let names: Vec<String> = dll
                .functions
                .into_iter()
                .map(|f| f.name)
                .filter(|name| whole || has(filter, name))
                .collect();
            if names.is_empty() && filter.is_some() {
                continue;
            }
            total += names.len();
            if rows.len() < limit {
                rows.push(json!({"dll": dll.dll, "functions": names, "delay": dll.delayed}));
            }
        }
        Ok(json!({"imports": rows, "function_count": total}))
    }
}

/// `text` with its line breaks and tabs written out.
fn one_line(text: &str) -> String {
    text.replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

fn has(filter: Option<&str>, text: &str) -> bool {
    filter.is_none_or(|f| text.to_ascii_lowercase().contains(&f.to_ascii_lowercase()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::probe::tests::tiny_pe;
    use std::path::PathBuf;
    use std::time::Duration;

    const NOTE: &str = "the usual note";
    const OTHER_FILE: &str = "restdecomp: the IL2CPP metadata is not of this file: 9 of its 9 methods are not at the start of a function here";
    const HIT: &str = "// f32 Player::health;\nvoid Game::Player::Hit(Player* param_1, f32 param_2) {\n    param_1->health = param_2;\n    sub_1020();\n    Game::Pool<T>::Return(param_1);\n}\n";
    const PLAIN: &str = "void sub_1010(u64 param_1, f32 param_2) {\n    *(f32*)(param_1 + 0x14) = param_2;\n    sub_1020();\n    sub_1030(param_1);\n}\n";

    fn never() -> bool {
        false
    }

    fn function(name: &str, code: &str, called: &str) -> Value {
        json!({"functions": [{
            "name": name, "entry_rva": 0x1010, "end_rva": 0x1018, "pseudo_c": code, "disassembly": [],
            "calls": [{"from_rva": 0x1014, "to_rva": 0x1030, "name": called, "is_import": false}],
        }]})
    }

    fn findings(matches: Value) -> Value {
        json!({"matches": matches, "refs": [], "more": false})
    }

    /// A game, a cache folder, and a RestDecomp that writes down its arguments. It prints
    /// `rich-<command>.json` when it gets metadata and `<command>.json` when not, and fails with
    /// what is in `refused.txt` when there is no such file.
    struct Setup {
        dir: tempfile::TempDir,
        exe: PathBuf,
        cache: PathBuf,
        tool: RestDecomp,
    }

    impl Setup {
        fn new(image: Vec<u8>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("GameAssembly.dll");
            std::fs::write(&exe, image).unwrap();
            let bat = dir.path().join("restdecomp.bat");
            let lines = [
                "@echo %*>>\"%~dp0args.log\"",
                "@set \"answer=%~dp0%~1.json\"",
                "@if \"%~2\"==\"--il2cpp\" set \"answer=%~dp0rich-%~1.json\"",
                "@if \"%~2\"==\"--unreal\" set \"answer=%~dp0rich-%~1.json\"",
                "@if exist \"%answer%\" (type \"%answer%\" & exit /b 0)",
                "@if exist \"%~dp0refused.txt\" type \"%~dp0refused.txt\" 1>&2",
                "@exit /b 2",
            ];
            std::fs::write(&bat, lines.join("\r\n")).unwrap();
            let setup = Self {
                exe,
                cache: dir.path().join("cache"),
                tool: RestDecomp::new(bat, Duration::from_secs(30)),
                dir,
            };
            setup.answer("function", function("sub_1010", PLAIN, "sub_1030"));
            setup.answer(
                "find",
                findings(json!([{"kind": "export", "rva": 0x1010, "text": "UpdateTick"}])),
            );
            setup
        }

        fn answer(&self, name: &str, answer: Value) {
            let path = self.dir.path().join(format!("{name}.json"));
            std::fs::write(path, answer.to_string()).unwrap();
        }

        /// What RestDecomp answers when it accepts the metadata.
        fn accept(&self) {
            self.answer(
                "rich-function",
                function("Game::Player::Hit", HIT, "Game::Pool<T>::Return"),
            );
            self.answer(
                "rich-find",
                findings(json!([
                    {"kind": "export", "rva": 0x1010, "text": "UpdateTick"},
                    {"kind": "method", "rva": 0x1030, "text": "Game::Pool<T>::Return"},
                    {"kind": "variable", "rva": 0x3000, "text": "Game::Player_TypeInfo"},
                ])),
            );
        }

        fn refuse(&self, message: &str) {
            std::fs::write(self.dir.path().join("refused.txt"), message).unwrap();
        }

        /// Keeps metadata for a file with the content of `of`. Its names are not those that
        /// `accept` answers with, which shows who named a function.
        fn import(&self, of: &Path) -> PathBuf {
            let path = il2cpp_metadata_path(&self.cache, &BinaryId::of_file(of).unwrap().0);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = "MakingRest-il2cpp 1 0123456789abcdef\n\
                M\t1010\tRust\u{1f}Player\tHit\tv\tp\tthis\n\
                N\t1020\tRust\u{1f}Shared\tRun\n\
                N\t1030\tRust\u{1f}Pool<T>\tReturn\n";
            std::fs::write(&path, text).unwrap();
            path
        }

        /// Runs `ask`, and also returns the arguments of each run of RestDecomp.
        fn run<T>(&self, ask: impl FnOnce(&Native) -> T) -> (T, Vec<String>) {
            let log = self.dir.path().join("args.log");
            let _ = std::fs::remove_file(&log);
            let pe = PeFile::open(&self.exe).unwrap();
            let native = Native::new(&self.tool, &self.exe, &pe, None, &self.cache, &never);
            let out = ask(&native);
            let runs = std::fs::read_to_string(&log).unwrap_or_default();
            (out, runs.lines().map(str::to_string).collect())
        }

        fn code(&self) -> (Value, Vec<String>) {
            self.run(|native| native.pseudocode(0x1010, NOTE).unwrap())
        }
    }

    #[test]
    fn il2cpp_metadata_reaches_every_question_about_functions() {
        let setup = Setup::new(tiny_pe(false));
        setup.accept();
        let metadata = setup.import(&setup.exe);
        let place = json!({"places": [{
            "rva": 0x1010, "section": ".text", "function": "Game::Player::Hit", "function_rva": 0x1010,
            "function_end_rva": 0x1018, "bounds": "pdata", "import": null, "vtable": null, "text": null,
        }]});
        setup.answer("rich-locate", place);
        setup.answer("rich-xrefs", json!({"refs": [], "more": false}));
        let node = json!({"rva": 0x1010, "name": "Game::Player::Hit", "depth": 0, "parent": null, "is_import": false});
        setup.answer(
            "rich-graph",
            json!({"nodes": [node], "edges": [], "found": true, "truncated": false}),
        );
        let ((), runs) = setup.run(|native| {
            native.pseudocode(0x1010, NOTE).unwrap();
            native.assembly(0x1010, 10).unwrap();
            native.callees(0x1010, 10).unwrap();
            native.callers(0x1010, 10).unwrap();
            native.feature("hit", 10).unwrap();
            native.procedures("hit", 10).unwrap();
            assert_eq!(native.symbol("Game::Player::Hit"), Some(0x1010));
            let req = TraceRequest {
                path: setup.exe.clone(),
                mode: "call_graph".into(),
                ..TraceRequest::default()
            };
            native.call_graph(0x1010, &req).unwrap();
        });
        let asked: BTreeSet<&str> = runs
            .iter()
            .filter_map(|run| run.split(' ').next())
            .collect();
        let all = ["find", "function", "graph", "locate", "xrefs"];
        assert_eq!(asked, BTreeSet::from(all), "{runs:?}");
        let metadata = metadata.display().to_string();
        let exe = setup.exe.display().to_string();
        for run in &runs {
            let words: Vec<&str> = run.split(' ').collect();
            assert_eq!(words[1], "--il2cpp", "{run}");
            assert_eq!(words[2].trim_matches('"'), metadata, "{run}");
            let end = words.iter().position(|word| *word == "--").unwrap();
            assert_eq!(words[end + 1].trim_matches('"'), exe, "{run}");
        }
    }

    #[test]
    fn names_and_fields_from_restdecomp_are_not_renamed_again() {
        let setup = Setup::new(tiny_pe(false));
        setup.accept();
        setup.import(&setup.exe);
        let (out, runs) = setup.code();
        assert_eq!(runs.len(), 1, "{runs:?}");
        // The metadata has a name for sub_1020 too. RestDecomp left it out, and so it stays.
        assert_eq!(out["pseudocode"], HIT);
        assert_eq!(out["function"], "Game::Player::Hit");
        assert_eq!(
            out["signature"],
            "void Game::Player::Hit(Player* param_1, f32 param_2)"
        );
        assert_ne!(out["note"], NOTE);

        let (callees, _) = setup.run(|native| native.callees(0x1010, 10).unwrap());
        assert_eq!(callees["callees"][0]["name"], "Game::Pool<T>::Return");
        let (rows, _) = setup.run(|native| native.procedures("e", 10).unwrap());
        let found: Vec<(&Value, &Value)> =
            rows.iter().map(|r| (&r["name"], &r["source"])).collect();
        // A variable is not a function.
        assert_eq!(
            json!(found),
            json!([
                ["UpdateTick", "export"],
                ["Game::Pool<T>::Return", "il2cpp"]
            ])
        );
        let (feature, _) = setup.run(|native| native.feature("e", 10).unwrap());
        assert_eq!(feature["matches"][2]["kind"], "variable", "{feature}");
    }

    #[test]
    fn metadata_of_another_file_costs_one_run_and_gives_no_names() {
        let setup = Setup::new(tiny_pe(false));
        setup.import(&setup.exe);
        setup.refuse(OTHER_FILE);
        let ((), runs) = setup.run(|native| {
            let out = native.pseudocode(0x1010, NOTE).unwrap();
            assert_eq!(out["pseudocode"], PLAIN);
            assert_eq!(out["function"], "sub_1010");
            assert_eq!(out["note"], NOTE);
            let callees = native.callees(0x1010, 10).unwrap();
            assert_eq!(callees["callees"][0]["name"], "sub_1030");
        });
        let with: Vec<bool> = runs.iter().map(|run| run.contains("--il2cpp")).collect();
        assert_eq!(with, [true, false, false], "{runs:?}");
    }

    #[test]
    fn metadata_that_restdecomp_does_not_read_still_names_methods() {
        // An older RestDecomp, a file of another version, and a crash without a message.
        for message in [
            "restdecomp: unknown option --il2cpp",
            "restdecomp: the metadata file is not one that this version of MakingRest wrote for IL2CPP",
            "",
        ] {
            let setup = Setup::new(tiny_pe(false));
            setup.import(&setup.exe);
            setup.refuse(message);
            let (out, runs) = setup.code();
            assert_eq!(runs.len(), 2, "{message}: {runs:?}");
            let expected = PLAIN
                .replace("sub_1010(", "Rust::Player::Hit(")
                .replace("sub_1020(", "Rust::Shared::Run(")
                .replace("sub_1030(", "Rust::Pool<T>::Return(");
            assert_eq!(out["pseudocode"], expected, "{message}");
            assert_eq!(out["function"], "Rust::Player::Hit");
            assert_eq!(out["note"], NOTE);
        }
    }

    #[test]
    fn a_question_that_fails_either_way_does_not_give_up_the_metadata() {
        let setup = Setup::new(tiny_pe(false));
        setup.accept();
        setup.import(&setup.exe);
        setup.refuse("restdecomp: nothing here is called Nobody");
        let (out, runs) = setup.run(|native| {
            assert_eq!(native.symbol("Nobody"), None);
            native.pseudocode(0x1010, NOTE).unwrap()
        });
        assert_eq!(out["pseudocode"], HIT);
        assert_eq!(runs.len(), 3, "{runs:?}");
    }

    #[test]
    fn missing_or_stale_metadata_is_not_passed() {
        let setup = Setup::new(tiny_pe(false));
        setup.accept();
        let plain = |when: &str| {
            let (out, runs) = setup.code();
            assert_eq!(out["pseudocode"], PLAIN, "{when}");
            assert_eq!(out["note"], NOTE, "{when}");
            assert_eq!(runs.len(), 1, "{when}");
            assert!(!runs[0].contains("--il2cpp"), "{when}: {runs:?}");
        };
        plain("nothing was imported");
        // The game was updated after the import.
        let old = setup.dir.path().join("old.dll");
        let mut image = tiny_pe(false);
        image[0x220] ^= 1;
        std::fs::write(&old, image).unwrap();
        let stale = setup.import(&old);
        plain("the metadata is of an older build");
        std::fs::remove_file(stale).unwrap();
        plain("the metadata is gone");
    }

    /// Keeps the names of an Unreal game, and with `whole` also the metadata with them.
    fn import_unreal(setup: &Setup, whole: bool) {
        let sha = BinaryId::of_file(&setup.exe).unwrap().0;
        let functions = [(0x1030, "/Script/Engine.Actor", "SetOwner")].into_iter();
        makingrest_static::unreal::save_unreal_names(&setup.cache, &sha, functions).unwrap();
        if whole {
            let text = "MakingRest-unreal 1 0123456789abcdef\nN\t1030\tActor\tSetOwner\n";
            std::fs::write(unreal_metadata_path(&setup.cache, &sha), text).unwrap();
        }
    }

    #[test]
    fn unreal_metadata_is_passed_with_its_own_option() {
        let setup = Setup::new(tiny_pe(false));
        setup.accept();
        import_unreal(&setup, true);
        let (out, runs) = setup.code();
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(runs[0].contains(" --unreal "), "{runs:?}");
        assert_eq!(out["pseudocode"], HIT);
        assert_eq!(out["note"], UNREAL_NOTE);
        let (rows, _) = setup.run(|native| native.procedures("e", 10).unwrap());
        assert_eq!(rows[1]["source"], "unreal", "{rows:?}");
    }

    #[test]
    fn refused_unreal_metadata_leaves_only_names_that_can_be_right() {
        for (message, named) in [
            (OTHER_FILE.replace("IL2CPP", "Unreal"), false),
            ("restdecomp: unknown option --unreal".to_string(), true),
        ] {
            let setup = Setup::new(tiny_pe(false));
            import_unreal(&setup, true);
            setup.refuse(&message);
            let (out, runs) = setup.code();
            assert_eq!(runs.len(), 2, "{message}: {runs:?}");
            let expected = if named {
                PLAIN.replace("sub_1030(", "Actor::SetOwner(")
            } else {
                PLAIN.to_string()
            };
            assert_eq!(out["pseudocode"], expected, "{message}");
            assert_eq!(out["note"], NOTE, "{message}");
        }
    }

    #[test]
    fn unreal_names_alone_and_x86_files_do_not_get_the_option() {
        let setup = Setup::new(tiny_pe(false));
        import_unreal(&setup, false);
        let (out, runs) = setup.code();
        assert_eq!(
            out["pseudocode"],
            PLAIN.replace("sub_1030(", "Actor::SetOwner(")
        );
        assert!(!runs.concat().contains("--unreal"), "{runs:?}");

        let mut image = tiny_pe(false);
        image[0x84..0x86].copy_from_slice(&0x14cu16.to_le_bytes());
        image[0x98..0x9a].copy_from_slice(&0x10bu16.to_le_bytes());
        let setup = Setup::new(image);
        assert!(is_x86(&PeFile::open(&setup.exe).unwrap()));
        setup.accept();
        setup.import(&setup.exe);
        import_unreal(&setup, true);
        let (out, runs) = setup.code();
        assert_eq!(out["function"], "Rust::Player::Hit");
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].contains("--il2cpp"), "{runs:?}");
        assert!(!runs[0].contains("--unreal"), "{runs:?}");
    }
}
