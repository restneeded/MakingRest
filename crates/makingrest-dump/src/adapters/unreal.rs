//! Unreal adapter for Zircon/UE4SS/Dumper-7 JSON or SDK text. The normalized JSON shape
//! is accepted directly; SDK headers are parsed for class/field comments:
//! `float Health; // 0x0290(0x0004)(Edit)` from Dumper-7 and
//! `float Health; // 0x0290 (size: 0x4)` from UE4SS.

use crate::adapters::generic::{hex_prefix, split_comment, type_size};
use crate::adapters::mono::nested_name;
use crate::model::{Class, EngineModel, EnumDef, Field, Method};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};

/// What an open brace belongs to.
enum Block {
    /// The body of the class at this index of the model.
    Class(usize),
    /// The body of an unnamed struct or union in the class at this index. Its members belong
    /// to that class, which had this many fields before them.
    Unnamed(usize, usize),
    /// The body of the enum at this index of the model.
    Enum(usize),
    /// A namespace that adds this many names to what is in it.
    Namespace(usize),
    /// A function or initializer.
    Other,
}

impl Block {
    /// The class that members in this block belong to.
    fn class(&self) -> Option<usize> {
        match self {
            Block::Class(index) | Block::Unnamed(index, _) => Some(*index),
            _ => None,
        }
    }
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
    let mut namespaces: Vec<String> = Vec::new();
    // What the next opening brace belongs to.
    let mut pending: Option<Block> = None;
    // The size Dumper-7 writes above a class.
    let mut size = None;
    // The value of the next enumerator without one, if that is known.
    let mut next = Some(0);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let (code, comment) = split_comment(line);
        let code = without_attributes(code.trim());
        let code = code.trim();
        if code.is_empty() {
            size = total_size(comment).or(size);
            continue;
        }
        let head = code.split('{').next().unwrap_or("").trim();
        if let Some((name, parent)) = type_header(head, &["class", "struct", "union"]) {
            let outer = blocks.iter().rev().find_map(Block::class);
            pending = Some(match outer {
                // The members of an unnamed struct or union belong to the class around it.
                Some(index) if name.is_empty() => {
                    Block::Unnamed(index, model.classes[index].fields.len())
                }
                None if name.is_empty() => Block::Other,
                _ => {
                    model.classes.push(Class {
                        name: scoped_name(&model, &namespaces, outer, name),
                        parent: parent.map(|parent| plain_path(&parent)),
                        size: size.take(),
                        fields: Vec::new(),
                        methods: Vec::new(),
                    });
                    Block::Class(model.classes.len() - 1)
                }
            });
        } else if let Some((name, _)) = type_header(head, &["enum"]) {
            let outer = blocks.iter().rev().find_map(Block::class);
            model.enums.push(EnumDef {
                name: if name.is_empty() {
                    name
                } else {
                    scoped_name(&model, &namespaces, outer, name)
                },
                values: Vec::new(),
            });
            next = Some(0);
            pending = Some(Block::Enum(model.enums.len() - 1));
        } else if let Some(name) = head.strip_prefix("namespace ") {
            // Everything Dumper-7 writes is in `SDK`, so that says nothing.
            let names = name.split("::").map(str::trim);
            let names = names.filter(|name| !matches!(*name, "" | "SDK"));
            let before = namespaces.len();
            namespaces.extend(names.map(str::to_string));
            pending = Some(Block::Namespace(namespaces.len() - before));
        } else if let Some(index) = blocks.last().and_then(Block::class)
            && !code.starts_with('}')
        {
            if let Some(field) = field_from_line(code, comment) {
                model.classes[index].fields.push(field);
            } else if let Some(method) = method_from_line(code) {
                model.classes[index].methods.push(method);
            }
        }
        // Enums can be on one line, and then have several of these parts.
        let mut rest = code;
        loop {
            let end = rest.find(['{', '}']);
            let part = &rest[..end.unwrap_or(rest.len())];
            if let Some(Block::Enum(index)) = blocks.last() {
                let values = &mut model.enums[*index].values;
                for part in part.split(',') {
                    add_enumerator(part.trim(), values, &mut next);
                }
            }
            let Some(end) = end else { break };
            let opens = rest[end..].starts_with('{');
            rest = &rest[end + 1..];
            if opens {
                blocks.push(pending.take().unwrap_or(Block::Other));
                continue;
            }
            match blocks.pop() {
                Some(Block::Class(index)) => {
                    // UE4SS writes the size after the class: `}; // Size: 0x290`.
                    if let Some(size) = comment.strip_prefix("Size:")
                        && let Some((size, _)) = hex_prefix(size.trim())
                    {
                        model.classes[index].size = Some(size);
                    }
                    // `struct FInner { ... } Inner;` is a member too.
                    let outer = blocks.last().and_then(Block::class);
                    let name = &model.classes[index].name;
                    let name = name.rsplit('.').next().unwrap_or(name);
                    if let Some(outer) = outer
                        && let Some(field) = field_from_line(&format!("{name} {rest}"), comment)
                    {
                        model.classes[outer].fields.push(field);
                    }
                }
                Some(Block::Unnamed(index, start)) => {
                    let member = field_from_line(&format!("struct {rest}"), comment);
                    name_members(&mut model.classes[index].fields, start, rest, member);
                }
                Some(Block::Namespace(count)) => namespaces.truncate(namespaces.len() - count),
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

/// The name of a type inside the class at `outer`, or in the open namespaces. The bare name
/// would share database keys with every other type of that name.
fn scoped_name(
    model: &EngineModel,
    namespaces: &[String],
    outer: Option<usize>,
    name: String,
) -> String {
    match outer {
        None if !namespaces.is_empty() => format!("{}.{name}", namespaces.join(".")),
        _ => nested_name(model, outer, name),
    }
}

/// A type name as the model has it: `SDK::Params::AActor` is `Params.AActor`.
pub(crate) fn plain_path(name: &str) -> String {
    let end = name.find('<').unwrap_or(name.len());
    let path = name[..end].trim_start_matches("::");
    let path = path.strip_prefix("SDK::").unwrap_or(path);
    format!("{}{}", path.replace("::", "."), &name[end..])
}

/// Puts the members of an unnamed struct or union that is a member itself under its name:
/// those of `union { float X; } Value;` are at `Value.X`.
fn name_members(fields: &mut Vec<Field>, start: usize, rest: &str, member: Option<Field>) {
    let name = rest.trim().trim_end_matches(';').trim();
    let Some((name, array)) = split_array(name) else {
        return;
    };
    if !array.is_empty() {
        // The members are those of each element, so only the whole has one place.
        fields.truncate(start);
        fields.extend(member);
        return;
    }
    // Offsets of members can be into the class or into the member that has them.
    let base = member.map_or(0, |member| member.offset);
    let inside = fields[start..].iter().any(|field| field.offset < base);
    for field in &mut fields[start..] {
        field.name = format!("{name}.{}", field.name);
        if inside {
            field.offset += base;
        }
    }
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

/// The name at the end of a declaration, and the array lengths after it. None without a name.
fn split_array(decl: &str) -> Option<(&str, String)> {
    let mut decl = decl.trim_end();
    let mut array = String::new();
    while let Some(at) = decl.strip_suffix(']').and_then(|d| d.rfind('[')) {
        array.insert_str(0, &decl[at..]);
        decl = decl[..at].trim_end();
    }
    (!decl.is_empty()).then_some((decl, array))
}

/// Takes `[[nodiscard]]` and the like out of a line.
fn without_attributes(code: &str) -> String {
    let mut out = String::new();
    let mut rest = code;
    while let Some(start) = rest.find("[[") {
        let Some(end) = rest[start..].find("]]") else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = rest[start + end + 2..].trim_start();
    }
    out + rest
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
    let (decl, array) = split_array(decl)?;
    let start = decl.rfind(|c: char| !c.is_alphanumeric() && c != '_')?;
    let start = start + decl[start..].chars().next()?.len_utf8();
    let (ty, name) = decl.split_at(start);
    let mut ty = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || ty.is_empty() {
        return None;
    }
    let element = type_size(&ty);
    ty.push_str(&array);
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
        static_path: None,
        is_static: false,
        bit,
        confidence: Confidence::Medium,
    })
}

/// Reads `struct FVector K2_GetActorLocation() const;`. What Dumper-7 adds itself, such as
/// `StaticClass`, has a body instead of a `;`.
fn method_from_line(code: &str) -> Option<Method> {
    let decl = code.strip_suffix(';')?.trim();
    // The `(` of a delegate's type is inside its `<...>`.
    let mut depth = 0i32;
    let open = decl.find(|c: char| {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ => {}
        }
        depth == 0 && c == '('
    })?;
    let before = decl[..open].trim_end();
    let start = before
        .rfind(|c: char| !c.is_alphanumeric() && c != '_')
        .map_or(0, |at| {
            at + before[at..].chars().next().map_or(1, char::len_utf8)
        });
    let name = &before[start..];
    // A constructor has no type before its name, and an operator no name.
    let ty = before[..start].trim();
    if name.is_empty()
        || ty.is_empty()
        || ty.ends_with("operator")
        || ty.ends_with('~')
        || ["friend ", "using ", "typedef "]
            .iter()
            .any(|word| decl.starts_with(word))
    {
        return None;
    }
    Some(Method {
        name: name.to_string(),
        rva: None,
        signature: Some(decl.split_whitespace().collect::<Vec<_>>().join(" ")),
    })
}

/// Reads `ROLE_None = 0`. A value that is left out is one more than the last.
fn add_enumerator(code: &str, values: &mut Vec<(String, i64)>, next: &mut Option<i64>) {
    let (name, value) = match code.split_once('=') {
        Some((name, value)) => (name.trim(), enumerator_value(value.trim(), values)),
        None => (code, *next),
    };
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return;
    }
    *next = value.map(|value| value.wrapping_add(1));
    if let Some(value) = value {
        values.push((name.to_string(), value));
    }
}

fn enumerator_value(text: &str, known: &[(String, i64)]) -> Option<i64> {
    // The largest values of 64 bits keep their bits.
    if let Some((value, rest)) = hex_prefix(text) {
        return rest.is_empty().then_some(value as i64);
    }
    text.parse()
        .or_else(|_| text.parse::<u64>().map(|value| value as i64))
        .ok()
        .or_else(|| known.iter().find(|(name, _)| name == text).map(|(_, v)| *v))
}
