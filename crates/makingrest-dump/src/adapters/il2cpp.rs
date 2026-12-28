//! Il2CppDumper's `dump.cs` text adapter. Field lines look like
//! `public int health; // 0x10` and classes start with `public class Player`.
//!
//! `il2cpp.h` and `script.json`, which the dumper writes next to it, settle which base
//! class is meant and where the runtime keeps class objects and strings.

use crate::adapters::generic::{csharp_size, hex_prefix, split_comment};
use crate::il2cpp::names::{self, Header, Kind};
use crate::il2cpp::{
    Global, GlobalKind, Instance, Metadata, TypeDef, TypeName, fill_fields, identifier,
    link_parents, mark_unknown, qualified,
};
use crate::model::{Class, EngineModel, EnumDef, Field, Method};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// What Il2CppDumper prints for a `[ThreadStatic]` field, which has no fixed offset.
const THREAD_STATIC: u64 = 0xFFFF_FFFF;

pub fn parse(text: &str) -> WbResult<EngineModel> {
    parse_with(text, None, None)
}

/// Reads `dump.cs` at `path`, along with the files the dumper wrote next to it.
pub fn parse_beside(path: &Path, text: &str) -> WbResult<EngineModel> {
    let read = |name: &str| std::fs::read_to_string(path.with_file_name(name)).ok();
    parse_with(
        text,
        read("il2cpp.h").as_deref(),
        read("script.json").as_deref(),
    )
}

/// Reads the dump that belongs to a `script.json`.
pub fn parse_script(path: &Path) -> WbResult<EngineModel> {
    let dump = path.with_file_name("dump.cs");
    let text = std::fs::read_to_string(&dump).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!(
                "script.json has no fields, and {} could not be read: {e}",
                dump.display()
            ),
            "keep dump.cs, il2cpp.h and script.json from one Il2CppDumper run in one folder, and import dump.cs",
        )
    })?;
    parse_beside(&dump, &text)
}

/// A type as it is written, before anything is said about names.
struct Written {
    header: Header,
    namespace: String,
    index: Option<u32>,
    /// The type whose body it is in, if the text nests them.
    outer: Option<usize>,
    fields: Vec<Field>,
    methods: Vec<Method>,
    instances: Vec<(usize, u64, Vec<String>)>,
    values: Vec<(String, i64)>,
}

#[derive(Default)]
struct Reader {
    types: Vec<Written>,
    /// The first type of each image, and its name.
    images: Vec<(u32, String)>,
    image_base: Option<u64>,
    /// The RVA written above the next method. The inner one is none for a method without
    /// code of its own.
    rva: Option<Option<u64>>,
    thread_statics: usize,
}

pub fn parse_with(text: &str, header: Option<&str>, script: Option<&str>) -> WbResult<EngineModel> {
    let reader = read(text);
    if !reader
        .types
        .iter()
        .any(|t| matches!(t.header.kind, Kind::Class | Kind::Struct))
    {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the Il2CppDumper text had no classes with offsets",
            "pass the generated dump.cs or a JSON dump",
        ));
    }
    let header = header.map(read_header).unwrap_or_default();
    let mut model = EngineModel::new(EngineFamily::UnityIl2Cpp, "il2cppdumper@6.7.46");
    if reader.thread_statics > 0 {
        let discarded = &mut model.discarded;
        discarded.insert("thread_static_fields".into(), reader.thread_statics);
    }
    let mut bases = HashMap::new();
    build(&mut model, reader, &mut bases);
    mark_unknown(&mut model);
    link_parents(&mut model, &bases, |ty| {
        let full = identifier(&ty.full_name()?);
        header.bases.get(&full).cloned()
    });
    fill_fields(&mut model);
    let globals = script.map(|text| read_script(text, &model)).transpose()?;
    if let Some(meta) = &mut model.il2cpp {
        meta.static_fields_offset = header.static_fields.filter(|_| meta.pointer_size == 8);
        meta.globals = globals.unwrap_or_default();
    }
    Ok(model)
}

fn read(text: &str) -> Reader {
    let mut out = Reader::default();
    let mut namespace = String::new();
    // Open braces. `None` is anything that is not the body of a type.
    let mut scopes: Vec<Option<usize>> = Vec::new();
    // A type whose opening brace has not been read yet.
    let mut pending: Option<usize> = None;
    let mut block_comment = false;
    for line in text.lines() {
        let t = line.trim();
        if block_comment || t.starts_with("/*") {
            // The generic instance lists after a method.
            block_comment = !t.contains("*/");
            if let Some(Some(index)) = scopes.last() {
                read_instance(&mut out.types[*index], t);
            }
            continue;
        }
        let (code, comment) = split_comment(t);
        if code.trim().is_empty() {
            if let Some(name) = comment.strip_prefix("Namespace:") {
                // Starts every top-level type, so nothing before it is still open.
                namespace = name.trim().to_string();
                scopes.clear();
                pending = None;
            } else if let Some(rva) = comment.strip_prefix("RVA: ") {
                out.read_rva(rva);
            } else if comment.starts_with("Image ") {
                out.images.extend(image(comment));
            }
            continue;
        }
        let decl = names::skip_attributes(&code);
        let head = decl.split('{').next().unwrap_or("").trim();
        if !head.contains(';')
            && let Some(header) = names::header(head)
        {
            out.types.push(Written {
                header,
                namespace: namespace.clone(),
                index: comment
                    .strip_prefix("TypeDefIndex:")
                    .and_then(|index| index.trim().parse().ok()),
                outer: scopes.iter().rev().find_map(|scope| *scope),
                fields: Vec::new(),
                methods: Vec::new(),
                instances: Vec::new(),
                values: Vec::new(),
            });
            pending = Some(out.types.len() - 1);
        } else if let Some(Some(index)) = scopes.last() {
            let ty = &mut out.types[*index];
            if ty.header.kind == Kind::Enum
                && let Some(value) = enum_value(decl)
            {
                ty.values.push(value);
            } else if let Some(field) = field_from_line(decl, comment) {
                if field.is_static && field.offset == THREAD_STATIC {
                    out.thread_statics += 1;
                } else {
                    ty.fields.push(field);
                }
            } else if let Some(method) = names::method(head.trim_end_matches(';')) {
                let name = method.name.to_string();
                ty.methods.push(Method {
                    name,
                    rva: out.rva.take().flatten(),
                    signature: Some(head.trim_end_matches(';').to_string()),
                });
            }
        }
        for c in code.chars() {
            match c {
                '{' => scopes.push(pending.take()),
                '}' => {
                    scopes.pop();
                }
                _ => {}
            }
        }
    }
    out
}

impl Reader {
    /// Reads `0x1A2B30 Offset: 0x1A1530 VA: 0x1801A2B30`, or `-1 Offset: -1`.
    fn read_rva(&mut self, text: &str) {
        let rva = hex_prefix(text).map(|(rva, _)| rva);
        if self.image_base.is_none()
            && let Some(rva) = rva
            && let Some((_, va)) = text.split_once("VA: ")
            && let Some((va, _)) = hex_prefix(va)
        {
            self.image_base = va.checked_sub(rva);
        }
        self.rva = Some(rva);
    }
}

/// Reads `Image 1: Assembly-CSharp.dll - 1764`.
fn image(comment: &str) -> Option<(u32, String)> {
    let (_, rest) = comment.split_once(": ")?;
    let (name, start) = rest.rsplit_once(" - ")?;
    Some((start.trim().parse().ok()?, name.trim().to_string()))
}

/// Reads a line of the list of functions that the instances of a generic method have.
fn read_instance(ty: &mut Written, line: &str) {
    let Some(method) = ty.methods.len().checked_sub(1) else {
        return;
    };
    let Some(item) = line.strip_prefix("|-") else {
        return;
    };
    if let Some(rva) = item.strip_prefix("RVA: ") {
        if let Some((rva, _)) = hex_prefix(rva) {
            ty.instances.push((method, rva, Vec::new()));
        }
    } else if let Some((owner, _, names)) = ty.instances.last_mut()
        && *owner == method
    {
        names.push(item.trim().to_string());
    }
}

/// Reads `public const Player.State Dead = 1;`.
fn enum_value(code: &str) -> Option<(String, i64)> {
    let (before, value) = code.trim().strip_suffix(';')?.split_once(" = ")?;
    let (modifiers, rest) = names::split_modifiers(before);
    if !modifiers.contains(&"const") {
        return None;
    }
    let (_, name) = names::typed_name(rest)?;
    let value = value.trim();
    let value = value
        .parse()
        .or_else(|_| value.parse::<u64>().map(|v| v as i64))
        .ok()?;
    Some((name.to_string(), value))
}

/// Reads `public int health; // 0x10`.
fn field_from_line(code: &str, comment: &str) -> Option<Field> {
    let (offset, _) = hex_prefix(comment).or_else(|| Some((comment.parse().ok()?, "")))?;
    let decl = code.trim().strip_suffix(';')?;
    // Not at every equals sign: the compiler has types like `__StaticArrayInitTypeSize=16`.
    let decl = decl.split(" = ").next()?;
    if decl.contains('(') {
        return None;
    }
    let (modifiers, rest) = names::split_modifiers(decl);
    let (ty, name) = names::typed_name(rest).unwrap_or(("bytes", rest));
    let is_static = modifiers.contains(&"static");
    let ty = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(Field {
        name: name.trim_start_matches('*').to_string(),
        offset,
        size: csharp_size(&ty),
        ty,
        access: modifiers
            .iter()
            .find(|p| matches!(**p, "public" | "private" | "protected" | "internal"))
            .map(|s| s.to_string()),
        static_address: None,
        static_path: None,
        is_static,
        bit: None,
        confidence: Confidence::Medium,
    })
}

/// Moves the types into the model under names that no two of them share.
fn build(model: &mut EngineModel, reader: Reader, bases: &mut HashMap<String, Vec<String>>) {
    let assembly = |index: u32| {
        reader
            .images
            .iter()
            .filter(|(first, _)| *first <= index)
            .max_by_key(|(first, _)| *first)
            .map(|(_, name)| name.clone())
    };
    let mut types: Vec<TypeDef> = Vec::with_capacity(reader.types.len());
    for ty in &reader.types {
        let display = match ty.outer {
            Some(outer) => format!("{}.{}", types[outer].display, ty.header.name),
            None => ty.header.name.clone(),
        };
        types.push(TypeDef {
            name: String::new(),
            display,
            kind: ty.header.kind,
            namespace: Some(ty.namespace.clone()),
            assembly: ty.index.and_then(assembly),
            index: ty.index,
            parent: None,
            parent_inferred: false,
            underlying: None,
        });
    }
    find_namespaces(&mut types);
    name_apart(&mut types);
    // Only a 32-bit object has room for a field here: the header of others ends at 0x10.
    let is_small = reader.types.iter().any(|ty| {
        let mut fields = ty.fields.iter().filter(|f| !f.is_static);
        ty.header.kind == Kind::Class && fields.any(|f| (8..16).contains(&f.offset))
    });
    let mut instances = Vec::new();
    for (written, ty) in reader.types.into_iter().zip(&mut types) {
        if written.header.kind == Kind::Class {
            bases.insert(ty.name.clone(), written.header.bases);
        }
        match written.header.kind {
            Kind::Enum => {
                let number = written.fields.iter().find(|f| !f.is_static);
                ty.underlying = number.map(|f| f.ty.clone());
                model.enums.push(EnumDef {
                    name: ty.name.clone(),
                    values: written.values,
                });
                continue;
            }
            Kind::Interface => continue,
            Kind::Class | Kind::Struct => {}
        }
        let of_class = written.instances.into_iter();
        instances.extend(of_class.map(|(method, rva, names)| Instance {
            class: ty.name.clone(),
            method,
            rva,
            names,
        }));
        model.classes.push(Class {
            name: ty.name.clone(),
            parent: None,
            size: None,
            fields: written.fields,
            methods: written.methods,
        });
    }
    model.il2cpp = Some(Metadata {
        pointer_size: if is_small { 4 } else { 8 },
        image_base: reader.image_base,
        types,
        instances,
        globals: Vec::new(),
        static_fields_offset: None,
    });
}

/// Gives nested types the namespace of the type around them, which the dumper leaves out.
fn find_namespaces(types: &mut [TypeDef]) {
    let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
    let parsed: Vec<TypeName> = types.iter().map(|t| TypeName::parse(&t.display)).collect();
    for (at, name) in parsed.iter().enumerate() {
        by_path.entry(name.path.clone()).or_default().push(at);
    }
    // Outer types first, so that theirs is known.
    let mut order: Vec<(usize, usize)> = parsed
        .iter()
        .enumerate()
        .filter_map(|(at, name)| Some((outer_path(&name.path)?.matches('.').count(), at)))
        .collect();
    order.sort_unstable();
    for (_, at) in order {
        let name = &parsed[at];
        let outer = outer_path(&name.path).unwrap_or_default();
        if types[at]
            .namespace
            .as_deref()
            .is_some_and(|ns| !ns.is_empty())
        {
            continue;
        }
        let mut found: HashSet<Option<String>> = HashSet::new();
        for around in by_path.get(outer).into_iter().flatten() {
            // A nested type has the type parameters of the one around it, and then its own.
            if types[*around].assembly == types[at].assembly
                && name.args.starts_with(&parsed[*around].args)
            {
                found.insert(types[*around].namespace.clone());
            }
        }
        types[at].namespace = match found.len() {
            1 => found.into_iter().next().flatten(),
            _ => None,
        };
    }
}

/// `Player.Stats` for `Player.Stats.Kind`. The compiler's own names can start with a dot
/// inside brackets, which is not one between types.
fn outer_path(path: &str) -> Option<&str> {
    let mut depth = 0i32;
    let mut last = None;
    for (at, c) in path.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            '.' if depth == 0 => last = Some(at),
            _ => {}
        }
    }
    last.map(|at| &path[..at])
}

/// Adds the namespace to names that more than one type has, then the assembly, and then
/// the index. Their fields would otherwise share database keys and overwrite each other.
fn name_apart(types: &mut [TypeDef]) {
    for ty in types.iter_mut() {
        ty.name = ty.display.clone();
    }
    let clear: [fn(&TypeDef) -> Option<String>; 3] = [
        |ty| {
            let namespace = ty.namespace.as_deref().filter(|ns| !ns.is_empty())?;
            Some(qualified(namespace, &ty.display))
        },
        |ty| {
            let assembly = ty.assembly.as_deref()?;
            let assembly = assembly.strip_suffix(".dll").unwrap_or(assembly);
            Some(format!("{assembly}!{}", ty.name))
        },
        |ty| Some(format!("{}#{}", ty.name, ty.index?)),
    ];
    for rename in clear {
        let mut uses: HashMap<String, usize> = HashMap::new();
        for ty in types.iter() {
            *uses.entry(ty.name.clone()).or_default() += 1;
        }
        for ty in types.iter_mut() {
            if uses[&ty.name] > 1
                && let Some(name) = rename(ty)
            {
                ty.name = name;
            }
        }
    }
    // Text without indexes can still repeat a declaration.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for ty in types.iter_mut() {
        let count = seen.entry(ty.name.clone()).or_default();
        *count += 1;
        if *count > 1 {
            ty.name = format!("{}#{count}", ty.name);
        }
    }
}

#[derive(Default)]
struct CHeader {
    /// The base of each class that has one, by names with every sign replaced.
    bases: HashMap<String, String>,
    static_fields: Option<u64>,
}

/// Reads `il2cpp.h`. It names a base in full where `dump.cs` leaves the namespace out.
fn read_header(text: &str) -> CHeader {
    let mut out = CHeader::default();
    // Classes that got the same name have a number added to it, and with it are not found.
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim_end() == "struct Il2CppClass_1" || line.starts_with("struct Il2CppClass_1 {") {
            out.static_fields = class_head_size(&mut lines);
        } else if line.starts_with("struct ")
            && let Some((name, base)) = line.trim_end_matches([' ', '{']).split_once(" : ")
            && let Some(name) = name.split_whitespace().last()
            && let (Some(name), Some(base)) =
                (name.strip_suffix("_Fields"), base.strip_suffix("_Fields"))
        {
            out.bases.insert(name.to_string(), base.to_string());
        }
    }
    out
}

/// The size of the part of a class object in front of the pointer to its static fields, in
/// a 64-bit process.
fn class_head_size<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Option<u64> {
    let mut size = 0;
    for line in lines {
        let line = line.trim();
        if line.starts_with('}') {
            return (size > 0).then_some(size);
        }
        let Some(member) = line.strip_suffix(';') else {
            continue;
        };
        if member.contains('*') {
            size += 8;
        } else if member.starts_with("Il2CppType ") {
            size += 16;
        } else {
            return None;
        }
    }
    None
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Script {
    #[serde(default)]
    script_method: Vec<Named>,
    #[serde(default)]
    script_string: Vec<Text>,
    #[serde(default)]
    script_metadata: Vec<Named>,
    #[serde(default)]
    script_metadata_method: Vec<Named>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Named {
    address: u64,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Text {
    address: u64,
    value: String,
}

fn read_script(text: &str, model: &EngineModel) -> WbResult<Vec<Global>> {
    let script: Script = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("script.json next to the dump is not what Il2CppDumper writes: {e}"),
            "run Il2CppDumper again, or remove script.json to import dump.cs alone",
        )
    })?;
    // One left over from another version of the game would name the wrong addresses.
    let known: HashSet<u64> = script.script_method.iter().map(|m| m.address).collect();
    let methods = model.classes.iter().flat_map(|class| &class.methods);
    let addresses: HashSet<u64> = methods.filter_map(|method| method.rva).collect();
    let shared = addresses.intersection(&known).count();
    if shared * 10 < addresses.len() * 9 {
        return Err(TypedFailure::new(
            "DumpImportInvalid",
            format!(
                "script.json has only {shared} of the {} method addresses in dump.cs, so they are from different dumps",
                addresses.len()
            ),
            "run Il2CppDumper again, or remove script.json to import dump.cs alone",
        ));
    }
    let metadata = script.script_metadata.into_iter().map(|item| Global {
        rva: item.address,
        what: match item.name.strip_suffix("_TypeInfo") {
            Some(name) => GlobalKind::TypeInfo(name.to_string()),
            None => GlobalKind::Other(item.name),
        },
    });
    let methods = script.script_metadata_method.into_iter();
    let methods = methods.map(|item| Global {
        rva: item.address,
        what: GlobalKind::Other(item.name),
    });
    let strings = script.script_string.into_iter().map(|item| Global {
        rva: item.address,
        what: GlobalKind::Text(item.value),
    });
    Ok(metadata.chain(methods).chain(strings).collect())
}
