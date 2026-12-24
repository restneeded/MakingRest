//! Generic JSON and text dump adapters.

use crate::model::{Class, EngineModel, EnumDef, Field};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};
use serde_json::Value;

/// Parses canonical `{ "engine", "classes": [...] }` JSON and the common alternate key
/// spellings dumpers use (`Name`, `Offset`, `Type`, `Structs`, ...).
pub fn parse_json(text: &str) -> WbResult<EngineModel> {
    let value: Value = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("dump JSON is invalid: {e}"),
            "pass a JSON export from Zircon, Il2CppDumper, dnSpyEx, or the normalized shape",
        )
    })?;
    let engine = value
        .get("engine")
        .and_then(Value::as_str)
        .map(EngineFamily::parse)
        .unwrap_or_default();
    let source = value
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("dump-import@1")
        .to_string();
    let mut model = EngineModel::new(engine, source);
    model.binary_id = value
        .get("binary_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let list = value
        .get("classes")
        .or_else(|| value.get("Classes"))
        .or_else(|| value.get("structs"))
        .or_else(|| value.get("Structs"));
    if let Some(Value::Array(items)) = list {
        for item in items {
            if let Some(class) = class_from_value(item, None) {
                model.classes.push(class);
            }
        }
    } else if let Some(Value::Object(map)) = list {
        for (name, item) in map {
            let class = class_from_value(item, Some(name.as_str())).unwrap_or_else(|| Class {
                name: name.clone(),
                parent: None,
                size: None,
                fields: Vec::new(),
                methods: Vec::new(),
            });
            model.classes.push(class);
        }
    }
    let enums = value
        .get("enums")
        .or_else(|| value.get("Enums"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for e in enums {
        let name = e
            .get("name")
            .or_else(|| e.get("Name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let mut values = Vec::new();
        if let Some(Value::Array(vs)) = e.get("values").or_else(|| e.get("Values")) {
            for v in vs {
                if let Some(pair) = v.as_array()
                    && pair.len() == 2
                {
                    values.push((
                        pair[0].as_str().unwrap_or("").to_string(),
                        pair[1].as_i64().unwrap_or(0),
                    ));
                } else if let Some(obj) = v.as_object() {
                    let n = obj
                        .get("name")
                        .or_else(|| obj.get("Name"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let val = obj
                        .get("value")
                        .or_else(|| obj.get("Value"))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    values.push((n, val));
                }
            }
        }
        model.enums.push(EnumDef { name, values });
    }
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the dump JSON had no recognizable classes array",
            "export classes from Zircon (`zircon dump --pid <pid> --script --defaults -o out.json`) or use `dump import`",
        ));
    }
    Ok(model)
}

fn class_from_value(value: &Value, map_name: Option<&str>) -> Option<Class> {
    let name = value
        .get("name")
        .or_else(|| value.get("Name"))
        .or_else(|| value.get("full_name"))
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .or(map_name)?;
    let parent = value
        .get("parent")
        .or_else(|| value.get("Parent"))
        .or_else(|| value.get("super"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let size = value
        .get("size")
        .or_else(|| value.get("Size"))
        .and_then(as_u64);
    let mut fields = Vec::new();
    if let Some(Value::Array(list)) = value.get("fields").or_else(|| value.get("Fields")) {
        for f in list {
            let Some(fname) = f
                .get("name")
                .or_else(|| f.get("Name"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let offset = f
                .get("offset")
                .or_else(|| f.get("Offset"))
                .or_else(|| f.get("offset_hex"))
                .and_then(as_u64)
                .unwrap_or(0);
            let ty = f
                .get("ty")
                .or_else(|| f.get("type"))
                .or_else(|| f.get("Type"))
                .and_then(Value::as_str)
                .unwrap_or("bytes")
                .to_string();
            let size = f
                .get("size")
                .or_else(|| f.get("Size"))
                .and_then(as_u64)
                .unwrap_or_else(|| type_size(&ty));
            fields.push(Field {
                name: fname.to_string(),
                offset,
                ty,
                size,
                access: f
                    .get("access")
                    .or_else(|| f.get("Access"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                static_address: f
                    .get("static_address")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                confidence: match f
                    .get("confidence")
                    .and_then(Value::as_str)
                    .unwrap_or("medium")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "high" => Confidence::High,
                    "low" => Confidence::Low,
                    _ => Confidence::Medium,
                },
            });
        }
    }
    Some(Class {
        name: name.to_string(),
        parent,
        size,
        fields,
        methods: Vec::new(),
    })
}

fn as_u64(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let text = v.as_str()?.trim();
    if let Some(hex) = text.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).ok()
    } else {
        text.parse().ok()
    }
}

pub fn type_size(ty: &str) -> u64 {
    match ty.trim().trim_start_matches("class ").trim_end_matches('*') {
        "bool" | "u8" | "i8" | "char" | "uint8_t" | "int8_t" => 1,
        "u16" | "i16" | "short" | "uint16_t" | "int16_t" => 2,
        "u32" | "i32" | "int" | "float" | "f32" | "uint32_t" | "int32_t" => 4,
        "u64" | "i64" | "long" | "double" | "f64" | "ptr" | "uint64_t" | "int64_t" => 8,
        _ => 0,
    }
}

/// Parses simple text layouts such as `Player.health = 0x10 f32` or class/field blocks.
pub fn parse_text(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::Unknown, "dump-text@1");
    let mut current: Option<Class> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix("class ")
            .or_else(|| line.strip_prefix("struct "))
        {
            if let Some(class) = current.take() {
                model.classes.push(class);
            }
            current = Some(Class {
                name: name.trim().trim_end_matches('{').trim().to_string(),
                parent: None,
                size: None,
                fields: Vec::new(),
                methods: Vec::new(),
            });
            continue;
        }
        if line == "}" {
            if let Some(class) = current.take() {
                model.classes.push(class);
            }
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once('=')
            && let Some((class, field)) = lhs.trim().split_once('.')
        {
            let mut parts = rhs.split_whitespace();
            let offset = parts
                .next()
                .and_then(|o| as_u64(&Value::String(o.to_string())))
                .unwrap_or(0);
            let ty = parts.next().unwrap_or("bytes").to_string();
            let size = type_size(&ty);
            let entry = model.classes.iter_mut().find(|c| c.name == class).or({
                // A dotted line with no class block opens one.
                None
            });
            let target = match entry {
                Some(c) => &mut *c,
                None => {
                    model.classes.push(Class {
                        name: class.to_string(),
                        parent: None,
                        size: None,
                        fields: Vec::new(),
                        methods: Vec::new(),
                    });
                    model.classes.last_mut().unwrap()
                }
            };
            target.fields.push(Field {
                name: field.trim().to_string(),
                offset,
                ty,
                size,
                access: None,
                static_address: None,
                confidence: Confidence::Medium,
            });
        }
    }
    if let Some(class) = current.take() {
        model.classes.push(class);
    }
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpImportInvalid",
            "the dump text had no recognizable class or field lines",
            "import a JSON export or a `Class.field = 0x10 type` text file",
        ));
    }
    Ok(model)
}
