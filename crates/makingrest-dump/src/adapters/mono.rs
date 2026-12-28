//! Mono/.NET adapter for a managed assembly, or for the C# dnSpyEx writes from one. The
//! assembly gives real offsets. The text gives none, so those are inferred until confirmed
//! at runtime.

use crate::adapters::generic::csharp_size;
use crate::model::{Class, EngineModel, EnumDef, Field, Method};
use makingrest_static::clr::{ClrAssembly, TypeKind, TypeName};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};
use std::collections::{HashMap, HashSet};
use std::path::Path;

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

/// Reads a managed assembly such as `Assembly-CSharp.dll`. The assemblies beside it say how
/// large base classes and structs are, so a copy on its own has fewer offsets.
pub fn parse_assembly(path: &Path) -> WbResult<EngineModel> {
    let assembly = ClrAssembly::open(path).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("could not read .NET metadata: {e}"),
            "pass Assembly-CSharp.dll from the game's Managed folder",
        )
    })?;
    let engine = if assembly.is_unity_mono() {
        EngineFamily::UnityMono
    } else {
        EngineFamily::DotNet
    };
    let source = concat!("mono-metadata@", env!("CARGO_PKG_VERSION"));
    let mut model = EngineModel::new(engine, source);
    let types: Vec<_> = assembly
        .types()
        .iter()
        // The data behind array initializers.
        .filter(|ty| !ty.name.name.starts_with("<PrivateImplementationDetails>"))
        .collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for ty in &types {
        *uses.entry(&ty.name.name).or_default() += 1;
    }
    // Only a name that several namespaces use needs one.
    let name = |name: &TypeName| match uses.get(name.name.as_str()) {
        Some(2..) => name.full(),
        _ => name.name.clone(),
    };
    for ty in &types {
        if ty.kind == TypeKind::Enum {
            let values = ty.fields.iter().filter_map(|field| {
                let value = field.constant.as_ref()?;
                // The largest values of a ulong enum keep their bits.
                let value = value
                    .parse()
                    .or_else(|_| value.parse::<u64>().map(|v| v as i64));
                Some((field.name.clone(), value.ok()?))
            });
            model.enums.push(EnumDef {
                name: name(&ty.name),
                values: values.collect(),
            });
            continue;
        }
        let fields = ty.fields.iter().filter(|field| !field.is_const());
        let class = Class {
            name: name(&ty.name),
            parent: match ty.kind {
                TypeKind::Class | TypeKind::Delegate => ty.base.as_ref().map(name),
                _ => None,
            },
            size: ty.size.map(u64::from),
            fields: fields
                .map(|field| Field {
                    name: field.name.clone(),
                    offset: field.offset.unwrap_or(0).into(),
                    ty: field.ty.clone(),
                    size: field.size.unwrap_or(0).into(),
                    access: Some(field.access.to_string()),
                    static_address: None,
                    static_path: None,
                    is_static: field.is_static,
                    bit: None,
                    // No offset can be known after a field of an open type parameter.
                    confidence: match field.offset {
                        Some(_) => Confidence::Medium,
                        None => Confidence::Low,
                    },
                })
                .collect(),
            // The RVA in the metadata is that of the IL. The compiled code has no fixed one.
            methods: ty
                .methods
                .iter()
                .map(|method| Method {
                    name: method.name.clone(),
                    rva: None,
                    signature: Some(method.signature.clone()),
                })
                .collect(),
        };
        if !ty.interfaces.is_empty() {
            let interfaces = ty.interfaces.iter().map(name).collect();
            model.interfaces.insert(class.name.clone(), interfaces);
        }
        model.classes.push(class);
    }
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the assembly defines no classes",
            "pass Assembly-CSharp.dll from the game's Managed folder",
        ));
    }
    Ok(model)
}

/// Reads C# as dnSpyEx writes it.
pub fn parse(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::UnityMono, "dnspyex@6.6.0");
    let code = strip_literals(text);
    let mut blocks: Vec<Block> = Vec::new();
    // The namespace of each class, and those that are open.
    let mut declared: Vec<String> = Vec::new();
    let mut namespaces: Vec<String> = Vec::new();
    let mut bases: Vec<Vec<String>> = Vec::new();
    // The declaration being read in the innermost namespace or class.
    let mut decl = String::new();
    for c in code.chars() {
        let block = blocks.last().copied().unwrap_or(Block::Namespace);
        match c {
            '{' => {
                blocks.push(if block == Block::Other {
                    Block::Other
                } else if let Some((name, parent)) = class_header(&decl) {
                    let (parent, interfaces) = split_bases(&decl, parent);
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
                    declared.push(namespaces.join("."));
                    bases.push(interfaces);
                    decl.clear();
                    Block::Class(model.classes.len() - 1)
                } else if let Some(name) = skip_attributes(&decl).strip_prefix("namespace ") {
                    namespaces.push(name.trim().to_string());
                    decl.clear();
                    Block::Namespace
                } else {
                    Block::Other
                });
            }
            '}' => {
                if blocks.pop() == Some(Block::Namespace) {
                    namespaces.pop();
                }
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
                } else if let Some(name) = skip_attributes(&decl).strip_prefix("namespace ") {
                    // `namespace Game;` holds the rest of its file. An export of several
                    // files in one starts the next with its own.
                    namespaces = vec![name.trim().to_string()];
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
    qualify_duplicates(&mut model, &declared);
    for (class, interfaces) in model.classes.iter().zip(bases) {
        if !interfaces.is_empty() {
            model.interfaces.insert(class.name.clone(), interfaces);
        }
    }
    Ok(model)
}

/// Adds the namespace to class names that more than one namespace uses. Their fields would
/// otherwise share database keys and overwrite each other.
fn qualify_duplicates(model: &mut EngineModel, declared: &[String]) {
    let mut seen = HashSet::new();
    let shared: HashSet<String> = model
        .classes
        .iter()
        .filter(|class| !seen.insert(class.name.clone()))
        .map(|class| class.name.clone())
        .collect();
    for (class, namespace) in model.classes.iter_mut().zip(declared) {
        if shared.contains(&class.name) && !namespace.is_empty() {
            class.name = format!("{namespace}.{}", class.name);
        }
    }
}

/// Splits what follows the colon of a declaration into the base class and the interfaces.
/// The text does not say which is which, so this goes by the `I` that names interfaces.
fn split_bases(decl: &str, bases: Option<String>) -> (Option<String>, Vec<String>) {
    // A comma between type arguments does not end a name.
    let mut depth = 0i32;
    let bases = bases.unwrap_or_default();
    let mut names: Vec<String> = bases
        .split(|c: char| {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            c == ',' && depth == 0
        })
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let is_interface = |name: &str| {
        let simple = name.split('<').next().unwrap_or(name);
        let simple = simple.rsplit('.').next().unwrap_or(simple);
        let mut chars = simple.chars();
        chars.next() == Some('I') && chars.next().is_some_and(char::is_uppercase)
    };
    let is_struct = skip_attributes(decl)
        .split_whitespace()
        .find(|word| matches!(*word, "class" | "struct"))
        == Some("struct");
    let has_parent = !is_struct && names.first().is_some_and(|name| !is_interface(name));
    let parent = has_parent.then(|| names.remove(0));
    (parent, names)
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
            "public"
                | "private"
                | "protected"
                | "internal"
                | "static"
                | "readonly"
                | "volatile"
                | "unsafe"
                | "new"
                | "event"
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
        static_path: None,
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
