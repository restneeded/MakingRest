//! Snapshots of what [`inspect_managed_object`] reports about one managed object, and their
//! differences by field, collection index and dictionary slot instead of by address.

use crate::roots::{MemoryAccess, ModuleInfo};
use crate::snapshot::{LaunchMatch, Origin, ensure_same_origin, save_json};
use crate::unity::inspect_managed_object;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Schema of the files of managed snapshots.
pub const MANAGED_SNAPSHOT_SCHEMA: u32 = 1;
/// The `kind` that tells these files from those of raw memory, which have none.
pub const MANAGED_SNAPSHOT_KIND: &str = "unity_managed";
/// The most changes that a diff lists.
pub const MAX_MANAGED_CHANGES: usize = 256;

const RECAPTURE: &str = "run `makingrest-wb mem unity-snapshot` again";

/// One step of a path in a report. Those that name a field, a class or an item mean the same in
/// every snapshot of the object, unlike a position in a list.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathStep {
    Key(String),
    Index(usize),
    Field {
        declaring_class: String,
        /// Not there if it could not be read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The address of the metadata of the field.
        field: String,
    },
    /// The index in an array or list, or the slot of a dictionary entry.
    Item {
        item: u64,
    },
    Class {
        class: String,
    },
}

impl PathStep {
    /// The step to the element at `position` of the list that is called `list`.
    pub(crate) fn to_element(list: Option<&PathStep>, position: usize, element: &Value) -> Self {
        let text = |value: &Value| value.as_str().map(str::to_string);
        let stable = match list {
            Some(Self::Key(list)) => match list.as_str() {
                "fields" => text(&element["declaring_class"]["class"])
                    .zip(text(&element["field"]))
                    .map(|(declaring_class, field)| Self::Field {
                        declaring_class,
                        name: text(&element["name"]),
                        field,
                    }),
                "items" => element["index"].as_u64().map(|item| Self::Item { item }),
                "classes" => text(&element["class"]).map(|class| Self::Class { class }),
                _ => None,
            },
            _ => None,
        };
        stable.unwrap_or(Self::Index(position))
    }

    /// The step without the name of a field, which one of two snapshots may not have.
    fn nameless(&self) -> Self {
        let mut step = self.clone();
        if let Self::Field { name, .. } = &mut step {
            *name = None;
        }
        step
    }

    /// Whether both lead to the same place. An unknown name agrees with any.
    fn agrees(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Field { name: Some(a), .. }, Self::Field { name: Some(b), .. }) if a != b => {
                false
            }
            _ => self.nameless() == other.nameless(),
        }
    }
}

fn paths_agree(a: &[PathStep], b: &[PathStep]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.agrees(b))
}

/// What is at a path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Value(Value),
    /// It could not be read.
    Error(Value),
    /// Why it was not read.
    State(Value),
    Missing,
}

/// A stored part of the report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selected {
    /// Empty for the whole report.
    pub path: Vec<PathStep>,
    /// The path as it was asked for, with positions.
    pub requested: Vec<PathStep>,
    /// How many steps of `path` the report had. Those after them are as in `requested`.
    pub resolved: usize,
    pub result: Outcome,
    /// Whether the report left some elements out of this list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

impl Selected {
    /// Whether both are of the same place. Where one report broke off, what was asked for decides.
    /// A list that is too short does not say so, as its positions do not identify its elements.
    fn is_same_place(&self, other: &Self) -> bool {
        if paths_agree(&self.path, &other.path) {
            return true;
        }
        let short = if self.resolved < other.resolved {
            self
        } else {
            other
        };
        let at = short.resolved;
        let too_short = short.result == Outcome::Missing
            && matches!(short.requested.get(at), Some(PathStep::Index(_)));
        !too_short
            && self.requested.len() == other.requested.len()
            && self.requested[at..] == other.requested[at..]
            && paths_agree(&self.path[..at], &other.path[..at])
    }

    /// Whether all its parts can be used as they are.
    fn is_valid(&self) -> bool {
        self.path.len() == self.requested.len() && self.resolved <= self.path.len()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManagedSnapshot {
    pub schema: u32,
    pub kind: String,
    pub tag: String,
    pub pid: u32,
    /// As in [`crate::Snapshot`], this and the next two are for the caller to fill in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_id: Option<String>,
    pub taken_at: u64,
    pub modules: Vec<ModuleInfo>,
    /// The address of the object.
    pub object: String,
    /// The address of its concrete class.
    pub class: String,
    /// The name and namespace of that class.
    #[serde(rename = "type")]
    pub ty: Value,
    /// Whether the classes and their lists of fields could be read completely.
    pub complete: bool,
    pub selected: Vec<Selected>,
}

#[derive(Deserialize)]
struct Header {
    schema: Option<u32>,
    kind: Option<String>,
    /// Only snapshots of raw memory have it.
    regions: Option<serde::de::IgnoredAny>,
}

impl ManagedSnapshot {
    /// Keeps the snapshot that was at `path` if this fails.
    pub fn save(&self, path: &Path) -> WbResult<()> {
        save_json(self, path)
    }

    pub fn load(path: &Path) -> WbResult<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            TypedFailure::new(
                "SnapshotReadFailed",
                format!("could not read snapshot {}: {e}", path.display()),
                RECAPTURE,
            )
        })?;
        let invalid = |e: String| {
            TypedFailure::new(
                "SnapshotInvalid",
                format!("snapshot {} is not valid: {e}", path.display()),
                RECAPTURE,
            )
        };
        let header: Header = serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        if header.kind.as_deref() != Some(MANAGED_SNAPSHOT_KIND) {
            let kind = match header.kind {
                Some(kind) => format!("a `{kind}` snapshot"),
                None if header.regions.is_some() => "a snapshot of raw memory".into(),
                None => return Err(invalid("it has no `kind`".into())),
            };
            return Err(TypedFailure::new(
                "SnapshotKindMismatch",
                format!(
                    "snapshot {} is {kind}, not one of a managed object",
                    path.display()
                ),
                "compare snapshots of `mem snap` with `makingrest-wb mem diff`, and take managed ones with `mem unity-snapshot`",
            ));
        }
        if header.schema != Some(MANAGED_SNAPSHOT_SCHEMA) {
            let found = header
                .schema
                .map_or("no schema".into(), |schema| format!("schema {schema}"));
            return Err(TypedFailure::new(
                "SnapshotSchemaMismatch",
                format!(
                    "snapshot {} has {found}; expected {MANAGED_SNAPSHOT_SCHEMA}",
                    path.display()
                ),
                "recapture both snapshots with this version of MakingRest",
            ));
        }
        let snapshot: Self = serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        if !snapshot.selected.iter().all(Selected::is_valid) {
            return Err(invalid("a selected path is inconsistent".into()));
        }
        Ok(snapshot)
    }

    fn origin(&self) -> Origin<'_> {
        Origin {
            tag: &self.tag,
            pid: self.pid,
            process_start_time: self.process_start_time,
            provider: self.provider.as_deref(),
            binary_id: self.binary_id.as_deref(),
            modules: &self.modules,
            command: "mem unity-snapshot",
        }
    }

    fn identity(&self) -> ObjectIdentity {
        ObjectIdentity {
            object: self.object.clone(),
            class: self.class.clone(),
            ty: self.ty.clone(),
        }
    }

    /// The selected paths that the report does not have.
    pub fn missing(&self) -> impl Iterator<Item = &[PathStep]> {
        self.selected
            .iter()
            .filter(|part| part.result == Outcome::Missing)
            .map(|part| part.requested.as_slice())
    }
}

/// Inspects the object at `object` and keeps the parts of the report at the paths in `select`, or
/// all of it if there are none. An object whose class cannot be read is an error, as is a bridge
/// that stops working. Any other value that cannot be read is part of the snapshot.
pub fn managed_snapshot(
    root: &dyn MemoryAccess,
    tag: &str,
    object: u64,
    select: &[Vec<PathStep>],
) -> WbResult<ManagedSnapshot> {
    let report = inspect_managed_object(root, object);
    if let Some((code, message)) = bridge_failure(&report) {
        return Err(TypedFailure::new(
            code,
            format!("the bridge stopped working during the inspection: {message}"),
            "check the bridge with `makingrest-wb backend probe`, then take the snapshot again",
        ));
    }
    let (Some(class), Some(ty)) = (report["class"].as_str(), report.get("type")) else {
        let error = &report["type_error"];
        return Err(TypedFailure::new(
            "ManagedObjectUnreadable",
            format!("the class of the object at 0x{object:x} could not be read: {error}"),
            "check with `makingrest-wb mem unity-managed` that the address is that of a live managed object",
        ));
    };
    // Had the process ended or the object been freed meanwhile, the rest would be mostly errors.
    let word = root.read(object, 8).ok();
    let now = word.and_then(|word| Some(u64::from_le_bytes(word.try_into().ok()?)));
    if now.map(|now| format!("0x{now:x}")).as_deref() != Some(class) {
        return Err(TypedFailure::new(
            "ManagedObjectChanged",
            format!("the object at 0x{object:x} was freed or replaced during the inspection"),
            "find the live object again, then take the snapshot of its address",
        ));
    }
    let whole = [Vec::new()];
    let select = if select.is_empty() { &whole } else { select };
    Ok(ManagedSnapshot {
        schema: MANAGED_SNAPSHOT_SCHEMA,
        kind: MANAGED_SNAPSHOT_KIND.into(),
        tag: tag.into(),
        pid: root.info().pid.unwrap_or(0),
        process_start_time: None,
        provider: None,
        binary_id: None,
        taken_at: makingrest_wbcore::error::now_ms(),
        modules: root.modules().unwrap_or_default(),
        object: format!("0x{object:x}"),
        class: class.into(),
        ty: ty.clone(),
        complete: report["ok"] == true,
        selected: select.iter().map(|path| resolve(&report, path)).collect(),
    })
}

/// The code and message of an error in `report` that is one of the bridge itself.
pub(crate) fn bridge_failure(report: &Value) -> Option<(&str, &str)> {
    match report {
        Value::Object(fields) => {
            if let (Some(code), Some(message)) = (
                fields.get("code").and_then(Value::as_str),
                fields.get("message").and_then(Value::as_str),
            ) && code.starts_with("Bridge")
            {
                return Some((code, message));
            }
            fields.values().find_map(bridge_failure)
        }
        Value::Array(items) => items.iter().find_map(bridge_failure),
        _ => None,
    }
}

/// Finds the part of `report` at `path`, whose positions become fields, items and classes.
fn resolve(report: &Value, path: &[PathStep]) -> Selected {
    let mut stable: Vec<PathStep> = Vec::with_capacity(path.len());
    let mut value = report;
    let mut partial = false;
    // Whether `value` is the items of an array or list, where the position is the index.
    let mut indexed = false;
    for (done, step) in path.iter().enumerate() {
        let next = match step {
            PathStep::Key(key) => value.as_object().and_then(|fields| fields.get(key)),
            PathStep::Index(index) => value.as_array().and_then(|items| items.get(*index)),
            _ => None,
        };
        let Some(next) = next else {
            stable.extend_from_slice(&path[done..]);
            let mut resolved = done;
            if let (true, PathStep::Index(index)) = (indexed, step) {
                stable[done] = PathStep::Item {
                    item: *index as u64,
                };
                resolved += 1;
            }
            let result = match (value, step) {
                (Value::Object(fields), PathStep::Key(key)) => outcome(fields, key),
                _ => Outcome::Missing,
            };
            return Selected {
                path: stable,
                requested: path.to_vec(),
                resolved,
                result,
                partial: indexed && partial,
            };
        };
        indexed = matches!(step, PathStep::Key(key) if key == "items")
            && value["managed_type"]["name"] != "Dictionary`2";
        partial = match (value, step) {
            (Value::Object(fields), PathStep::Key(key)) => is_partial(fields, key),
            _ => false,
        };
        stable.push(match step {
            PathStep::Index(index) => PathStep::to_element(stable.last(), *index, next),
            other => other.clone(),
        });
        value = next;
    }
    Selected {
        path: stable,
        requested: path.to_vec(),
        resolved: path.len(),
        result: Outcome::Value(value.clone()),
        partial,
    }
}

/// What `fields` has for `key`. Reports have an error or a state in its place as `<key>_error` or
/// `<key>_state`, and the items of an array just an `error`.
fn outcome(fields: &Map<String, Value>, key: &str) -> Outcome {
    if let Some(value) = fields.get(key) {
        return Outcome::Value(value.clone());
    }
    let item_error = || fields.get("error").filter(|_| key == "value");
    if let Some(error) = fields.get(&format!("{key}_error")).or_else(item_error) {
        return Outcome::Error(error.clone());
    }
    fields
        .get(&format!("{key}_state"))
        .map_or(Outcome::Missing, |state| Outcome::State(state.clone()))
}

/// Whether the report left elements out of the list `key` of `parent`, because of a limit or an
/// error.
fn is_partial(parent: &Map<String, Value>, key: &str) -> bool {
    let is_true = |key: &str| parent.get(key) == Some(&Value::Bool(true));
    match key {
        "items" => ["truncated", "scan_truncated", "budget_exhausted"]
            .into_iter()
            .any(is_true),
        "fields" | "classes" => {
            let unread = |class: &Value| class.get("fields_error").is_some();
            is_true("fields_truncated")
                || is_true("parents_truncated")
                || parent.contains_key("parents_error")
                || parent.contains_key("fields_errors")
                || parent
                    .get("classes")
                    .and_then(Value::as_array)
                    .is_some_and(|classes| classes.iter().any(unread))
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedChangeKind {
    Added,
    Removed,
    Changed,
    BecameUnreadable,
    BecameReadable,
    /// It could be read in neither snapshot, for different reasons.
    ErrorChanged,
    /// The reason that it is not read is another one, or is new or gone.
    StateChanged,
}

/// One difference. Each side has its value, its error, its state, or nothing if it is not there.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManagedChange {
    pub kind: ManagedChangeKind,
    pub path: Vec<PathStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_state: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_state: Option<Value>,
}

/// What was compared and is the same.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Unchanged {
    /// Fields of the object and of structs in it, with all that is in them.
    pub fields: usize,
    /// Items of arrays and lists, and entries of dictionaries.
    pub items: usize,
    /// Single values, such as numbers, strings and references.
    pub values: usize,
    /// Values that could be read in neither snapshot.
    pub errors: usize,
    /// Values that are not read, for the same reason in both.
    pub not_read: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectIdentity {
    pub object: String,
    pub class: String,
    #[serde(rename = "type")]
    pub ty: Value,
}

/// Two different objects, which are not compared.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Replaced {
    pub before: ObjectIdentity,
    pub after: ObjectIdentity,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManagedDiff {
    pub launch: LaunchMatch,
    /// Set if the snapshots are of different addresses. Nothing was compared then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Replaced>,
    /// The first [`MAX_MANAGED_CHANGES`].
    pub changes: Vec<ManagedChange>,
    /// How many there are in all.
    pub change_count: usize,
    /// How many of them are not in `changes`.
    pub changes_truncated: usize,
    pub unchanged: Unchanged,
    /// Fields and items that only one snapshot has, since the limits or an error left them out of
    /// the other.
    pub not_compared: usize,
    /// Selected paths that only one of the snapshots has.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only_before: Vec<Vec<PathStep>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only_after: Vec<Vec<PathStep>>,
}

/// Compares two snapshots of one object. Fields are matched by their metadata, and items by their
/// index or slot. Snapshots of different targets, launches, providers or classes are refused.
pub fn diff_managed(before: &ManagedSnapshot, after: &ManagedSnapshot) -> WbResult<ManagedDiff> {
    let launch = ensure_same_origin(&before.origin(), &after.origin())?;
    if before.class != after.class || before.ty != after.ty {
        return Err(TypedFailure::new(
            "SnapshotClassMismatch",
            format!(
                "snapshot `{}` is of class {} {} and `{}` of class {} {}",
                before.tag, before.class, before.ty, after.tag, after.class, after.ty
            ),
            "diff snapshots of the same object; another class at its address means that it is gone",
        ));
    }
    let mut out = ManagedDiff {
        launch,
        replaced: None,
        changes: Vec::new(),
        change_count: 0,
        changes_truncated: 0,
        unchanged: Unchanged::default(),
        not_compared: 0,
        only_before: Vec::new(),
        only_after: Vec::new(),
    };
    if before.object != after.object {
        out.replaced = Some(Replaced {
            before: before.identity(),
            after: after.identity(),
        });
        return Ok(out);
    }

    let mut shared = Vec::new();
    for old in &before.selected {
        match after.selected.iter().find(|new| old.is_same_place(new)) {
            Some(new) => shared.push((old, new)),
            None => out.only_before.push(old.path.clone()),
        }
    }
    for new in &after.selected {
        if !before.selected.iter().any(|old| old.is_same_place(new)) {
            out.only_after.push(new.path.clone());
        }
    }
    if shared.is_empty() {
        return Err(TypedFailure::new(
            "SnapshotSelectionMismatch",
            format!(
                "snapshots `{}` and `{}` have no selected path in common",
                before.tag, after.tag
            ),
            "recapture both snapshots with the same --select, or both without it",
        ));
    }
    let mut differ = Differ {
        out,
        path: Vec::new(),
        silent: false,
    };
    for (index, (old, new)) in shared.iter().enumerate() {
        // What is below another selected path is compared with that one.
        let covered = shared.iter().enumerate().any(|(other, (outer, _))| {
            let len = outer.path.len();
            other != index && len < old.path.len() && paths_agree(&outer.path, &old.path[..len])
        });
        // A limit or an error left one of them out.
        let missing = |part: &Selected| part.result == Outcome::Missing;
        let unknown = missing(old) != missing(new)
            && [old, new].iter().any(|part| missing(part) && part.partial);
        if unknown && !covered {
            differ.out.not_compared += 1;
        } else if !covered {
            let known = if old.resolved > new.resolved {
                old
            } else {
                new
            };
            differ.path.clone_from(&known.path);
            differ.outcomes(&old.result, &new.result, [old.partial, new.partial]);
        }
    }
    let mut out = differ.out;
    out.changes_truncated = out.change_count - out.changes.len();
    Ok(out)
}

/// What the keys of an object of a report show it to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Text,
    Enum,
    Char,
    Collection,
    Struct,
    Reference,
    Other,
}

fn shape(fields: &Map<String, Value>) -> Shape {
    let has = |key| fields.contains_key(key);
    if has("items") {
        Shape::Collection
    } else if has("struct_type") && has("fields") {
        Shape::Struct
    } else if has("text") && has("length") {
        Shape::Text
    } else if has("enum_type") {
        Shape::Enum
    } else if has("code_unit") {
        Shape::Char
    } else if has("address") {
        Shape::Reference
    } else {
        Shape::Other
    }
}

/// Whether two strings have the same text. A truncated one is only known to if it is the same
/// string, as strings do not change.
fn same_text(before: &Map<String, Value>, after: &Map<String, Value>) -> bool {
    let same = |key| before.get(key) == after.get(key);
    let whole = before.get("truncated") != Some(&Value::Bool(true));
    same("length") && same("text") && same("truncated") && (whole || same("address"))
}

/// What a report counts or says about itself, which follows from the rest of it, or about the
/// place of an element in a list.
const DERIVED: [&str; 4] = ["index", "returned", "item_errors", "scanned"];
/// The same at the top of a report, and what is compared before the report is.
const DERIVED_AT_TOP: [&str; 8] = [
    "ok",
    "object",
    "class",
    "type",
    "field_count",
    "field_errors",
    "values",
    "class_index",
];
/// What identifies a field.
const FIELD_IDENTITY: [&str; 2] = ["declaring_class", "field"];

struct Differ {
    out: ManagedDiff,
    path: Vec<PathStep>,
    /// Whether this is about metadata, of which only changes are reported.
    silent: bool,
}

impl Differ {
    fn push(&mut self, kind: ManagedChangeKind, before: &Outcome, after: &Outcome) {
        self.out.change_count += 1;
        if self.out.changes.len() >= MAX_MANAGED_CHANGES {
            return;
        }
        let split = |outcome: &Outcome| match outcome.clone() {
            Outcome::Value(value) => (Some(value), None, None),
            Outcome::Error(error) => (None, Some(error), None),
            Outcome::State(state) => (None, None, Some(state)),
            Outcome::Missing => (None, None, None),
        };
        let (before, before_error, before_state) = split(before);
        let (after, after_error, after_state) = split(after);
        self.out.changes.push(ManagedChange {
            kind,
            path: self.path.clone(),
            before,
            before_error,
            before_state,
            after,
            after_error,
            after_state,
        });
    }

    fn outcomes(&mut self, before: &Outcome, after: &Outcome, partial: [bool; 2]) {
        use ManagedChangeKind as Kind;
        let kind = match (before, after) {
            (Outcome::Value(before), Outcome::Value(after)) => {
                return self.values(before, after, partial);
            }
            (Outcome::Missing, Outcome::Missing) => return,
            (Outcome::Error(a), Outcome::Error(b)) if a == b => {
                self.out.unchanged.errors += usize::from(!self.silent);
                return;
            }
            (Outcome::State(a), Outcome::State(b)) if a == b => {
                self.out.unchanged.not_read += usize::from(!self.silent);
                return;
            }
            (Outcome::Error(_), Outcome::Error(_)) => Kind::ErrorChanged,
            (_, Outcome::Error(_)) => Kind::BecameUnreadable,
            (Outcome::Error(_), _) => Kind::BecameReadable,
            (Outcome::State(_), _) | (_, Outcome::State(_)) => Kind::StateChanged,
            (Outcome::Missing, _) => Kind::Added,
            (_, Outcome::Missing) => Kind::Removed,
        };
        self.push(kind, before, after);
    }

    fn values(&mut self, before: &Value, after: &Value, partial: [bool; 2]) {
        let same = match (before, after) {
            (Value::Array(before), Value::Array(after)) => {
                return self.lists(before, after, partial);
            }
            (Value::Object(old), Value::Object(new)) if before != after => {
                match (shape(old), shape(new)) {
                    (Shape::Text, Shape::Text) => same_text(old, new),
                    (Shape::Reference, Shape::Reference) => {
                        let same = |key| old.get(key) == new.get(key);
                        if same("address") && same("managed_class") {
                            return self.objects(old, new);
                        }
                        false
                    }
                    (first @ (Shape::Collection | Shape::Struct | Shape::Other), second)
                        if first == second =>
                    {
                        return self.objects(old, new);
                    }
                    _ => false,
                }
            }
            // Equal ones are still walked where there are fields and items to count.
            (Value::Object(old), Value::Object(new))
                if matches!(shape(old), Shape::Collection | Shape::Struct | Shape::Other) =>
            {
                return self.objects(old, new);
            }
            _ => before == after,
        };
        if same {
            self.out.unchanged.values += usize::from(!self.silent);
        } else {
            self.push(
                ManagedChangeKind::Changed,
                &Outcome::Value(before.clone()),
                &Outcome::Value(after.clone()),
            );
        }
    }

    fn objects(&mut self, before: &Map<String, Value>, after: &Map<String, Value>) {
        let has = |key| before.contains_key(key) || after.contains_key(key);
        let top = self.path.is_empty();
        let is_field = has("declaring_class") && has("field");
        let described = top
            || is_field
            || has("struct_type")
            || has("items")
            || matches!(self.path.last(), Some(PathStep::Item { .. }));
        let is_item = matches!(self.path.last(), Some(PathStep::Item { .. }));

        let mut seen = HashSet::new();
        for key in before.keys().chain(after.keys()) {
            // A value, its error and its state are one thing.
            let base = match key.as_str() {
                "error" if is_item => "value",
                key => key
                    .strip_suffix("_error")
                    .or_else(|| key.strip_suffix("_state"))
                    .unwrap_or(key),
            };
            // An object that has both keeps them apart.
            let both = |fields: &Map<String, Value>| {
                key != base && fields.contains_key(key) && fields.contains_key(base)
            };
            let name = if both(before) || both(after) {
                key.as_str()
            } else {
                base
            };
            if !seen.insert(name)
                || DERIVED.contains(&name)
                || top && DERIVED_AT_TOP.contains(&name)
                || is_field && FIELD_IDENTITY.contains(&name)
            {
                continue;
            }
            let outer = self.silent;
            self.silent |= described && !matches!(name, "value" | "key" | "items" | "fields");
            self.path.push(PathStep::Key(name.into()));
            self.outcomes(
                &outcome(before, name),
                &outcome(after, name),
                [is_partial(before, name), is_partial(after, name)],
            );
            self.path.pop();
            self.silent = outer;
        }
    }

    fn lists(&mut self, before: &[Value], after: &[Value], partial: [bool; 2]) {
        let steps = |list: &[Value]| -> Vec<PathStep> {
            list.iter()
                .enumerate()
                .map(|(index, element)| PathStep::to_element(self.path.last(), index, element))
                .collect()
        };
        let (old, new) = (steps(before), steps(after));
        let places: HashMap<PathStep, usize> = new
            .iter()
            .enumerate()
            .map(|(index, step)| (step.nameless(), index))
            .collect();
        let mut matched = vec![false; new.len()];
        for (step, element) in old.iter().zip(before) {
            let place = places
                .get(&step.nameless())
                .copied()
                .filter(|at| step.agrees(&new[*at]) && !matched[*at]);
            let Some(at) = place else {
                self.unmatched(step, &new, partial[1], ManagedChangeKind::Removed, element);
                continue;
            };
            matched[at] = true;
            let changes = self.out.change_count;
            self.path.push(new[at].clone());
            self.values(element, &after[at], [false; 2]);
            self.path.pop();
            if self.out.change_count == changes && !self.silent {
                match step {
                    PathStep::Field { .. } => self.out.unchanged.fields += 1,
                    PathStep::Item { .. } => self.out.unchanged.items += 1,
                    _ => {}
                }
            }
        }
        for (at, step) in new.iter().enumerate().filter(|(at, _)| !matched[*at]) {
            self.unmatched(step, &old, partial[0], ManagedChangeKind::Added, &after[at]);
        }
    }

    /// Reports an element that the `other` list does not have, unless that one is only `partial`
    /// and might have it. Items are read in order, so that is only so after the last one.
    fn unmatched(
        &mut self,
        step: &PathStep,
        other: &[PathStep],
        partial: bool,
        kind: ManagedChangeKind,
        element: &Value,
    ) {
        let unknown = partial
            && match (step, other.last()) {
                (PathStep::Item { item }, Some(PathStep::Item { item: last })) => item > last,
                _ => true,
            };
        if unknown {
            self.out.not_compared += 1;
            return;
        }
        let value = Outcome::Value(element.clone());
        self.path.push(step.clone());
        match kind {
            ManagedChangeKind::Added => self.push(kind, &Outcome::Missing, &value),
            _ => self.push(kind, &value, &Outcome::Missing),
        }
        self.path.pop();
    }
}
