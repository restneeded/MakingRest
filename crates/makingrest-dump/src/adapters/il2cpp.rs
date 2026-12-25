//! Il2CppDumper's `dump.cs` text adapter. Field lines look like
//! `public int health; // 0x10` and classes start with `public class Player`.

use crate::adapters::generic::{csharp_size, hex_prefix, split_comment};
use crate::adapters::mono::{class_header, nested_name};
use crate::model::{Class, EngineModel, Field};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};
use std::collections::HashMap;

/// What Il2CppDumper prints for a `[ThreadStatic]` field, which has no fixed offset.
const THREAD_STATIC: u64 = 0xFFFF_FFFF;

pub fn parse(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::UnityIl2Cpp, "il2cppdumper@6.7.46");
    // The namespace of each class, and whether it is a reference type.
    let mut declared: Vec<(String, bool)> = Vec::new();
    let mut namespace = String::new();
    // Open braces. `None` is anything that is not a class body.
    let mut scopes: Vec<Option<usize>> = Vec::new();
    // A class whose opening brace has not been read yet.
    let mut pending: Option<usize> = None;
    let mut block_comment = false;
    for line in text.lines() {
        let t = line.trim();
        if block_comment || t.starts_with("/*") {
            // The generic instance lists after a method.
            block_comment = !t.contains("*/");
            continue;
        }
        let (code, comment) = split_comment(t);
        if let Some(name) = comment.strip_prefix("Namespace:") {
            // Starts every top-level type, so nothing before it is still open.
            namespace = name.trim().to_string();
            scopes.clear();
            pending = None;
            continue;
        }
        let head = code.split('{').next().unwrap_or("").trim();
        if !head.contains(';')
            && let Some((name, parent)) = class_header(head)
        {
            let outer = scopes.iter().rev().find_map(|scope| *scope);
            model.classes.push(Class {
                name: nested_name(&model, outer, name),
                parent,
                size: None,
                fields: Vec::new(),
                methods: Vec::new(),
            });
            let by_reference = head
                .split_whitespace()
                .find(|word| matches!(*word, "class" | "struct"))
                == Some("class");
            declared.push((namespace.clone(), by_reference));
            pending = Some(model.classes.len() - 1);
        } else if let Some(Some(index)) = scopes.last()
            && let Some(field) = field_from_line(&code, comment, declared[*index].1)
        {
            model.classes[*index].fields.push(field);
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
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the Il2CppDumper text had no classes with offsets",
            "pass the generated dump.cs or a JSON dump",
        ));
    }
    qualify_duplicates(&mut model, &declared);
    Ok(model)
}

/// Adds the namespace to class names that more than one namespace uses. Their fields would
/// otherwise share database keys and overwrite each other.
fn qualify_duplicates(model: &mut EngineModel, declared: &[(String, bool)]) {
    let mut uses: HashMap<String, usize> = HashMap::new();
    for class in &model.classes {
        *uses.entry(class.name.clone()).or_default() += 1;
    }
    for (class, (namespace, _)) in model.classes.iter_mut().zip(declared) {
        if uses[&class.name] > 1 && !namespace.is_empty() {
            class.name = format!("{namespace}.{}", class.name);
        }
    }
}

/// Reads `public int health; // 0x10`.
fn field_from_line(code: &str, comment: &str, by_reference: bool) -> Option<Field> {
    let (offset, _) = hex_prefix(comment).or_else(|| Some((comment.parse().ok()?, "")))?;
    let decl = code.trim().strip_suffix(';')?;
    let decl = decl.split('=').next()?;
    if decl.contains('(') {
        return None;
    }
    // Last token before `;` is the field name; the tokens before it are the type.
    let mut parts: Vec<&str> = decl.split_whitespace().collect();
    let name = parts.pop()?.trim_start_matches('*');
    let access = parts
        .iter()
        .find(|p| matches!(**p, "public" | "private" | "protected" | "internal"))
        .map(|s| s.to_string());
    let is_static = parts.contains(&"static");
    if is_static && offset == THREAD_STATIC {
        return None;
    }
    parts.retain(|p| {
        !matches!(
            *p,
            "public" | "private" | "protected" | "internal" | "static" | "readonly" | "const"
        )
    });
    let ty = if parts.is_empty() {
        "bytes".to_string()
    } else {
        parts.join(" ")
    };
    // An object starts with its header, so a field at 0 is one Il2CppDumper had no offset
    // for. That is every field of an open generic class.
    let unknown = by_reference && !is_static && offset == 0;
    Some(Field {
        name: name.to_string(),
        offset,
        size: csharp_size(&ty),
        ty,
        access,
        static_address: None,
        is_static,
        bit: None,
        confidence: if unknown {
            Confidence::Low
        } else {
            Confidence::Medium
        },
    })
}
