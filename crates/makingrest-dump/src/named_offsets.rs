//! Reads a plain list of named numbers, such as the INI or text file that many small dumpers
//! write, into the semantic graph of the artifact registry. Nothing is stored here.
//!
//! Such a file says neither what its numbers are nor of which module. So the importer has to say
//! both, and nothing is guessed: all numbers of a file are RVAs, or all are offsets inside of an
//! object.
//!
//! # Lines
//!
//! - `[Section]`, whose name can have single spaces.
//! - `name = value`, `name: value`, or `name value`. A name is like `m_iHealth`,
//!   `C_Player::m_iHealth`, or `local-player.health`.
//! - A comment after `;`, `#`, or `//`, at the start of a line or after a space.
//!
//! A value is decimal, or hexadecimal with `0x`. One like `00401000` is refused, since it is
//! likely hexadecimal without saying so. Any other line refuses the whole file.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `named_offsets` | `offsets` | `file_bytes`, `offset_mode`, `section_count`, `entry_count` |
//! | `module` | `module:NAME` | |
//! | `section` | `MODULE/section:NAME` | `entry_count` |
//! | `global` | `SECTION/global:NAME` | `module`, `rva`, `symbol`, `section` |
//! | `global_member` | `SECTION/member:NAME` | `module`, `offset`, `symbol`, `section` |
//!
//! What is before the first section is in the module itself, and has no `section`. `contains` goes
//! from the file to the module, from that to its sections, and from each to its entries.

use crate::registry::{DiagnosticCode, Diagnostics, Projection, escaped};
use crate::source2_roots::{edge, node};
use makingrest_bindb::registry::{self, Adapter, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::json;
use std::collections::HashSet;

const ROOT_KEY: &str = "offsets";

/// The largest file that is read.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// How many sections and entries a file can have together.
pub const MAX_ENTRIES: usize = 200_000;
pub const MAX_NAME_BYTES: usize = 128;
/// An image is smaller than this, so what is not cannot be relative to one. No object is as large
/// either.
const MAX_IMAGE_BYTES: u64 = 1 << 31;
/// An object that is larger than this is not likely.
const MAX_LIKELY_MEMBER: u32 = 1024 * 1024;

/// What all numbers of a file are. Only the importer knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetMode {
    /// From the base of the module.
    Rva,
    /// From the start of an object.
    Offset,
}

impl OffsetMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rva => "rva",
            Self::Offset => "offset",
        }
    }
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "named-offsets".into(),
        version: "1".into(),
    }
}

/// Makes the graph of a file whose numbers are all of `module` and what `mode` says. The same
/// arguments always give the same one. A file with any line that is not understood is refused as a
/// whole.
pub fn parse(bytes: &[u8], module: &str, mode: OffsetMode) -> WbResult<Projection> {
    if module.trim().is_empty() || module.contains(['/', '\\']) {
        return Err(TypedFailure::invalid_argument(
            "the module is not a file name",
            "pass the file name of the module without its folder, such as Game.exe",
        ));
    }
    let sections = read(bytes, mode).map_err(Refused::failure)?;
    let graph = graph(&sections, module, bytes.len(), mode);
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(graph)
}

/// Why a file is refused. It does not repeat the file, which is untrusted.
#[derive(Debug, Clone, Copy)]
enum Refused {
    Malformed(&'static str),
    /// The line that is wrong.
    Line(usize, &'static str),
    Duplicate(usize, &'static str),
    Absolute(usize),
    Overflow(usize),
    TooLarge(&'static str, usize),
}

impl Refused {
    fn failure(self) -> TypedFailure {
        let invalid = |why: String| {
            TypedFailure::new(
                "NamedOffsetsInvalid",
                why,
                "pass a file with only [sections], comments, and lines like name = 0x10",
            )
        };
        match self {
            Self::Malformed(why) => invalid(why.into()),
            Self::Line(line, why) => invalid(format!("{why}, in line {line}")),
            Self::Duplicate(line, what) => TypedFailure::new(
                "NamedOffsetsContradictory",
                format!("{what}, in line {line}"),
                "keep one of them, or put each into its own section",
            ),
            Self::Absolute(line) => TypedFailure::new(
                "NamedOffsetsAbsolute",
                format!(
                    "a value is too large to be relative to a module, so it is an address in a process, in line {line}"
                ),
                "subtract the base of the module from each address",
            ),
            Self::Overflow(line) => TypedFailure::new(
                "NamedOffsetsOverflow",
                format!("a value is too large to be an offset in an object, in line {line}"),
                "pass a file with only offsets from the start of an object",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "NamedOffsetsTooLarge",
                format!("the file has more {what} than the limit of {limit}"),
                "split the file, and import each part",
            ),
        }
    }
}

type Found<T> = Result<T, Refused>;

// Reading a file.

/// The entries of a section. Those before the first one have no name.
#[derive(Default)]
struct Section<'t> {
    name: Option<&'t str>,
    entries: Vec<(&'t str, u32)>,
}

fn read(bytes: &[u8], mode: OffsetMode) -> Found<Vec<Section<'_>>> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(Refused::TooLarge("bytes", MAX_FILE_BYTES));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Refused::Malformed("it is not UTF-8"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    let mut out = vec![Section::default()];
    let mut section_names = HashSet::new();
    // Of the section that is being read.
    let mut names = HashSet::new();
    let mut count = 0;
    for (number, line) in (1..).zip(text.lines()) {
        let line = without_comment(line).trim();
        if line.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_ENTRIES {
            return Err(Refused::TooLarge("sections and entries", MAX_ENTRIES));
        }
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest.strip_suffix(']').map(str::trim);
            let Some(name) = name.filter(|name| name.split(' ').all(is_name)) else {
                return Err(Refused::Line(number, "it is not a section with a name"));
            };
            check_length(name)?;
            if !section_names.insert(name) {
                return Err(Refused::Duplicate(number, "a section is there twice"));
            }
            names.clear();
            out.push(Section {
                name: Some(name),
                entries: Vec::new(),
            });
            continue;
        }
        let (name, value) = assignment(line)
            .filter(|(name, _)| is_name(name))
            .ok_or(Refused::Line(number, "it is not a name with one value"))?;
        check_length(name)?;
        let value = value_of(value, number, mode)?;
        if !names.insert(name) {
            return Err(Refused::Duplicate(
                number,
                "a name is there twice in one section",
            ));
        }
        if let Some(last) = out.last_mut() {
            last.entries.push((name, value));
        }
    }
    if out.iter().all(|one| one.entries.is_empty()) {
        return Err(Refused::Malformed("it has no named values"));
    }
    Ok(out)
}

/// The line up to a comment. One that is not at the start needs a space before it, so that
/// `0x10;0x20` is not read as `0x10`.
fn without_comment(line: &str) -> &str {
    let is_start = |at: usize| {
        let (before, rest) = line.split_at(at);
        (rest.starts_with([';', '#']) || rest.starts_with("//"))
            && (before.is_empty() || before.ends_with(char::is_whitespace))
    };
    let end = line
        .char_indices()
        .map(|(at, _)| at)
        .find(|&at| is_start(at));
    &line[..end.unwrap_or(line.len())]
}

/// The two sides of the first `=`, or else of the first `:` that is not in a `::`, or else of the
/// first space.
fn assignment(line: &str) -> Option<(&str, &str)> {
    let colon = || {
        let bytes = line.as_bytes();
        (0..bytes.len()).find(|&at| {
            bytes[at] == b':'
                && bytes.get(at + 1) != Some(&b':')
                && (at == 0 || bytes[at - 1] != b':')
        })
    };
    let (name, value) = match line.find('=').or_else(colon) {
        Some(at) => (&line[..at], &line[at + 1..]),
        None => line.split_once(char::is_whitespace)?,
    };
    Some((name.trim(), value.trim()))
}

/// Whether this is like `m_iHealth`, `C_Player::m_iHealth`, or `local-player.health`.
fn is_name(name: &str) -> bool {
    let is_part = |part: &str| {
        let is_word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$');
        let bytes = part.as_bytes();
        bytes
            .first()
            .is_some_and(|b| is_word(b) && !b.is_ascii_digit())
            && bytes.last().is_some_and(is_word)
            && bytes.iter().all(|b| is_word(b) || matches!(b, b'.' | b'-'))
    };
    name.split("::").all(is_part)
}

fn check_length(name: &str) -> Found<()> {
    if name.len() > MAX_NAME_BYTES {
        return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
    }
    Ok(())
}

fn value_of(text: &str, line: usize, mode: OffsetMode) -> Found<u32> {
    if text.starts_with('-') {
        return Err(Refused::Line(line, "a value is negative"));
    }
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let (digits, radix) = hex.map_or((text, 10), |digits| (digits, 16));
    // `from_str_radix` also takes a sign.
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return Err(Refused::Line(
            line,
            "a value is neither decimal nor hexadecimal with 0x",
        ));
    }
    if radix == 10 && digits.len() > 1 && digits.starts_with('0') {
        return Err(Refused::Line(
            line,
            "a value begins with 0, so it is not clear whether it is hexadecimal",
        ));
    }
    // Only one that is too large fails here.
    let value = u64::from_str_radix(digits, radix).unwrap_or(u64::MAX);
    let too_large = match mode {
        OffsetMode::Rva => Refused::Absolute(line),
        OffsetMode::Offset => Refused::Overflow(line),
    };
    if value >= MAX_IMAGE_BYTES {
        return Err(too_large);
    }
    // Dumpers write this for what they did not find.
    if value == 0 && mode == OffsetMode::Rva {
        return Err(Refused::Line(
            line,
            "an RVA is 0, where the header of the module is",
        ));
    }
    u32::try_from(value).map_err(|_| too_large)
}

// The graph.

fn graph(sections: &[Section], module: &str, file_bytes: usize, mode: OffsetMode) -> Projection {
    let mut out = Projection::default();
    let mut diagnostics = Diagnostics::default();
    let module_key = format!("module:{}", escaped(module));
    let properties = json!({
        "file_bytes": file_bytes,
        "offset_mode": mode.as_str(),
        "section_count": sections.iter().filter(|one| one.name.is_some()).count(),
        "entry_count": sections.iter().map(|one| one.entries.len()).sum::<usize>(),
    });
    node(&mut out, ROOT_KEY, "named_offsets", "", properties);
    node(&mut out, &module_key, "module", module, json!({}));
    edge(&mut out, ROOT_KEY, &module_key, 0);
    diagnostics.add(
        Code::NoBinaryIdentity,
        ROOT_KEY.into(),
        "the file does not say which module it is of, so only the importer does",
    );
    diagnostics.add(
        Code::OffsetModeGiven,
        ROOT_KEY.into(),
        "the file does not say what its values are, so only the importer does",
    );

    let (class, kind, number) = match mode {
        OffsetMode::Rva => ("global", "global", "rva"),
        OffsetMode::Offset => ("global_member", "member", "offset"),
    };
    // Where the next section or entry of the module is.
    let mut in_module = 0;
    for section in sections {
        let mut owner = module_key.clone();
        if let Some(name) = section.name {
            owner = format!("{module_key}/section:{}", escaped(name));
            let properties = json!({"entry_count": section.entries.len()});
            node(&mut out, &owner, "section", name, properties);
            edge(&mut out, &module_key, &owner, in_module);
            in_module += 1;
            if section.entries.is_empty() {
                diagnostics.add(
                    Code::EmptySection,
                    owner.clone(),
                    "the section has no values, so the file may be incomplete",
                );
            }
        } else {
            in_module += section.entries.len();
        }
        for (order, &(name, value)) in section.entries.iter().enumerate() {
            let key = format!("{owner}/{kind}:{}", escaped(name));
            let mut properties = json!({"module": module, "symbol": name});
            properties[number] = json!(value);
            if let Some(section) = section.name {
                properties["section"] = json!(section);
            }
            node(&mut out, &key, class, name, properties);
            edge(&mut out, &owner, &key, order);
            if mode == OffsetMode::Offset && value > MAX_LIKELY_MEMBER {
                diagnostics.add(
                    Code::UnlikelyOffset,
                    key,
                    "the offset is larger than an object is likely to be, so it may be an RVA",
                );
            }
        }
    }
    out.diagnostics = diagnostics.finish();
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    OffsetModeGiven,
    EmptySection,
    UnlikelyOffset,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::OffsetModeGiven => "offset_mode_given",
            Self::EmptySection => "empty_section",
            Self::UnlikelyOffset => "unlikely_offset",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoBinaryIdentity | Self::OffsetModeGiven => Severity::Info,
            Self::EmptySection | Self::UnlikelyOffset => Severity::Warning,
        }
    }
}
