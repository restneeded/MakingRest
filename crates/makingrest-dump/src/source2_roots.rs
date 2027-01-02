//! Reads the global roots of a Source 2 game (`offsets.json` or `offsets.hpp`), as cs2-dumper
//! writes them, into the semantic graph of the artifact registry. Nothing is stored here.
//!
//! The format is that of <https://github.com/a2x/cs2-dumper>, read here as of commit 1ad41d1
//! (`src/output/offsets.rs` and `src/analysis/offsets.rs`). Neither file has a version, and
//! neither names the build or the hash of a module.
//!
//! A file has the roots of several modules, but an artifact is of one binary. So only those of
//! the module that the importer names are in the graph. The others are still checked, and listed
//! by name.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `source2_roots` | `roots` | `format`, `file_bytes`, `generated_at`, `module_count`, `other_modules`, `global_count`, `member_count` |
//! | `module` | `module:NAME` | |
//! | `global` | `MODULE/global:NAME` | `module`, `rva`, `symbol` |
//! | `global_member` | `MODULE/member:NAME` | `module`, `offset`, `symbol`, `global` |
//!
//! cs2-dumper lists offsets inside of an object next to the roots, and only the name tells them
//! apart: `dwSensitivity_sensitivity` is in what `dwSensitivity` is of. Such a number is never
//! given as an RVA.
//!
//! # Edges
//!
//! `contains` goes from the file to the module, from that to its globals, and from those to their
//! members. A member whose global the dumper did not find is in the module, with a diagnostic.
//!
//! # Left out
//!
//! The buttons, interfaces, and schemas that cs2-dumper writes into other files. Those are
//! refused, since their names mean something else.

use crate::registry::{DiagnosticCode, Diagnostics, Projection, escaped};
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

const ROOTS_KEY: &str = "roots";

/// The largest file that is read. A real one has a few KiB.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_MODULES: usize = 64;
/// How many offsets all modules can have together.
pub const MAX_OFFSETS: usize = 10_000;
const MAX_NAME_BYTES: usize = 128;
/// An image is smaller than this, so what is not cannot be relative to one.
const MAX_IMAGE_BYTES: u64 = 1 << 31;
/// An object that is larger than this is not likely.
const MAX_LIKELY_MEMBER: u32 = 1024 * 1024;
/// How much of a file is looked at to tell what it is.
const DETECT_BYTES: usize = 4096;

const BANNER: &str = "// Generated using https://github.com/a2x/cs2-dumper";
const NAMESPACE: &str = "cs2_dumper";

/// What a file has of one module.
#[derive(Debug, Clone, PartialEq)]
pub struct RootsFile {
    /// Whether it says that cs2-dumper made it. Only the header does.
    pub is_cs2_dumper: bool,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "source2-roots".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin as one of the two files does: the JSON with a module that has a name
/// like `dwEntityList`, the header with its namespaces.
pub fn is_source2_roots(bytes: &[u8]) -> bool {
    let start = &bytes[..bytes.len().min(DETECT_BYTES)];
    module_start(start).is_some_and(|rest| rest.starts_with(b"dw")) || is_roots_header(start)
}

/// Whether a file of this name is likely one, whatever is in it.
pub fn is_source2_roots_name(name: &str) -> bool {
    ["offsets.json", "offsets.hpp"]
        .iter()
        .any(|one| name.eq_ignore_ascii_case(one))
}

/// What follows the quote that opens the first name in the first module of a JSON of cs2-dumper.
pub(crate) fn module_start(start: &[u8]) -> Option<&[u8]> {
    let after = |from: &'_ [u8], sign: u8| -> Option<usize> {
        let rest = from.trim_ascii_start().strip_prefix(&[sign])?;
        Some(from.len() - rest.len())
    };
    let rest = &start[after(start, b'{')?..];
    let rest = &rest[after(rest, b'"')?..];
    let end = rest.iter().position(|&b| b == b'"')?;
    is_module(std::str::from_utf8(&rest[..end]).ok()?).then_some(())?;
    let rest = &rest[end + 1..];
    let rest = &rest[after(rest, b':')?..];
    let rest = &rest[after(rest, b'{')?..];
    Some(&rest[after(rest, b'"')?..])
}

fn is_roots_header(start: &[u8]) -> bool {
    let text = match std::str::from_utf8(start) {
        Ok(text) => text,
        // The end can be in the middle of a character.
        Err(error) => std::str::from_utf8(&start[..error.valid_up_to()]).unwrap_or_default(),
    };
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with('#'));
    lines.next().and_then(opened) == Some(NAMESPACE)
        && lines.next().and_then(opened) == Some("offsets")
}

/// Makes the graph of what a file has of `module`, whose name can differ in case. The same
/// arguments always give the same one. What is damaged, incomplete, or contradicts itself is
/// refused as a whole, also when it is of another module.
pub fn parse(bytes: &[u8], module: &str) -> WbResult<RootsFile> {
    let contents = read(bytes).map_err(Refused::failure)?;
    let found = contents
        .modules
        .iter()
        .find(|one| one.name.eq_ignore_ascii_case(module));
    let Some(found) = found else {
        return Err(TypedFailure::new(
            "ArtifactModuleConflict",
            "the file has no roots of the module given",
            "pass the file name of a module that the file lists, such as client.dll, with its SHA-256",
        ));
    };
    if found.offsets.is_empty() {
        return Err(Refused::Malformed("it has no roots of the module given").failure());
    }
    let graph = graph(&contents, found, bytes.len());
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(RootsFile {
        is_cs2_dumper: contents.is_cs2_dumper,
        graph,
    })
}

/// Why a file is refused. It does not repeat the file, which is untrusted.
#[derive(Debug, Clone, Copy)]
enum Refused {
    Malformed(&'static str),
    /// The line of the header, or of the JSON, that is wrong.
    Line(usize, &'static str),
    Contradiction(&'static str),
    Absolute,
    TooLarge(&'static str, usize),
    Unsupported(&'static str),
}

impl Refused {
    fn failure(self) -> TypedFailure {
        let invalid = |why: String| {
            TypedFailure::new(
                "Source2RootsInvalid",
                why,
                "pass the whole offsets.json or offsets.hpp of a cs2-dumper run that did not fail",
            )
        };
        match self {
            Self::Malformed(why) => invalid(why.into()),
            Self::Line(line, why) => invalid(format!("{why}, in line {line}")),
            Self::Contradiction(why) => TypedFailure::new(
                "Source2RootsContradictory",
                why,
                "make the file again with an unchanged cs2-dumper",
            ),
            Self::Absolute => TypedFailure::new(
                "Source2RootsAbsolute",
                "a root is too large to be relative to a module, so it is an address in a process",
                "make the file with offsets from the base of each module, as cs2-dumper does",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "Source2RootsTooLarge",
                format!("the file has more {what} than the limit of {limit}"),
                "pass the offsets.json or offsets.hpp as cs2-dumper wrote it",
            ),
            Self::Unsupported(what) => TypedFailure::new(
                "Source2RootsUnsupported",
                format!("{what} is not supported"),
                "pass the offsets.json or offsets.hpp of cs2-dumper as of commit 1ad41d1",
            ),
        }
    }
}

type Found<T> = Result<T, Refused>;

// Reading a file.

#[derive(Default)]
struct Contents {
    format: &'static str,
    is_cs2_dumper: bool,
    generated_at: Option<String>,
    modules: Vec<Module>,
}

struct Module {
    name: String,
    offsets: Vec<Offset>,
}

struct Offset {
    name: String,
    value: u32,
}

impl Offset {
    /// The global that this is a member of, if it is one.
    fn global(&self) -> Option<&str> {
        self.name.split_once('_').map(|(global, _)| global)
    }
}

fn read(bytes: &[u8]) -> Found<Contents> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(Refused::TooLarge("bytes", MAX_FILE_BYTES));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Refused::Malformed("it is not UTF-8"))?;
    let found = if text.trim_start().starts_with('{') {
        read_json(text)?
    } else {
        read_header(text)?
    };
    check(&found.modules)?;
    Ok(found)
}

/// Fails if anything is there twice, or there is too much or nothing of it.
fn check(modules: &[Module]) -> Found<()> {
    if modules.is_empty() {
        return Err(Refused::Malformed("it has no modules"));
    }
    if modules.len() > MAX_MODULES {
        return Err(Refused::TooLarge("modules", MAX_MODULES));
    }
    if modules.iter().map(|one| one.offsets.len()).sum::<usize>() > MAX_OFFSETS {
        return Err(Refused::TooLarge("offsets", MAX_OFFSETS));
    }
    let mut names = HashSet::new();
    for module in modules {
        // Windows does not tell such names apart.
        if !names.insert(module.name.to_ascii_lowercase()) {
            return Err(Refused::Contradiction("a module is there twice"));
        }
        let mut names = HashSet::new();
        if !module.offsets.iter().all(|one| names.insert(&one.name)) {
            return Err(Refused::Contradiction(
                "a name is there twice in one module",
            ));
        }
    }
    Ok(())
}

/// Whether this can be the file name of a module.
pub(crate) fn is_module(name: &str) -> bool {
    let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    name.len() <= MAX_NAME_BYTES
        && name.chars().all(is_part)
        && name
            .rsplit_once('.')
            .is_some_and(|(stem, end)| !stem.is_empty() && matches!(end, "dll" | "exe" | "so"))
}

/// An offset of either file. `None` is a number that no `u64` can hold, or not one at all.
fn offset(name: &str, value: Option<u64>) -> Found<Offset> {
    if name.len() > MAX_NAME_BYTES {
        return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
    }
    // Every root has this prefix. Buttons, interfaces, and schemas do not.
    let rest = name.strip_prefix("dw").unwrap_or_default();
    if !rest.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err(Refused::Unsupported("a name that is not like dwEntityList"));
    }
    if !rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || rest.ends_with('_') {
        return Err(Refused::Malformed("a name is not one of C++"));
    }
    let value = value.ok_or(Refused::Malformed(
        "an offset is not a whole number of 0 or more",
    ))?;
    if value >= MAX_IMAGE_BYTES {
        return Err(Refused::Absolute);
    }
    let out = Offset {
        name: name.into(),
        value: u32::try_from(value).map_err(|_| Refused::Absolute)?,
    };
    if out.value == 0 && out.global().is_none() {
        return Err(Refused::Malformed(
            "a root is at 0, where the header of its module is",
        ));
    }
    Ok(out)
}

/// The entries of a JSON object in their order, with those that are there twice.
struct Entries<T>(Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entries<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Reader<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Reader<T> {
            type Value = Entries<T>;

            fn expecting(&self, out: &mut fmt::Formatter) -> fmt::Result {
                out.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = from.next_entry()? {
                    out.push(entry);
                }
                Ok(Entries(out))
            }
        }

        from.deserialize_map(Reader(PhantomData))
    }
}

fn read_json(text: &str) -> Found<Contents> {
    let root: Entries<Entries<Value>> = serde_json::from_str(text).map_err(|error| {
        let why = if error.is_data() {
            "it is not an object of modules with an object of offsets each"
        } else {
            "it is not JSON or ends too early"
        };
        Refused::Line(error.line(), why)
    })?;
    let mut out = Contents {
        format: "json",
        ..Contents::default()
    };
    for (name, offsets) in root.0 {
        if !is_module(&name) {
            return Err(Refused::Malformed("a module has no file name of one"));
        }
        let offsets = offsets.0.iter();
        let offsets = offsets.map(|(name, value)| offset(name, value.as_u64()));
        out.modules.push(Module {
            name,
            offsets: offsets.collect::<Found<_>>()?,
        });
    }
    Ok(out)
}

/// The name of the namespace that a line opens.
fn opened(line: &str) -> Option<&str> {
    let name = line.strip_prefix("namespace ")?.strip_suffix('{')?.trim();
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (!name.is_empty() && name.chars().all(is_name)).then_some(name)
}

/// A name without the signs that cs2-dumper replaces or adds to make a namespace of a module.
fn bare(name: &str) -> String {
    let kept = name.chars().filter(char::is_ascii_alphanumeric);
    kept.map(|c| c.to_ascii_lowercase()).collect()
}

/// Reads only the lines that cs2-dumper writes, not C++ in general.
fn read_header(text: &str) -> Found<Contents> {
    let mut out = Contents {
        format: "hpp",
        ..Contents::default()
    };
    let mut depth = 0;
    let mut is_done = false;
    // What the comment before a namespace says, which has the name as it is.
    let mut module = None;
    for (number, line) in (1..).zip(text.lines().map(str::trim)) {
        let wrong = |why| Err(Refused::Line(number, why));
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix("//") {
            if number == 1 {
                out.is_cs2_dumper = line == BANNER;
            } else if number == 2 && out.is_cs2_dumper {
                let time = comment.trim();
                let is_time = |c: char| c.is_ascii_alphanumeric() || " -:.+".contains(c);
                let is_time = (1..=64).contains(&time.len()) && time.chars().all(is_time);
                out.generated_at = is_time.then(|| time.into());
            } else if let Some(name) = comment.trim().strip_prefix("Module:") {
                if depth != 2 || module.is_some() {
                    return wrong("a module is named where none begins");
                }
                let name = name.trim();
                if !is_module(name) {
                    return wrong("a module has no file name of one");
                }
                module = Some(name.to_string());
            }
            continue;
        }
        if depth == 0 && !is_done && (line == "#pragma once" || line.starts_with("#include <")) {
            continue;
        }
        if is_done {
            return wrong("there is more after the end");
        }
        if let Some(name) = opened(line) {
            match depth {
                0 if name == NAMESPACE => {}
                1 if name == "offsets" => {}
                1 => return Err(Refused::Unsupported("a header of anything but offsets")),
                2 => {
                    let Some(module) = module.take() else {
                        return wrong("a namespace does not say which module it is of");
                    };
                    if bare(&module) != bare(name) {
                        return Err(Refused::Contradiction(
                            "a namespace is of another module than the comment before it says",
                        ));
                    }
                    out.modules.push(Module {
                        name: module,
                        offsets: Vec::new(),
                    });
                }
                _ => return wrong("a namespace is not where one should be"),
            }
            depth += 1;
        } else if line == "}" && depth > 0 && module.is_none() {
            depth -= 1;
            is_done = depth == 0;
        } else if let (3, Some(last)) = (depth, out.modules.last_mut()) {
            let Some((name, value)) = constant(line) else {
                return wrong("it is not an offset as cs2-dumper writes one");
            };
            last.offsets.push(offset(name, value)?);
        } else {
            return wrong("it is not a line that cs2-dumper writes");
        }
    }
    if !is_done {
        return Err(Refused::Malformed("it ends too early"));
    }
    Ok(out)
}

/// The name and number of a line such as `constexpr std::ptrdiff_t dwEntityList = 0x10;`.
fn constant(line: &str) -> Option<(&str, Option<u64>)> {
    let line = line.strip_prefix("constexpr std::ptrdiff_t ")?;
    let (name, value) = line.strip_suffix(';')?.split_once(" = ")?;
    let digits = value.strip_prefix("0x")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Only one that is too large fails here, and no such number is relative to a module.
    let value = u64::from_str_radix(digits, 16).unwrap_or(u64::MAX);
    Some((name, Some(value)))
}

// The graph.

fn graph(contents: &Contents, module: &Module, file_bytes: usize) -> Projection {
    let mut out = Projection::default();
    let mut diagnostics = Diagnostics::default();
    let module_key = format!("module:{}", escaped(&module.name));
    let is_other = |one: &&Module| one.name != module.name;
    let others: Vec<&str> = contents
        .modules
        .iter()
        .filter(is_other)
        .map(|one| &*one.name)
        .collect();
    let globals: HashMap<&str, String> = module
        .offsets
        .iter()
        .filter(|one| one.global().is_none())
        .map(|one| (&*one.name, format!("{module_key}/global:{}", one.name)))
        .collect();

    let mut properties = json!({
        "format": contents.format,
        "file_bytes": file_bytes,
        "module_count": contents.modules.len(),
        "other_modules": others,
        "global_count": globals.len(),
        "member_count": module.offsets.len() - globals.len(),
    });
    if let Some(time) = &contents.generated_at {
        properties["generated_at"] = json!(time);
    }
    node(&mut out, ROOTS_KEY, "source2_roots", "", properties);
    node(&mut out, &module_key, "module", &module.name, json!({}));
    edge(&mut out, ROOTS_KEY, &module_key, 0);
    diagnostics.add(
        Code::NoBinaryIdentity,
        ROOTS_KEY.into(),
        "the file names its modules but has the hash of none, so only the importer does",
    );
    if !others.is_empty() {
        diagnostics.add(
            Code::ModulesOmitted,
            ROOTS_KEY.into(),
            format!(
                "the roots of {} other modules are not in the graph; import the file again for each",
                others.len()
            ),
        );
    }

    for (order, one) in module.offsets.iter().enumerate() {
        let Some(global) = one.global() else {
            let key = &globals[&*one.name];
            let properties = json!({
                "module": module.name,
                "rva": one.value,
                "symbol": one.name,
            });
            node(&mut out, key, "global", &one.name, properties);
            edge(&mut out, &module_key, key, order);
            continue;
        };
        let key = format!("{module_key}/member:{}", one.name);
        let properties = json!({
            "module": module.name,
            "offset": one.value,
            "symbol": one.name,
            "global": global,
        });
        node(&mut out, &key, "global_member", &one.name, properties);
        let owner = globals.get(global);
        edge(&mut out, owner.unwrap_or(&module_key), &key, order);
        if owner.is_none() {
            diagnostics.add(
                Code::MissingGlobal,
                key.clone(),
                "the file does not have the global that this is a member of",
            );
        }
        if one.value > MAX_LIKELY_MEMBER {
            diagnostics.add(
                Code::UnlikelyOffset,
                key,
                "the offset is larger than an object is likely to be, so the dumper may have found something else",
            );
        }
    }
    out.diagnostics = diagnostics.finish();
    out
}

pub(crate) fn node(out: &mut Projection, key: &str, class: &str, name: &str, properties: Value) {
    let properties = match properties {
        Value::Object(properties) => properties.into_iter().collect(),
        _ => Default::default(),
    };
    out.nodes.push(Node {
        key: key.into(),
        class: class.into(),
        name: name.into(),
        transforms: Vec::new(),
        properties,
    });
}

pub(crate) fn edge(out: &mut Projection, from: &str, to: &str, ordinal: usize) {
    out.edges.push(Edge {
        from: from.into(),
        kind: "contains".into(),
        to: to.into(),
        ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    ModulesOmitted,
    MissingGlobal,
    UnlikelyOffset,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::ModulesOmitted => "modules_omitted",
            Self::MissingGlobal => "missing_global",
            Self::UnlikelyOffset => "unlikely_offset",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoBinaryIdentity | Self::ModulesOmitted => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
