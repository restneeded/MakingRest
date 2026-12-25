//! The normalized engine model. Everything an adapter produces lands here.

use makingrest_wbcore::{Confidence, EngineFamily};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
        }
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

    pub fn find_field(&self, class: &str, field: &str) -> Option<&Field> {
        self.find_class(class)?
            .fields
            .iter()
            .find(|f| f.name == field || f.name.eq_ignore_ascii_case(field))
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

/// A class name without its namespace and enclosing classes. Dots inside `<...>` belong to
/// type arguments.
fn simple_name(name: &str) -> &str {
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
