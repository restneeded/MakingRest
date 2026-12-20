//! Mono/.NET adapter for dnSpyEx or a metadata text export. Offsets are inferred until
//! confirmed at runtime.

use crate::adapters::generic::type_size;
use crate::model::{Class, EngineModel, Field};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};

pub fn parse(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::UnityMono, "dnspyex@6.6.0");
    let mut current: Option<Class> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.contains("class ") && t.contains('{') {
            if let Some(c) = current.take() {
                model.classes.push(c);
            }
            let name = t
                .split_once("class ")
                .and_then(|(_, rest)| {
                    rest.split(|c: char| c.is_whitespace() || c == '{' || c == ':')
                        .next()
                })
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            current = Some(Class {
                name,
                parent: t
                    .split_once(':')
                    .map(|(_, p)| p.trim().trim_end_matches('{').trim().to_string()),
                size: None,
                fields: Vec::new(),
                methods: Vec::new(),
            });
            continue;
        }
        if t == "}" {
            if let Some(c) = current.take() {
                model.classes.push(c);
            }
            continue;
        }
        if t.ends_with(';')
            && !t.contains('(')
            && let Some(class) = current.as_mut()
        {
            let decl = t.trim_end_matches(';').trim();
            let mut parts: Vec<&str> = decl.split_whitespace().collect();
            if let Some(name) = parts.pop() {
                if matches!(name, "get" | "set") || name.is_empty() {
                    continue;
                }
                let access = parts
                    .iter()
                    .find(|p| matches!(**p, "public" | "private" | "protected" | "internal"))
                    .map(|s| s.to_string());
                parts.retain(|p| {
                    !matches!(
                        *p,
                        "public"
                            | "private"
                            | "protected"
                            | "internal"
                            | "static"
                            | "readonly"
                            | "const"
                    )
                });
                let ty = parts.join(" ");
                let ty = if ty.is_empty() { "bytes".into() } else { ty };
                let size = type_size(&ty);
                // Offset is inferred sequentially until confirmed at runtime.
                let offset = class
                    .fields
                    .last()
                    .map(|f| f.offset + f.size.max(1))
                    .unwrap_or(0);
                class.fields.push(Field {
                    name: name.trim_start_matches('*').to_string(),
                    offset,
                    ty,
                    size,
                    access,
                    static_address: None,
                    confidence: Confidence::Low,
                });
            }
        }
    }
    if let Some(c) = current.take() {
        model.classes.push(c);
    }
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the Mono/.NET text had no classes",
            "pass a dnSpyEx text export or use `dump import` with JSON",
        ));
    }
    Ok(model)
}
