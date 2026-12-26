//! Managed .NET inspection over a cached dnSpyEx console project.
//!
//! One run of `dnSpy.Console.exe <assembly> -o <cache> --no-resources --no-baml
//! --no-sln --spaces 4` decompiles an assembly to C# source under
//! `<cache_dir>/dotnet-v1/<sha>/cs`. Types, member signatures, enum values, constants,
//! and P/Invoke boundaries are parsed from those cache files. Per-type IL is fetched on
//! demand with `-t <type> -l IL` and cached too.

use crate::AnalysisCounters;
use makingrest_static::process::{ProcessErrorKind, run_captured};
use makingrest_wbcore::BinaryId;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn never_cancel() -> bool {
    false
}

fn check_cancel(cancel: &dyn Fn() -> bool) -> Result<(), String> {
    if cancel() {
        Err("dnSpyEx analysis was cancelled".into())
    } else {
        Ok(())
    }
}

/// Version of the dnSpy cache layout.
pub const DOTNET_CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DotnetMember {
    pub kind: String,
    pub name: String,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dll: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_point: Option<String>,
    #[serde(skip)]
    pub attrs: Vec<String>,
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip)]
    pub start_line: usize,
    #[serde(skip)]
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DotnetType {
    pub name: String,
    pub kind: String,
    pub bases: Vec<String>,
    pub members: Vec<DotnetMember>,
    #[serde(skip)]
    pub attrs: Vec<String>,
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip)]
    pub start_line: usize,
    #[serde(skip)]
    pub end_line: usize,
}

/// Parsed managed metadata from every cached `.cs` file.
#[derive(Debug, Clone, Default)]
pub struct DotnetIndex {
    pub types: Vec<DotnetType>,
}

#[derive(Debug, Clone)]
struct TypeFrame {
    idx: usize,
    body_depth: i32,
}

#[derive(Debug, Clone)]
struct OpenMember {
    ti: usize,
    mi: usize,
    body_depth: i32,
}

#[derive(Debug, Clone)]
struct PendingType {
    name: String,
    kind: String,
    bases: Vec<String>,
    namespace: String,
    parent: Option<String>,
    attrs: Vec<String>,
    start_line: usize,
}

#[derive(Debug, Clone)]
struct PendingMember {
    ti: usize,
    mi: usize,
}

/// The dnSpy console project-out arguments, pinned in one place.
pub fn project_args(binary: &Path, out_dir: &Path) -> Vec<String> {
    vec![
        binary.display().to_string(),
        "-o".into(),
        out_dir.display().to_string(),
        "--no-resources".into(),
        "--no-baml".into(),
        "--no-sln".into(),
        "--spaces".into(),
        "4".into(),
    ]
}

/// Type decompile arguments: C# by default, IL when `lang == "IL"`.
pub fn type_args(binary: &Path, type_name: &str, lang: Option<&str>) -> Vec<String> {
    let mut args = vec![
        binary.display().to_string(),
        "-t".into(),
        type_name.to_string(),
    ];
    if let Some(lang) = lang {
        args.push("-l".into());
        args.push(lang.into());
    }
    args
}

fn strip_comments(line: &str, in_block: &mut bool) -> String {
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if *in_block {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let b = bytes[i];
        if let Some(q) = quote {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            *in_block = true;
            i += 2;
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

fn brace_delta(line: &str) -> i32 {
    let mut delta = 0;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                let _ = chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' => delta += 1,
            '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn identifier_before(line: &str, mut end: usize) -> Option<String> {
    let bytes: Vec<char> = line.chars().collect();
    if end > bytes.len() {
        end = bytes.len();
    }
    while end > 0 && bytes[end - 1].is_whitespace() {
        end -= 1;
    }
    // Skip a generic parameter list `<T, U>`.
    if end > 0 && bytes[end - 1] == '>' {
        let mut depth = 0i32;
        while end > 0 {
            let c = bytes[end - 1];
            if c == '>' {
                depth += 1;
            } else if c == '<' {
                depth -= 1;
                if depth == 0 {
                    end -= 1;
                    break;
                }
            }
            end -= 1;
        }
        while end > 0 && bytes[end - 1].is_whitespace() {
            end -= 1;
        }
    }
    let stop = end;
    while end > 0 && is_ident_char(bytes[end - 1]) {
        end -= 1;
    }
    if end == stop {
        return None;
    }
    Some(bytes[end..stop].iter().collect())
}

fn find_type_decl(line: &str) -> Option<(String, String, Vec<String>)> {
    let words = ["class", "struct", "interface", "enum", "record"];
    let bytes = line.as_bytes();
    let mut found: Option<(usize, &str)> = None;
    for word in words {
        let mut start = 0;
        while let Some(pos) = line[start..].find(word) {
            let at = start + pos;
            let before_ok = at == 0 || !is_ident_char(bytes[at - 1] as char);
            let after = at + word.len();
            let after_ok = after >= bytes.len() || !is_ident_char(bytes[after] as char);
            if before_ok && after_ok {
                found = Some((at, word));
                break;
            }
            start = at + word.len();
        }
        if found.is_some() {
            break;
        }
    }
    let (at, word) = found?;
    if word == "record" {
        // `record struct Foo` is a struct; plain `record Foo` is a class-like record.
    }
    let rest = line[at + word.len()..].trim_start();
    let name: String = rest.chars().take_while(|c| is_ident_char(*c)).collect();
    if name.is_empty() {
        return None;
    }
    let bases = if let Some(colon) = rest.find(':') {
        let after = &rest[colon + 1..];
        let after = after.split('{').next().unwrap_or(after);
        let after = after.split(" where ").next().unwrap_or(after);
        after
            .split(',')
            .map(|b| b.trim().trim_end_matches("{};").trim().to_string())
            .filter(|b| !b.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    Some((word.to_string(), name, bases))
}

fn method_name_before_paren(line: &str) -> Option<String> {
    let open = line.find('(')?;
    let before = &line[..open];
    identifier_before(before, before.len())
}

fn control_word(name: &str) -> bool {
    matches!(
        name,
        "if" | "for"
            | "foreach"
            | "while"
            | "switch"
            | "catch"
            | "using"
            | "lock"
            | "return"
            | "new"
            | "throw"
            | "fixed"
            | "checked"
            | "unchecked"
            | "when"
            | "nameof"
    )
}

fn last_identifier_before(line: &str, marker: char) -> Option<String> {
    let at = line.find(marker)?;
    identifier_before(line, at)
}

fn parse_dll_import(attrs: &[String]) -> Option<(String, Option<String>)> {
    let joined = attrs.join(" ");
    if !joined.contains("DllImport") {
        return None;
    }
    let quoted: Vec<String> = {
        let mut out = Vec::new();
        let mut rest = joined.as_str();
        while let Some(start) = rest.find('"') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('"') else { break };
            out.push(after[..end].to_string());
            rest = &after[end + 1..];
        }
        out
    };
    let dll = quoted.first()?.clone();
    let entry_point = joined
        .find("EntryPoint")
        .and_then(|_| quoted.get(1).cloned());
    Some((dll, entry_point))
}

fn parse_cs(path: &Path, text: &str) -> Vec<DotnetType> {
    let mut out: Vec<DotnetType> = Vec::new();
    let mut depth: i32 = 0;
    let mut ns_stack: Vec<(String, i32)> = Vec::new();
    let mut file_ns: Option<String> = None;
    let mut types_stack: Vec<TypeFrame> = Vec::new();
    let mut open_members: Vec<OpenMember> = Vec::new();
    let mut pending_type: Option<PendingType> = None;
    let mut pending_member: Option<PendingMember> = None;
    let mut pending_attrs: Vec<String> = Vec::new();
    let mut in_block = false;

    for (li, raw) in text.lines().enumerate() {
        let line_no = li + 1;
        let stripped = strip_comments(raw, &mut in_block);
        let trimmed = stripped.trim();
        let delta = brace_delta(&stripped);
        let new_depth = (depth + delta).max(0);
        let starts_open = trimmed.starts_with('{');
        let starts_close = trimmed.starts_with('}');

        // A brace on its own line completes a pending type or member declaration.
        if let Some(pt) = pending_type.take() {
            if starts_open {
                let ns = pt.namespace.clone();
                let parent = pt.parent.clone();
                let full = if let Some(parent) = &parent {
                    format!("{parent}.{}", pt.name)
                } else if ns.is_empty() {
                    pt.name.clone()
                } else {
                    format!("{ns}.{}", pt.name)
                };
                let idx = out.len();
                out.push(DotnetType {
                    name: full,
                    kind: pt.kind,
                    bases: pt.bases,
                    members: Vec::new(),
                    attrs: pt.attrs,
                    file: path.to_path_buf(),
                    start_line: pt.start_line,
                    end_line: line_no,
                });
                if new_depth > depth {
                    types_stack.push(TypeFrame {
                        idx,
                        body_depth: new_depth,
                    });
                }
            } else {
                pending_type = Some(pt);
            }
        }
        if let Some(pm) = pending_member.take() {
            if starts_open {
                out[pm.ti].members[pm.mi].end_line = line_no;
                out[pm.ti].members[pm.mi].start_line =
                    out[pm.ti].members[pm.mi].start_line.min(line_no);
                if new_depth > depth {
                    open_members.push(OpenMember {
                        ti: pm.ti,
                        mi: pm.mi,
                        body_depth: new_depth,
                    });
                }
            } else {
                pending_member = Some(pm);
            }
        }

        while let Some(om) = open_members.last().cloned() {
            if new_depth < om.body_depth {
                out[om.ti].members[om.mi].end_line = line_no;
                open_members.pop();
            } else {
                break;
            }
        }
        while let Some(tf) = types_stack.last().cloned() {
            if new_depth < tf.body_depth {
                out[tf.idx].end_line = line_no;
                types_stack.pop();
            } else {
                break;
            }
        }
        while let Some((_, body_depth)) = ns_stack.last().cloned() {
            if new_depth < body_depth {
                ns_stack.pop();
            } else {
                break;
            }
        }

        if trimmed.is_empty() || trimmed == "{" || trimmed == "}" || starts_close {
            depth = new_depth;
            continue;
        }

        // Namespace declarations.
        if let Some(rest) = trimmed.strip_prefix("namespace ") {
            let name = rest.trim_end_matches(['{', ';']).trim();
            if !name.is_empty() {
                let full = match ns_stack.last() {
                    Some((n, _)) => format!("{n}.{name}"),
                    None => name.to_string(),
                };
                if trimmed.ends_with(';') {
                    file_ns = Some(full);
                } else {
                    let body_depth = if trimmed.contains('{') {
                        new_depth
                    } else {
                        depth + 1
                    };
                    ns_stack.push((full, body_depth));
                }
            }
            depth = new_depth;
            continue;
        }

        let in_type_body = types_stack.last().is_some_and(|tf| depth == tf.body_depth);
        let at_decl_depth = types_stack.is_empty() || in_type_body;
        let active_ns = file_ns
            .clone()
            .or_else(|| ns_stack.last().map(|(n, _)| n.clone()))
            .unwrap_or_default();
        let parent = types_stack.last().map(|tf| out[tf.idx].name.clone());

        // Attributes attach to the next declaration.
        if trimmed.starts_with('[') {
            pending_attrs.push(trimmed.to_string());
            depth = new_depth;
            continue;
        }

        if at_decl_depth
            && !in_type_body
            && let Some((kind, name, bases)) = find_type_decl(trimmed)
        {
            let pt = PendingType {
                name,
                kind,
                bases,
                namespace: active_ns,
                parent,
                attrs: std::mem::take(&mut pending_attrs),
                start_line: line_no,
            };
            if trimmed.contains('{') {
                let full = if let Some(parent) = &pt.parent {
                    format!("{parent}.{}", pt.name)
                } else if pt.namespace.is_empty() {
                    pt.name.clone()
                } else {
                    format!("{}.{}", pt.namespace, pt.name)
                };
                let idx = out.len();
                let mut ty = DotnetType {
                    name: full,
                    kind: pt.kind,
                    bases: pt.bases,
                    members: Vec::new(),
                    attrs: pt.attrs,
                    file: path.to_path_buf(),
                    start_line: line_no,
                    end_line: line_no,
                };
                if !(trimmed.contains('{') && trimmed.contains('}') && delta == 0) {
                    types_stack.push(TypeFrame {
                        idx,
                        body_depth: new_depth,
                    });
                }
                let _ = &mut ty;
                out.push(ty);
            } else {
                pending_type = Some(pt);
            }
            depth = new_depth;
            continue;
        }

        if in_type_body && let Some(tf) = types_stack.last().cloned() {
            let ti = tf.idx;
            let kind = out[ti].kind.clone();
            if kind == "enum" {
                let candidate = trimmed.trim_end_matches(',').trim();
                if !candidate.is_empty() {
                    let (name_part, value) = match candidate.split_once('=') {
                        Some((n, v)) => (n.trim(), Some(v.trim().to_string())),
                        None => (candidate, None),
                    };
                    let name = name_part
                        .split_whitespace()
                        .last()
                        .unwrap_or(name_part)
                        .to_string();
                    if !name.is_empty() && name.chars().all(is_ident_char) {
                        let attrs = std::mem::take(&mut pending_attrs);
                        out[ti].members.push(DotnetMember {
                            kind: "enum_value".into(),
                            name,
                            signature: trimmed.to_string(),
                            value,
                            dll: None,
                            entry_point: None,
                            attrs,
                            file: path.to_path_buf(),
                            start_line: line_no,
                            end_line: line_no,
                        });
                    }
                }
                depth = new_depth;
                continue;
            }

            if !trimmed.starts_with('[') && trimmed.contains("const ") {
                let no_semi = trimmed.trim_end_matches(';').trim();
                let (name, value) = if let Some((left, right)) = no_semi.split_once('=') {
                    (
                        left.split_whitespace().last().unwrap_or("").to_string(),
                        Some(right.trim().to_string()),
                    )
                } else {
                    (
                        no_semi.split_whitespace().last().unwrap_or("").to_string(),
                        None,
                    )
                };
                if !name.is_empty() {
                    let attrs = std::mem::take(&mut pending_attrs);
                    out[ti].members.push(DotnetMember {
                        kind: "const".into(),
                        name,
                        signature: no_semi.to_string(),
                        value,
                        dll: None,
                        entry_point: None,
                        attrs,
                        file: path.to_path_buf(),
                        start_line: line_no,
                        end_line: line_no,
                    });
                }
                depth = new_depth;
                continue;
            }

            let has_paren = trimmed.contains('(');
            if has_paren
                && let Some(name) = method_name_before_paren(trimmed)
                && !control_word(&name)
            {
                let attrs = std::mem::take(&mut pending_attrs);
                let (dll, entry_point) = match parse_dll_import(&attrs) {
                    Some((d, e)) => (Some(d), e),
                    None => (None, None),
                };
                let signature = trimmed.trim_end_matches(['{', ';']).trim().to_string();
                let mi = out[ti].members.len();
                out[ti].members.push(DotnetMember {
                    kind: "method".into(),
                    name,
                    signature,
                    value: None,
                    dll,
                    entry_point,
                    attrs,
                    file: path.to_path_buf(),
                    start_line: line_no,
                    end_line: line_no,
                });
                if trimmed.ends_with(';') || trimmed.contains("=>") {
                    // No block body.
                } else if trimmed.contains('{') {
                    if new_depth > depth {
                        open_members.push(OpenMember {
                            ti,
                            mi,
                            body_depth: new_depth,
                        });
                    } else {
                        out[ti].members[mi].end_line = line_no;
                    }
                } else {
                    pending_member = Some(PendingMember { ti, mi });
                }
                depth = new_depth;
                continue;
            }

            if trimmed.contains('{') && !trimmed.contains('(') {
                // Property or auto-property.
                let name = last_identifier_before(trimmed, '{')
                    .or_else(|| last_identifier_before(trimmed, '='))
                    .unwrap_or_default();
                if !name.is_empty() && !control_word(&name) {
                    let attrs = std::mem::take(&mut pending_attrs);
                    let mi = out[ti].members.len();
                    out[ti].members.push(DotnetMember {
                        kind: "property".into(),
                        name,
                        signature: trimmed.trim_end_matches('{').trim().to_string(),
                        value: None,
                        dll: None,
                        entry_point: None,
                        attrs,
                        file: path.to_path_buf(),
                        start_line: line_no,
                        end_line: line_no,
                    });
                    if new_depth > depth {
                        open_members.push(OpenMember {
                            ti,
                            mi,
                            body_depth: new_depth,
                        });
                    }
                    depth = new_depth;
                    continue;
                }
            }

            if trimmed.ends_with(';') {
                let name = last_identifier_before(trimmed, '=')
                    .or_else(|| identifier_before(trimmed, trimmed.len() - 1))
                    .unwrap_or_default();
                if !name.is_empty() && !control_word(&name) {
                    let attrs = std::mem::take(&mut pending_attrs);
                    out[ti].members.push(DotnetMember {
                        kind: "field".into(),
                        name,
                        signature: trimmed.trim_end_matches(';').trim().to_string(),
                        value: None,
                        dll: None,
                        entry_point: None,
                        attrs,
                        file: path.to_path_buf(),
                        start_line: line_no,
                        end_line: line_no,
                    });
                }
                depth = new_depth;
                continue;
            }
        }

        depth = new_depth;
    }
    // Close any still-open spans at the last line.
    let last_line = text.lines().count().max(1);
    for tf in types_stack {
        out[tf.idx].end_line = last_line;
    }
    for om in open_members {
        out[om.ti].members[om.mi].end_line = last_line;
    }
    out
}

fn collect_cs(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 8 || out.len() > 20_000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_cs(&path, out, depth + 1);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cs"))
        {
            out.push(path);
        }
    }
}

impl DotnetIndex {
    /// Parses every `.cs` file under `dir` (the dnSpy project output folder).
    pub fn load(dir: &Path) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!(
                "the dnSpy cache folder {} does not exist",
                dir.display()
            ));
        }
        let mut files = Vec::new();
        collect_cs(dir, &mut files, 0);
        if files.is_empty() {
            return Err(format!(
                "the dnSpy cache folder {} has no .cs files",
                dir.display()
            ));
        }
        let mut types = Vec::new();
        let mut total_bytes = 0usize;
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            total_bytes += text.len();
            if total_bytes > 64 * 1024 * 1024 {
                break;
            }
            types.extend(parse_cs(&file, &text));
        }
        Ok(Self { types })
    }

    pub fn symbols(&self, query: &str, limit: usize) -> Vec<String> {
        let q = query.to_ascii_lowercase();
        let mut out = Vec::new();
        for ty in &self.types {
            if ty.name.to_ascii_lowercase().contains(&q) {
                out.push(format!("{} {}", ty.kind, ty.name));
            }
            for member in &ty.members {
                if matches!(
                    member.kind.as_str(),
                    "method" | "property" | "field" | "const"
                ) && (member.name.to_ascii_lowercase().contains(&q)
                    || ty.name.to_ascii_lowercase().contains(&q))
                {
                    out.push(format!(
                        "{}.{} — {}",
                        ty.name, member.name, member.signature
                    ));
                }
            }
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        out
    }

    pub fn procedures(&self, query: &str, limit: usize) -> Vec<Value> {
        let q = query.to_ascii_lowercase();
        let mut out = Vec::new();
        for ty in &self.types {
            for member in &ty.members {
                if member.kind == "method"
                    && (member.name.to_ascii_lowercase().contains(&q)
                        || ty.name.to_ascii_lowercase().contains(&q))
                {
                    out.push(json!({
                        "name": format!("{}.{}", ty.name, member.name),
                        "type": ty.name,
                        "signature": member.signature,
                        "rva": Value::Null,
                        "source": "dotnet",
                    }));
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
        out
    }

    pub fn types_json(&self, filter: Option<&str>, limit: usize) -> Value {
        let needle = filter.map(|f| f.to_ascii_lowercase());
        let mut rows = Vec::new();
        for ty in &self.types {
            let type_match = needle
                .as_deref()
                .is_none_or(|n| ty.name.to_ascii_lowercase().contains(n));
            let members: Vec<&DotnetMember> = ty
                .members
                .iter()
                .filter(|m| {
                    type_match
                        || needle.as_deref().is_none_or(|n| {
                            m.name.to_ascii_lowercase().contains(n)
                                || m.signature.to_ascii_lowercase().contains(n)
                        })
                })
                .collect();
            if needle.is_some() && !type_match && members.is_empty() {
                continue;
            }
            rows.push(json!({
                "name": ty.name,
                "kind": ty.kind,
                "bases": ty.bases,
                "members": members.iter().map(|m| {
                    let mut v = json!({
                        "kind": m.kind,
                        "name": m.name,
                        "signature": m.signature,
                    });
                    if let Some(val) = &m.value { v["value"] = json!(val); }
                    if let Some(dll) = &m.dll { v["dll"] = json!(dll); }
                    if let Some(ep) = &m.entry_point { v["entry_point"] = json!(ep); }
                    v
                }).collect::<Vec<_>>(),
            }));
            if rows.len() >= limit {
                break;
            }
        }
        json!({"types": rows})
    }

    pub fn native_json(&self, filter: Option<&str>, limit: usize) -> Value {
        let needle = filter.map(|f| f.to_ascii_lowercase());
        let mut native = Vec::new();
        let mut structs = Vec::new();
        for ty in &self.types {
            if ty.attrs.iter().any(|a| a.contains("StructLayout"))
                && needle
                    .as_deref()
                    .is_none_or(|n| ty.name.to_ascii_lowercase().contains(n))
            {
                structs.push(json!({"type": ty.name, "attributes": ty.attrs}));
            }
            for m in &ty.members {
                let Some(dll) = &m.dll else { continue };
                if needle.as_deref().is_some_and(|n| {
                    !m.name.to_ascii_lowercase().contains(n)
                        && !ty.name.to_ascii_lowercase().contains(n)
                        && !dll.to_ascii_lowercase().contains(n)
                }) {
                    continue;
                }
                native.push(json!({
                    "type": ty.name,
                    "method": m.name,
                    "dll": dll,
                    "entry_point": m.entry_point,
                    "signature": m.signature,
                }));
                if native.len() >= limit {
                    break;
                }
            }
            if native.len() >= limit {
                break;
            }
        }
        json!({"native": native, "structs": structs})
    }

    /// Finds a method by `Type.Method`, `Namespace.Type::Method`, or bare method name.
    pub fn find_method(&self, function: &str) -> Result<(&DotnetType, &DotnetMember), String> {
        let (type_hint, method_name) = if let Some((t, m)) = function.rsplit_once("::") {
            (Some(t.trim()), m.trim())
        } else if let Some((t, m)) = function.rsplit_once('.') {
            (Some(t.trim()), m.trim())
        } else {
            (None, function.trim())
        };
        let mut candidates: Vec<(&DotnetType, &DotnetMember)> = Vec::new();
        for ty in &self.types {
            let type_ok = type_hint
                .is_none_or(|hint| ty.name == hint || ty.name.ends_with(&format!(".{hint}")));
            if !type_ok {
                continue;
            }
            for m in &ty.members {
                if m.kind == "method"
                    && (m.name == method_name || m.name.eq_ignore_ascii_case(method_name))
                {
                    candidates.push((ty, m));
                }
            }
        }
        if candidates.is_empty() {
            // The function may name a type: return its first method or an empty marker.
            if let Some(ty) = self
                .types
                .iter()
                .find(|t| t.name == function || t.name.ends_with(&format!(".{function}")))
                && let Some(m) = ty.members.iter().find(|m| m.kind == "method")
            {
                return Ok((ty, m));
            }
            return Err(format!(
                "no .NET method `{function}` in the dnSpy cache; use re_search kind=symbols or re_inspect view=types"
            ));
        }
        if candidates.len() > 1 && type_hint.is_none() {
            let names: Vec<String> = candidates
                .iter()
                .take(6)
                .map(|(t, m)| format!("{}.{}", t.name, m.name))
                .collect();
            return Err(format!(
                "`{function}` matches more than one .NET method ({}); give Type.Method",
                names.join(", ")
            ));
        }
        Ok(candidates[0])
    }

    pub fn source_lines(&self, ty: &DotnetType, member: &DotnetMember) -> Option<String> {
        let text = std::fs::read_to_string(&member.file).ok()?;
        let lines: Vec<&str> = text.lines().collect();
        let start = member.start_line.saturating_sub(1);
        let end = member.end_line.min(lines.len());
        if start >= end {
            return None;
        }
        let _ = ty;
        Some(lines[start..end].join("\n"))
    }

    pub fn type_source(&self, ty: &DotnetType) -> Option<String> {
        let text = std::fs::read_to_string(&ty.file).ok()?;
        let lines: Vec<&str> = text.lines().collect();
        let start = ty.start_line.saturating_sub(1);
        let end = ty.end_line.min(lines.len());
        if start >= end {
            return None;
        }
        Some(lines[start..end].join("\n"))
    }

    /// Methods whose cached source contains a call-looking mention of `member`.
    pub fn callers(&self, ty: &DotnetType, member: &DotnetMember) -> Vec<String> {
        let mut out = Vec::new();
        for other_ty in &self.types {
            for other in &other_ty.members {
                if other.kind != "method"
                    || (other_ty.name == ty.name
                        && other.name == member.name
                        && other.start_line == member.start_line)
                {
                    continue;
                }
                let Some(src) = self.source_lines(other_ty, other) else {
                    continue;
                };
                let needle_a = format!("{}.{}", ty.name, member.name);
                let needle_b = format!(
                    "{}.{}",
                    ty.name.rsplit('.').next().unwrap_or(&ty.name),
                    member.name
                );
                if src.contains(&format!("{needle_a}("))
                    || src.contains(&format!("{needle_b}("))
                    || src.contains(&format!(" {}( ", member.name))
                    || src.contains(&format!("{}(", member.name))
                {
                    let label = format!("{}.{}", other_ty.name, other.name);
                    if !out.contains(&label) {
                        out.push(label);
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// Call-looking identifiers inside a method body. Best effort from cached C#.
    pub fn callees(&self, ty: &DotnetType, member: &DotnetMember) -> Vec<String> {
        let Some(src) = self.source_lines(ty, member) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            let bytes: Vec<char> = trimmed.chars().collect();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == '(' {
                    let mut end = i;
                    while end > 0 && bytes[end - 1].is_whitespace() {
                        end -= 1;
                    }
                    let stop = end;
                    while end > 0 && is_ident_char(bytes[end - 1]) {
                        end -= 1;
                    }
                    if end < stop {
                        let name: String = bytes[end..stop].iter().collect();
                        if !control_word(&name)
                            && name != member.name
                            && !name.starts_with("0x")
                            && !out.contains(&name)
                        {
                            out.push(name);
                        }
                    }
                }
                i += 1;
            }
        }
        out.sort();
        out
    }
}

/// Managed inspection backed by one dnSpyEx cache per binary SHA-256.
#[derive(Debug)]
pub struct DotnetAnalysis {
    dnspy: Option<PathBuf>,
    cache_dir: PathBuf,
    open_timeout: Duration,
    call_timeout: Duration,
    counters: Mutex<AnalysisCounters>,
}

impl DotnetAnalysis {
    pub fn new(dnspy: Option<PathBuf>, cache_dir: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self::with_timeouts(dnspy, cache_dir, timeout, timeout)
    }

    pub fn with_timeouts(
        dnspy: Option<PathBuf>,
        cache_dir: impl Into<PathBuf>,
        open_timeout: Duration,
        call_timeout: Duration,
    ) -> Self {
        Self {
            dnspy,
            cache_dir: cache_dir.into(),
            open_timeout,
            call_timeout,
            counters: Mutex::new(AnalysisCounters::default()),
        }
    }

    pub fn counters(&self) -> AnalysisCounters {
        *self.counters.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    fn count(&self, run: bool) {
        let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        if run {
            c.analysis_runs += 1;
        } else {
            c.cache_hits += 1;
        }
    }

    fn work_dir(&self, binary: &Path) -> Result<PathBuf, String> {
        let sha = BinaryId::of_file(binary)
            .map(|id| id.0)
            .map_err(|e| format!("could not hash {}: {e}", binary.display()))?;
        let cache_dir = if self.cache_dir.is_absolute() {
            self.cache_dir.clone()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(&self.cache_dir)
        };
        Ok(cache_dir.join("dotnet-v1").join(sha))
    }

    /// Ensures the dnSpy project cache exists; returns its work folder.
    pub fn ensure_cache(&self, binary: &Path) -> Result<PathBuf, String> {
        self.ensure_cache_with_cancel(binary, &never_cancel)
    }

    pub fn ensure_cache_with_cancel(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<PathBuf, String> {
        check_cancel(cancel)?;
        let work = self.work_dir(binary)?;
        let cs = work.join("cs");
        if work.join("ready").is_file() && cs.is_dir() {
            self.count(false);
            return Ok(work);
        }
        let dnspy = self.dnspy.as_ref().ok_or_else(|| {
            "dnSpyEx console was not found in the payload; reinstall MakingRest or use the native Ghidra views".to_string()
        })?;
        if !dnspy.is_file() {
            return Err(format!(
                "dnSpyEx console was not found at {}; reinstall MakingRest",
                dnspy.display()
            ));
        }
        let lock = work.join("lock");
        if let Some(parent) = lock.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create cache {}: {e}", parent.display()))?;
        }
        let start = Instant::now();
        loop {
            check_cancel(cancel)?;
            match std::fs::create_dir(&lock) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if start.elapsed() > self.open_timeout {
                        return Err(format!(
                            "timed out waiting for the dnSpy cache lock at {}",
                            lock.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(format!("could not lock the dnSpy cache: {e}")),
            }
        }
        let _ = std::fs::remove_dir_all(&cs);
        let _ = std::fs::remove_file(work.join("ready"));
        let args = project_args(binary, &cs);
        let result = self.run_dnspy(
            dnspy,
            &args,
            &work.join("dnspy.log"),
            self.open_timeout,
            cancel,
        );
        let _ = std::fs::remove_dir(&lock);
        result?;
        if !cs.is_dir() {
            return Err(format!(
                "dnSpyEx finished but wrote no project folder at {}",
                cs.display()
            ));
        }
        std::fs::write(
            work.join("ready"),
            format!("cache_version={DOTNET_CACHE_VERSION}\n"),
        )
        .map_err(|e| format!("could not mark the dnSpy cache ready: {e}"))?;
        self.count(true);
        Ok(work)
    }

    pub fn index(&self, binary: &Path) -> Result<DotnetIndex, String> {
        self.index_with_cancel(binary, &never_cancel)
    }

    pub fn index_with_cancel(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<DotnetIndex, String> {
        let work = self.ensure_cache_with_cancel(binary, cancel)?;
        check_cancel(cancel)?;
        DotnetIndex::load(&work.join("cs"))
    }

    /// Fetches and caches `-t <type> -l <lang>` output, returning the text.
    pub fn type_output(
        &self,
        binary: &Path,
        type_name: &str,
        lang: &str,
    ) -> Result<String, String> {
        self.type_output_with_cancel(binary, type_name, lang, &never_cancel)
    }

    pub fn type_output_with_cancel(
        &self,
        binary: &Path,
        type_name: &str,
        lang: &str,
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        let work = self.ensure_cache_with_cancel(binary, cancel)?;
        let slug: String = type_name
            .chars()
            .map(|c| if is_ident_char(c) { c } else { '_' })
            .collect();
        let file = work
            .join("types")
            .join(format!("{slug}-{}.txt", lang.to_ascii_lowercase()));
        if file.is_file()
            && let Ok(text) = std::fs::read_to_string(&file)
            && !text.trim().is_empty()
        {
            self.count(false);
            return Ok(text);
        }
        let dnspy = self.dnspy.as_ref().ok_or_else(|| {
            "dnSpyEx console was not found in the payload; reinstall MakingRest".to_string()
        })?;
        let args = type_args(binary, type_name, Some(lang));
        let out = self.run_dnspy_capture(
            dnspy,
            &args,
            &work.join("dnspy.log"),
            self.call_timeout,
            cancel,
        )?;
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&file, &out);
        self.count(true);
        Ok(out)
    }

    fn run_dnspy(
        &self,
        dnspy: &Path,
        args: &[String],
        log_path: &Path,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        self.run_dnspy_capture(dnspy, args, log_path, timeout, cancel)
            .map(|_| ())
    }

    fn run_dnspy_capture(
        &self,
        dnspy: &Path,
        args: &[String],
        log_path: &Path,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        let mut cmd = Command::new(dnspy);
        cmd.args(args);
        let output = run_captured(&mut cmd, timeout, cancel, "dnSpyEx").map_err(|e| {
            if e.kind == ProcessErrorKind::Spawn {
                format!("{} ({})", e.message, dnspy.display())
            } else {
                e.message
            }
        })?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let log = format!(
            "args: {}\nexit: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            output.status.code(),
            stdout,
            stderr
        );
        let _ = std::fs::write(log_path, log);
        if !output.status.success() {
            return Err(format!(
                "dnSpyEx exited with {:?}; log: {}",
                output.status.code(),
                log_path.display()
            ));
        }
        Ok(stdout)
    }

    pub fn inspect_types(
        &self,
        binary: &Path,
        filter: Option<&str>,
        limit: usize,
    ) -> Result<Value, String> {
        self.inspect_types_with_cancel(binary, filter, limit, &never_cancel)
    }

    pub fn inspect_types_with_cancel(
        &self,
        binary: &Path,
        filter: Option<&str>,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let index = self.index_with_cancel(binary, cancel)?;
        Ok(index.types_json(filter, limit))
    }

    pub fn inspect_native(
        &self,
        binary: &Path,
        filter: Option<&str>,
        limit: usize,
    ) -> Result<Value, String> {
        self.inspect_native_with_cancel(binary, filter, limit, &never_cancel)
    }

    pub fn inspect_native_with_cancel(
        &self,
        binary: &Path,
        filter: Option<&str>,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let index = self.index_with_cancel(binary, cancel)?;
        Ok(index.native_json(filter, limit))
    }

    pub fn search_symbols(
        &self,
        binary: &Path,
        query: &str,
        limit: usize,
    ) -> Result<Vec<String>, String> {
        self.search_symbols_with_cancel(binary, query, limit, &never_cancel)
    }

    pub fn search_symbols_with_cancel(
        &self,
        binary: &Path,
        query: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<String>, String> {
        Ok(self
            .index_with_cancel(binary, cancel)?
            .symbols(query, limit))
    }

    pub fn search_procedures(
        &self,
        binary: &Path,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        self.search_procedures_with_cancel(binary, query, limit, &never_cancel)
    }

    pub fn search_procedures_with_cancel(
        &self,
        binary: &Path,
        query: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<Value>, String> {
        Ok(self
            .index_with_cancel(binary, cancel)?
            .procedures(query, limit))
    }

    pub fn decompile(&self, binary: &Path, function: &str, view: &str) -> Result<Value, String> {
        self.decompile_with_cancel(binary, function, view, &never_cancel)
    }

    pub fn decompile_with_cancel(
        &self,
        binary: &Path,
        function: &str,
        view: &str,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let work = self.ensure_cache_with_cancel(binary, cancel)?;
        check_cancel(cancel)?;
        let index = DotnetIndex::load(&work.join("cs"))?;
        let (ty, member) = index.find_method(function)?;
        let full = format!("{}.{}", ty.name, member.name);
        match view {
            "pseudocode" => {
                let source = index
                    .source_lines(ty, member)
                    .or_else(|| index.type_source(ty))
                    .ok_or_else(|| {
                        format!("could not read cached C# source for {full}; delete the binary's dnSpy cache and retry")
                    })?;
                Ok(json!({
                    "function": full,
                    "type": ty.name,
                    "signature": member.signature,
                    "pseudocode": source,
                }))
            }
            "assembly" => {
                let il = self.type_output_with_cancel(binary, &ty.name, "IL", cancel)?;
                let block = extract_il_method(&il, &member.name).unwrap_or(il);
                Ok(json!({
                    "function": full,
                    "type": ty.name,
                    "signature": member.signature,
                    "il": block,
                }))
            }
            "callers" => {
                let callers: Vec<Value> = index
                    .callers(ty, member)
                    .into_iter()
                    .map(|name| json!({"name": name, "source": "dnspy"}))
                    .collect();
                Ok(json!({
                    "function": full,
                    "type": ty.name,
                    "callers": callers,
                    "count": callers.len(),
                }))
            }
            "callees" => {
                let callees: Vec<Value> = index
                    .callees(ty, member)
                    .into_iter()
                    .map(|name| json!({"name": name, "source": "dnspy"}))
                    .collect();
                Ok(json!({
                    "function": full,
                    "type": ty.name,
                    "callees": callees,
                    "count": callees.len(),
                    "note": "calls read from cached C#; virtual and interface dispatch targets are not resolved",
                }))
            }
            other => Err(format!(
                "unknown view `{other}`; use pseudocode, assembly, callers, or callees"
            )),
        }
    }
}

/// Pulls one method's IL block out of dnSpy `-t <type> -l IL` output.
pub fn extract_il_method(text: &str, method: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_start();
        if line.contains(".method") && line.contains(method) && line.contains('(') {
            let mut braces = 0i32;
            let mut seen_open = false;
            let mut block = Vec::new();
            let mut j = i;
            while j < lines.len() {
                let l = lines[j];
                block.push(l);
                if l.contains('{') {
                    braces += 1;
                    seen_open = true;
                }
                if l.contains('}') {
                    braces -= 1;
                }
                if (seen_open && braces <= 0) || l.contains("end of method") {
                    break;
                }
                j += 1;
            }
            return Some(block.join("\n"));
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
using System;
using System.Runtime.InteropServices;

namespace Game.Core
{
    public enum Mode
    {
        Idle = 0,
        Combat = 1,
    }

    [StructLayout(LayoutKind.Sequential)]
    public class Player : Entity
    {
        public const int MaxHealth = 100;
        public int Health;
        public float X { get; set; }

        [DllImport("kernel32.dll", EntryPoint = "ReadProcessMemory")]
        public static extern bool ReadMemory(IntPtr handle);

        public void TakeDamage(int amount)
        {
            Health -= amount;
            UpdateHud(Health);
        }

        private void UpdateHud(int value)
        {
            Console.WriteLine(value);
        }
    }
}
"#;

    #[test]
    fn console_arguments_are_pinned() {
        let project = project_args(Path::new("game.dll"), Path::new("cache/cs"));
        assert_eq!(project[0], "game.dll");
        assert!(project.iter().any(|a| a == "-o"));
        assert!(project.iter().any(|a| a == "cache/cs"));
        for flag in ["--no-resources", "--no-baml", "--no-sln"] {
            assert!(project.iter().any(|a| a == flag), "{flag}");
        }
        assert!(project.iter().any(|a| a == "--spaces"));
        let spaces = project.iter().position(|a| a == "--spaces").unwrap();
        assert_eq!(project[spaces + 1], "4");
        let il = type_args(Path::new("game.dll"), "Game.Core.Player", Some("IL"));
        assert!(il.iter().any(|a| a == "-t"));
        assert!(il.iter().any(|a| a == "Game.Core.Player"));
        assert!(il.iter().any(|a| a == "-l"));
        assert!(il.iter().any(|a| a == "IL"));
    }

    #[test]
    fn the_csharp_parser_reads_types_members_enums_and_pinvoke() {
        let types = parse_cs(Path::new("sample.cs"), SAMPLE);
        assert_eq!(types.len(), 2, "{types:#?}");
        let en = &types[0];
        assert_eq!(en.kind, "enum");
        assert_eq!(en.name, "Game.Core.Mode");
        assert_eq!(en.members.len(), 2);
        assert_eq!(en.members[1].name, "Combat");
        assert_eq!(en.members[1].value.as_deref(), Some("1"));

        let player = &types[1];
        assert_eq!(player.name, "Game.Core.Player");
        assert_eq!(player.bases, vec!["Entity"]);
        assert!(player.attrs.iter().any(|a| a.contains("StructLayout")));
        let member = |name: &str| player.members.iter().find(|m| m.name == name).unwrap();
        assert_eq!(member("MaxHealth").kind, "const");
        assert_eq!(member("MaxHealth").value.as_deref(), Some("100"));
        assert_eq!(member("Health").kind, "field");
        assert_eq!(member("X").kind, "property");
        let read = member("ReadMemory");
        assert_eq!(read.kind, "method");
        assert_eq!(read.dll.as_deref(), Some("kernel32.dll"));
        assert_eq!(read.entry_point.as_deref(), Some("ReadProcessMemory"));
        let take = member("TakeDamage");
        assert_eq!(take.kind, "method");
        assert!(take.end_line > take.start_line);
        assert!(
            take.signature.contains("TakeDamage(int amount)"),
            "{}",
            take.signature
        );
        let update = member("UpdateHud");
        assert!(update.end_line > update.start_line);
    }

    #[test]
    fn cached_index_serves_types_native_symbols_and_decompile() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("game.dll");
        std::fs::write(&binary, b"not really a PE").unwrap();
        let sha = BinaryId::of_file(&binary).unwrap().0;
        let work = dir.path().join("dotnet-v1").join(&sha);
        std::fs::create_dir_all(work.join("cs")).unwrap();
        std::fs::write(work.join("cs").join("Sample.cs"), SAMPLE).unwrap();
        std::fs::write(work.join("ready"), "cache_version=1\n").unwrap();
        let analysis = DotnetAnalysis::new(None, dir.path(), Duration::from_secs(5));
        let types = analysis.inspect_types(&binary, Some("player"), 10).unwrap();
        assert_eq!(types["types"][0]["name"], "Game.Core.Player");
        let native = analysis.inspect_native(&binary, None, 10).unwrap();
        assert_eq!(native["native"][0]["method"], "ReadMemory");
        assert_eq!(native["native"][0]["dll"], "kernel32.dll");
        assert_eq!(native["structs"][0]["type"], "Game.Core.Player");
        let symbols = analysis.search_symbols(&binary, "Take", 10).unwrap();
        assert!(symbols.iter().any(|s| s.contains("TakeDamage")));
        let pseudo = analysis
            .decompile(&binary, "Game.Core.Player.TakeDamage", "pseudocode")
            .unwrap();
        assert!(
            pseudo["pseudocode"]
                .as_str()
                .unwrap()
                .contains("Health -= amount")
        );
        let callers = analysis.decompile(&binary, "UpdateHud", "callers").unwrap();
        assert_eq!(callers["callers"][0]["name"], "Game.Core.Player.TakeDamage");
        let callees = analysis
            .decompile(&binary, "TakeDamage", "callees")
            .unwrap();
        let names = callees["callees"].to_string();
        assert!(names.contains("UpdateHud"), "{names}");
        // The cache is reused, not rebuilt.
        assert!(analysis.counters().cache_hits >= 6);
        // IL needs dnSpy; without it the error is clear.
        let err = analysis
            .decompile(&binary, "TakeDamage", "assembly")
            .unwrap_err();
        assert!(err.contains("dnSpyEx"), "{err}");
    }

    #[test]
    fn il_blocks_are_extracted_by_method_name() {
        let il = ".method public hidebysig instance void TakeDamage(int32 amount) cil managed\n{\n  ret\n}\n.method private void Other() cil managed\n{\n  ret\n}\n";
        let block = extract_il_method(il, "TakeDamage").unwrap();
        assert!(block.contains("TakeDamage"));
        assert!(!block.contains("Other"));
    }
}
