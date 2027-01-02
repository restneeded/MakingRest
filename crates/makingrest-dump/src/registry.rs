//! Projects an engine model into the semantic graph of the artifact registry. Nothing is
//! stored: the caller adds the identity and source of the dump and imports the result.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `engine_model` | `model` | `engine`, `source`, `discarded`, `pointer_size`, `image_base`, `static_fields_offset` |
//! | `class`, `struct`, `interface` | `type:NAME` | `size`, `parent`, `parent_resolution`, `parent_candidates`, `interfaces`, and for IL2CPP `display`, `namespace`, `assembly`, `index` |
//! | `enum` | `enum:NAME` | `underlying`, and the same for IL2CPP |
//! | `field` | `TYPE/field:NAME` | `type`, `offset`, `size`, `confidence`, `access`, `static`, `static_address`, `static_path`, `bit`, `computed`, `reference` |
//! | `method` | `TYPE/method:SIGNATURE` | `rva`, `signature`, `instance_rvas` |
//! | `enum_value` | `ENUM/value:NAME` | `value` |
//!
//! Numbers are integers. What the dump does not say is left out, such as a field size of 0.
//! A `%`, `/`, or `#` in a name is escaped in keys as in a URL. So `#2` at the end of a key
//! always means the second thing of that name in the source, which also has `occurrence`.
//! A method without a signature goes by its name.
//!
//! # Edges
//!
//! `contains` goes from the model to its types and from those to their members, `inherits` to
//! the base class, and `implements` to an interface. The ordinal is the place in the source.
//! A base or interface that is missing or ambiguous has no edge. The type still has its name,
//! with a resolution of `exact`, `inferred`, `ambiguous`, or `unresolved`.
//!
//! # Diagnostics
//!
//! The registry keeps few, so only the first [`MAX_LISTED`] of each code are listed, and one
//! more says how many there are in all.

use crate::il2cpp::{FieldNotes, Kind, Metadata, TypeDef, TypeName, kind_text};
use crate::model::{Class, EngineModel, EnumDef, Field, Method, simple_name};
use makingrest_bindb::registry::{self, Adapter, Diagnostic, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};

/// How many diagnostics of one code are listed one by one. With every code used, they still
/// fit into [`registry::MAX_DIAGNOSTICS`].
pub const MAX_LISTED: usize = 12;

const MODEL_KEY: &str = "model";

/// The graph of a model, as [`registry::ArtifactImport`] takes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Projection {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub diagnostics: Vec<Diagnostic>,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same model gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "engine-model".into(),
        version: "1".into(),
    }
}

/// Makes the graph of `model`. The same model always gives the same one. A model that does not
/// fit into the limits of the registry fails with `RegistryArtifactInvalid`.
pub fn project(model: &EngineModel) -> WbResult<Projection> {
    let types = Types::new(model);
    check_count(model, types.all.len())?;
    let mut out = Builder::default();
    out.model(model);
    let mut notes = FieldNotes::new(model);
    let instances = out.instances(model, &types);
    for (at, ty) in types.all.iter().enumerate() {
        out.ty(model, &types, at);
        if let Some(class) = ty.class {
            // The notes go by name, so they cannot tell classes with the same one apart.
            let notes = notes
                .as_mut()
                .filter(|_| types.named(&class.name).len() == 1);
            out.fields(&ty.key, class, notes);
            out.methods(
                &ty.key,
                class,
                instances.get(&at).unwrap_or(&BTreeMap::new()),
            );
        }
        if let Some(one) = ty.values {
            out.values(&ty.key, one);
        }
    }
    for name in model.interfaces.keys() {
        if types.named(name).is_empty() {
            out.diagnostics.add(
                Code::UnknownInterfaceOwner,
                format!("type:{}", escaped(name)),
                "the dump lists interfaces for a type it does not have",
            );
        }
    }
    let out = Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    };
    registry::check_graph(&out.nodes, &out.edges, &out.diagnostics)?;
    Ok(out)
}

/// Fails before a graph that is too large is made.
fn check_count(model: &EngineModel, types: usize) -> WbResult<()> {
    let members = model
        .classes
        .iter()
        .map(|c| c.fields.len() + c.methods.len());
    let values = model.enums.iter().map(|e| e.values.len());
    let count = 1 + types + members.chain(values).sum::<usize>();
    if count > registry::MAX_NODES {
        return Err(TypedFailure::new(
            "RegistryArtifactInvalid",
            format!(
                "the dump makes {count} nodes, more than the limit of {}",
                registry::MAX_NODES
            ),
            "import a dump of fewer types, such as one assembly or package at a time",
        ));
    }
    Ok(())
}

/// A name as a part of a key, without the signs that keys are put together with.
pub(crate) fn escaped(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '%' => out.push_str("%25"),
            '/' => out.push_str("%2F"),
            '#' => out.push_str("%23"),
            _ => out.push(c),
        }
    }
    out
}

/// Tells things with the same key apart by their order in the source.
#[derive(Default)]
pub(crate) struct Keys {
    /// How many have the key, in the order they were first seen.
    seen: Vec<(String, usize)>,
    at: HashMap<String, usize>,
}

impl Keys {
    /// The key to use, and the how manieth with it this is.
    pub(crate) fn take(&mut self, key: String) -> (String, usize) {
        let at = *self.at.entry(key.clone()).or_insert_with(|| {
            self.seen.push((key.clone(), 0));
            self.seen.len() - 1
        });
        self.seen[at].1 += 1;
        match self.seen[at].1 {
            1 => (key, 1),
            count => (format!("{key}#{count}"), count),
        }
    }

    pub(crate) fn repeated(self) -> impl Iterator<Item = (String, usize)> {
        self.seen.into_iter().filter(|(_, count)| *count > 1)
    }
}

/// A type of the model, with all that its parts say about it.
struct Type<'a> {
    name: &'a str,
    key: String,
    occurrence: usize,
    class: Option<&'a Class>,
    values: Option<&'a EnumDef>,
    def: Option<&'a TypeDef>,
}

impl Type<'_> {
    fn kind(&self) -> &'static str {
        match (self.def, self.values) {
            (_, Some(_)) => "enum",
            (Some(def), _) => kind_text::text(def.kind),
            _ => "class",
        }
    }
}

enum Resolved {
    Exact(usize),
    /// The likeliest one, or the only one that ends the same way.
    Inferred(usize),
    /// How many it could be.
    Ambiguous(usize),
    Missing,
}

impl Resolved {
    fn of(candidates: &[usize], exact: bool) -> Self {
        match candidates {
            [] => Self::Missing,
            [one] if exact => Self::Exact(*one),
            [one] => Self::Inferred(*one),
            several => Self::Ambiguous(several.len()),
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Exact(_) => "exact",
            Self::Inferred(_) => "inferred",
            Self::Ambiguous(_) => "ambiguous",
            Self::Missing => "unresolved",
        }
    }

    fn found(&self) -> Option<usize> {
        match self {
            Self::Exact(at) | Self::Inferred(at) => Some(*at),
            _ => None,
        }
    }
}

/// The types of a model by the names that others refer to them with. Enums are left out of
/// the names, as nothing derives from one.
struct Types<'a> {
    all: Vec<Type<'a>>,
    keys: Keys,
    by_name: HashMap<&'a str, Vec<usize>>,
    by_simple_name: HashMap<&'a str, Vec<usize>>,
    /// Generic types by path and number of type parameters, and by the end of the path.
    by_path: HashMap<(String, usize), Vec<usize>>,
    by_simple_path: HashMap<(String, usize), Vec<usize>>,
    /// How many IL2CPP types are written this way in the dump.
    displays: HashMap<&'a str, usize>,
}

impl<'a> Types<'a> {
    fn new(model: &'a EngineModel) -> Self {
        let defs: &[TypeDef] = model.il2cpp.as_ref().map_or(&[], |meta| &meta.types);
        let mut unused: HashMap<(&str, bool), VecDeque<usize>> = HashMap::new();
        let mut displays: HashMap<&str, usize> = HashMap::new();
        for (at, def) in defs.iter().enumerate() {
            let key = (def.name.as_str(), def.kind == Kind::Enum);
            unused.entry(key).or_default().push_back(at);
            *displays.entry(&def.display).or_default() += 1;
        }
        let mut is_used = vec![false; defs.len()];
        let mut def_of = |name: &'a str, is_enum: bool| {
            let at = unused.get_mut(&(name, is_enum))?.pop_front()?;
            is_used[at] = true;
            Some(&defs[at])
        };
        let mut found = Vec::new();
        for class in &model.classes {
            let def = def_of(&class.name, false);
            found.push((class.name.as_str(), Some(class), None, def));
        }
        for one in &model.enums {
            let def = def_of(&one.name, true);
            found.push((one.name.as_str(), None, Some(one), def));
        }
        // The model itself has nothing on interfaces.
        for (def, is_used) in defs.iter().zip(is_used) {
            if !is_used {
                found.push((def.name.as_str(), None, None, Some(def)));
            }
        }

        let mut out = Self {
            all: Vec::with_capacity(found.len()),
            keys: Keys::default(),
            by_name: HashMap::new(),
            by_simple_name: HashMap::new(),
            by_path: HashMap::new(),
            by_simple_path: HashMap::new(),
            displays,
        };
        for (at, (name, class, values, def)) in found.into_iter().enumerate() {
            let is_enum = values.is_some() || def.is_some_and(|def| def.kind == Kind::Enum);
            let space = if is_enum { "enum" } else { "type" };
            let (key, occurrence) = out.keys.take(format!("{space}:{}", escaped(name)));
            if !is_enum {
                out.by_name.entry(name).or_default().push(at);
                let simple = simple_name(name);
                out.by_simple_name.entry(simple).or_default().push(at);
                let generic = TypeName::parse(name);
                if !generic.args.is_empty() {
                    let arity = generic.args.len();
                    let simple = simple_name(&generic.path).to_string();
                    let paths = out.by_path.entry((generic.path, arity));
                    paths.or_default().push(at);
                    let paths = out.by_simple_path.entry((simple, arity));
                    paths.or_default().push(at);
                }
            }
            out.all.push(Type {
                name,
                key,
                occurrence,
                class,
                values,
                def,
            });
        }
        out
    }

    fn named(&self, name: &str) -> &[usize] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }

    fn parent(&self, at: usize, parent: &str) -> Resolved {
        let Some(def) = self.all[at].def else {
            return self.resolve(at, parent);
        };
        // The adapter already put the name in the model here if it knows the type.
        let mut found = Resolved::of(self.named(parent), true);
        if matches!(found, Resolved::Missing) {
            let name = TypeName::parse(parent);
            let generic = self.by_path.get(&(name.path, name.args.len()));
            found = Resolved::of(generic.map_or(&[], Vec::as_slice), true);
        }
        match found {
            // A name that only looks like one in the model, since no base can be this.
            Resolved::Exact(base)
                if base == at || self.all[base].def.is_some_and(|d| d.kind != Kind::Class) =>
            {
                Resolved::Missing
            }
            Resolved::Exact(base) if def.parent_inferred => match self.displays.get(parent) {
                // Nothing says whether it was chosen or is only what the dump calls them all.
                Some(&count) if count > 1 => Resolved::Ambiguous(count),
                _ => Resolved::Inferred(base),
            },
            found => found,
        }
    }

    /// Finds what the type at `from` means by a name, as [`crate::Parents`] does. An instance
    /// of a generic type also finds its definition.
    fn resolve(&self, from: usize, name: &str) -> Resolved {
        let generic = TypeName::parse(name);
        let arity = generic.args.len();
        let own = self.all[from].name;
        // From the innermost namespace outward.
        let mut scope = &own[..own.len() - simple_name(own).len()];
        loop {
            let named = self.named(&format!("{scope}{name}"));
            // A type does not derive from itself, so the name is of one further out.
            if !named.is_empty() && named != [from] {
                return Resolved::of(named, true);
            }
            if arity > 0
                && let Some(found) = self
                    .by_path
                    .get(&(format!("{scope}{}", generic.path), arity))
                && found[..] != [from]
            {
                return Resolved::of(found, true);
            }
            if scope.is_empty() {
                break;
            }
            scope = scope[..scope.len() - 1]
                .rfind('.')
                .map_or("", |at| &scope[..at + 1]);
        }
        let simple = self.by_simple_name.get(simple_name(name));
        let simple = simple.or_else(|| {
            let path = simple_name(&generic.path).to_string();
            self.by_simple_path.get(&(path, arity))
        });
        match simple {
            Some(found) if found[..] != [from] => Resolved::of(found, false),
            _ => Resolved::Missing,
        }
    }
}

/// The functions of the generic instances of a class, by the index of the method.
type InstanceRvas = BTreeMap<usize, Vec<u64>>;

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
}

impl Builder {
    /// Adds a node without the properties that are null.
    fn node(&mut self, key: &str, class: &str, name: &str, properties: Value) {
        let Value::Object(properties) = properties else {
            unreachable!("properties are written as objects");
        };
        self.nodes.push(Node {
            key: key.into(),
            class: class.into(),
            name: name.into(),
            transforms: Vec::new(),
            properties: properties
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .collect(),
        });
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, ordinal: usize) {
        self.edges.push(Edge {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
        });
    }

    fn model(&mut self, model: &EngineModel) {
        let discarded: Map<String, Value> = model
            .discarded
            .iter()
            .map(|(what, count)| (what.clone(), json!(count)))
            .collect();
        for (what, count) in &model.discarded {
            self.diagnostics.add(
                Code::Discarded,
                what.clone(),
                format!("the adapter left out {count} of these"),
            );
        }
        let meta = model.il2cpp.as_ref();
        let globals = meta.map_or(0, |meta| meta.globals.len());
        if globals > 0 {
            self.diagnostics.add(
                Code::GlobalsOmitted,
                MODEL_KEY.into(),
                format!("{globals} runtime globals of the dump are not in the graph"),
            );
        }
        let properties = json!({
            "engine": model.engine.as_str(),
            "source": model.source,
            "discarded": (!discarded.is_empty()).then_some(discarded),
            "pointer_size": meta.map(|meta| meta.pointer_size),
            "image_base": meta.and_then(|meta| meta.image_base),
            "static_fields_offset": meta.and_then(|meta| meta.static_fields_offset),
        });
        self.node(MODEL_KEY, "engine_model", "", properties);
    }

    fn ty(&mut self, model: &EngineModel, types: &Types, at: usize) {
        let ty = &types.all[at];
        let mut properties = json!({
            "size": ty.class.and_then(|class| class.size),
            "occurrence": (ty.occurrence > 1).then_some(ty.occurrence),
        });
        if let Some(def) = ty.def {
            properties["display"] = json!(def.display);
            properties["namespace"] = json!(def.namespace);
            properties["assembly"] = json!(def.assembly);
            properties["index"] = json!(def.index);
            properties["underlying"] = json!(def.underlying);
        }
        // Listed once for each name, with the first type that has it.
        if ty.occurrence == 1
            && let Some(&at) = types.keys.at.get(&ty.key)
            && let (_, count @ 2..) = types.keys.seen[at]
        {
            self.diagnostics
                .repeated(Code::DuplicateType, &ty.key, count);
        }

        let parent = match ty.class {
            Some(class) => class.parent.as_deref(),
            None => ty.def.and_then(|def| def.parent.as_deref()),
        };
        if let Some(parent) = parent {
            let found = types.parent(at, parent);
            properties["parent"] = json!(parent);
            properties["parent_resolution"] = json!(found.as_str());
            if let Some(base) = found.found() {
                self.edge(&ty.key, "inherits", &types.all[base].key, 0);
            }
            match found {
                Resolved::Exact(_) => {}
                Resolved::Inferred(_) => self.diagnostics.add(
                    Code::InferredParent,
                    ty.key.clone(),
                    "the dump does not settle the base class, and this is the likeliest one",
                ),
                Resolved::Ambiguous(count) => {
                    properties["parent_candidates"] = json!(count);
                    self.diagnostics.add(
                        Code::AmbiguousParent,
                        ty.key.clone(),
                        format!("{count} types have the name of the base class"),
                    );
                }
                Resolved::Missing => self.diagnostics.add(
                    Code::UnresolvedParent,
                    ty.key.clone(),
                    "the dump does not have the base class",
                ),
            }
        }

        let is_enum = ty.kind() == "enum";
        if let Some(interfaces) = model.interfaces.get(ty.name).filter(|_| !is_enum) {
            properties["interfaces"] = self.interfaces(types, at, interfaces);
        }
        self.node(&ty.key, ty.kind(), ty.name, properties);
        self.edge(MODEL_KEY, "contains", &ty.key, at);
    }

    fn interfaces(&mut self, types: &Types, at: usize, interfaces: &[String]) -> Value {
        let ty = &types.all[at];
        // The model has them by name, so they can be those of another type with this one.
        let owners = types.named(ty.name).len();
        if owners > 1 {
            if ty.occurrence == 1 {
                self.diagnostics.add(
                    Code::AmbiguousInterfaceOwner,
                    ty.key.clone(),
                    format!("the dump does not say which of {owners} types has the interfaces"),
                );
            }
            return interfaces
                .iter()
                .map(|name| json!({ "name": name, "resolution": "ambiguous_owner" }))
                .collect();
        }
        let mut out = Vec::with_capacity(interfaces.len());
        for (ordinal, name) in interfaces.iter().enumerate() {
            let found = types.resolve(at, name);
            out.push(json!({ "name": name, "resolution": found.as_str() }));
            if let Some(target) = found.found() {
                self.edge(&ty.key, "implements", &types.all[target].key, ordinal);
            }
            let number = ordinal + 1;
            let (code, message) = match found {
                Resolved::Exact(_) => continue,
                Resolved::Inferred(_) => (
                    Code::InferredInterface,
                    format!("only the last part of the name of interface {number} matches"),
                ),
                Resolved::Ambiguous(count) => (
                    Code::AmbiguousInterface,
                    format!("{count} types have the name of interface {number}"),
                ),
                Resolved::Missing => (
                    Code::UnresolvedInterface,
                    format!("the dump does not have interface {number}"),
                ),
            };
            self.diagnostics.add(code, ty.key.clone(), message);
        }
        Value::Array(out)
    }

    fn fields(&mut self, owner: &str, class: &Class, mut notes: Option<&mut FieldNotes>) {
        let mut keys = Keys::default();
        for (order, field) in class.fields.iter().enumerate() {
            let (key, occurrence) = keys.take(format!("{owner}/field:{}", escaped(&field.name)));
            let mut properties = field_properties(field);
            if let Some(notes) = &mut notes {
                notes.add(&class.name, order, &mut properties);
                // The edge has it.
                properties["order"] = Value::Null;
            }
            if occurrence > 1 {
                properties["occurrence"] = json!(occurrence);
            }
            self.node(&key, "field", &field.name, properties);
            self.edge(owner, "contains", &key, order);
        }
        for (key, count) in keys.repeated() {
            self.diagnostics.repeated(Code::DuplicateField, &key, count);
        }
    }

    fn methods(&mut self, owner: &str, class: &Class, instances: &InstanceRvas) {
        let mut keys = Keys::default();
        let mut names: HashMap<&str, usize> = HashMap::new();
        for (order, method) in class.methods.iter().enumerate() {
            let Method {
                name,
                rva,
                signature,
            } = method;
            *names.entry(name).or_default() += 1;
            let identity = escaped(signature.as_deref().unwrap_or(name));
            let (key, occurrence) = keys.take(format!("{owner}/method:{identity}"));
            let properties = json!({
                "rva": rva,
                "signature": signature,
                "instance_rvas": instances.get(&order),
                "occurrence": (occurrence > 1).then_some(occurrence),
            });
            self.node(&key, "method", name, properties);
            self.edge(owner, "contains", &key, class.fields.len() + order);
        }
        let mut repeated = 0;
        for (key, count) in keys.repeated() {
            repeated += count - 1;
            self.diagnostics
                .repeated(Code::DuplicateMethod, &key, count);
        }
        let overloads = class.methods.len() - names.len() - repeated;
        if overloads > 0 {
            self.diagnostics.add(
                Code::OverloadedMethod,
                owner.into(),
                format!("{overloads} methods share a name with another and differ in signature"),
            );
        }
    }

    fn values(&mut self, owner: &str, one: &EnumDef) {
        let mut keys = Keys::default();
        for (order, (name, value)) in one.values.iter().enumerate() {
            let (key, occurrence) = keys.take(format!("{owner}/value:{}", escaped(name)));
            let properties = json!({
                "value": value,
                "occurrence": (occurrence > 1).then_some(occurrence),
            });
            self.node(&key, "enum_value", name, properties);
            self.edge(owner, "contains", &key, order);
        }
        for (key, count) in keys.repeated() {
            self.diagnostics
                .repeated(Code::DuplicateEnumValue, &key, count);
        }
    }

    /// The functions of generic instances, by the index of the type.
    fn instances(&mut self, model: &EngineModel, types: &Types) -> HashMap<usize, InstanceRvas> {
        let mut out: HashMap<usize, InstanceRvas> = HashMap::new();
        let instances = model
            .il2cpp
            .iter()
            .flat_map(|meta: &Metadata| &meta.instances);
        let mut names = 0;
        for instance in instances {
            names += instance.names.len();
            let owner = match types.named(&instance.class) {
                [at] => types.all[*at].class.map(|class| (*at, class)),
                _ => None,
            };
            match owner {
                Some((at, class)) if instance.method < class.methods.len() => {
                    let methods = out.entry(at).or_default();
                    let rvas = methods.entry(instance.method).or_default();
                    rvas.push(instance.rva);
                }
                _ => self.diagnostics.add(
                    Code::UnknownInstanceOwner,
                    format!("type:{}", escaped(&instance.class)),
                    "a generic instance is of a method that cannot be told",
                ),
            }
        }
        if names > 0 {
            self.diagnostics.add(
                Code::InstanceNamesOmitted,
                MODEL_KEY.into(),
                format!("the names of {names} generic method instances are not in the graph, only their RVAs"),
            );
        }
        out
    }
}

fn field_properties(field: &Field) -> Value {
    json!({
        "type": field.ty,
        "offset": field.offset,
        "size": (field.size > 0).then_some(field.size),
        "confidence": field.confidence,
        "access": field.access,
        "static": field.is_static.then_some(true),
        "static_address": field.static_address,
        "static_path": field.static_path,
        "bit": field.bit,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    Discarded,
    DuplicateType,
    DuplicateField,
    DuplicateMethod,
    DuplicateEnumValue,
    OverloadedMethod,
    AmbiguousParent,
    InferredParent,
    UnresolvedParent,
    AmbiguousInterfaceOwner,
    UnknownInterfaceOwner,
    AmbiguousInterface,
    InferredInterface,
    UnresolvedInterface,
    UnknownInstanceOwner,
    InstanceNamesOmitted,
    GlobalsOmitted,
}

/// What a diagnostic is about. They are listed in the order of the codes.
pub(crate) trait DiagnosticCode: Copy + Ord {
    fn as_str(self) -> &'static str;
    fn severity(self) -> Severity;
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::Discarded => "discarded",
            Self::DuplicateType => "duplicate_type",
            Self::DuplicateField => "duplicate_field",
            Self::DuplicateMethod => "duplicate_method",
            Self::DuplicateEnumValue => "duplicate_enum_value",
            Self::OverloadedMethod => "overloaded_method",
            Self::AmbiguousParent => "ambiguous_parent",
            Self::InferredParent => "inferred_parent",
            Self::UnresolvedParent => "unresolved_parent",
            Self::AmbiguousInterfaceOwner => "ambiguous_interface_owner",
            Self::UnknownInterfaceOwner => "unknown_interface_owner",
            Self::AmbiguousInterface => "ambiguous_interface",
            Self::InferredInterface => "inferred_interface",
            Self::UnresolvedInterface => "unresolved_interface",
            Self::UnknownInstanceOwner => "unknown_instance_owner",
            Self::InstanceNamesOmitted => "instance_names_omitted",
            Self::GlobalsOmitted => "globals_omitted",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::OverloadedMethod
            | Self::UnresolvedInterface
            | Self::InstanceNamesOmitted
            | Self::GlobalsOmitted => Severity::Info,
            _ => Severity::Warning,
        }
    }
}

/// The first subjects and messages of each code, and how many there are in all.
pub(crate) struct Diagnostics<C>(BTreeMap<C, (usize, Vec<(String, String)>)>);

impl<C> Default for Diagnostics<C> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<C: DiagnosticCode> Diagnostics<C> {
    /// The message must not repeat text of the dump, which can be of any length.
    pub(crate) fn add(&mut self, code: C, subject: String, message: impl Into<String>) {
        let (count, listed) = self.0.entry(code).or_default();
        *count += 1;
        if listed.len() < MAX_LISTED {
            listed.push((subject, message.into()));
        }
    }

    pub(crate) fn repeated(&mut self, code: C, key: &str, count: usize) {
        let message = format!(
            "the source has this {count} times; the keys of the others end in #2 to #{count}"
        );
        self.add(code, key.into(), message);
    }

    pub(crate) fn finish(self) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        for (code, (count, listed)) in self.0 {
            let diagnostic = |subject, message| Diagnostic {
                severity: code.severity(),
                code: code.as_str().into(),
                message,
                subject,
            };
            let shown = listed.len();
            out.extend(
                listed
                    .into_iter()
                    .map(|(subject, message)| diagnostic(Some(subject), message)),
            );
            if count > shown {
                let message = format!("{count} in all, of which the first {shown} are listed");
                out.push(diagnostic(None, message));
            }
        }
        out
    }
}
