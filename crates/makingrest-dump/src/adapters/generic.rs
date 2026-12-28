//! Generic JSON and text dump adapters.

use crate::model::{Class, EngineModel, EnumDef, Field, Method};
use makingrest_wbcore::address::static_path_module;
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};
use serde_json::{Value, json};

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
            match class_from_value(item, None, &mut model) {
                Some(class) => model.classes.push(class),
                None => model.discard("classes_without_name"),
            }
        }
    } else if let Some(Value::Object(map)) = list {
        for (name, item) in map {
            // The name in the map is enough, so this is never none.
            let class = class_from_value(item, Some(name), &mut model);
            model.classes.extend(class);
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
            model.discard("enums_without_name");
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
    if let Some(interfaces) = value.get("interfaces") {
        match serde_json::from_value(interfaces.clone()) {
            Ok(interfaces) => model.interfaces = interfaces,
            Err(_) => model.discard("unreadable_interfaces"),
        }
    }
    if model.classes.is_empty() && model.enums.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the dump JSON had no recognizable classes array",
            "export classes from Zircon (`zircon dump --pid <pid> --script --defaults -o out.json`) or use `dump import`",
        ));
    }
    Ok(model)
}

/// Counts in `model` what it leaves out of the class.
fn class_from_value(
    value: &Value,
    map_name: Option<&str>,
    model: &mut EngineModel,
) -> Option<Class> {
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
                model.discard("fields_without_name");
                continue;
            };
            let offset = f
                .get("offset")
                .or_else(|| f.get("Offset"))
                .or_else(|| f.get("offset_hex"))
                .and_then(as_u64);
            let static_address = present(f, "static_address").and_then(|address| {
                let read = address_text(address);
                if read.is_none() {
                    model.discard("unreadable_static_addresses");
                }
                read
            });
            let static_path = present(f, "static_path").and_then(|path| {
                let read = static_path(path);
                if read.is_none() {
                    model.discard("unreadable_static_paths");
                }
                read
            });
            let is_placed = offset.is_some() || static_address.is_some() || static_path.is_some();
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
                offset: offset.unwrap_or(0),
                ty,
                size,
                access: f
                    .get("access")
                    .or_else(|| f.get("Access"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                static_address,
                static_path,
                is_static: ["static", "is_static", "IsStatic"]
                    .iter()
                    .find_map(|key| f.get(*key)?.as_bool())
                    .unwrap_or(false),
                bit: f
                    .get("bit")
                    .and_then(as_u64)
                    .and_then(|bit| u8::try_from(bit).ok()),
                confidence: match f
                    .get("confidence")
                    .and_then(Value::as_str)
                    .unwrap_or("medium")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    // Then 0 only stands for an offset that the dump does not have.
                    _ if !is_placed => Confidence::Low,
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
        methods: value
            .get("methods")
            .or_else(|| value.get("Methods"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(method_from_value)
            .collect(),
    })
}

fn method_from_value(value: &Value) -> Option<Method> {
    let text = |keys: [&str; 2]| keys.iter().find_map(|key| value.get(*key)?.as_str());
    Some(Method {
        name: text(["name", "Name"])?.to_string(),
        rva: value
            .get("rva")
            .or_else(|| value.get("RVA"))
            .and_then(as_u64),
        signature: text(["signature", "Signature"]).map(str::to_string),
    })
}

fn present<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|value| !value.is_null())
}

/// An address as text. A dump can also have it as a number.
fn address_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        _ => value.as_u64().map(|address| format!("0x{address:x}")),
    }
}

/// `{"base_rva": "0x5000", "offsets": ["0xb8", "0x8"]}`, with the numbers written like that,
/// and the `module` when the dump names one.
fn static_path(value: &Value) -> Option<Value> {
    let hex = |value: &Value| as_u64(value).map(|number| format!("0x{number:x}"));
    let base = hex(value.get("base_rva")?)?;
    let offsets = value.get("offsets")?.as_array()?;
    let offsets = offsets.iter().map(hex).collect::<Option<Vec<_>>>()?;
    let mut path = json!({ "base_rva": base, "offsets": offsets });
    let module = static_path_module(value).ok()?;
    if value.get("module").is_some() {
        path["module"] = module.into();
    }
    Some(path)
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
    let ty = ty.trim();
    if ty.ends_with(['*', '&']) {
        return 8;
    }
    match ty.trim_start_matches("class ") {
        "bool" | "u8" | "i8" | "char" | "uint8_t" | "int8_t" => 1,
        "u16" | "i16" | "short" | "uint16_t" | "int16_t" => 2,
        "u32" | "i32" | "int" | "float" | "f32" | "uint32_t" | "int32_t" => 4,
        "u64" | "i64" | "long" | "double" | "f64" | "ptr" | "uint64_t" | "int64_t" => 8,
        _ => 0,
    }
}

/// The size of a C# type in a 64-bit process, or 0 when its name does not say. C# and C++
/// disagree about `char`, and a C# `string` or array field holds a reference.
pub fn csharp_size(ty: &str) -> u64 {
    let ty = ty.trim();
    if ty.ends_with(']') {
        return 8;
    }
    match ty {
        "bool" | "byte" | "sbyte" => 1,
        "char" | "short" | "ushort" => 2,
        "int" | "uint" | "float" | "Color32" => 4,
        "long" | "ulong" | "double" | "string" | "object" | "IntPtr" | "UIntPtr" | "nint"
        | "nuint" | "Vector2" | "Vector2Int" => 8,
        "Vector3" | "Vector3Int" => 12,
        "decimal" | "Vector4" | "Quaternion" | "Color" => 16,
        "Matrix4x4" => 64,
        _ => type_size(ty),
    }
}

/// Splits a source line into its code, with string and character literals emptied, and the
/// text of its `//` comment.
pub(crate) fn split_comment(line: &str) -> (String, &str) {
    let mut code = String::with_capacity(line.len());
    let mut chars = line.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '/' if chars.peek().is_some_and(|(_, next)| *next == '/') => {
                return (code, line[at + 2..].trim());
            }
            '"' | '\'' => {
                while let Some((_, inner)) = chars.next() {
                    if inner == c {
                        break;
                    }
                    if inner == '\\' {
                        chars.next();
                    }
                }
                code.push(' ');
            }
            _ => code.push(c),
        }
    }
    (code, "")
}

/// Reads a leading `0x` number and returns it with the text after it.
pub(crate) fn hex_prefix(text: &str) -> Option<(u64, &str)> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    let end = digits
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(digits.len());
    let value = u64::from_str_radix(&digits[..end], 16).ok()?;
    Some((value, &digits[end..]))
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
                .and_then(|o| as_u64(&Value::String(o.to_string())));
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
                offset: offset.unwrap_or(0),
                ty,
                size,
                access: None,
                static_address: None,
                static_path: None,
                is_static: false,
                bit: None,
                confidence: match offset {
                    Some(_) => Confidence::Medium,
                    None => Confidence::Low,
                },
            });
        } else {
            model.discard("unreadable_lines");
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
