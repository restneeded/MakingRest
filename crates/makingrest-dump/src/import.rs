//! Import a dump file and write its fields into the binary DB.

use crate::adapters;
use crate::adapters::unreal::plain_path;
use crate::il2cpp;
use crate::model::{EngineModel, Parents};
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::ids::{ValueType, parse_u64_any};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, EngineFamily, FactStatus, Source, TypedFailure, WbResult};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Imports a dump file, choosing an adapter from the name and content. A managed assembly
/// is its own dump.
pub fn import_file(path: &Path) -> WbResult<EngineModel> {
    let unreadable = |e: &dyn std::fmt::Display| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("could not read {}: {e}", path.display()),
            "pass a managed assembly, or a JSON or text dump produced by a bundled engine dumper",
        )
    };
    let bytes = std::fs::read(path).map_err(|e| unreadable(&e))?;
    if bytes.starts_with(b"MZ") {
        return adapters::mono::parse_assembly(path);
    }
    let text = String::from_utf8(bytes).map_err(|e| unreadable(&e))?;
    adapters::detect(path, &text)
}

/// Parses JSON (canonical or Zircon shape).
pub fn import_json(text: &str) -> WbResult<EngineModel> {
    adapters::generic::parse_json(text)
}

/// Parses text (Il2CppDumper dump.cs, Mono, or simple layout text).
pub fn import_text(text: &str) -> WbResult<EngineModel> {
    adapters::generic::parse_text(text)
}

/// What `apply_to_db` did with a model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Applied {
    /// How many facts of each kind were written.
    pub fields: usize,
    pub classes: usize,
    pub enums: usize,
    /// How many things the dump has that no current fact says, by what they are.
    pub discarded: BTreeMap<String, usize>,
    /// Fields stored as inferred, since the dump does not settle their offset.
    pub inferred_offsets: usize,
    /// Static fields stored without an address or a path to them.
    pub unlocated_statics: usize,
}

impl Applied {
    pub fn total(&self) -> usize {
        self.fields + self.classes + self.enums
    }
}

/// Writes each field, and what is known about classes and enums, as facts of the dump.
/// A conflicting inferred layout does not replace a confirmed layout in the current view;
/// both revisions remain visible through `explain`.
pub fn apply_to_db(
    db: &mut BinaryDb,
    binary_id: &str,
    model: &EngineModel,
    run_id: Option<&str>,
) -> WbResult<Applied> {
    let mut applied = Applied {
        discarded: model.discarded.clone(),
        ..Applied::default()
    };
    let (tool, version) = split_source(&model.source);
    let source = || {
        let source = Source::new(tool.clone(), version.clone(), Provenance::Reflection);
        match run_id {
            Some(run) => source.with_run(run),
            None => source,
        }
    };
    // Which type a field is inherited from, and what the types of fields are.
    for ty in model.il2cpp.iter().flat_map(|meta| &meta.types) {
        let meta = model.il2cpp.as_ref().expect("it has the types");
        db.record_fact(&FactWrite {
            binary_id: binary_id.to_string(),
            kind: "class".into(),
            key: ty.name.clone(),
            value: il2cpp::class_fact(meta, ty),
            status: if ty.parent_inferred {
                FactStatus::Inferred
            } else {
                FactStatus::Observed
            },
            confidence: if ty.parent_inferred {
                Confidence::Low
            } else {
                Confidence::Medium
            },
            source: source(),
            evidence: Some(format!("dump:{}", model.engine.as_str())),
            carried_from: None,
        })?;
        applied.classes += 1;
    }
    let mut notes = il2cpp::FieldNotes::new(model);
    let mut keys = HashSet::new();
    let mut replaced = 0;
    for class in &model.classes {
        for (order, field) in class.fields.iter().enumerate() {
            let mut value = json!({
                "offset": field.offset,
                "ty": field.ty,
                "size": field.size,
                "access": field.access,
                "static_address": field.static_address,
                "static": field.is_static,
                "bit": field.bit,
                "class": class.name,
                "field": field.name,
            });
            if let Some(path) = &field.static_path {
                value["static_path"] = path.clone();
            }
            if let Some(notes) = &mut notes {
                notes.add(&class.name, order, &mut value);
            }
            if field.is_static
                && value["static_address"].is_null()
                && value.get("static_path").is_none()
            {
                applied.unlocated_statics += 1;
            }
            if matches!(field.confidence, Confidence::Low) {
                applied.inferred_offsets += 1;
            }
            let write = FactWrite {
                binary_id: binary_id.to_string(),
                kind: "field".into(),
                key: format!("{}::{}", class.name, field.name),
                value,
                status: if matches!(field.confidence, Confidence::Low) {
                    FactStatus::Inferred
                } else {
                    FactStatus::Observed
                },
                confidence: if matches!(field.confidence, Confidence::Low) {
                    Confidence::Low
                } else {
                    Confidence::Medium
                },
                source: source(),
                evidence: Some(format!("dump:{}", model.engine.as_str())),
                carried_from: None,
            };
            db.record_fact(&write)?;
            applied.fields += 1;
            // Only the last of several fields with one name is current.
            if !keys.insert((&class.name, &field.name)) {
                replaced += 1;
            }
        }
    }
    // The classes of an IL2CPP dump are stored above.
    if model.il2cpp.is_none() {
        for (kind, key, value) in types(model) {
            match kind {
                "class" => applied.classes += 1,
                _ => applied.enums += 1,
            }
            db.record_fact(&FactWrite {
                binary_id: binary_id.to_string(),
                kind: kind.into(),
                key,
                value,
                status: FactStatus::Observed,
                confidence: Confidence::Medium,
                source: source(),
                evidence: Some(format!("dump:{}", model.engine.as_str())),
                carried_from: None,
            })?;
        }
    }
    let interfaces = model.interfaces.values().map(Vec::len).sum();
    let enums = model.enums.len() - applied.enums;
    for (what, count) in [
        ("replaced_fields", replaced),
        ("interfaces", interfaces),
        ("enums", enums),
    ] {
        if count > 0 {
            applied.discarded.insert(what.into(), count);
        }
    }
    Ok(applied)
}

/// What to store about classes and enums besides fields: what a class derives from and can
/// do, and the names of values.
fn types(model: &EngineModel) -> Vec<(&'static str, String, Value)> {
    let parents = Parents::new(model);
    let mut out = Vec::new();
    for class in &model.classes {
        // With nothing to say, it would only hide what another dump said.
        if model.engine != EngineFamily::Unreal
            && class.parent.is_none()
            && class.size.is_none()
            && class.methods.is_empty()
        {
            continue;
        }
        // The name in the model, so that a reader finds the fields of that class.
        let parent = parents.parent(class).map(|parent| &parent.name);
        let value = json!({
            "parent": parent.or(class.parent.as_ref()),
            // Then the stored fields under that name are of several classes.
            "parent_ambiguous": parent.is_none()
                && class.parent.as_ref().is_some_and(|name| parents.is_ambiguous(name)),
            "size": class.size,
            "methods": class.methods,
        });
        out.push(("class", class.name.clone(), value));
    }
    for one in &model.enums {
        let value = json!({ "values": one.values });
        out.push(("enum", one.name.clone(), value));
    }
    out
}

/// A type without `class`, `struct` or `enum` before it, and the lengths of the array it is:
/// `struct SDK::FVector[0x2]` is `FVector` and `[2]`.
pub fn split_type(ty: &str) -> (String, Vec<u64>) {
    let mut ty = ty.split(" : ").next().unwrap_or(ty).trim();
    let mut lengths = Vec::new();
    while let Some(inner) = ty.strip_suffix(']')
        && let Some(at) = inner.rfind('[')
        && let Ok(length) = parse_u64_any(inner[at + 1..].trim())
    {
        lengths.insert(0, length);
        ty = ty[..at].trim_end();
    }
    for word in ["enum ", "class ", "struct ", "union "] {
        ty = ty.strip_prefix(word).unwrap_or(ty).trim_start();
    }
    (plain_path(ty), lengths)
}

/// How to read a field of this declared type and size. Anything that is not a plain value,
/// such as a struct or an inline array, is bytes.
pub fn value_type(ty: &str, size: u64) -> ValueType {
    // `uint8 : 1` is a bit of a uint8.
    let ty = ty.split(" : ").next().unwrap_or(ty).trim();
    if ty.ends_with(['*', '&']) || ty.ends_with("[]") {
        return ValueType::Ptr;
    }
    if size == 8 && (ty.starts_with("TObjectPtr<") || ty.starts_with("TSubclassOf<")) {
        return ValueType::Ptr;
    }
    if (ty.starts_with("TEnumAsByte<") || ty.starts_with("enum ")) && !ty.ends_with(']') {
        return number_type(size).unwrap_or(ValueType::U8);
    }
    match ty {
        // A C# string or object field holds a reference; a dump that means text at the
        // offset itself gives no size.
        "string" | "object" if size == 8 => ValueType::Ptr,
        "IntPtr" | "UIntPtr" | "nint" | "nuint" => ValueType::Ptr,
        "char" if size == 2 => ValueType::U16,
        "char" | "int8" | "int8_t" => ValueType::I8,
        "uint8" | "uint8_t" | "unsigned char" => ValueType::U8,
        "uint16" | "uint16_t" | "ushort" => ValueType::U16,
        "int16" | "int16_t" | "short" => ValueType::I16,
        "uint32" | "uint32_t" => ValueType::U32,
        "int32" | "int32_t" => ValueType::I32,
        "uint64" | "uint64_t" | "ulong" => ValueType::U64,
        "int64" | "int64_t" => ValueType::I64,
        _ => ty.parse().unwrap_or(ValueType::Bytes),
    }
}

/// The unsigned number with this many bytes, which is what an enum is stored as.
pub fn number_type(size: u64) -> Option<ValueType> {
    match size {
        1 => Some(ValueType::U8),
        2 => Some(ValueType::U16),
        4 => Some(ValueType::U32),
        8 => Some(ValueType::U64),
        _ => None,
    }
}

fn split_source(source: &str) -> (String, String) {
    match source.rsplit_once('@') {
        Some((tool, version)) => (tool.to_string(), version.to_string()),
        None => (source.to_string(), "unknown".to_string()),
    }
}
