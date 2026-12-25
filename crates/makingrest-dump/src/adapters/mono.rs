//! Mono/.NET adapter for dnSpyEx or a metadata text export. Offsets are inferred until
//! confirmed at runtime.

use crate::adapters::generic::csharp_size;
use crate::model::{Class, EngineModel, Field};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};

/// What an open brace belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Block {
    /// A namespace, or the file itself. It can hold classes.
    Namespace,
    /// The body of the class at this index of the model.
    Class(usize),
    /// A method, property, enum, or initializer. Nothing in it is a field.
    Other,
}

pub fn parse(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::UnityMono, "dnspyex@6.6.0");
    let code = strip_literals(text);
    let mut blocks: Vec<Block> = Vec::new();
    // The declaration being read in the innermost namespace or class.
    let mut decl = String::new();
    for c in code.chars() {
        let block = blocks.last().copied().unwrap_or(Block::Namespace);
        match c {
            '{' => {
                blocks.push(if block == Block::Other {
                    Block::Other
                } else if let Some((name, parent)) = class_header(&decl) {
                    let outer = match block {
                        Block::Class(index) => Some(index),
                        _ => None,
                    };
                    model.classes.push(Class {
                        name: nested_name(&model, outer, name),
                        parent,
                        size: None,
                        fields: Vec::new(),
                        methods: Vec::new(),
                    });
                    decl.clear();
                    Block::Class(model.classes.len() - 1)
                } else if skip_attributes(&decl).starts_with("namespace ") {
                    decl.clear();
                    Block::Namespace
                } else {
                    Block::Other
                });
            }
            '}' => {
                blocks.pop();
                // A field initializer such as `= { 1, 2 }` still runs up to its `;`.
                let inside = blocks.last() == Some(&Block::Other);
                if !inside && !(block == Block::Other && has_initializer(&decl)) {
                    decl.clear();
                }
            }
            _ if block == Block::Other => {}
            ';' => {
                if let Block::Class(index) = block {
                    let fields = &mut model.classes[index].fields;
                    let previous = fields.iter().rfind(|f| !f.is_static);
                    if let Some(field) = field_from_decl(&decl, previous) {
                        fields.push(field);
                    }
                }
                decl.clear();
            }
            _ => decl.push(c),
        }
    }
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the Mono/.NET text had no classes",
            "pass a dnSpyEx text export or use `dump import` with JSON",
        ));
    }
    Ok(model)
}

/// The name of a class inside the class at `outer`: `Player.Stats`, as Il2CppDumper writes
/// it. The bare name would share database keys with every other class's `Stats`.
pub(crate) fn nested_name(model: &EngineModel, outer: Option<usize>, name: String) -> String {
    match outer {
        Some(outer) => format!("{}.{name}", model.classes[outer].name),
        None => name,
    }
}

/// The name and parent of a C# class or struct declaration, without its opening brace.
pub(crate) fn class_header(decl: &str) -> Option<(String, Option<String>)> {
    let mut rest = skip_attributes(decl);
    loop {
        let (word, after) = rest.split_once(char::is_whitespace)?;
        rest = after.trim_start();
        match word {
            "class" | "struct" => break,
            "public" | "private" | "protected" | "internal" | "static" | "sealed" | "abstract"
            | "partial" | "readonly" | "ref" | "unsafe" | "new" => {}
            _ => return None,
        }
    }
    // `where T : Base` constrains a type parameter and names no parent.
    let rest = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    let rest = rest.split(" where ").next()?;
    // The name of a generic class runs to its closing bracket: `Pool<TKey, TValue>`.
    let mut generic = 0i32;
    let end = rest
        .find(|c: char| {
            match c {
                '<' => generic += 1,
                '>' => generic -= 1,
                _ => {}
            }
            generic == 0 && (c == ' ' || c == ':')
        })
        .unwrap_or(rest.len());
    let (name, after) = rest.split_at(end);
    if name.is_empty() {
        return None;
    }
    let parent = after
        .split_once(':')
        .map(|(_, parent)| parent.trim().to_string())
        .filter(|parent| !parent.is_empty());
    Some((name.to_string(), parent))
}

/// Whether the declaration is a field that has reached its initial value.
fn has_initializer(decl: &str) -> bool {
    skip_attributes(decl)
        .split_once('=')
        .is_some_and(|(before, _)| !is_method(before))
}

fn is_method(decl: &str) -> bool {
    decl.contains('(') || decl.split_whitespace().any(|word| word == "operator")
}

fn field_from_decl(decl: &str, previous: Option<&Field>) -> Option<Field> {
    let decl = skip_attributes(decl);
    let decl = match decl.split_once('=') {
        // `int Count => 5` is a property.
        Some((_, value)) if value.starts_with('>') => return None,
        Some((before, _)) => before,
        None => decl,
    };
    if is_method(decl) {
        return None;
    }
    let mut parts: Vec<&str> = decl.split_whitespace().collect();
    // A constant is compiled into its uses and takes no space.
    if parts.contains(&"const") {
        return None;
    }
    let is_static = parts.contains(&"static");
    let name = parts.pop()?.trim_start_matches('*');
    let access = parts
        .iter()
        .find(|p| matches!(**p, "public" | "private" | "protected" | "internal"))
        .map(|s| s.to_string());
    parts.retain(|p| {
        !matches!(
            *p,
            "public" | "private" | "protected" | "internal" | "static" | "readonly" | "volatile"
        )
    });
    if name.is_empty() || parts.is_empty() {
        return None;
    }
    let ty = parts.join(" ");
    let size = csharp_size(&ty);
    // Offset is inferred sequentially until confirmed at runtime. Static fields are stored
    // apart from the instance, at an address the text does not give.
    let offset = match previous {
        Some(previous) if !is_static => {
            (previous.offset + stored(previous.size).0).next_multiple_of(stored(size).1)
        }
        _ => 0,
    };
    Some(Field {
        name: name.to_string(),
        offset,
        ty,
        size,
        access,
        static_address: None,
        is_static,
        bit: None,
        confidence: Confidence::Low,
    })
}

/// The space and alignment of a field of this size. A type of unknown size is taken to be a
/// reference, which most of them are.
fn stored(size: u64) -> (u64, u64) {
    match size {
        0 => (8, 8),
        1 | 2 | 4 | 8 => (size, size),
        // The Unity math types are made of floats.
        _ => (size, 4),
    }
}

/// Drops leading `[Attribute(...)]` groups.
fn skip_attributes(decl: &str) -> &str {
    let mut rest = decl.trim();
    while rest.starts_with('[') {
        let mut depth = 0usize;
        let end = rest.char_indices().find_map(|(at, c)| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at)
        });
        let Some(end) = end else { return "" };
        rest = rest[end + 1..].trim_start();
    }
    rest
}

/// Removes comments and preprocessor lines and empties string and character literals, so
/// braces and semicolons in them do not count.
fn strip_literals(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut line_start = true;
    while let Some(c) = chars.next() {
        match c {
            '#' if line_start => while chars.next_if(|c| *c != '\n').is_some() {},
            '/' if chars.peek() == Some(&'/') => while chars.next_if(|c| *c != '\n').is_some() {},
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                out.push(' ');
            }
            '"' | '\'' => {
                // A verbatim string spans lines and has no escapes. Its doubled quotes read
                // as two strings side by side.
                let verbatim = c == '"' && (out.ends_with('@') || out.ends_with("@$"));
                while let Some(inner) = chars.next_if(|next| verbatim || *next != '\n') {
                    if inner == c {
                        break;
                    }
                    if inner == '\\' && !verbatim {
                        chars.next_if(|next| *next != '\n');
                    }
                }
                if verbatim && chars.peek() == Some(&'"') {
                    // Keeps the marker next to the second half of a doubled quote.
                    continue;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
        if c == '\n' {
            line_start = true;
        } else if !c.is_whitespace() {
            line_start = false;
        }
    }
    out
}
