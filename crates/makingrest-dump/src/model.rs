//! The normalized engine model. Everything an adapter produces lands here.

use makingrest_wbcore::{Confidence, EngineFamily};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineModel {
    pub engine: EngineFamily,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_id: Option<String>,
    /// The tool and version that produced this model, e.g. `zircon@0.10.0`.
    pub source: String,
    #[serde(default)]
    pub classes: Vec<Class>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enums: Vec<EnumDef>,
    /// The interfaces each class implements, by class name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub interfaces: BTreeMap<String, Vec<String>>,
    /// What only an IL2CPP dump says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub il2cpp: Option<crate::il2cpp::Metadata>,
    /// How many things the adapter found in the dump and could not keep, by what they are.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub discarded: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Class {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<Method>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub offset: u64,
    /// A type name such as `f32`, `u32`, `Vec3`, or `class Player*`.
    pub ty: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_address: Option<String>,
    /// The way to a static field: `base_rva` in `module`, then the offset to add after each
    /// pointer that is read. Without a `module` it is in `GameAssembly.dll`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_path: Option<Value>,
    /// The offset is into the class's static storage, not into an instance.
    #[serde(default, rename = "static", skip_serializing_if = "std::ops::Not::not")]
    pub is_static: bool,
    /// The bit of the byte at `offset` that holds a bitfield member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit: Option<u8>,
    #[serde(default)]
    pub confidence: Confidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Method {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rva: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumDef {
    pub name: String,
    #[serde(default)]
    pub values: Vec<(String, i64)>,
}

impl EngineModel {
    pub fn new(engine: EngineFamily, source: impl Into<String>) -> Self {
        Self {
            engine,
            binary_id: None,
            source: source.into(),
            classes: Vec::new(),
            enums: Vec::new(),
            interfaces: BTreeMap::new(),
            il2cpp: None,
            discarded: BTreeMap::new(),
        }
    }

    pub(crate) fn discard(&mut self, what: &str) {
        *self.discarded.entry(what.to_string()).or_default() += 1;
    }

    /// The class with this name. The last part of a nested or namespaced name also finds it
    /// when no other class ends the same way.
    pub fn find_class(&self, name: &str) -> Option<&Class> {
        let exact = self.classes.iter().find(|c| c.name == name);
        if let Some(class) = exact.or_else(|| {
            self.classes
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(name))
        }) {
            return Some(class);
        }
        let mut matches = self.classes.iter().filter(|c| simple_name(&c.name) == name);
        matches.next().filter(|_| matches.next().is_none())
    }

    /// The field with this name in the class, or in the closest class it derives from.
    pub fn find_field(&self, class: &str, field: &str) -> Option<&Field> {
        let class = self.find_class(class)?;
        let own = |class: &'_ Class| {
            let mut fields = class.fields.iter();
            fields.position(|f| f.name == field || f.name.eq_ignore_ascii_case(field))
        };
        if let Some(at) = own(class) {
            return Some(&class.fields[at]);
        }
        let mut lineage = Parents::new(self).lineage(class).into_iter();
        lineage.find_map(|class| Some(&class.fields[own(class)?]))
    }

    /// JSON shape used for bindb diffs and `dump show`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn class_count(&self) -> usize {
        self.classes.len()
    }

    pub fn field_count(&self) -> usize {
        self.classes.iter().map(|c| c.fields.len()).sum()
    }
}

/// Finds the classes that others derive from.
pub struct Parents<'a> {
    /// None for a name that several classes have.
    by_name: HashMap<&'a str, Option<&'a Class>>,
    by_simple_name: HashMap<&'a str, Option<&'a Class>>,
}

impl<'a> Parents<'a> {
    pub fn new(model: &'a EngineModel) -> Self {
        let mut out = Self {
            by_name: HashMap::new(),
            by_simple_name: HashMap::new(),
        };
        for class in &model.classes {
            for (names, name) in [
                (&mut out.by_name, class.name.as_str()),
                (&mut out.by_simple_name, simple_name(&class.name)),
            ] {
                names
                    .entry(name)
                    .and_modify(|known| *known = None)
                    .or_insert(Some(class));
            }
        }
        out
    }

    /// The class that `class` derives from, if the dump has it and only one can be meant.
    pub fn parent(&self, class: &Class) -> Option<&'a Class> {
        let parent = class.parent.as_deref()?;
        // As C++ looks for it: from the innermost namespace outward.
        let mut scope = &class.name[..class.name.len() - simple_name(&class.name).len()];
        loop {
            let name = format!("{scope}{parent}");
            if let Some(found) = self.by_name.get(name.as_str()) {
                return *found;
            }
            if scope.is_empty() {
                break;
            }
            scope = scope[..scope.len() - 1]
                .rfind('.')
                .map_or("", |at| &scope[..at + 1]);
        }
        *self.by_simple_name.get(simple_name(parent))?
    }

    /// Whether several classes have exactly this name.
    pub fn is_ambiguous(&self, name: &str) -> bool {
        matches!(self.by_name.get(name), Some(None))
    }

    /// All classes that `class` derives from, closest first.
    pub fn lineage(&self, class: &Class) -> Vec<&'a Class> {
        let mut out: Vec<&Class> = Vec::new();
        let mut seen = HashSet::from([class.name.as_str()]);
        let mut next = self.parent(class);
        while let Some(parent) = next {
            // A broken dump can have a circle.
            if !seen.insert(&parent.name) {
                break;
            }
            out.push(parent);
            next = self.parent(parent);
        }
        out
    }
}

/// A class name without its namespace and enclosing classes. Dots inside `<...>` belong to
/// type arguments.
pub fn simple_name(name: &str) -> &str {
    let mut depth = 0i32;
    let mut start = 0;
    for (at, c) in name.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            '.' if depth == 0 => start = at + 1,
            _ => {}
        }
    }
    &name[start..]
}
