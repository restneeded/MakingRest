//! Il2CppDumper's `dump.cs` text adapter. Field lines look like
//! `public int health; // 0x10` and classes start with `public class Player`.

use crate::adapters::generic::type_size;
use crate::model::{Class, EngineModel, Field};
use makingrest_wbcore::taxonomy::EngineFamily;
use makingrest_wbcore::{Confidence, TypedFailure, WbResult};

pub fn parse(text: &str) -> WbResult<EngineModel> {
    let mut model = EngineModel::new(EngineFamily::UnityIl2Cpp, "il2cppdumper@6.7.46");
    let mut current: Option<Class> = None;
    for line in text.lines() {
        let t = line.trim();
        let is_class =
            (t.contains("class ") || t.starts_with("public struct ") || t.starts_with("struct "))
                && !t.ends_with(';')
                && !t.contains('(');
        if is_class {
            if let Some(class) = current.take() {
                model.classes.push(class);
            }
            let name = t
                .split_whitespace()
                .find(|w| {
                    !matches!(
                        *w,
                        "public"
                            | "private"
                            | "internal"
                            | "protected"
                            | "sealed"
                            | "abstract"
                            | "static"
                    )
                })
                .and_then(|_| {
                    let idx = t.find("class ").or_else(|| t.find("struct "))?;
                    let rest = &t[idx..];
                    let after = rest.split_once(' ')?.1;
                    let name = after
                        .split(|c: char| c.is_whitespace() || c == ':' || c == '{')
                        .next()?;
                    Some(name.trim().to_string())
                })
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            current = Some(Class {
                name,
                parent: t
                    .split_once(':')
                    .map(|(_, p)| {
                        p.split("//")
                            .next()
                            .unwrap_or("")
                            .trim()
                            .trim_end_matches('{')
                            .trim()
                            .to_string()
                    })
                    .filter(|p| !p.is_empty()),
                size: None,
                fields: Vec::new(),
                methods: Vec::new(),
            });
            continue;
        }
        if t.starts_with('}') {
            if let Some(class) = current.take() {
                model.classes.push(class);
            }
            continue;
        }
        // Field with an offset comment: `public int health; // 0x10`
        if let Some((code, comment)) = t.split_once("//") {
            let comment = comment.trim();
            let offset = if let Some(hex) = comment.strip_prefix("0x") {
                u64::from_str_radix(hex.trim(), 16).ok()
            } else {
                comment.parse::<u64>().ok()
            };
            let Some(offset) = offset else { continue };
            let code = code.trim();
            if code.ends_with(';')
                && !code.contains('(')
                && let Some(class) = current.as_mut()
            {
                // Last token before `;` is the field name; the tokens before it are the type.
                let decl = code.trim_end_matches(';').trim();
                let decl = decl.split('=').next().unwrap_or(decl).trim();
                let mut parts: Vec<&str> = decl.split_whitespace().collect();
                if let Some(name) = parts.pop() {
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
                    class.fields.push(Field {
                        name: name.trim_start_matches('*').to_string(),
                        offset,
                        ty,
                        size,
                        access,
                        static_address: comment.contains("Static").then(|| comment.to_string()),
                        confidence: Confidence::Medium,
                    });
                }
            }
        }
    }
    if let Some(class) = current.take() {
        model.classes.push(class);
    }
    if model.classes.is_empty() {
        return Err(TypedFailure::new(
            "DumpUnsupportedLayout",
            "the Il2CppDumper text had no classes with offsets",
            "pass the generated dump.cs or a JSON dump",
        ));
    }
    Ok(model)
}
