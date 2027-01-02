//! What an IL2CPP dump says about types beyond their fields: which assembly and namespace
//! each is in, what it derives from, and how generic ones are laid out.
//!
//! A dump leaves things open: bases have no namespace, and the fields of a generic class
//! have no offsets, since each instance of it has its own. What is worked out here instead
//! is marked as inferred, and what stays open is left out.

pub mod names;
pub mod recovered;
pub mod refs;

pub use names::{Kind, TypeName};

use crate::adapters::generic::csharp_size;
use crate::model::EngineModel;
use makingrest_wbcore::Confidence;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Deeper nesting than this is a loop made by two types with the same name.
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub pointer_size: u64,
    /// The base address the dump's own addresses were made with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<u64>,
    /// Every type of the dump. The fields of classes and structs are in the model.
    pub types: Vec<TypeDef>,
    /// The functions of methods of generic types, one for each group of instances.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<Instance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub globals: Vec<Global>,
    /// Where a class object keeps the pointer to its static fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_fields_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeDef {
    /// The name in the model, which no other type has.
    pub name: String,
    /// The name as the dump writes it wherever the type is used, without a namespace.
    pub display: String,
    #[serde(with = "kind_text")]
    pub kind: Kind,
    /// Empty for the global namespace, and none when the dump leaves it open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assembly: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// The base class, by its name in the model when that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Several types have the name of the base, and this is only the likeliest.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parent_inferred: bool,
    /// The type of the numbers of an enum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underlying: Option<String>,
}

/// One function that serves a method for the generic instances `names`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub class: String,
    pub method: usize,
    pub rva: u64,
    pub names: Vec<String>,
}

/// A variable the runtime fills in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Global {
    pub rva: u64,
    #[serde(flatten)]
    pub what: GlobalKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "name")]
pub enum GlobalKind {
    /// The class object of a type, by its full name.
    TypeInfo(String),
    /// A string literal.
    Text(String),
    /// Anything else, by the dumper's name for it.
    Other(String),
}

pub(crate) mod kind_text {
    use super::Kind;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn text(kind: Kind) -> &'static str {
        match kind {
            Kind::Class => "class",
            Kind::Struct => "struct",
            Kind::Enum => "enum",
            Kind::Interface => "interface",
        }
    }

    pub fn parse(text: &str) -> Kind {
        match text {
            "struct" => Kind::Struct,
            "enum" => Kind::Enum,
            "interface" => Kind::Interface,
            _ => Kind::Class,
        }
    }

    pub fn serialize<S: Serializer>(kind: &Kind, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(text(*kind))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Kind, D::Error> {
        Ok(parse(&String::deserialize(d)?))
    }
}

impl TypeDef {
    pub fn params(&self) -> Vec<String> {
        TypeName::parse(&self.display)
            .args
            .iter()
            .map(TypeName::to_string)
            .collect()
    }

    /// The name with its namespace, as the dumper's `script.json` writes it.
    pub fn full_name(&self) -> Option<String> {
        Some(qualified(self.namespace.as_deref()?, &self.display))
    }
}

pub(crate) fn qualified(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{namespace}.{name}")
    }
}

/// What a value of a type takes up, and how to read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub size: u64,
    pub align: u64,
    pub reference: bool,
}

/// What a type name refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    One(usize),
    Several(Vec<usize>),
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FieldDef {
    name: String,
    ty: String,
    /// None when the dump has none.
    offset: Option<u64>,
    /// 0 when unknown.
    size: u64,
    is_static: bool,
    inferred: bool,
    /// How to get to a static field, where the dump says.
    static_path: Option<Value>,
}

/// A field of an instance, declared by its class or a base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// The name of the class that declares it.
    pub class: String,
    pub name: String,
    /// With type parameters replaced by what this instance has for them.
    pub ty: String,
    pub offset: Option<u64>,
    pub size: u64,
    /// Whether the field holds a pointer to an object.
    pub reference: bool,
    /// The offset does not come from the dump, or belongs to a base that is only likely.
    pub inferred: bool,
    /// The type arguments change the field, so what is stored for its class is not it.
    pub instantiated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    /// Fields of the bases first.
    pub fields: Vec<Slot>,
    /// Where the last field ends, when that is known.
    pub end: Option<u64>,
    /// A base the dump does not have, so its fields are missing.
    pub missing_base: Option<String>,
}

/// The types of a dump with their fields, to find and lay out.
#[derive(Debug, Default)]
pub struct Types {
    pointer: u64,
    types: Vec<TypeDef>,
    params: Vec<Vec<String>>,
    fields: Vec<Vec<FieldDef>>,
    by_name: HashMap<String, usize>,
    /// By path and number of type parameters, as names are written in a dump.
    by_display: HashMap<(String, usize), Vec<usize>>,
    /// The same for the names in the model and those with a namespace.
    by_path: HashMap<(String, usize), Vec<usize>>,
    by_full: HashMap<String, Vec<usize>>,
    shapes: RefCell<HashMap<String, Option<Shape>>>,
}

impl Types {
    fn new(pointer: u64, types: Vec<TypeDef>) -> Self {
        let mut out = Self {
            pointer,
            fields: vec![Vec::new(); types.len()],
            ..Self::default()
        };
        for (at, ty) in types.iter().enumerate() {
            out.by_name.entry(ty.name.clone()).or_insert(at);
            let name = TypeName::parse(&ty.display);
            out.by_display
                .entry((name.path, name.args.len()))
                .or_default()
                .push(at);
            let full = ty.full_name();
            let mut paths = HashSet::from([TypeName::parse(&ty.name).path]);
            paths.extend(full.as_deref().map(|full| TypeName::parse(full).path));
            for path in paths {
                let arity = ty.params().len();
                out.by_path.entry((path, arity)).or_default().push(at);
            }
            if let Some(full) = full {
                out.by_full.entry(full).or_default().push(at);
            }
            out.params.push(ty.params());
        }
        out.types = types;
        out
    }

    /// None when the model has no IL2CPP metadata.
    pub fn of_model(model: &EngineModel) -> Option<Self> {
        let meta = model.il2cpp.as_ref()?;
        let mut out = Self::new(meta.pointer_size, meta.types.clone());
        for class in &model.classes {
            let Some(at) = out.by_name.get(&class.name).copied() else {
                continue;
            };
            out.fields[at] = class
                .fields
                .iter()
                .map(|f| FieldDef {
                    name: f.name.clone(),
                    ty: f.ty.clone(),
                    offset: (f.confidence != Confidence::Low).then_some(f.offset),
                    size: f.size,
                    is_static: f.is_static,
                    inferred: false,
                    static_path: f.static_path.clone(),
                })
                .collect();
        }
        Some(out)
    }

    /// The types as `apply_to_db` stored them: the value of each `class` and `field` fact,
    /// and whether the fact is only inferred.
    pub fn of_facts<'a>(
        classes: impl IntoIterator<Item = (&'a str, &'a Value)>,
        fields: impl IntoIterator<Item = (&'a Value, bool)>,
    ) -> Option<Self> {
        let mut pointer = None;
        let text = |value: &Value, key: &str| value[key].as_str().map(str::to_string);
        let types: Vec<TypeDef> = classes
            .into_iter()
            .filter_map(|(name, value)| {
                pointer = pointer.or(value["pointer_size"].as_u64());
                Some(TypeDef {
                    name: name.to_string(),
                    display: text(value, "display")?,
                    kind: kind_text::parse(value["kind"].as_str()?),
                    namespace: text(value, "namespace"),
                    assembly: text(value, "assembly"),
                    index: value["index"].as_u64().map(|index| index as u32),
                    parent: text(value, "parent"),
                    parent_inferred: value["parent_inferred"] == true,
                    underlying: text(value, "underlying"),
                })
            })
            .collect();
        let mut out = Self::new(pointer?, types);
        // Facts come by key, but the order of the fields decides where they go.
        let mut fields: Vec<(&Value, bool)> = fields.into_iter().collect();
        fields.sort_by_key(|(value, _)| value["order"].as_u64());
        for (value, inferred) in fields {
            let (Some(class), Some(name)) = (value["class"].as_str(), value["field"].as_str())
            else {
                continue;
            };
            let Some(at) = out.by_name.get(class).copied() else {
                continue;
            };
            // An offset that was worked out is worked out again for each instance.
            let own = !(inferred && value["computed"] == true);
            out.fields[at].push(FieldDef {
                name: name.to_string(),
                ty: text(value, "ty").unwrap_or_default(),
                offset: value["offset"].as_u64().filter(|_| own),
                size: value["size"].as_u64().unwrap_or(0),
                is_static: value["static"] == true,
                inferred,
                static_path: value.get("static_path").cloned(),
            });
        }
        Some(out)
    }

    pub fn get(&self, at: usize) -> &TypeDef {
        &self.types[at]
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    /// The type a name in the dump refers to.
    pub fn resolve(&self, name: &TypeName) -> Found {
        // Names in the model are only longer than those in a dump when that tells types
        // apart, so a hit here is meant.
        let key = (name.path.clone(), name.args.len());
        match self.by_display.get(&key).map(Vec::as_slice) {
            Some([one]) => return Found::One(*one),
            Some(several) => return Found::Several(several.to_vec()),
            None => {}
        }
        let keyword = match name.path.as_str() {
            "string" => "String",
            "object" => "Object",
            _ => return self.find_unique(name).map_or(Found::Nothing, Found::One),
        };
        match self
            .by_full
            .get(&format!("System.{keyword}"))
            .map(Vec::as_slice)
        {
            Some([one]) => Found::One(*one),
            _ => Found::Nothing,
        }
    }

    fn find_unique(&self, name: &TypeName) -> Option<usize> {
        if name.args.is_empty()
            && let Some(at) = self.by_name.get(&name.path)
        {
            return Some(*at);
        }
        // `UI.Pool<int>` for the definition `UI.Pool<T>`.
        let key = (name.path.clone(), name.args.len());
        match self.by_path.get(&key)?.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }
    /// The type someone asks for by the name in the model, with its namespace, or as
    /// pseudocode writes it. The exact name wins over types that only end the same way.
    pub fn find(&self, name: &str) -> Result<(usize, Vec<TypeName>), Vec<String>> {
        if let Some(at) = self.by_name.get(name) {
            return Ok((*at, Vec::new()));
        }
        let parsed = TypeName::parse(&name.replace("::", "."));
        // With spaces as names in the model have them.
        let name = parsed.to_string();
        if let Some(at) = self.by_name.get(&name) {
            return Ok((*at, Vec::new()));
        }
        match self.by_full.get(&name).map(Vec::as_slice) {
            Some([at]) => return Ok((*at, Vec::new())),
            // Two assemblies have it.
            Some(several) if !several.is_empty() => {
                return Err(several
                    .iter()
                    .map(|at| self.types[*at].name.clone())
                    .collect());
            }
            _ => {}
        }
        let found = match self.find_unique(&parsed) {
            Some(at) => Found::One(at),
            None => self.resolve(&parsed),
        };
        match found {
            Found::One(at) => Ok((at, parsed.args)),
            Found::Several(several) => Err(several
                .iter()
                .map(|at| self.types[*at].name.clone())
                .collect()),
            Found::Nothing => Err(Vec::new()),
        }
    }

    /// The size and alignment of a value of this type, or none when the dump leaves it open.
    pub fn shape(&self, ty: &str) -> Option<Shape> {
        let (ty, by_address) = names::by_address(ty);
        self.shape_of(&TypeName::parse(ty), by_address, 0)
    }

    fn pointer_shape(&self, reference: bool) -> Shape {
        Shape {
            size: self.pointer,
            align: self.pointer,
            reference,
        }
    }

    fn shape_of(&self, name: &TypeName, by_address: bool, depth: usize) -> Option<Shape> {
        if by_address || !name.suffix.is_empty() {
            return Some(self.pointer_shape(name.suffix.ends_with(']')));
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let value = |size| {
            Some(Shape {
                size,
                align: size,
                reference: false,
            })
        };
        match name.path.as_str() {
            "bool" | "byte" | "sbyte" => return value(1),
            "char" | "short" | "ushort" => return value(2),
            "int" | "uint" | "float" => return value(4),
            "long" | "ulong" | "double" => return value(8),
            "IntPtr" | "UIntPtr" | "nint" | "nuint" => return Some(self.pointer_shape(false)),
            "string" | "object" => return Some(self.pointer_shape(true)),
            _ => {}
        }
        let key = name.to_string();
        if let Some(known) = self.shapes.borrow().get(&key) {
            return *known;
        }
        let shape = match self.resolve(name) {
            Found::One(at) => self.shape_at(at, &name.args, depth),
            Found::Several(several) => {
                // It does not matter which one is meant if they are all alike.
                let mut shapes = several
                    .iter()
                    .map(|at| self.shape_at(*at, &name.args, depth));
                let first = shapes.next().flatten();
                first.filter(|_| shapes.all(|shape| shape == first))
            }
            Found::Nothing => match csharp_size(&key) {
                0 => None,
                size => Some(Shape {
                    size,
                    align: size.min(4),
                    reference: false,
                }),
            },
        };
        self.shapes.borrow_mut().insert(key, shape);
        shape
    }

    fn shape_at(&self, at: usize, args: &[TypeName], depth: usize) -> Option<Shape> {
        let ty = &self.types[at];
        match ty.kind {
            Kind::Class | Kind::Interface => Some(self.pointer_shape(true)),
            Kind::Enum => {
                let number = ty.underlying.as_deref().unwrap_or("int");
                self.shape_of(&TypeName::parse(number), false, depth + 1)
            }
            Kind::Struct => {
                // The compiler gives these a size the fields do not show.
                if let Some((_, size)) = ty.display.split_once("__StaticArrayInitTypeSize=") {
                    let size = size.split('_').next()?.parse().ok()?;
                    return Some(Shape {
                        size,
                        align: 1,
                        reference: false,
                    });
                }
                if ty.display.ends_with("e__FixedBuffer") {
                    return None;
                }
                let mut end = 0;
                let mut align = 1;
                for slot in self.lay_out(at, args, depth + 1).fields {
                    let shape = self.shape_of(&TypeName::parse(&slot.ty), false, depth + 1)?;
                    end = end.max(slot.offset? + shape.size);
                    align = align.max(shape.align);
                }
                Some(Shape {
                    // An empty struct still takes a byte.
                    size: end.max(1).next_multiple_of(align),
                    align,
                    reference: false,
                })
            }
        }
    }

    /// The instance fields of a type with these type arguments, those of its bases first.
    /// Without arguments, the parameters of a generic type stand for classes, as they do in
    /// the code that the runtime shares between all instances with classes.
    pub fn layout(&self, at: usize, args: &[TypeName]) -> Layout {
        self.lay_out(at, args, 0)
    }

    fn lay_out(&self, at: usize, args: &[TypeName], depth: usize) -> Layout {
        let ty = &self.types[at];
        let params = &self.params[at];
        let is_open = args.len() != params.len();
        let open: Vec<TypeName>;
        let args = if is_open {
            open = vec![TypeName::plain("object"); params.len()];
            &open
        } else {
            args
        };
        let mut layout = match (&ty.parent, ty.kind) {
            (Some(parent), Kind::Class) => {
                let parent = TypeName::parse(parent).substitute(params, args);
                match self.resolve_parent(&parent) {
                    Some(base) if base != at && depth <= MAX_DEPTH => {
                        let mut layout = self.lay_out(base, &parent.args, depth + 1);
                        for slot in &mut layout.fields {
                            slot.inferred |= ty.parent_inferred;
                        }
                        // Nothing is put into the padding at the end of a base.
                        layout.end = layout.end.map(|end| end.next_multiple_of(self.pointer));
                        layout
                    }
                    _ => Layout {
                        missing_base: Some(parent.to_string()),
                        ..Layout::default()
                    },
                }
            }
            (None, Kind::Class) => Layout {
                end: Some(2 * self.pointer),
                ..Layout::default()
            },
            _ => Layout {
                end: Some(0),
                ..Layout::default()
            },
        };
        let own: Vec<&FieldDef> = self.fields[at].iter().filter(|f| !f.is_static).collect();
        // The fields of a class are behind those of its bases. Any that are not were worked
        // out wrong.
        if let Some(first) = own.iter().filter_map(|f| f.offset).min()
            && ty.kind == Kind::Class
        {
            for slot in &mut layout.fields {
                if slot.inferred && slot.offset.is_some_and(|at| at + slot.size.max(1) > first) {
                    slot.offset = None;
                }
            }
        }
        for field in own {
            let written = TypeName::parse(&field.ty);
            let real = written.substitute(params, args);
            let shape = self.shape_of(&real, false, depth + 1);
            let size = shape.map_or(field.size, |shape| shape.size);
            let offset = field.offset.or_else(|| {
                // In the order they are declared, each at the next place it fits.
                Some(layout.end?.next_multiple_of(shape?.align))
            });
            layout.end = offset
                .filter(|_| size > 0)
                .map(|at| layout.end.unwrap_or(0).max(at + size));
            layout.fields.push(Slot {
                class: ty.name.clone(),
                name: field.name.clone(),
                ty: if is_open {
                    field.ty.clone()
                } else {
                    real.to_string()
                },
                offset,
                size,
                reference: shape.is_some_and(|shape| shape.reference),
                inferred: field.offset.is_none() || field.inferred,
                instantiated: !is_open && !params.is_empty(),
            });
        }
        layout
    }

    fn resolve_parent(&self, parent: &TypeName) -> Option<usize> {
        self.find_unique(parent)
            .or_else(|| match self.resolve(parent) {
                Found::One(at) => Some(at),
                _ => None,
            })
    }

    /// The type to read a value as: an enum is its number, and a class a pointer.
    pub fn read_as(&self, ty: &str) -> String {
        if self.shape(ty).is_some_and(|shape| shape.reference) {
            return "object".to_string();
        }
        match self.resolve(&TypeName::parse(ty)) {
            Found::One(at) if self.types[at].kind == Kind::Enum => {
                let number = self.types[at].underlying.as_deref();
                number.unwrap_or("int").to_string()
            }
            _ => ty.to_string(),
        }
    }

    /// The names of the static fields a type declares. Statics are not inherited: a base has
    /// storage of its own.
    pub fn statics(&self, at: usize) -> impl Iterator<Item = &str> {
        self.fields[at]
            .iter()
            .filter(|f| f.is_static)
            .map(|f| f.name.as_str())
    }

    /// The likeliest of several base classes, and whether it is the only possible one.
    fn choose_parent(&self, child: usize, name: &TypeName) -> Option<(usize, bool)> {
        let candidates = match self.resolve(name) {
            Found::One(at) => {
                return (at != child && self.types[at].kind == Kind::Class).then_some((at, true));
            }
            Found::Several(several) => several,
            Found::Nothing => return None,
        };
        let offsets = |at: usize| {
            let offsets = self.fields[at].iter().filter(|f| !f.is_static);
            offsets.filter_map(|f| f.offset)
        };
        let own = offsets(child).min();
        let possible: Vec<usize> = candidates
            .into_iter()
            .filter(|at| *at != child && self.types[*at].kind == Kind::Class)
            // Fields of a base are in front of the class's own.
            .filter(|at| {
                own.zip(offsets(*at).max())
                    .is_none_or(|(own, base)| base < own)
            })
            .collect();
        if let [one] = possible[..] {
            return Some((one, true));
        }
        // C# looks in the namespace of the class first, and then in those around it.
        let mut scope = self.types[child].namespace.as_deref()?;
        loop {
            let near: Vec<usize> = possible
                .iter()
                .copied()
                .filter(|at| self.types[*at].namespace.as_deref() == Some(scope))
                .collect();
            let assembly = &self.types[child].assembly;
            let own: Vec<usize> = near
                .iter()
                .copied()
                .filter(|at| self.types[*at].assembly == *assembly)
                .collect();
            if let [one] = own[..] {
                return Some((one, false));
            }
            if let [one] = near[..] {
                return Some((one, false));
            }
            if !near.is_empty() || scope.is_empty() {
                return None;
            }
            scope = scope.rsplit_once('.').map_or("", |(outer, _)| outer);
        }
    }
}

/// Works out the base class of every type from the first name after its colon, which is
/// that of an interface when there is no base. `bases` has the names for each type, and
/// `known` the full name of a base with every sign replaced, where the dump gives it.
pub(crate) fn link_parents(
    model: &mut EngineModel,
    bases: &HashMap<String, Vec<String>>,
    known: impl Fn(&TypeDef) -> Option<String>,
) {
    let Some(types) = Types::of_model(model) else {
        return;
    };
    let mut parents: HashMap<String, (Option<String>, bool)> = HashMap::new();
    for (at, ty) in types.types.iter().enumerate() {
        let Some(first) = bases.get(&ty.name).and_then(|bases| bases.first()) else {
            continue;
        };
        if ty.kind != Kind::Class {
            continue;
        }
        let name = TypeName::parse(first);
        let found = types.resolve(&name);
        let all = match &found {
            Found::One(at) => vec![*at],
            Found::Several(several) => several.clone(),
            Found::Nothing => Vec::new(),
        };
        let is_interface = if all.is_empty() {
            let mut letters = name.path.rsplit('.').next().unwrap_or("").chars();
            letters.next() == Some('I') && letters.next().is_some_and(char::is_uppercase)
        } else {
            all.iter()
                .all(|at| types.types[*at].kind == Kind::Interface)
        };
        if is_interface {
            continue;
        }
        let stated = known(ty).and_then(|flat| {
            let mut hits = all.iter().copied().filter(|at| {
                types.types[*at].kind == Kind::Class
                    && types.types[*at]
                        .full_name()
                        .is_some_and(|full| identifier(&full) == flat)
            });
            let hit = hits.next()?;
            hits.next().is_none().then_some((hit, true))
        });
        let parent = match stated.or_else(|| types.choose_parent(at, &name)) {
            Some((base, is_certain)) => {
                let mut real = TypeName::parse(&types.types[base].name);
                real.args = name.args.clone();
                (Some(real.to_string()), !is_certain)
            }
            // It says at least that there is a base whose fields are missing.
            None => (Some(first.clone()), true),
        };
        parents.insert(ty.name.clone(), parent);
    }
    for class in &mut model.classes {
        class.parent = parents.get(&class.name).and_then(|(name, _)| name.clone());
    }
    let meta = model.il2cpp.as_mut().expect("types come from it");
    for ty in &mut meta.types {
        if let Some((parent, inferred)) = parents.remove(&ty.name) {
            ty.parent = parent;
            ty.parent_inferred = inferred;
        }
    }
}

/// A name as `il2cpp.h` writes it.
pub(crate) fn identifier(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Marks the fields the dumper had no offset for, where it prints 0. No field of an object
/// is at 0, as its header is there. The dumper has no offsets for generic types at all,
/// since each instance of one has its own.
pub(crate) fn mark_unknown(model: &mut EngineModel) {
    let Some(types) = Types::of_model(model) else {
        return;
    };
    for class in &mut model.classes {
        let Some(at) = types.by_name.get(&class.name).copied() else {
            continue;
        };
        let is_generic = !types.params[at].is_empty();
        let mut instance = class.fields.iter().filter(|f| !f.is_static);
        let has_offsets = instance.any(|f| f.offset != 0)
            || (types.types[at].kind == Kind::Struct && !is_generic);
        for field in &mut class.fields {
            let is_known = if field.is_static {
                !is_generic
            } else {
                has_offsets && (field.offset != 0 || types.types[at].kind != Kind::Class)
            };
            if !is_known {
                field.confidence = Confidence::Low;
            }
        }
    }
}

/// Puts what the layouts show into the fields of the model: sizes of types the dump
/// declares, and likely offsets for fields it has none for.
pub(crate) fn fill_fields(model: &mut EngineModel) {
    let Some(types) = Types::of_model(model) else {
        return;
    };
    for class in &mut model.classes {
        let Some(at) = types.by_name.get(&class.name).copied() else {
            continue;
        };
        let layout = types.layout(at, &[]);
        let mut slots = layout.fields.iter().filter(|slot| slot.class == class.name);
        let is_generic = !types.params[at].is_empty();
        if class.size.is_none() && types.types[at].kind == Kind::Struct && !is_generic {
            class.size = types.shape_at(at, &[], 0).map(|shape| shape.size);
        }
        for (field, def) in class.fields.iter_mut().zip(&types.fields[at]) {
            if let Some(shape) = types.shape(&field.ty) {
                field.size = shape.size;
            }
            if field.is_static {
                if def.offset.is_none() {
                    field.confidence = Confidence::Low;
                }
                continue;
            }
            let Some(slot) = slots.next() else { break };
            if def.offset.is_none() {
                field.confidence = Confidence::Low;
                field.offset = slot.offset.unwrap_or(0);
            }
        }
    }
}

/// What to store for a type besides its fields.
pub(crate) fn class_fact(meta: &Metadata, ty: &TypeDef) -> Value {
    json!({
        "kind": kind_text::text(ty.kind),
        "display": ty.display,
        "namespace": ty.namespace,
        "assembly": ty.assembly,
        "index": ty.index,
        "parent": ty.parent,
        "parent_inferred": ty.parent_inferred,
        "underlying": ty.underlying,
        "pointer_size": meta.pointer_size,
    })
}

/// What to add to the stored value of each field.
pub(crate) struct FieldNotes<'a> {
    model: &'a EngineModel,
    types: Types,
    type_infos: HashMap<&'a str, u64>,
    /// The offsets in the model that were worked out, by class.
    laid: HashMap<String, HashSet<String>>,
}

impl<'a> FieldNotes<'a> {
    pub fn new(model: &'a EngineModel) -> Option<Self> {
        let types = Types::of_model(model)?;
        let meta = model.il2cpp.as_ref()?;
        let type_infos = meta
            .globals
            .iter()
            .filter_map(|global| match &global.what {
                GlobalKind::TypeInfo(name) => match types.by_full.get(name)?.as_slice() {
                    [at] => Some((*at, global.rva)),
                    _ => None,
                },
                _ => None,
            })
            .map(|(at, rva)| (meta.types[at].name.as_str(), rva))
            .collect();
        Some(Self {
            model,
            types,
            type_infos,
            laid: HashMap::new(),
        })
    }

    /// `order` is the position of the field in its class.
    pub fn add(&mut self, class: &str, order: usize, value: &mut Value) {
        let Some(at) = self.types.by_name.get(class).copied() else {
            return;
        };
        let Some(field) = self.types.fields[at].get(order) else {
            return;
        };
        value["order"] = order.into();
        if self.types.shape(&field.ty).is_some_and(|s| s.reference) {
            value["reference"] = true.into();
        }
        let is_generic = !self.types.params[at].is_empty();
        if field.is_static {
            // Each instance of a generic class has statics of its own.
            if field.offset.is_none() || is_generic {
                value["offset"] = Value::Null;
                return;
            }
            let meta = self.model.il2cpp.as_ref().expect("checked in `new`");
            if let (Some(rva), Some(statics)) =
                (self.type_infos.get(class), meta.static_fields_offset)
            {
                value["static_path"] = json!({
                    "base_rva": format!("0x{rva:x}"),
                    "offsets": [format!("0x{statics:x}"), format!("0x{:x}", field.offset.unwrap_or(0))],
                });
            }
            return;
        }
        if field.offset.is_some() {
            return;
        }
        let known = self.laid.entry(class.to_string()).or_insert_with(|| {
            let layout = self.types.layout(at, &[]);
            let own = layout.fields.into_iter().filter(|slot| slot.class == class);
            own.filter(|slot| slot.offset.is_some())
                .map(|slot| slot.name)
                .collect()
        });
        value["computed"] = true.into();
        if !known.contains(&field.name) {
            value["offset"] = Value::Null;
        }
    }
}
