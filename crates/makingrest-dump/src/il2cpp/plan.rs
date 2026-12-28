//! What `Il2Cpp.java` puts into the Ghidra project of a game: a text file with everything
//! about names, types, and layouts already decided, so the script only has to apply it.
//!
//! Each line is a letter and its values, with tabs between them:
//!
//! ```text
//! MakingRest-il2cpp 1 <id of the content>
//! E <type> <name> <size>                 an enum, and `V <name> <number>` for each value
//! S <type> <name> <size>                 a structure, and `F <offset> <kind> <name>`
//! D <rva> <Namespace.Class.Method(...)>  every method there is code for
//! X <rva> <count>                        a function that several different methods share
//! M <rva> <scope> <name> <result> (<kind> <name>)*
//! N <rva> <scope> <name>                 a method whose parameters are not all known
//! G <rva> <kind> <name> <text>           a variable
//! ```
//!
//! The parts of a scope have `\u{1f}` between them. Kinds are `v` for nothing, `p` for a
//! pointer to something unknown, `b1`, `c2`, `f4`, `i4`, and so on for numbers, `?8` for
//! that many unknown bytes, `=12` for type 12 itself, `&` in front for a pointer, and `@`
//! for an array of which only the first element is certain.

use super::names::{self, by_address};
use super::{Found, GlobalKind, Kind, Layout, TypeName, Types};
use crate::model::EngineModel;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write;

/// How the first line starts, before the id.
pub const HEADER: &str = "MakingRest-il2cpp 1 ";
/// Added to the names of fields whose offsets were worked out and not read.
pub const INFERRED: &str = "__inferred";
const SCOPE: char = '\u{1f}';
/// How many instances of a generic method are looked at to see that they are laid out alike.
const MAX_ALIKE: usize = 64;
/// Type arguments inside each other deeper than this can go on forever.
const MAX_NESTING: usize = 4;

struct Writer<'a> {
    model: &'a EngineModel,
    types: Types,
    pointer: u64,
    statics: Option<u64>,
    /// Numbers of the types written so far, by name.
    ids: HashMap<String, usize>,
    todo: VecDeque<(usize, Todo)>,
    out: String,
    enums: HashMap<&'a str, &'a [(String, i64)]>,
    fields: HashMap<&'a str, &'a [crate::model::Field]>,
}

/// The file for the native module of the game, or none for a model without IL2CPP metadata.
pub fn ghidra_plan(model: &EngineModel) -> Option<String> {
    let meta = model.il2cpp.as_ref()?;
    let mut w = Writer {
        model,
        types: Types::of_model(model)?,
        pointer: meta.pointer_size,
        statics: meta.static_fields_offset,
        ids: HashMap::new(),
        todo: VecDeque::new(),
        out: String::new(),
        enums: model
            .enums
            .iter()
            .map(|e| (e.name.as_str(), e.values.as_slice()))
            .collect(),
        fields: model
            .classes
            .iter()
            .map(|c| (c.name.as_str(), c.fields.as_slice()))
            .collect(),
    };
    w.methods();
    w.globals();
    w.write_types();
    Some(format!("{HEADER}{:016x}\n{}", fingerprint(&w.out), w.out))
}

/// Tells one content from another (FNV-1a), to see when a project has an older one.
pub(crate) fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A structure that has a number and is not written yet.
enum Todo {
    Object(usize, Vec<TypeName>),
    Array(TypeName),
    /// The object the runtime has for a class, and its static fields.
    Class(usize, usize),
}

/// One method at an address, and for a generic class the instance it is there for.
struct Code<'a> {
    class: usize,
    signature: &'a str,
    /// What the instances that share the function have for the type parameters.
    args: Vec<Vec<TypeName>>,
}

impl Writer<'_> {
    fn methods(&mut self) {
        let model = self.model;
        let mut code: BTreeMap<u64, Vec<Code>> = BTreeMap::new();
        let mut classes: HashMap<&str, (usize, &crate::model::Class)> = HashMap::new();
        for class in &model.classes {
            let Ok((at, _)) = self.types.find(&class.name) else {
                continue;
            };
            classes.insert(&class.name, (at, class));
            for method in &class.methods {
                if let (Some(rva), Some(signature)) = (method.rva, &method.signature) {
                    code.entry(rva).or_default().push(Code {
                        class: at,
                        signature,
                        args: Vec::new(),
                    });
                }
            }
        }
        for instance in model.il2cpp.iter().flat_map(|meta| &meta.instances) {
            let Some((at, class)) = classes.get(instance.class.as_str()).copied() else {
                continue;
            };
            let Some(method) = class.methods.get(instance.method) else {
                continue;
            };
            let Some(signature) = &method.signature else {
                continue;
            };
            let args = instance
                .names
                .iter()
                .map(|name| instance_args(name, &method.name))
                .collect();
            code.entry(instance.rva).or_default().push(Code {
                class: at,
                signature,
                args,
            });
        }
        for (rva, methods) in code {
            for method in &methods {
                let full = self.full_name(method.class);
                if let Some(m) = names::method(method.signature) {
                    let params: Vec<String> = m
                        .params
                        .iter()
                        .map(|(ty, name)| format!("{ty} {name}"))
                        .collect();
                    let _ = writeln!(
                        self.out,
                        "D\t{rva:x}\t{full}.{}({})",
                        m.name,
                        params.join(", ")
                    );
                }
            }
            // The linker keeps one copy of functions that are the same. The code no longer
            // says which of them is running.
            let different: HashSet<(usize, &str)> =
                methods.iter().map(|m| (m.class, m.signature)).collect();
            if different.len() > 1 {
                let _ = writeln!(self.out, "X\t{rva:x}\t{}", different.len());
            } else if let Some(method) = methods.first() {
                self.method(rva, method);
            }
        }
    }

    fn full_name(&self, at: usize) -> String {
        let ty = self.types.get(at);
        ty.full_name().unwrap_or_else(|| ty.name.clone())
    }

    /// The namespaces and classes around a method. Types of the same name in different
    /// assemblies are kept apart as they are in the model.
    fn scope(&self, at: usize) -> String {
        let ty = self.types.get(at);
        let mut parts = Vec::new();
        if let Some((assembly, _)) = ty.name.split_once('!') {
            parts.push(assembly.to_string());
        }
        match ty.namespace.as_deref() {
            Some(namespace) => {
                let namespace = namespace.split('.').filter(|part| !part.is_empty());
                parts.extend(namespace.map(str::to_string));
            }
            // The name in the model at least tells it from the others.
            None if ty.name != ty.display => return clean(&ty.name),
            None => {}
        }
        let name = TypeName::parse(&ty.display);
        let mut rest = name.path.as_str();
        while let Some(at) = top_dot(rest) {
            parts.push(rest[..at].to_string());
            rest = &rest[at + 1..];
        }
        let last = TypeName {
            path: rest.to_string(),
            ..name.clone()
        };
        parts.push(last.to_string());
        let parts: Vec<String> = parts.iter().map(|part| clean(part)).collect();
        parts.join(&SCOPE.to_string())
    }

    fn method(&mut self, rva: u64, code: &Code) {
        let Some(m) = names::method(code.signature) else {
            return;
        };
        let scope = self.scope(code.class);
        let name = clean(m.name);
        let kinds = self.signature(code, &m);
        match kinds {
            Some(kinds) => {
                let _ = write!(self.out, "M\t{rva:x}\t{scope}\t{name}\t{}", kinds.0);
                for (kind, name) in &kinds.1 {
                    let _ = write!(self.out, "\t{kind}\t{}", clean(name));
                }
                self.out.push('\n');
            }
            None => {
                let _ = writeln!(self.out, "N\t{rva:x}\t{scope}\t{name}");
            }
        }
    }

    /// The kinds of the result and the parameters, or none when one of them is open: its
    /// size decides where all the others are.
    fn signature(
        &mut self,
        code: &Code,
        method: &names::MethodName,
    ) -> Option<(String, Vec<(String, String)>)> {
        let class_params = self.types.params[code.class].clone();
        // `Get<T>` has type parameters of its own.
        let own = TypeName::parse(method.name).args;
        let mut names = class_params.clone();
        names.extend(own.iter().map(TypeName::to_string));
        let usable: Vec<&Vec<TypeName>> = code
            .args
            .iter()
            .filter(|args| args.len() == names.len())
            .take(MAX_ALIKE)
            .collect();
        if !names.is_empty() && usable.is_empty() {
            return None;
        }
        let none = Vec::new();
        let args = usable.first().copied().unwrap_or(&none);
        let mut kinds = Vec::new();
        let mut result = String::new();
        for (index, ty) in std::iter::once(method.result)
            .chain(method.params.iter().map(|(ty, _)| ty.as_str()))
            .enumerate()
        {
            let (ty, address) = by_address(ty);
            let written = TypeName::parse(ty);
            let real = written.substitute(&names, args);
            let kind = if index == 0 && ty == "void" && !address {
                "v".to_string()
            } else {
                // The instances share the code, so they agree on this or it is not known.
                let shape = self.types.shape_of(&real, address, 0);
                let alike = usable.iter().all(|args| {
                    self.types
                        .shape_of(&written.substitute(&names, args), address, 0)
                        == shape
                });
                if !alike {
                    return None;
                }
                let kind = self.kind(&real);
                if address {
                    format!("&{}", kind.unwrap_or_else(|| "v".into()))
                } else {
                    shape?;
                    kind?
                }
            };
            if index == 0 {
                result = kind;
            } else {
                kinds.push((kind, method.params[index - 1].1.to_string()));
            }
        }
        if !method.is_static {
            let this = self.this(code.class, &class_params, &usable);
            kinds.insert(0, (this, "this".to_string()));
        }
        kinds.push(("p".to_string(), "method".to_string()));
        Some((result, kinds))
    }

    /// A pointer to the object a method is called on.
    fn this(&mut self, class: usize, params: &[String], instances: &[&Vec<TypeName>]) -> String {
        let args: Vec<&[TypeName]> = instances.iter().map(|args| &args[..params.len()]).collect();
        let first: &[TypeName] = args.first().copied().unwrap_or(&[]);
        let places = |layout: Layout| -> Vec<(Option<u64>, u64)> {
            layout.fields.iter().map(|s| (s.offset, s.size)).collect()
        };
        let layout = places(self.types.layout(class, first));
        if !args
            .iter()
            .all(|args| places(self.types.layout(class, args)) == layout)
        {
            return "p".to_string();
        }
        format!("&={}", self.structure(class, first))
    }

    /// How to write a type that is not passed by address, or none when it is open.
    fn kind(&mut self, name: &TypeName) -> Option<String> {
        if let Some(element) = name.element() {
            return Some(if name.suffix.ends_with(']') {
                format!("&={}", self.array(&element))
            } else {
                let inner = self.kind(&element);
                format!("&{}", inner.unwrap_or_else(|| "v".into()))
            });
        }
        let number = match name.path.as_str() {
            "void" => "v",
            "bool" => "b1",
            "byte" => "u1",
            "sbyte" => "i1",
            "char" => "c2",
            "short" => "i2",
            "ushort" => "u2",
            "int" => "i4",
            "uint" => "u4",
            "float" => "f4",
            "long" => "i8",
            "ulong" => "u8",
            "double" => "f8",
            "IntPtr" | "UIntPtr" | "nint" | "nuint" => "p",
            _ => "",
        };
        if !number.is_empty() {
            return Some(number.to_string());
        }
        let shape = self.types.shape_of(name, false, 0);
        let at = match self.types.resolve(name) {
            Found::One(at) if nesting(name) <= MAX_NESTING => at,
            _ => {
                let shape = shape?;
                return Some(if shape.reference {
                    "p".to_string()
                } else {
                    format!("?{}", shape.size)
                });
            }
        };
        match self.types.get(at).kind {
            Kind::Interface => Some("p".to_string()),
            Kind::Class => Some(format!("&={}", self.structure(at, &name.args))),
            Kind::Enum => Some(format!("={}", self.enumeration(at, shape?.size))),
            Kind::Struct => {
                let size = shape?.size;
                if self.types.layout(at, &name.args).fields.is_empty() {
                    return Some(format!("?{size}"));
                }
                Some(format!("={}", self.structure(at, &name.args)))
            }
        }
    }

    fn number(&mut self, name: &str) -> (usize, bool) {
        let next = self.ids.len();
        match self.ids.get(name) {
            Some(id) => (*id, false),
            None => {
                self.ids.insert(name.to_string(), next);
                (next, true)
            }
        }
    }

    fn enumeration(&mut self, at: usize, size: u64) -> usize {
        let name = self.types.get(at).name.clone();
        let (id, is_new) = self.number(&name);
        if is_new {
            let _ = writeln!(self.out, "E\t{id}\t{}\t{size}", clean(&name));
            for (value, number) in self.enums.get(name.as_str()).copied().unwrap_or_default() {
                let _ = writeln!(self.out, "V\t{}\t{number}", clean(value));
            }
        }
        id
    }

    fn array(&mut self, element: &TypeName) -> usize {
        let (id, is_new) = self.number(&format!("{element}[]"));
        if is_new {
            self.todo.push_back((id, Todo::Array(element.clone())));
        }
        id
    }

    fn structure(&mut self, at: usize, args: &[TypeName]) -> usize {
        let name = self.instance_name(at, args);
        let (id, is_new) = self.number(&name);
        if is_new {
            self.todo.push_back((id, Todo::Object(at, args.to_vec())));
        }
        id
    }

    fn instance_name(&self, at: usize, args: &[TypeName]) -> String {
        let name = &self.types.get(at).name;
        if args.is_empty() {
            return name.clone();
        }
        let mut name = TypeName::parse(name);
        name.args = args.to_vec();
        name.to_string()
    }

    /// The object the runtime has for a class, which leads to its static fields. The header
    /// the dumper writes says where, so without it there is none.
    fn class_object(&mut self, at: usize) -> Option<usize> {
        self.statics?;
        let name = self.types.get(at).name.clone();
        let fields = *self.fields.get(name.as_str())?;
        if !self.types.params[at].is_empty() || !fields.iter().any(|f| f.is_static) {
            return None;
        }
        let (id, is_new) = self.number(&format!("{name}_c"));
        if is_new {
            let (storage, _) = self.number(&format!("{name}_StaticFields"));
            self.todo.push_back((id, Todo::Class(at, storage)));
        }
        Some(id)
    }

    /// Writes the structures that were asked for, and those that these ask for.
    fn write_types(&mut self) {
        while let Some((id, todo)) = self.todo.pop_front() {
            match todo {
                Todo::Object(at, args) => self.write_object(id, at, &args),
                Todo::Array(element) => self.write_array(id, &element),
                Todo::Class(at, storage) => self.write_class(id, at, storage),
            }
        }
    }

    /// An array object: its length and then the elements, after the object header and the
    /// bounds that only arrays of several dimensions have.
    fn write_array(&mut self, id: usize, element: &TypeName) {
        let shape = self.types.shape_of(element, false, 0);
        let kind = self.kind(element);
        let p = self.pointer;
        let size = 4 * p + shape.map_or(0, |shape| shape.size);
        let name = clean(&format!("{element}[]"));
        let _ = writeln!(self.out, "S\t{id}\t{name}\t{size}");
        let _ = writeln!(self.out, "F\t0\tp\tklass\nF\t{p:x}\tp\tmonitor");
        let _ = writeln!(self.out, "F\t{:x}\tp\tbounds", 2 * p);
        let _ = writeln!(self.out, "F\t{:x}\tu{p}\tmax_length", 3 * p);
        if let (Some(kind), Some(_)) = (kind, shape) {
            let _ = writeln!(self.out, "F\t{:x}\t@{kind}\tm_Items", 4 * p);
        }
    }

    fn write_object(&mut self, id: usize, at: usize, args: &[TypeName]) {
        let ty = self.types.get(at).clone();
        let name = self.instance_name(at, args);
        let layout = self.types.layout(at, args);
        let head = if ty.kind == Kind::Class {
            2 * self.pointer
        } else {
            0
        };
        let mut lines = String::new();
        let mut taken = head;
        if head > 0 {
            let klass = match self.class_object(at) {
                Some(id) => format!("&={id}"),
                None => "p".to_string(),
            };
            let _ = writeln!(
                lines,
                "F\t0\t{klass}\tklass\nF\t{:x}\tp\tmonitor",
                self.pointer
            );
        }
        let mut slots: Vec<_> = layout
            .fields
            .iter()
            .filter_map(|slot| Some((slot.offset?, slot)))
            .collect();
        slots.sort_by_key(|(offset, _)| *offset);
        let mut used: HashSet<String> = HashSet::from(["klass".into(), "monitor".into()]);
        for (index, (offset, slot)) in slots.iter().enumerate() {
            // The members of a union share a place, and only one of them fits.
            if *offset < taken {
                continue;
            }
            let next = slots[index + 1..]
                .iter()
                .map(|(next, _)| *next)
                .find(|next| next > offset);
            let room = next.map(|next| next - offset);
            let kind = self.kind(&TypeName::parse(&slot.ty));
            let (kind, size) = match kind {
                Some(kind) if slot.size > 0 && room.is_none_or(|room| slot.size <= room) => {
                    (kind, slot.size)
                }
                _ => {
                    let size = room.unwrap_or(1).min(0x1000);
                    (format!("?{size}"), size)
                }
            };
            taken = offset + size;
            let mut label = identifier(&slot.name);
            if slot.inferred {
                label.push_str(INFERRED);
            }
            if used.contains(&label) {
                // A base has a private field of the same name.
                label = format!("{label}_{offset:x}");
            }
            used.insert(label.clone());
            let _ = writeln!(lines, "F\t{offset:x}\t{kind}\t{label}");
        }
        let size = self
            .types
            .shape_at(at, args, 0)
            .filter(|_| ty.kind == Kind::Struct)
            .map_or(taken, |shape| shape.size.max(taken))
            .max(1);
        let _ = write!(self.out, "S\t{id}\t{}\t{size}\n{lines}", clean(&name));
    }

    fn write_class(&mut self, id: usize, at: usize, storage: usize) {
        let name = self.types.get(at).name.clone();
        let Some(statics) = self.statics else { return };
        let fields = self.fields.get(name.as_str()).copied().unwrap_or_default();
        let mut own: Vec<_> = fields.iter().filter(|f| f.is_static).collect();
        own.sort_by_key(|f| f.offset);
        let mut lines = String::new();
        let mut taken = 0;
        for (index, field) in own.iter().enumerate() {
            if field.offset < taken {
                continue;
            }
            let room = own.get(index + 1).map(|next| next.offset - field.offset);
            let kind = self.kind(&TypeName::parse(&field.ty));
            let known = self.types.shape(&field.ty).map(|shape| shape.size);
            let (kind, size) = match (kind, known) {
                (Some(kind), Some(size)) if room.is_none_or(|room| size <= room) => (kind, size),
                _ => {
                    let size = room.unwrap_or(1).clamp(1, 0x1000);
                    (format!("?{size}"), size)
                }
            };
            taken = field.offset + size;
            let label = identifier(&field.name);
            let _ = writeln!(lines, "F\t{:x}\t{kind}\t{label}", field.offset);
        }
        let name = clean(&name);
        let _ = write!(
            self.out,
            "S\t{storage}\t{name}_StaticFields\t{}\n{lines}",
            taken.max(1)
        );
        let _ = writeln!(self.out, "S\t{id}\t{name}_c\t{}", statics + self.pointer);
        let _ = writeln!(self.out, "F\t{statics:x}\t&={storage}\tstatic_fields");
    }

    fn globals(&mut self) {
        let globals = self.model.il2cpp.iter().flat_map(|meta| &meta.globals);
        for global in globals {
            let rva = global.rva;
            match &global.what {
                GlobalKind::TypeInfo(name) => {
                    let class = match self.types.by_full.get(name).map(Vec::as_slice) {
                        Some([at]) => Some(*at),
                        _ => None,
                    };
                    let object = class.and_then(|at| self.class_object(at));
                    let kind = object.map_or("p".to_string(), |id| format!("&={id}"));
                    let _ = writeln!(self.out, "G\t{rva:x}\t{kind}\t{}_TypeInfo\t", clean(name));
                }
                GlobalKind::Text(text) => {
                    let kind = self.kind(&TypeName::plain("string"));
                    let kind = kind.unwrap_or_else(|| "p".into());
                    let short: String = identifier(text).chars().take(40).collect();
                    let text: String = text.chars().take(400).collect();
                    let _ = writeln!(
                        self.out,
                        "G\t{rva:x}\t{kind}\tstr_{short}\t{}",
                        text.escape_debug()
                    );
                }
                GlobalKind::Other(name) => {
                    let _ = writeln!(self.out, "G\t{rva:x}\tp\t{}\t", clean(name));
                }
            }
        }
    }
}

fn nesting(name: &TypeName) -> usize {
    name.args
        .iter()
        .map(|arg| 1 + nesting(arg))
        .max()
        .unwrap_or(0)
}

/// The type arguments in `List<int>.Get<string>`, for the method `Get<T>`.
fn instance_args(instance: &str, method: &str) -> Vec<TypeName> {
    let bare = |name: &str| match name.ends_with('>') {
        // `<Foo>b__0` starts with a bracket and has no arguments.
        true => top_open(name).unwrap_or(name.len()),
        false => name.len(),
    };
    let own = &instance[bare(instance)..];
    let own = own.strip_prefix('<').and_then(|own| own.strip_suffix('>'));
    let has_own = bare(method) < method.len();
    let method = &method[..bare(method)];
    let class = if has_own {
        &instance[..bare(instance)]
    } else {
        instance
    };
    let class = class
        .strip_suffix(method)
        .and_then(|class| class.strip_suffix('.'))
        .unwrap_or(class);
    let mut args = TypeName::parse(class).args;
    if has_own && let Some(own) = own {
        args.extend(names::split_top(own, ',').map(TypeName::parse));
    }
    args
}

/// Where the bracket opens that the text ends with, unless it starts a name.
fn top_open(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    let at = text.char_indices().rev().find_map(|(at, c)| {
        match c {
            '>' => depth += 1,
            '<' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })?;
    (at > 0 && !text[..at].ends_with('.')).then_some(at)
}

/// The first dot outside brackets, except one that starts a name such as `.ctor`.
fn top_dot(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    text.char_indices().find_map(|(at, c)| {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            '.' if depth == 0 && at > 0 => return Some(at),
            _ => {}
        }
        None
    })
}

/// A name without what Ghidra or the format of the file does not take.
fn clean(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect()
}

/// A name C code can use.
fn identifier(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_give_the_arguments_of_the_class_and_the_method() {
        for (instance, method, expected) in [
            ("List<int>..ctor", ".ctor", vec!["int"]),
            (
                "Pool<int, Foo<bool>>.Rent",
                "Rent",
                vec!["int", "Foo<bool>"],
            ),
            ("Object.Get<object>", "Get<T>", vec!["object"]),
            (
                "Pool<int>.System.IFoo<T>.Add",
                "System.IFoo<T>.Add",
                vec!["int"],
            ),
            (
                "Pool<int>.Map<string, long>",
                "Map<A, B>",
                vec!["int", "string", "long"],
            ),
            ("Pool<int>.<Fill>b__0", "<Fill>b__0", vec!["int"]),
        ] {
            let args: Vec<String> = instance_args(instance, method)
                .iter()
                .map(TypeName::to_string)
                .collect();
            assert_eq!(args, expected, "{instance}");
        }
    }

    #[test]
    fn names_are_written_without_what_ghidra_does_not_take() {
        assert_eq!(clean("UI.Pool<Game.Key, int>"), "UI.Pool<Game.Key,int>");
        assert_eq!(
            identifier("<Speed>k__BackingField"),
            "_Speed_k__BackingField"
        );
    }
}
