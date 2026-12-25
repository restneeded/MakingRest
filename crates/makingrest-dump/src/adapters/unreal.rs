//! Unreal adapter for Zircon/UE4SS/Dumper-7 JSON or SDK text. The normalized JSON shape
//! is accepted directly; SDK headers are parsed for class/field comments:
//! `float Health; // 0x0290(0x0004)(Edit)` from Dumper-7 and
//! `float Health; // 0x0290 (size: 0x4)` from UE4SS.

use crate::adapters::generic::{hex_prefix, split_comment, type_size};
use crate::adapters::mono::nested_name;
use crate::model::{Class, EngineModel, EnumDef, Field};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};

/// What an open brace belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Block {
    /// The body of the class at this index of the model.
    Class(usize),
    /// The body of the enum at this index of the model.
    Enum(usize),
    /// A namespace, function, or initializer.
    Other,
}

pub fn parse(text: &str) -> WbResult<EngineModel> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let mut model = crate::adapters::generic::parse_json(text)?;
        if model.engine == EngineFamily::Unknown {
            model.engine = EngineFamily::Unreal;
        }
        if model.source == "dump-import@1" {
            model.source = "zircon@0.10.0".into();
        }
        return Ok(model);
    }
    parse_sdk(text)
}

/// Whether a line is a field of an SDK header: an offset comment with the size after it.
pub(crate) fn is_sdk_field(line: &str) -> bool {
    let (code, comment) = split_comment(line);
    code.trim_end().ends_with(';')
        && hex_prefix(comment).is_some_and(|(_, rest)| size_comment(rest).is_some())
}

fn parse_sdk(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::Unreal, "ue-sdk-import@1");
    let mut blocks: Vec<Block> = Vec::new();
    // What the next opening brace belongs to.
    let mut pending: Option<Block> = None;
    // The size Dumper-7 writes above a class.
    let mut size = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let (code, comment) = split_comment(line);
        let code = code.trim();
        if code.is_empty() {
            size = total_size(comment).or(size);
            continue;
        }
        let head = code.split('{').next().unwrap_or("").trim();
        if let Some((name, parent)) = type_header(head, &["class", "struct", "union"]) {
            let outer = blocks.iter().rev().find_map(|block| match block {
                Block::Class(index) => Some(*index),
                _ => None,
            });
            pending = Some(match outer {
                // The members of an unnamed struct or union belong to the class around it.
                Some(index) if name.is_empty() => Block::Class(index),
                None if name.is_empty() => Block::Other,
                _ => {
                    model.classes.push(Class {
                        name: nested_name(&model, outer, name),
                        parent,
                        size: size.take(),
                        fields: Vec::new(),
                        methods: Vec::new(),
                    });
                    Block::Class(model.classes.len() - 1)
                }
            });
        } else if let Some((name, _)) = type_header(head, &["enum"]) {
            model.enums.push(EnumDef {
                name,
                values: Vec::new(),
            });
            pending = Some(Block::Enum(model.enums.len() - 1));
        } else {
            match blocks.last() {
                Some(Block::Class(index)) => {
                    if let Some(field) = field_from_line(code, comment) {
                        model.classes[*index].fields.push(field);
                    }
                }
                Some(Block::Enum(index)) => {
                    let values = &mut model.enums[*index].values;
                    if let Some(value) = enumerator(code, values.last()) {
                        values.push(value);
                    }
                }
                _ => {}
            }
        }
        for c in code.chars() {
            match c {
                '{' => blocks.push(pending.take().unwrap_or(Block::Other)),
                '}' => {
                    // UE4SS writes the size after the class: `}; // Size: 0x290`.
                    if let Some(Block::Class(index)) = blocks.pop()
                        && let Some(size) = comment.strip_prefix("Size:")
                        && let Some((size, _)) = hex_prefix(size.trim())
                    {
                        model.classes[index].size = Some(size);
                    }
                }
                _ => {}
            }
        }
    }
    model.enums.retain(|e| !e.name.is_empty());
    if model.classes.is_empty() && model.enums.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the Unreal SDK text had no classes, structs, or enums",
            "pass a Dumper-7 or UE4SS header such as Engine_classes.hpp, or a JSON dump",
        ));
    }
    Ok(model)
}

/// The end of `0x0268 (0x0290 - 0x0028)`: own size, whole size, and inherited size.
fn total_size(comment: &str) -> Option<u64> {
    let (_, rest) = hex_prefix(comment)?;
    let (total, rest) = hex_prefix(rest.trim_start().strip_prefix('(')?)?;
    rest.trim_start().starts_with('-').then_some(total)
}

/// The size after an offset: `(0x0004)(Edit)` or ` (size: 0x4)`.
fn size_comment(rest: &str) -> Option<u64> {
    let rest = rest.trim_start().strip_prefix('(')?;
    let rest = rest.strip_prefix("size:").unwrap_or(rest);
    hex_prefix(rest.trim_start()).map(|(size, _)| size)
}

/// The name and first base of a C++ type definition, without its opening brace. The name of
/// an unnamed type is empty.
fn type_header(head: &str, keywords: &[&str]) -> Option<(String, Option<String>)> {
    let (keyword, rest) = head.split_once(char::is_whitespace).unwrap_or((head, ""));
    if !keywords.contains(&keyword) {
        return None;
    }
    let mut rest = rest.trim();
    if keyword == "enum" {
        rest = ["class ", "struct "]
            .iter()
            .find_map(|word| rest.strip_prefix(word))
            .unwrap_or(rest);
    }
    if let Some(after) = rest.strip_prefix("alignas(") {
        rest = after.split_once(')')?.1.trim();
    }
    // `class AActor;` declares nothing new, and `class AActor* Get()` is a function.
    if rest.contains([';', '(', '=']) {
        return None;
    }
    let (name, base) = match find_colon(rest) {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let name = name.trim();
    let name = name.strip_suffix(" final").unwrap_or(name).trim();
    // An export macro may come before the name: `ENGINE_API AActor`.
    let arguments = name.find('<').unwrap_or(name.len());
    let start = name[..arguments]
        .trim_end()
        .rfind(' ')
        .map_or(0, |at| at + 1);
    let parent = base.and_then(|base| {
        let words: Vec<&str> = base[..top_level_comma(base)]
            .split_whitespace()
            .filter(|word| {
                !matches!(
                    *word,
                    "public" | "protected" | "private" | "virtual" | "class" | "struct"
                )
            })
            .collect();
        (!words.is_empty()).then(|| words.join(" "))
    });
    Some((name[start..].to_string(), parent))
}

/// The first `:` outside `<...>` that is not half of a `::`.
fn find_colon(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    (0..bytes.len()).find(|&at| {
        match bytes[at] {
            b'<' => depth += 1,
            b'>' => depth -= 1,
            _ => {}
        }
        depth == 0
            && bytes[at] == b':'
            && bytes.get(at + 1) != Some(&b':')
            && (at == 0 || bytes[at - 1] != b':')
    })
}

fn top_level_comma(text: &str) -> usize {
    let mut depth = 0i32;
    text.find(|c: char| {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ => {}
        }
        depth == 0 && c == ','
    })
    .unwrap_or(text.len())
}

fn field_from_line(code: &str, comment: &str) -> Option<Field> {
    let (offset, rest) = hex_prefix(comment)?;
    let decl = code.strip_suffix(';')?.trim();
    // Static members have an address of their own, and `)` ends a function.
    if decl.starts_with("static ") || decl.ends_with(')') {
        return None;
    }
    let (decl, width) = match find_colon(decl) {
        Some(at) => (decl[..at].trim(), Some(decl[at + 1..].trim())),
        None => (decl, None),
    };
    // `int32 Slots[0x4]` is an array, so its length goes with the type.
    let (decl, array) = match decl.strip_suffix(']').and_then(|d| d.rfind('[')) {
        Some(at) => (decl[..at].trim(), &decl[at..]),
        None => (decl, ""),
    };
    let start = decl.rfind(|c: char| !c.is_alphanumeric() && c != '_')?;
    let start = start + decl[start..].chars().next()?.len_utf8();
    let (ty, name) = decl.split_at(start);
    let mut ty = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || ty.is_empty() {
        return None;
    }
    let element = type_size(&ty);
    ty.push_str(array);
    if let Some(width) = width {
        ty.push_str(&format!(" : {width}"));
    }
    let bit = rest
        .split_once("BitIndex:")
        .and_then(|(_, bit)| hex_prefix(bit.trim_start()))
        .and_then(|(bit, _)| u8::try_from(bit).ok());
    Some(Field {
        name: name.to_string(),
        offset,
        ty,
        size: size_comment(rest).unwrap_or(if array.is_empty() { element } else { 0 }),
        access: None,
        static_address: None,
        is_static: false,
        bit,
        confidence: Confidence::Medium,
    })
}

/// Reads `ROLE_None = 0,`. A value that is left out is one more than the last.
fn enumerator(code: &str, last: Option<&(String, i64)>) -> Option<(String, i64)> {
    let code = code.trim_end_matches(',').trim();
    let (name, value) = match code.split_once('=') {
        Some((name, value)) => {
            let value = value.trim();
            let value = match hex_prefix(value) {
                Some((value, _)) => value as i64,
                None => value.parse().ok()?,
            };
            (name.trim(), value)
        }
        None => (code, last.map_or(0, |(_, value)| value + 1)),
    };
    let valid = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    valid.then(|| (name.to_string(), value))
}
