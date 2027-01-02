//! References between the operations of `mem batch`: `"$id.path"` or
//! `{"from": "id", "path": "path"}` stands for a number in the `value` of an earlier
//! operation. Everything but that number is checked before the target is opened.
//!
//! In `addr` of `unity_object`, `unity_gameobject`, `unity_managed` and `unreal_object` one index can
//! be `[*]`, which stands for every item of a list.
//! `select` uses the same paths to name the parts of a `value` that are reported.

use makingrest_access::PathStep;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Map, Value, json};
use std::fmt;

const MAX_ID_CHARS: usize = 32;
const MAX_PATH_CHARS: usize = 256;
const MAX_PATH_PARTS: usize = 16;
/// Most keys of an object that a message about a missing one lists.
const MAX_LISTED_KEYS: usize = 16;
const MAX_SHOWN_CHARS: usize = 60;
/// Most items that `[*]` stands for.
pub(super) const MAX_ITEMS: usize = 256;
/// Most paths of one `select`.
const MAX_SELECTED: usize = 32;

const SYNTAX: &str = "write a reference as \"$id.path\" or {\"from\": \"id\", \"path\": \"path\"}, such as \"$manager.value\" or \"$player.fields[0].value\", where `id` is that of an earlier operation; only `addr` of `unity_object`, `unity_gameobject`, `unity_managed` and `unreal_object` also takes one [*], such as \"$units.objects[*].view\"";

const SELECT_SYNTAX: &str = "write `select` as an array of 1 to 32 different paths in the operation's `value`, such as [\"view\", \"hierarchy.nodes[0].name\"]";

const SELECT_ARGUMENT_SYNTAX: &str = "pass --select 1 to 32 different paths in the report of `mem unity-managed`, such as `fields[0].value` or `type.name`";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Key(String),
    Index(usize),
    /// `[*]`, every item of an array.
    Each,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(key) => write!(f, ".{key}"),
            Self::Index(index) => write!(f, "[{index}]"),
            Self::Each => f.write_str("[*]"),
        }
    }
}

/// Where in an operation a reference stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Field(&'static str),
    /// An item of an array.
    Item(&'static str, usize),
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(name) => f.write_str(name),
            Self::Item(name, index) => write!(f, "{name}[{index}]"),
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

/// What a finished operation left behind.
pub(super) struct Done {
    /// As it is reported.
    pub(super) result: Value,
    /// The whole `value` when `select` left only parts of it in `result`, so that a later
    /// reference does not depend on what was selected.
    pub(super) full: Option<Value>,
}

impl Done {
    fn value(&self) -> &Value {
        self.full.as_ref().unwrap_or(&self.result["value"])
    }
}

/// The checked paths of a `select`.
#[derive(Debug)]
pub(super) struct Selection(Vec<Vec<Part>>);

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

/// Whether an operation is one whose `addr` can have a `[*]`.
fn takes_each(op: &str) -> bool {
    matches!(
        op,
        "unity_object" | "unity_gameobject" | "unity_managed" | "unreal_object"
    )
}

/// Finds the references of operation `index` and puts a number that is valid everywhere in
/// the place of each, so that the rest of the operation can be checked.
pub(super) fn take_references(
    op: &mut Map<String, Value>,
    index: usize,
    ids: &[Option<String>],
) -> WbResult<Vec<Reference>> {
    let name = op.get("op").and_then(Value::as_str);
    let expands = name.is_some_and(takes_each);
    // These refuse an address that no object can have.
    let placeholder = match name {
        Some("unity_managed" | "unreal_list" | "unreal_object" | "unreal_refs") => 0x10000,
        _ => 1,
    };
    let fields: &[&'static str] = match name {
        Some("read") => &["rva", "addr", "len"],
        Some("ptr") => &["base", "len"],
        Some("struct") => &["ptr", "rva", "addr"],
        Some("unity_gameobjects" | "unity_cameras") => &["gom", "rva"],
        Some(
            "unity_object" | "unity_gameobject" | "unity_managed" | "unreal_object" | "unreal_refs",
        ) => &["addr"],
        Some("unreal_list") => &["outer", "address", "index"],
        _ => &[],
    };
    let mut slots: Vec<Slot> = fields
        .iter()
        .filter(|name| op.contains_key(**name))
        .map(|name| Slot::Field(name))
        .collect();
    let list = match name {
        Some("ptr") => Some("offsets"),
        Some("compare") => Some("bases"),
        _ => None,
    };
    if let Some(list) = list
        && let Some(items) = op.get(list).and_then(Value::as_array)
    {
        slots.extend((0..items.len()).map(|index| Slot::Item(list, index)));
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
        let bad_path = |why: &str| invalid(format!("in `{slot}`, the path `{}` {why}", clip(path)));
        let path = parse_path(path).map_err(|why| bad_path(&why))?;
        match path.iter().filter(|part| **part == Part::Each).count() {
            0 => {}
            1 if expands => {}
            1 => {
                return Err(bad_path(
                    "has the index [*], which only `addr` of `unity_object`, `unity_gameobject`, `unity_managed` and `unreal_object` takes",
                ));
            }
            _ => return Err(bad_path("has more than one index [*]")),
        }
        found.push(Reference {
            slot,
            from,
            from_id: id.to_string(),
            path,
            // `outer` is not one of them, as 0 is for the objects without an outer.
            address: matches!(
                slot,
                Slot::Field("addr" | "gom" | "address") | Slot::Item("bases", _)
            ) || matches!(slot, Slot::Field("base" | "ptr")) && !in_module,
        });
        slot.put(op, placeholder);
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

/// Takes the `select` out of an operation.
pub(super) fn take_selection(op: &mut Map<String, Value>) -> WbResult<Option<Selection>> {
    let Some(select) = op.remove("select") else {
        return Ok(None);
    };
    let Value::Array(texts) = select else {
        return Err(TypedFailure::invalid_argument(
            "`select` is not an array of paths",
            SELECT_SYNTAX,
        ));
    };
    check_paths(&texts, SELECT_SYNTAX).map(|paths| Some(Selection(paths)))
}

/// Checks the paths of a `--select` like those of a `select`.
pub(super) fn select_argument(texts: &[String]) -> WbResult<Vec<Vec<PathStep>>> {
    let texts: Vec<Value> = texts.iter().map(|text| json!(text)).collect();
    let step = |part: Part| match part {
        Part::Key(key) => PathStep::Key(key),
        Part::Index(index) => PathStep::Index(index),
        Part::Each => unreachable!("check_paths refuses [*]"),
    };
    let paths = check_paths(&texts, SELECT_ARGUMENT_SYNTAX)?;
    Ok(paths
        .into_iter()
        .map(|path| path.into_iter().map(step).collect())
        .collect())
}

fn check_paths(texts: &[Value], fix: &str) -> WbResult<Vec<Vec<Part>>> {
    let invalid = |message: String| TypedFailure::invalid_argument(message, fix);
    if texts.is_empty() {
        return Err(invalid("`select` has no paths".into()));
    }
    if texts.len() > MAX_SELECTED {
        return Err(invalid(format!(
            "`select` has {} paths, and at most {MAX_SELECTED} are allowed",
            texts.len()
        )));
    }
    let mut paths: Vec<Vec<Part>> = Vec::with_capacity(texts.len());
    for (index, text) in texts.iter().enumerate() {
        let bad = |why: &str| {
            let shown = match text {
                Value::String(text) => clip(text),
                other => clip(&other.to_string()),
            };
            invalid(format!("select[{index}] `{shown}` {why}"))
        };
        let text = text.as_str().ok_or_else(|| bad("is not text"))?;
        let path = parse_path(text).map_err(|why| bad(&why))?;
        if path.contains(&Part::Each) {
            return Err(bad("has the index [*], and only numbers are taken here"));
        }
        if paths.contains(&path) {
            return Err(bad("is there twice"));
        }
        paths.push(path);
    }
    Ok(paths)
}

impl Selection {
    /// The selected parts of `value` by their paths, and a `{path, message}` for each that is
    /// not there. A null in `value` is there.
    pub(super) fn of(&self, value: &Value) -> (Value, Vec<Value>) {
        let mut found = Map::new();
        let mut missing = Vec::new();
        for path in &self.0 {
            match find(value, path) {
                Ok(part) => {
                    found.insert(path_text(path), part.clone());
                }
                Err((done, parent)) => {
                    let mut message = lacks(path, done, parent);
                    // A Unity report says where it broke off, which is why the rest is not there.
                    if let Some(stage) = parent["error"]["stage"].as_str() {
                        message.push_str(&format!("; it broke off at `{stage}`"));
                    }
                    missing.push(json!({"path": path_text(path), "message": message}));
                }
            }
        }
        (Value::Object(found), missing)
    }
}

/// Parses `steps[0].pointer`. It is for the caller to refuse `[*]`.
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
            if let Some(rest) = indexes.strip_prefix("[*]") {
                parts.push(Part::Each);
                indexes = rest;
                continue;
            }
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
            Self::Item(name, index) => op.get(*name)?.get(index),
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
            Self::Item(name, index) => {
                if let Some(item) = op.get_mut(*name).and_then(|all| all.get_mut(index)) {
                    *item = number.into();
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

    /// The position of the operation it reads from.
    pub(super) fn from(&self) -> usize {
        self.from
    }

    /// Where its `[*]` is.
    fn each(&self) -> Option<usize> {
        self.path.iter().position(|part| *part == Part::Each)
    }

    /// Whether it stands for every item of a list.
    pub(super) fn is_wildcard(&self) -> bool {
        self.each().is_some()
    }

    /// Refuses a `[*]` that no result of its source could have a list for. `source` is the name
    /// of that operation, and `expanded` whether it has a `[*]` itself.
    pub(super) fn check_list(&self, source: &str, expanded: bool) -> WbResult<()> {
        if !self.is_wildcard() {
            return Ok(());
        }
        let lists: &[&str] = match source {
            _ if expanded => &["items"],
            "unity_object" => &["hierarchy"],
            "unity_objects" => &["objects"],
            "unity_gameobjects" => &["objects", "lists"],
            "unity_gameobject" => &["components"],
            "unity_cameras" => &["cameras"],
            "unity_managed" => &["fields", "classes"],
            "unreal_list" => &["objects", "gaps"],
            "modules" => &["modules"],
            "regions" => &["regions"],
            "struct" => &["fields"],
            "ptr" => &["steps", "offsets"],
            _ => &[],
        };
        if matches!(self.path.first(), Some(Part::Key(key)) if lists.contains(&key.as_str())) {
            return Ok(());
        }
        let has = match lists {
            [] => "has no list".to_string(),
            _ => format!("has lists only in {}", lists.join(", ")),
        };
        Err(invalid(format!(
            "`{}` takes every item of `{}` of `{}`, but a `{source}` operation {has}",
            self.slot,
            self.path_text(),
            self.from_id
        )))
    }

    fn unresolved(&self, path: &[Part], reason: &'static str, why: &str) -> Unresolved {
        Unresolved {
            reason,
            message: format!(
                "`{}` refers to `{}` of `{}`, {why}",
                self.slot,
                path_text(path),
                self.from_id
            ),
        }
    }

    /// The value of its source, if that succeeded.
    fn source<'a>(&self, done: &'a [Done]) -> Result<&'a Value, Unresolved> {
        let source = &done[self.from];
        if source.result["ok"] != true {
            let code = source.result["code"].as_str().unwrap_or("an unknown error");
            let why = format!("which failed with {code}");
            return Err(self.unresolved(&self.path, "source_failed", &why));
        }
        Ok(source.value())
    }

    /// The number it names in what was done so far.
    pub(super) fn resolve(&self, done: &[Done]) -> Result<u64, Unresolved> {
        self.number(self.source(done)?, &self.path)
    }

    /// The number of every item that its `[*]` stands for, in order. An item without one does
    /// not stop the others.
    pub(super) fn resolve_each(
        &self,
        done: &[Done],
    ) -> Result<Vec<Result<u64, Unresolved>>, Unresolved> {
        let value = self.source(done)?;
        let at = self.each().unwrap_or(self.path.len());
        let fail = |reason, why: &str| self.unresolved(&self.path, reason, why);
        let list = find(value, &self.path[..at]).map_err(|(done, parent)| {
            fail(
                "missing",
                &format!("but {}", lacks(&self.path, done, parent)),
            )
        })?;
        let name = path_text(&self.path[..at]);
        let Value::Array(items) = list else {
            return Err(fail("wrong_type", &format!("but `{name}` is not an array")));
        };
        if items.is_empty() {
            return Err(fail("empty", &format!("but `{name}` has no items")));
        }
        if items.len() > MAX_ITEMS {
            let count = items.len();
            return Err(fail(
                TOO_MANY,
                &format!("but `{name}` has {count} items, and [*] takes at most {MAX_ITEMS}"),
            ));
        }
        let mut path = self.path.clone();
        Ok((0..items.len())
            .map(|index| {
                path[at] = Part::Index(index);
                self.number(value, &path)
            })
            .collect())
    }

    /// The number at `path` in `value`.
    fn number(&self, value: &Value, path: &[Part]) -> Result<u64, Unresolved> {
        let fail = |reason, why: String| self.unresolved(path, reason, &why);
        let value = find(value, path).map_err(|(done, parent)| {
            fail("missing", format!("but {}", lacks(path, done, parent)))
        })?;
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
        self.describe(
            resolved
                .as_ref()
                .map(|number| ("resolved", format!("0x{number:x}").into())),
        )
    }

    /// The same for a reference with a `[*]`: how many items it stands for.
    pub(super) fn report_each(
        &self,
        resolved: &Result<Vec<Result<u64, Unresolved>>, Unresolved>,
    ) -> Value {
        self.describe(resolved.as_ref().map(|items| ("count", items.len().into())))
    }

    fn describe(&self, found: Result<(&str, Value), &Unresolved>) -> Value {
        let mut out = json!({
            "at": self.slot.to_string(),
            "from": self.from_id,
            "from_index": self.from,
            "path": self.path_text(),
        });
        match found {
            Ok((key, value)) => out[key] = value,
            Err(e) => {
                out["reason"] = e.reason.into();
                out["message"] = e.message.as_str().into();
            }
        }
        out
    }
}

/// The reason of a `[*]` that stands for more than [`MAX_ITEMS`].
const TOO_MANY: &str = "too_many";

impl Unresolved {
    pub(super) fn failure(&self) -> TypedFailure {
        if self.reason == TOO_MANY {
            return TypedFailure::new(
                "TooManyItems",
                self.message.clone(),
                "make the list shorter, or write out the indexes that are needed instead of [*]",
            );
        }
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

/// Follows `path` from `value`. If a part is not there, the error is its position and the value
/// that lacks it.
fn find<'a>(mut value: &'a Value, path: &[Part]) -> Result<&'a Value, (usize, &'a Value)> {
    for (done, part) in path.iter().enumerate() {
        let next = match part {
            Part::Key(key) => value.as_object().and_then(|fields| fields.get(key)),
            Part::Index(index) => value.as_array().and_then(|items| items.get(*index)),
            Part::Each => None,
        };
        value = next.ok_or((done, value))?;
    }
    Ok(value)
}

/// Says that `parent`, which the first `done` parts of `path` lead to, lacks the next one.
fn lacks(path: &[Part], done: usize, parent: &Value) -> String {
    let name = match done {
        0 => "its value".to_string(),
        _ => format!("`{}`", path_text(&path[..done])),
    };
    format!("{name} {}", without(parent, &path[done]))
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
        (_, Part::Index(_) | Part::Each) => "is not an array".into(),
    }
}
