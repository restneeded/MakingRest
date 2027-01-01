//! References between the operations of `mem batch`: `"$id.path"` or
//! `{"from": "id", "path": "path"}` stands for a number in the `value` of an earlier
//! operation. Everything but that number is checked before the target is opened.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Map, Value, json};
use std::fmt;

const MAX_ID_CHARS: usize = 32;
const MAX_PATH_CHARS: usize = 256;
const MAX_PATH_PARTS: usize = 16;
/// Most keys of an object that a message about a missing one lists.
const MAX_LISTED_KEYS: usize = 16;
const MAX_SHOWN_CHARS: usize = 60;

const SYNTAX: &str = "write a reference as \"$id.path\" or {\"from\": \"id\", \"path\": \"path\"}, such as \"$manager.value\" or \"$player.fields[0].value\", where `id` is that of an earlier operation";

#[derive(Debug, PartialEq, Eq)]
enum Part {
    Key(String),
    Index(usize),
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(key) => write!(f, ".{key}"),
            Self::Index(index) => write!(f, "[{index}]"),
        }
    }
}

/// Where in an operation a reference stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Field(&'static str),
    Offset(usize),
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(name) => f.write_str(name),
            Self::Offset(index) => write!(f, "offsets[{index}]"),
        }
    }
}

/// One checked reference.
#[derive(Debug)]
pub(super) struct Reference {
    slot: Slot,
    /// The position of the operation it reads from, which is an earlier one.
    from: usize,
    from_id: String,
    path: Vec<Part>,
    /// Whether the number is a whole address, which a null pointer is not.
    address: bool,
}

/// Why a reference gave no number.
#[derive(Debug)]
pub(super) struct Unresolved {
    reason: &'static str,
    message: String,
}

fn invalid(message: String) -> TypedFailure {
    TypedFailure::invalid_argument(message, SYNTAX)
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_SHOWN_CHARS) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// Takes the `id` out of an operation.
pub(super) fn take_id(op: &mut Map<String, Value>) -> WbResult<Option<String>> {
    let Some(id) = op.remove("id") else {
        return Ok(None);
    };
    match id {
        Value::String(id) if valid_id(&id) => Ok(Some(id)),
        other => Err(invalid(format!(
            "id {} is not a letter, then letters, digits, _ or -, at most {MAX_ID_CHARS} in all",
            clip(&other.to_string())
        ))),
    }
}

fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID_CHARS
        && id.starts_with(|c: char| c.is_ascii_alphabetic())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// Finds the references of operation `index` and puts a number that is valid everywhere in
/// the place of each, so that the rest of the operation can be checked.
pub(super) fn take_references(
    op: &mut Map<String, Value>,
    index: usize,
    ids: &[Option<String>],
) -> WbResult<Vec<Reference>> {
    let fields: &[&'static str] = match op.get("op").and_then(Value::as_str) {
        Some("read") => &["rva", "addr", "len"],
        Some("ptr") => &["base", "len"],
        Some("struct") => &["ptr", "rva", "addr"],
        Some("unity_object") => &["addr"],
        _ => &[],
    };
    let mut slots: Vec<Slot> = fields
        .iter()
        .filter(|name| op.contains_key(**name))
        .map(|name| Slot::Field(name))
        .collect();
    if op.get("op").is_some_and(|name| name == "ptr")
        && let Some(offsets) = op.get("offsets").and_then(Value::as_array)
    {
        slots.extend((0..offsets.len()).map(Slot::Offset));
    }
    // A module may really be called `$a.dll`, but not when `a` is an operation.
    if let Some(module) = op.get("module").and_then(Value::as_str)
        && let Some((id, _)) = module.strip_prefix('$').and_then(|m| m.split_once('.'))
        && ids.iter().flatten().any(|known| known == id)
    {
        return Err(invalid(
            "`module` does not take a reference; give its name, or a whole address".into(),
        ));
    }
    let in_module = op.get("module").is_some_and(|module| !module.is_null());
    let mut found = Vec::new();
    for slot in slots {
        let Some(value) = slot.of(op) else { continue };
        let Some((id, path)) =
            split(value).map_err(|e| invalid(format!("in `{slot}`, {}", e.message)))?
        else {
            continue;
        };
        let from = ids
            .iter()
            .position(|known| known.as_deref() == Some(id))
            .ok_or_else(|| {
                invalid(format!(
                    "in `{slot}`, no operation has the id `{}`",
                    clip(id)
                ))
            })?;
        if from == index {
            return Err(invalid(format!("`{slot}` refers to its own operation")));
        }
        if from > index {
            return Err(invalid(format!(
                "`{slot}` refers to `{id}`, which is operation {from} and runs later"
            )));
        }
        let path = parse_path(path)
            .map_err(|why| invalid(format!("in `{slot}`, the path `{}` {why}", clip(path))))?;
        found.push(Reference {
            slot,
            from,
            from_id: id.to_string(),
            path,
            address: slot == Slot::Field("addr")
                || matches!(slot, Slot::Field("base" | "ptr")) && !in_module,
        });
        slot.put(op, 1);
    }
    Ok(found)
}

/// The id and the path of a reference, or `None` for any other value.
fn split(value: &Value) -> WbResult<Option<(&str, &str)>> {
    let malformed = || invalid(format!("{} is not a reference", clip(&value.to_string())));
    match value {
        Value::String(text) => match text.strip_prefix('$') {
            None => Ok(None),
            Some(rest) => rest.split_once('.').map(Some).ok_or_else(malformed),
        },
        Value::Object(fields) => {
            let text = |key: &str| fields.get(key).and_then(Value::as_str);
            match (text("from"), text("path")) {
                (Some(id), Some(path)) if fields.len() == 2 => Ok(Some((id, path))),
                _ => Err(malformed()),
            }
        }
        _ => Ok(None),
    }
}

/// Parses `steps[0].pointer`.
fn parse_path(text: &str) -> Result<Vec<Part>, String> {
    if text.len() > MAX_PATH_CHARS {
        return Err(format!("is longer than {MAX_PATH_CHARS} characters"));
    }
    let mut parts = Vec::new();
    for piece in text.split('.') {
        let (key, mut indexes) = piece.split_at(piece.find('[').unwrap_or(piece.len()));
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            return Err("is not made of names and [indexes], such as steps[0].pointer".into());
        }
        parts.push(Part::Key(key.to_string()));
        while !indexes.is_empty() {
            let index = indexes
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .filter(|(digits, _)| digits.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|(digits, rest)| Some((digits.parse().ok()?, rest)));
            let Some((index, rest)) = index else {
                return Err("has an index that is not a number in brackets, such as [0]".into());
            };
            parts.push(Part::Index(index));
            indexes = rest;
        }
    }
    if parts.len() > MAX_PATH_PARTS {
        return Err(format!("has more than {MAX_PATH_PARTS} parts"));
    }
    Ok(parts)
}

impl Slot {
    fn of<'a>(&self, op: &'a Map<String, Value>) -> Option<&'a Value> {
        match self {
            Self::Field(name) => op.get(*name),
            Self::Offset(index) => op.get("offsets")?.get(index),
        }
    }

    fn put(&self, op: &mut Map<String, Value>, number: u64) {
        match self {
            Self::Field(name @ ("base" | "ptr")) => {
                op.insert((*name).into(), format!("0x{number:x}").into());
            }
            Self::Field(name) => {
                op.insert((*name).into(), number.into());
            }
            Self::Offset(index) => {
                if let Some(offset) = op.get_mut("offsets").and_then(|all| all.get_mut(index)) {
                    *offset = number.into();
                }
            }
        }
    }
}

impl Reference {
    /// Puts the number it resolved to in its place.
    pub(super) fn put(
        &self,
        op: &mut Map<String, Value>,
        resolved: &Result<u64, Unresolved>,
    ) -> WbResult<()> {
        let number = resolved.as_ref().map_err(Unresolved::failure)?;
        self.slot.put(op, *number);
        Ok(())
    }

    fn path_text(&self) -> String {
        path_text(&self.path)
    }

    /// The number it names in the results so far.
    pub(super) fn resolve(&self, results: &[Value]) -> Result<u64, Unresolved> {
        let fail = |reason, why: String| Unresolved {
            reason,
            message: format!(
                "`{}` refers to `{}` of `{}`, {why}",
                self.slot,
                self.path_text(),
                self.from_id
            ),
        };
        let source = results.get(self.from).unwrap_or(&Value::Null);
        if source["ok"] != true {
            let code = source["code"].as_str().unwrap_or("an unknown error");
            return Err(fail("source_failed", format!("which failed with {code}")));
        }
        let mut value = &source["value"];
        for (done, part) in self.path.iter().enumerate() {
            let next = match part {
                Part::Key(key) => value.as_object().and_then(|fields| fields.get(key)),
                Part::Index(index) => value.as_array().and_then(|items| items.get(*index)),
            };
            value = next.ok_or_else(|| {
                let parent = match done {
                    0 => "its value".to_string(),
                    _ => format!("`{}`", path_text(&self.path[..done])),
                };
                fail("missing", format!("but {parent} {}", without(value, part)))
            })?;
        }
        let number = match value {
            Value::Null => return Err(fail("null", "which is null".into())),
            Value::Number(number) => number.as_u64(),
            // How reports write addresses. Any other text is not taken for a number.
            Value::String(text) => text
                .strip_prefix("0x")
                .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|digits| u64::from_str_radix(digits, 16).ok()),
            _ => None,
        };
        let number = number.ok_or_else(|| {
            let kind = match value {
                Value::Bool(_) => "a boolean",
                Value::Number(_) => "a negative or fractional number",
                Value::String(_) => "text",
                Value::Array(_) => "an array",
                _ => "an object",
            };
            let shown = match value {
                Value::Array(_) | Value::Object(_) => String::new(),
                Value::String(text) => format!(" `{}`", clip(text)),
                scalar => format!(" {scalar}"),
            };
            fail(
                "wrong_type",
                format!("which is {kind}{shown} and not an unsigned number"),
            )
        })?;
        if number == 0 && self.address {
            return Err(fail("null_pointer", "which is a null pointer".into()));
        }
        Ok(number)
    }

    /// What a result says about the reference.
    pub(super) fn report(&self, resolved: &Result<u64, Unresolved>) -> Value {
        let mut out = json!({
            "at": self.slot.to_string(),
            "from": self.from_id,
            "from_index": self.from,
            "path": self.path_text(),
        });
        match resolved {
            Ok(number) => out["resolved"] = format!("0x{number:x}").into(),
            Err(e) => {
                out["reason"] = e.reason.into();
                out["message"] = e.message.as_str().into();
            }
        }
        out
    }
}

impl Unresolved {
    fn failure(&self) -> TypedFailure {
        bad_reference(self.message.clone())
    }
}

pub(super) fn bad_reference(message: String) -> TypedFailure {
    TypedFailure::new(
        "BadReference",
        message,
        "compare `references` with the `value` of the operation it reads from, and correct the path or that operation",
    )
}

fn path_text(parts: &[Part]) -> String {
    let text: String = parts.iter().map(Part::to_string).collect();
    text.trim_start_matches('.').to_string()
}

/// How `value` lacks `part`.
fn without(value: &Value, part: &Part) -> String {
    match (value, part) {
        // One field of a `struct` that could not be read.
        (Value::Object(fields), _) if value["ok"] == false && fields.contains_key("code") => {
            format!("failed with {}", value["code"].as_str().unwrap_or_default())
        }
        (Value::Object(fields), Part::Key(key)) => {
            let keys: Vec<&str> = fields
                .keys()
                .take(MAX_LISTED_KEYS)
                .map(String::as_str)
                .collect();
            format!("has no `{}`, only {}", clip(key), keys.join(", "))
        }
        (Value::Array(items), Part::Index(index)) => {
            format!("has {} items and no [{index}]", items.len())
        }
        (_, Part::Key(_)) => "is not an object".into(),
        (_, Part::Index(_)) => "is not an array".into(),
    }
}
