//! Zircon dump adapter. Zircon's JSON carries classes with fields; this parser accepts
//! the normalized shape and the common `Classes`/`Structs` and field key variants, and the
//! classes, structures and functions of the `packages` that Zircon 0.10.0 writes for Unreal.

use crate::adapters::generic;
use crate::model::EngineModel;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::HashMap;

pub const TOOL: &str = "zircon";
pub const VERSION: &str = "0.10.0";

/// Parses Zircon's run output. If it emits a metadata wrapper with `result` or `dump`,
/// the inner object is used.
pub fn parse(text: &str) -> WbResult<EngineModel> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "DumpImportInvalid",
            format!("Zircon dump is not valid JSON: {e}"),
            "run `zircon dump --pid <pid> --script --defaults -o dump.json` and import that file",
        )
    })?;
    let inner = value
        .get("dump")
        .or_else(|| value.get("result"))
        .cloned()
        .unwrap_or(value);
    if let Some(classes) = package_classes(&inner) {
        let source = format!("{TOOL}@{VERSION}");
        let flat = json!({ "engine": "unreal", "source": source, "classes": classes });
        return generic::parse_json(&flat.to_string());
    }
    let mut model = generic::parse_json(&inner.to_string()).or_else(|_| {
        // A top-level array of classes is also accepted.
        let wrapped = serde_json::json!({ "classes": inner });
        generic::parse_json(&wrapped.to_string())
    })?;
    if model.source == "dump-import@1" {
        model.source = format!("{TOOL}@{VERSION}");
    }
    Ok(model)
}

/// The classes in `packages[].classes[]` of an Unreal dump in the normalized shape, or none
/// for any other layout. The structures of each package are among them.
fn package_classes(dump: &Value) -> Option<Vec<Value>> {
    let packages = dump.get("packages")?.as_array()?;
    // Zircon leaves the runtime out when it is Unreal.
    let runtime = dump.pointer("/header/runtime").and_then(Value::as_str);
    if runtime.is_some_and(|runtime| runtime != "unreal") {
        return None;
    }
    let list = |value: &Value, key: &str| {
        let items = value.get(key).and_then(Value::as_array);
        items.cloned().unwrap_or_default()
    };
    let classes: Vec<Value> = packages
        .iter()
        .flat_map(|package| [list(package, "classes"), list(package, "structs")].concat())
        .collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for name in classes.iter().filter_map(|class| class["name"].as_str()) {
        *uses.entry(name).or_default() += 1;
    }
    let normalized = classes.iter().map(|class| {
        // Classes of several packages with one name would overwrite each other's facts.
        let shared = class["name"].as_str().is_some_and(|name| uses[name] > 1);
        let name = class.get("path").filter(|_| shared);
        let functions = list(class, "functions");
        let methods = functions.iter().map(|function| {
            // Zircon leaves the address out when it has none.
            json!({
                "name": function["name"],
                "rva": function["native_rva"],
                "signature": signature(function),
            })
        });
        let properties = list(class, "properties");
        json!({
            "name": name.unwrap_or(&class["name"]),
            "parent": class["super"],
            "size": class["size"],
            "fields": properties.iter().map(field).collect::<Vec<_>>(),
            "methods": methods.collect::<Vec<_>>(),
        })
    });
    Some(normalized.collect())
}

/// A property as a field of the normalized shape.
fn field(property: &Value) -> Value {
    let number = |value: &Value| value.as_u64().unwrap_or(0);
    let (size, each) = (number(&property["size"]), number(&property["type"]["size"]));
    let count = number(&property["array_dim"]).max(1);
    let ty = type_text(&property["type"]);
    // Without a size of its type that fits, nothing says how long an element of an array is.
    let (ty, size) = match each.checked_mul(count) {
        _ if count == 1 => (ty, size),
        Some(whole) if each > 0 && (size == each || size == whole) => {
            (format!("{ty}[{count}]"), whole)
        }
        _ => ("bytes".to_string(), size),
    };
    let is_bit = property["is_bitfield"].as_bool().unwrap_or(false);
    let bit = property["field_mask"]
        .as_u64()
        .filter(|mask| *mask != 0)
        .map_or(number(&property["bit_index"]), |mask| {
            mask.trailing_zeros().into()
        });
    json!({
        "name": property["name"],
        "offset": property["offset"],
        "size": size,
        "ty": ty,
        "bit": is_bit.then_some(bit),
    })
}

/// A type as C++ code of the game writes it, but without the letter before the name of a class.
fn type_text(ty: &Value) -> String {
    let name = ty["name"].as_str().unwrap_or("");
    let params: Vec<String> = ty["params"]
        .as_array()
        .into_iter()
        .flatten()
        .map(type_text)
        .collect();
    let of = |template: &str| format!("{template}<{name}>");
    let with = |template: &str| format!("{template}<{}>", params.join(", "));
    match ty["kind"].as_str().unwrap_or("") {
        kind @ ("bool" | "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32"
        | "uint64" | "float" | "double") => kind.into(),
        "name" => "FName".into(),
        "string" => "FString".into(),
        "text" => "FText".into(),
        "enum" if !name.is_empty() => format!("enum {name}"),
        "struct" if !name.is_empty() => format!("struct {name}"),
        "objectptr" if !name.is_empty() => format!("{name}*"),
        "objectptr" => "void*".into(),
        "classptr" => of("TSubclassOf"),
        "weakptr" => of("TWeakObjectPtr"),
        "lazyptr" => of("TLazyObjectPtr"),
        "softptr" => of("TSoftObjectPtr"),
        "softclassptr" => of("TSoftClassPtr"),
        "interface" => of("TScriptInterface"),
        "array" => with("TArray"),
        "set" => with("TSet"),
        "map" => with("TMap"),
        "optional" => with("TOptional"),
        "delegate" => "FScriptDelegate".into(),
        "multicast_delegate" => "FMulticastScriptDelegate".into(),
        "fieldpath" => "FFieldPath".into(),
        _ => "bytes".into(),
    }
}

/// `static bool Find(Actor* Who)`, or none when the dump does not say whether it is static.
fn signature(function: &Value) -> Option<String> {
    const STATIC: u64 = 0x2000;
    let flags = &function["flags"];
    let flags = flags.as_u64().or_else(|| {
        let hex = flags.as_str()?.strip_prefix("0x")?;
        u64::from_str_radix(hex, 16).ok()
    })?;
    let mut result = "void".to_string();
    let mut params = Vec::new();
    for param in function["params"].as_array().into_iter().flatten() {
        let is = |key: &str| param[key].as_bool().unwrap_or(false);
        let ty = type_text(&param["type"]);
        if is("is_return") {
            result = ty;
            continue;
        }
        params.push(format!(
            "{}{ty}{} {}",
            if is("is_const") { "const " } else { "" },
            if is("is_out") { "&" } else { "" },
            param["name"].as_str().unwrap_or("")
        ));
    }
    Some(format!(
        "{}{result} {}({})",
        if flags & STATIC == 0 { "" } else { "static " },
        function["name"].as_str()?,
        params.join(", ")
    ))
}
