//! Schema lookup for the analysis operations, and running several of them in one call.
//!
//! A composition is data only: a list of steps, each one an existing operation with its
//! arguments, where an argument may name a value in an earlier step's output. A step may run
//! once for each item of a short array from an earlier step, one after another; there is no
//! other loop and no expression language. Every step goes through the same code as a call of
//! its own, so its answer, its errors, and what it caches are the same.
//!
//! Everything that can be checked against the operations' own schemas is checked before the
//! first step runs. A step may only refer to steps before it, so a cycle cannot be written.

use super::{Inner, ReOutput, ReSpec, ReToolkit, asked_for, object, operation_specs};
use crate::query::{self, JsonPath, Query};
use crate::spill::{self, Spill};
use crate::{clip, failure};
use serde_json::{Map, Value, json};
use std::path::Path;

pub(super) mod job;
#[cfg(test)]
mod tests;

pub(super) const SCHEMA: &str = "re_analysis_schema";
pub(super) const COMPOSE: &str = "re_analysis_compose";

const MAX_STEPS: usize = 32;
const MAX_ID_CHARS: usize = 32;
/// Most items one `foreach` step runs for.
const MAX_ITEMS: usize = 8;
/// What a `foreach` step calls its item, as in `$item.rva`.
const ITEM: &str = "item";
/// Most bytes one reference may bring into a step's arguments.
const MAX_REFERENCE_BYTES: usize = 16 * 1024;
/// Most bytes of a step's arguments once every reference is filled in.
const MAX_ARGS_BYTES: usize = 64 * 1024;
/// Step outputs up to this size are written into the record; larger ones get a handle.
const MAX_RECORDED_BYTES: usize = 2 * 1024;
/// Most bytes the list of steps takes in an answer before it is left to the record.
const MAX_STEP_LIST_BYTES: usize = 1400;
/// Most characters of an error repeated in an answer. The record has all of it.
const MAX_ERROR_CHARS: usize = 300;
/// Failed items of one step named in an answer, and most characters of each one's error.
const MAX_LISTED_ITEMS: usize = 3;
const MAX_ITEM_ERROR_CHARS: usize = 120;

pub(super) fn tool_specs() -> [ReSpec; 2] {
    [
        ReSpec {
            name: SCHEMA,
            description: "Argument schema of the operations re_analysis_compose runs. Without op, each one's argument names and types.",
            parameters: object(
                json!({"op": {"type": "string", "description": "One operation, for its full schema."}}),
                &[],
            ),
        },
        ReSpec {
            name: COMPOSE,
            description: "Run up to 32 re_* operations in order in one call, when later arguments come from earlier results. An argument that is exactly \"$id.path\", such as \"$find.procedures[0].rva\", or {from: id, path}, takes that value from an earlier step's full result; [*] gives an array, and $id.handle its rs_ handle. {literal: text} passes text as it is. foreach runs a step once per item of an earlier array, at most 8, with \"$item.path\", {item: path}, or \"$item\" as the item's value; its result is an array of {index, ok, result or failure}, such as $read[*].result.rva, and a failed item does not stop the others. All steps are checked before any runs; a failed step stops the rest and keeps what succeeded. record.handle has every step's output.",
            parameters: object(
                json!({
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {"type": "string", "description": "Unique: a letter, then letters, digits, _ or -."},
                                "op": {"type": "string"},
                                "foreach": {"anyOf": [{"type": "string"}, {"type": "object"}], "description": "An array, such as \"$find.procedures\" or {from, path}."},
                                "args": {"type": "object", "description": "As for the tool itself."}
                            },
                            "required": ["id", "op"],
                            "additionalProperties": false
                        }
                    },
                    "result": {
                        "type": "object",
                        "description": "Step to return. Default the last one's whole result.",
                        "properties": {
                            "from": {"type": "string"},
                            "select": {"type": "array", "items": {"type": "string"}, "description": "Only these paths of it, or after foreach of each item's result."}
                        },
                        "additionalProperties": false
                    },
                }),
                &["steps"],
            ),
        },
    ]
}

fn unknown_operation(op: &str, known: &[ReSpec]) -> String {
    let names: Vec<&str> = known.iter().map(|spec| spec.name).collect();
    format!(
        "unknown operation `{}`; use one of {}",
        clip(op, 60),
        names.join(", ")
    )
}

/// Answers `re_analysis_schema` from the specs the tools themselves are offered with.
pub(super) fn schema(args: &Value) -> Result<Value, String> {
    let [own, _] = tool_specs();
    check(&own.parameters, args, "", &[]).map_err(|e| format!("malformed schema request: {e}"))?;
    let known = operation_specs();
    let Some(op) = args["op"].as_str() else {
        let list: Vec<Value> = known.iter().map(outline).collect();
        return Ok(json!({
            "operations": list,
            "more": format!("{SCHEMA} {{\"op\": ...}} gives one full schema with descriptions"),
        }));
    };
    let spec = known
        .iter()
        .find(|spec| spec.name == op)
        .ok_or_else(|| format!("malformed op: {}", unknown_operation(op, &known)))?;
    Ok(json!({
        "op": spec.name,
        "description": spec.description,
        "parameters": spec.parameters,
    }))
}

/// An operation's argument names and types, without the descriptions.
fn outline(spec: &ReSpec) -> Value {
    let args: Map<String, Value> = spec.parameters["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, schema)| (name.clone(), type_of(schema)))
        .collect();
    json!({"op": spec.name, "required": spec.parameters["required"], "args": args})
}

/// A schema's type in short: its choices, or its name, with `[]` after it for a list.
fn type_of(schema: &Value) -> Value {
    if schema["enum"].is_array() {
        return schema["enum"].clone();
    }
    match schema["type"].as_str() {
        Some("array") => match type_of(&schema["items"]) {
            Value::String(item) => json!(format!("{item}[]")),
            choices => json!([choices]),
        },
        Some(name) => json!(name),
        None => json!("any"),
    }
}

// ---- checking arguments against a schema -------------------------------------------

/// Checks `value` against the parts of JSON Schema the tool specs use. Places listed in
/// `open` are filled in later and pass as they are. Null passes where nothing is required,
/// since the tools read it as absent.
pub(super) fn check(schema: &Value, value: &Value, at: &str, open: &[&str]) -> Result<(), String> {
    if value.is_null() || open.contains(&at) {
        return Ok(());
    }
    let name = || match at {
        "" => "the arguments".to_string(),
        at => format!("`{}`", clip(at.trim_start_matches('/'), 80)),
    };
    if let Some(choices) = schema["enum"].as_array()
        && !choices.contains(value)
    {
        let choices: Vec<String> = choices
            .iter()
            .map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_string))
            .collect();
        return Err(format!(
            "{} is {}, not one of {}",
            name(),
            clip(&value.to_string(), 60),
            choices.join(", ")
        ));
    }
    if let Some(any) = schema["anyOf"].as_array()
        && !any.iter().any(|one| check(one, value, at, open).is_ok())
    {
        return Err(format!("{} cannot be {}", name(), kind_of(value)));
    }
    let fits = match schema["type"].as_str() {
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("array") => value.is_array(),
        Some("object") => value.is_object(),
        _ => true,
    };
    if !fits {
        let wanted = schema["type"].as_str().unwrap_or_default();
        return Err(format!(
            "{} must be of type {wanted}, not {}",
            name(),
            kind_of(value)
        ));
    }
    match value {
        Value::Object(fields) => {
            let known = &schema["properties"];
            for (key, field) in fields {
                let place = format!("{at}/{}", escaped(key));
                match known.get(key) {
                    Some(schema) => check(schema, field, &place, open)?,
                    None if schema["additionalProperties"] == json!(false) => {
                        let names: Vec<&String> =
                            known.as_object().into_iter().flat_map(Map::keys).collect();
                        let names: Vec<&str> = names.into_iter().map(String::as_str).collect();
                        return Err(format!(
                            "unknown argument `{}`; it takes {}",
                            clip(key, 60),
                            names.join(", ")
                        ));
                    }
                    None => {}
                }
            }
            for key in schema["required"].as_array().into_iter().flatten() {
                let key = key.as_str().unwrap_or_default();
                let filled_later = open.contains(&format!("{at}/{}", escaped(key)).as_str());
                if !filled_later && fields.get(key).is_none_or(Value::is_null) {
                    return Err(format!("missing argument `{key}` in {}", name()));
                }
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                check(&schema["items"], item, &format!("{at}/{i}"), open)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// A key as one part of a JSON pointer.
fn escaped(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

// ---- the plan ----------------------------------------------------------------------

/// A place in a step's arguments that takes its value from an earlier step or the item.
#[derive(Debug)]
struct Reference {
    /// JSON pointer to the place.
    at: String,
    /// Which step it reads, by position, or `None` for the item of a `foreach`.
    from: Option<usize>,
    from_id: String,
    path: JsonPath,
}

impl Reference {
    fn text(&self) -> String {
        match self.from {
            Some(_) => format!("`{}` of step `{}`", self.path.text(), self.from_id),
            None => format!("`{}` of the item", self.path.text()),
        }
    }

    /// Puts the value it names in its place.
    fn put(&self, args: &mut Value, value: Value) -> Result<(), String> {
        let size = value.to_string().len();
        if size > MAX_REFERENCE_BYTES {
            return Err(format!(
                "reference to {} is too large: {size} bytes, at most {MAX_REFERENCE_BYTES}",
                self.text()
            ));
        }
        // A null argument is an absent one, which could widen a search unasked. Inside a
        // filter, null is a value to compare with.
        if value.is_null() && !self.at.trim_start_matches('/').contains('/') {
            return Err(format!("reference to {} gives null", self.text()));
        }
        if let Some(place) = args.pointer_mut(&self.at) {
            *place = value;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Step {
    id: String,
    op: &'static str,
    parameters: Value,
    /// The arguments as they were given.
    given: Value,
    /// The arguments with literals unwrapped and null where a reference goes.
    args: Value,
    references: Vec<Reference>,
    /// The array whose items the step runs for.
    foreach: Option<Reference>,
}

/// What the references in a step's arguments may name.
struct Scope<'a> {
    step: usize,
    ids: &'a [&'a str],
    /// Whether the step has an item.
    item: bool,
}

#[derive(Debug)]
struct Plan {
    steps: Vec<Step>,
    /// The step asked for by name, by position.
    from: Option<usize>,
    select: Vec<String>,
}

fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID_CHARS
        && id.starts_with(|c: char| c.is_ascii_alphabetic())
        && id.chars().all(id_char)
}

fn id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Splits `$id.path` or `$id[0]` into the id and the path. Any other text, such as `$5`,
/// `$HOME`, or the JSON path `$.rows[*]`, is not a reference.
fn split_reference(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('$')?;
    let (id, path) = rest.split_at(rest.find(|c| !id_char(c))?);
    (id.starts_with(|c: char| c.is_ascii_alphabetic()) && path.starts_with(['.', '[']))
        .then_some((id, path))
}

impl Plan {
    /// Reads and checks every step. Nothing has run when this fails.
    fn parse(args: &Value) -> Result<Self, String> {
        let [_, own] = tool_specs();
        let bad = |why: String| format!("malformed compose: {why}");
        check(&own.parameters, args, "", &[]).map_err(bad)?;
        let items = args["steps"].as_array().map_or(&[][..], Vec::as_slice);
        if items.is_empty() || items.len() > MAX_STEPS {
            return Err(bad(format!(
                "give 1 to {MAX_STEPS} steps, not {}",
                items.len()
            )));
        }
        let mut ids: Vec<&str> = Vec::new();
        for item in items {
            let id = item["id"].as_str().unwrap_or_default();
            if !valid_id(id) {
                return Err(bad(format!(
                    "step id `{}` must be a letter, then letters, digits, _ or -, at most {MAX_ID_CHARS} in all",
                    clip(id, 60)
                )));
            }
            if ids.contains(&id) {
                return Err(bad(format!("step id `{id}` is used twice")));
            }
            ids.push(id);
        }
        let loops = items.iter().any(|item| item.get("foreach").is_some());
        if loops && ids.contains(&ITEM) {
            return Err(bad(format!(
                "step id `{ITEM}` is taken: with foreach, `${ITEM}` is the item. Use another id"
            )));
        }
        let known = operation_specs();
        let steps = items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                Step::parse(i, item, &ids, &known)
                    .map_err(|why| format!("malformed step `{}`: {why}", ids[i]))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let wanted = &args["result"];
        let from = match wanted["from"].as_str() {
            Some(id) => Some(
                ids.iter()
                    .position(|known| *known == id)
                    .ok_or_else(|| bad(format!("`result` names no step: `{}`", clip(id, 60))))?,
            ),
            None => None,
        };
        Query::parse("", &json!({"select": wanted["select"]}))
            .map_err(|e| bad(format!("in `result`, {e}")))?;
        let select = wanted["select"].as_array().into_iter().flatten();
        Ok(Self {
            steps,
            from,
            select: select
                .filter_map(Value::as_str)
                .map(|path| path.trim().to_string())
                .collect(),
        })
    }
}

impl Step {
    fn parse(i: usize, item: &Value, ids: &[&str], known: &[ReSpec]) -> Result<Self, String> {
        let op = item["op"].as_str().unwrap_or_default();
        let spec = known
            .iter()
            .find(|spec| spec.name == op)
            .ok_or_else(|| unknown_operation(op, known))?;
        let given = match &item["args"] {
            Value::Null => json!({}),
            args => args.clone(),
        };
        let foreach = match item.get("foreach") {
            Some(source) => Some(array_source(source, i, ids)?),
            None => None,
        };
        let scope = Scope {
            step: i,
            ids,
            item: foreach.is_some(),
        };
        let mut references = Vec::new();
        let args = template(&given, "", &scope, &mut references)?;
        if foreach.is_some() && references.iter().all(|r| r.from.is_some()) {
            return Err(format!(
                "no argument uses `${ITEM}`, so foreach would repeat one call. Use \"${ITEM}.path\", or leave out foreach"
            ));
        }
        let open: Vec<&str> = references.iter().map(|r| r.at.as_str()).collect();
        check(&spec.parameters, &args, "", &open)?;
        // A query has rules of its own, which only need its arguments.
        if op == "re_evidence_query" && references.is_empty() {
            Query::parse(args["handle"].as_str().unwrap_or_default(), &args)?;
        }
        Ok(Self {
            id: ids[i].to_string(),
            op: spec.name,
            parameters: spec.parameters.clone(),
            given,
            args,
            references,
            foreach,
        })
    }

    /// Checks filled in arguments. Places in `open` are filled in later.
    fn check(&self, args: &Value, open: &[&str]) -> Result<(), String> {
        let size = args.to_string().len();
        if !self.references.is_empty() && size > MAX_ARGS_BYTES {
            return Err(format!(
                "reference values make the arguments too large: {size} bytes, at most {MAX_ARGS_BYTES}"
            ));
        }
        check(&self.parameters, args, "", open)
            .map_err(|why| format!("malformed step `{}`: {why}", self.id))
    }

    /// The arguments for one item, from those with every other reference filled in.
    fn with_item(&self, args: &Value, item: &Value) -> Result<Value, String> {
        let mut args = args.clone();
        for reference in self.references.iter().filter(|r| r.from.is_none()) {
            let path = &reference.path;
            let value = gathered(path, &path.values(item)).ok_or_else(|| {
                format!(
                    "reference to {} found nothing: {}",
                    reference.text(),
                    path.nearest(item)
                )
            })?;
            reference.put(&mut args, value)?;
        }
        self.check(&args, &[])?;
        Ok(args)
    }
}

/// Reads `foreach`, which is one reference to an earlier step and nothing else.
fn array_source(source: &Value, step: usize, ids: &[&str]) -> Result<Reference, String> {
    let scope = Scope {
        step,
        ids,
        item: false,
    };
    let mut found = Vec::new();
    template(source, "", &scope, &mut found).map_err(|why| format!("in `foreach`, {why}"))?;
    found.pop().filter(|r| r.at.is_empty()).ok_or_else(|| {
        format!(
            "`foreach` is {}, not an array of an earlier step, such as \"$find.procedures\" or {{\"from\": \"find\", \"path\": \"procedures\"}}",
            clip(&source.to_string(), 80)
        )
    })
}

/// Copies arguments, taking out each reference and unwrapping each literal.
fn template(
    value: &Value,
    at: &str,
    scope: &Scope,
    found: &mut Vec<Reference>,
) -> Result<Value, String> {
    let step = scope.step;
    let mut refer = |id: &str, path: &str| -> Result<Value, String> {
        if scope.item && id == ITEM {
            found.push(Reference {
                at: at.to_string(),
                from: None,
                from_id: ITEM.to_string(),
                path: JsonPath::parse(path)?,
            });
            return Ok(Value::Null);
        }
        let position = scope.ids.iter().position(|known| *known == id);
        let from = position.ok_or_else(|| {
            if id == ITEM {
                return format!("`${ITEM}` needs `foreach` on the same step. For plain text that starts with $, give {{\"literal\": ...}}");
            }
            format!(
                "it refers to an unknown step `{}`. For plain text that starts with $, give {{\"literal\": ...}}",
                clip(id, 60)
            )
        })?;
        if from == step {
            return Err("it refers to itself, which is a cycle".into());
        }
        if from > step {
            return Err(format!(
                "it refers to step `{id}`, which runs after it. Steps run in the order given, so a reference, or a cycle of them, can only point back"
            ));
        }
        found.push(Reference {
            at: at.to_string(),
            from: Some(from),
            from_id: id.to_string(),
            path: JsonPath::parse(path)?,
        });
        Ok(Value::Null)
    };
    match value {
        Value::String(text) if scope.item && text == "$item" => refer(ITEM, "$"),
        Value::String(text) => match split_reference(text) {
            Some((id, path)) => refer(id, &format!("${path}")),
            None => Ok(value.clone()),
        },
        // No operation has an argument field called `from`, `item`, or `literal`.
        Value::Object(fields) if fields.contains_key("from") => {
            let path = match fields.get("path") {
                None => Some("$"),
                Some(path) => path.as_str(),
            };
            match (fields["from"].as_str(), path) {
                (Some(id), Some(path)) if fields.keys().all(|k| k == "from" || k == "path") => {
                    refer(id, path)
                }
                _ => Err(format!(
                    "malformed reference {}. Use {{\"from\": \"step\", \"path\": \"rows[0].rva\"}}",
                    clip(&value.to_string(), 80)
                )),
            }
        }
        Value::Object(fields) if scope.item && fields.contains_key(ITEM) => {
            match fields[ITEM].as_str().filter(|_| fields.len() == 1) {
                Some(path) => refer(ITEM, path),
                None => Err(format!(
                    "malformed reference {}. Use {{\"item\": \"rva\"}}",
                    clip(&value.to_string(), 80)
                )),
            }
        }
        Value::Object(fields) if fields.contains_key("literal") => {
            if fields.len() > 1 {
                return Err("malformed literal: an object with `literal` has no other key".into());
            }
            Ok(fields["literal"].clone())
        }
        Value::Object(fields) => fields
            .iter()
            .map(|(key, field)| {
                let at = format!("{at}/{}", escaped(key));
                Ok((key.clone(), template(field, &at, scope, found)?))
            })
            .collect::<Result<Map<_, _>, String>>()
            .map(Value::Object),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| template(item, &format!("{at}/{i}"), scope, found))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        other => Ok(other.clone()),
    }
}

// ---- running -----------------------------------------------------------------------

/// What a step that succeeded gave.
struct Output {
    /// The whole result, when it did not spill.
    data: Option<Value>,
    /// Set when the whole result is in a file.
    handle: Option<String>,
    bytes: usize,
    /// Whether the tool gives this result under `result`, so that paths may start there.
    wrapped: bool,
}

/// A step that was started, or one item of it.
struct Run {
    /// The arguments it ran with, or `None` when a reference could not be filled in. The
    /// items of a `foreach` each have their own.
    args: Option<Value>,
    target: Option<String>,
    outcome: Outcome,
}

enum Outcome {
    One(Result<Output, String>),
    Each(Fan),
}

/// What a `foreach` step did.
struct Fan {
    /// How many items the array has.
    total: usize,
    /// The items that were started, in order. None of them is a `Fan`.
    items: Vec<Run>,
    /// Whether one of them was cancelled, so that the rest were not started.
    stopped: bool,
    /// Set when the array of all results was stored for a later step.
    handle: Option<String>,
}

/// What a composition has done before it goes on.
#[derive(Default)]
struct Progress {
    /// The steps that are done.
    runs: Vec<Run>,
    /// The `foreach` step after them, when some of its items are done.
    open: Option<Fan>,
}

/// Is told how far a composition got: the steps that are done, and the one being done.
type Keep<'a> = dyn FnMut(&mut [Run], Option<&Fan>) -> Result<(), String> + 'a;

/// The calls a step makes.
enum Calls {
    One(Value),
    /// The arguments without the item's, and the items.
    Each(Value, Vec<Value>),
}

fn unlike_saved(step: &Step) -> String {
    format!(
        "corrupt job checkpoint: step `{}` is not the one its saved items belong to",
        step.id
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    /// Some items succeeded.
    Partial,
    Failed,
}

impl Run {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            args: None,
            target: None,
            outcome: Outcome::One(Err(message.into())),
        }
    }

    fn status(&self) -> Status {
        match &self.outcome {
            Outcome::One(Ok(_)) => Status::Ok,
            Outcome::One(Err(_)) => Status::Failed,
            Outcome::Each(fan) => match fan.succeeded() {
                n if n == fan.total => Status::Ok,
                0 => Status::Failed,
                _ => Status::Partial,
            },
        }
    }

    /// Whether the steps after it do not run.
    fn ends(&self) -> bool {
        self.status() == Status::Failed
            || matches!(&self.outcome, Outcome::Each(fan) if fan.stopped)
    }

    /// Whether it failed because the run was stopped.
    fn cancelled(&self) -> bool {
        self.error()
            .is_some_and(|(_, message)| failure::classify(message).code == "Cancelled")
    }

    /// The error that speaks for the step, and the item it is of.
    fn error(&self) -> Option<(Option<usize>, &str)> {
        match &self.outcome {
            Outcome::One(result) => Some((None, result.as_ref().err()?)),
            Outcome::Each(fan) => {
                let mut errors = fan.errors();
                let first = if fan.stopped {
                    errors.find(|(i, _)| fan.items[*i].cancelled())
                } else {
                    errors.next()
                };
                first.map(|(i, message)| (Some(i), message))
            }
        }
    }

    fn output(&self) -> Option<&Output> {
        match &self.outcome {
            Outcome::One(result) => result.as_ref().ok(),
            Outcome::Each(_) => None,
        }
    }

    fn handle(&self) -> Option<&String> {
        match &self.outcome {
            Outcome::One(result) => result.as_ref().ok()?.handle.as_ref(),
            Outcome::Each(fan) => fan.handle.as_ref(),
        }
    }

    /// The targets it and its items were about.
    fn targets(&self) -> Vec<&String> {
        let items: &[Run] = match &self.outcome {
            Outcome::One(_) => &[],
            Outcome::Each(fan) => &fan.items,
        };
        let items = items.iter().filter_map(|item| item.target.as_ref());
        self.target.iter().chain(items).collect()
    }
}

impl Fan {
    fn succeeded(&self) -> usize {
        self.items.iter().filter(|i| i.output().is_some()).count()
    }

    fn errors(&self) -> impl Iterator<Item = (usize, &str)> {
        let items = self.items.iter().enumerate();
        items.filter_map(|(i, item)| match &item.outcome {
            Outcome::One(Err(message)) => Some((i, message.as_str())),
            _ => None,
        })
    }

    fn counts(&self) -> Value {
        let ok = self.succeeded();
        json!({
            "all": self.total,
            "ok": ok,
            "failed": self.items.len() - ok,
            "not_run": self.total - self.items.len(),
        })
    }
}

impl Output {
    /// Sorts out a tool's answer: what its data is, and whether all of it is there.
    fn of(answer: Value) -> Self {
        let whole = answer.to_string().len();
        let wrapped = answer.as_object().is_some_and(|fields| {
            fields.contains_key("result")
                && fields.keys().all(|k| k == "result" || k == "evidence_ids")
        });
        let data = match answer {
            Value::Object(mut fields) if wrapped => fields.remove("result").unwrap_or_default(),
            answer => answer,
        };
        // Pages of stored results also name a handle. Only an outline says how to read on.
        let handle = data["handle"]
            .as_str()
            .filter(|handle| {
                spill::valid_handle(handle)
                    && data["read_more"].is_string()
                    && data.get("preview").is_some()
            })
            .map(str::to_string);
        Self {
            bytes: match &handle {
                Some(_) => data["bytes"].as_u64().unwrap_or_default() as usize,
                None => whole,
            },
            data: handle.is_none().then_some(data),
            handle,
            wrapped,
        }
    }
}

impl ReToolkit {
    /// Runs a composition. Steps take the toolkit one at a time, so calls of other
    /// executors can go between them.
    pub(super) fn compose(
        &self,
        finder: Option<&str>,
        args: &Value,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> ReOutput {
        let plan = match Plan::parse(args) {
            Ok(plan) => plan,
            Err(message) => return ReOutput::err(message),
        };
        let from = Progress::default();
        match self.execute(finder, &plan, from, workdir, cancel, &mut |_, _| Ok(())) {
            Ok(mut runs) => {
                let kept = self.record(&plan, &mut runs);
                self.answer(&plan, &runs, kept, Map::new())
            }
            Err(message) => ReOutput::err(message),
        }
    }

    /// Runs the steps that `from` does not have yet. `keep` is told after each item, with
    /// its step so far, and after each step; when it fails, nothing more runs.
    fn execute(
        &self,
        finder: Option<&str>,
        plan: &Plan,
        from: Progress,
        workdir: &Path,
        cancel: &dyn Fn() -> bool,
        keep: &mut Keep<'_>,
    ) -> Result<Vec<Run>, String> {
        let Progress { mut runs, mut open } = from;
        for step in &plan.steps[runs.len()..] {
            let once = |args: Value| {
                let (answer, target) = self.run(finder, step.op, &args, workdir, cancel);
                Run {
                    args: Some(args),
                    target,
                    outcome: Outcome::One(answer.map(Output::of)),
                }
            };
            let open = open.take();
            let run = if open.is_none() && cancel() {
                Run::failed("the composition was cancelled before this step")
            } else {
                match (self.calls(step, &mut runs), open) {
                    (Ok(Calls::One(args)), None) => once(args),
                    (Ok(Calls::Each(args, values)), open) => {
                        self.each(step, &args, &values, open, &once, cancel, &mut |fan| {
                            keep(&mut runs, Some(fan))
                        })?
                    }
                    (Err(message), None) => Run::failed(message),
                    (_, Some(_)) => return Err(unlike_saved(step)),
                }
            };
            let ends = run.ends();
            runs.push(run);
            keep(&mut runs, None)?;
            if ends {
                break;
            }
        }
        Ok(runs)
    }

    /// The calls a step makes. Fails when it cannot be started.
    fn calls(&self, step: &Step, runs: &mut [Run]) -> Result<Calls, String> {
        let Some(source) = &step.foreach else {
            let args = self.fill_in(step, runs)?;
            step.check(&args, &[])?;
            return Ok(Calls::One(args));
        };
        let values = self.items(source, runs)?;
        let args = self.fill_in(step, runs)?;
        // What is wrong for every item is the step's error, and no item runs.
        let places = step.references.iter().filter(|r| r.from.is_none());
        let places: Vec<&str> = places.map(|r| r.at.as_str()).collect();
        step.check(&args, &places)?;
        Ok(Calls::Each(args, values))
    }

    /// Runs a step for each item that did not succeed in `open`, in order.
    #[allow(clippy::too_many_arguments)]
    fn each(
        &self,
        step: &Step,
        args: &Value,
        values: &[Value],
        open: Option<Fan>,
        once: &dyn Fn(Value) -> Run,
        cancel: &dyn Fn() -> bool,
        keep: &mut dyn FnMut(&Fan) -> Result<(), String>,
    ) -> Result<Run, String> {
        let mut fan = Fan {
            total: values.len(),
            items: Vec::with_capacity(values.len()),
            stopped: false,
            handle: None,
        };
        if let Some(open) = open {
            if open.total != fan.total {
                return Err(unlike_saved(step));
            }
            fan.items = open.items;
        }
        for (i, value) in values.iter().enumerate() {
            if let Some(done) = fan.items.get(i).filter(|item| item.output().is_some()) {
                if done.args != step.with_item(args, value).ok() {
                    return Err(unlike_saved(step));
                }
                continue;
            }
            let mut item = if cancel() {
                Run::failed("the composition was cancelled before this item")
            } else {
                step.with_item(args, value).map_or_else(Run::failed, once)
            };
            self.store_large(step.op, &mut item);
            fan.stopped = item.cancelled();
            match fan.items.get_mut(i) {
                Some(place) => *place = item,
                None => fan.items.push(item),
            }
            keep(&fan)?;
            if fan.stopped {
                break;
            }
        }
        Ok(Run {
            args: None,
            target: None,
            outcome: Outcome::Each(fan),
        })
    }

    /// The items a `foreach` names. Too many are refused, not cut.
    fn items(&self, source: &Reference, runs: &mut [Run]) -> Result<Vec<Value>, String> {
        match self.look_up(source, runs, true)? {
            Value::Array(items) if items.len() > MAX_ITEMS => Err(format!(
                "foreach takes at most {MAX_ITEMS} items, and {} has {}",
                source.text(),
                items.len()
            )),
            Value::Array(items) => Ok(items),
            other => Err(format!(
                "reference to {} gives {}, and foreach needs an array",
                source.text(),
                kind_of(&other)
            )),
        }
    }

    /// The step's arguments with every reference to a step replaced by the value it names.
    fn fill_in(&self, step: &Step, runs: &mut [Run]) -> Result<Value, String> {
        let mut args = step.args.clone();
        for reference in step.references.iter().filter(|r| r.from.is_some()) {
            let value = self.look_up(reference, runs, false)?;
            reference.put(&mut args, value)?;
        }
        Ok(args)
    }

    /// The value a reference to a step names. With `empty`, a `[*]` over an empty array is
    /// an empty array and not an error.
    fn look_up(
        &self,
        reference: &Reference,
        runs: &mut [Run],
        empty: bool,
    ) -> Result<Value, String> {
        let path = &reference.path;
        let find = |data: &Value| {
            gathered(path, &path.values(data))
                .or_else(|| (empty && path.over_nothing(data)).then(|| json!([])))
        };
        // Only earlier steps are referred to, and those all gave something.
        let run = reference.from.and_then(|from| runs.get_mut(from));
        let run = run.ok_or_else(|| format!("reference to {}: no such step", reference.text()))?;
        let text = path.text();
        let item_handles = text
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .is_some_and(|(_, rest)| rest == ".handle");
        let (data, wrapped) = match &mut run.outcome {
            Outcome::One(Err(_)) => {
                return Err(format!(
                    "reference to {}: that step failed",
                    reference.text()
                ));
            }
            Outcome::One(Ok(output)) => (self.whole(output)?, output.wrapped),
            Outcome::Each(fan) => {
                if item_handles {
                    for item in &mut fan.items {
                        self.store_output(COMPOSE, item)?;
                    }
                }
                (self.gather(fan)?, false)
            }
        };
        if let Some(value) = find(&data) {
            return Ok(value);
        }
        if wrapped
            && path.starts_with("result")
            && let Some(value) = find(&json!({"result": data}))
        {
            return Ok(value);
        }
        if text != "handle" {
            return Err(format!(
                "reference to {} found nothing: {}",
                reference.text(),
                path.nearest(&data)
            ));
        }
        // A small result has no handle until one is asked for.
        if let Outcome::Each(fan) = &mut run.outcome {
            if fan.handle.is_none() {
                let (handle, _) = self.keep_as(COMPOSE, &reference.from_id, None, &data)?;
                fan.handle = Some(handle);
            }
        } else {
            self.store_output(COMPOSE, run)?;
        }
        Ok(json!(run.handle()))
    }

    /// Gives a result a handle if it succeeded and has none.
    fn store_output(&self, label: &str, run: &mut Run) -> Result<(), String> {
        let asked = asked_for(run.args.as_ref().unwrap_or(&Value::Null));
        if let Outcome::One(Ok(output)) = &mut run.outcome
            && output.handle.is_none()
            && let Some(data) = &output.data
        {
            let (handle, _) = self.keep_as(label, &asked, run.target.clone(), data)?;
            output.handle = Some(handle);
        }
        Ok(())
    }

    /// Stores a result that is too large to be written into the record. When that fails it
    /// has no handle, and the record takes it whatever its size.
    fn store_large(&self, op: &str, run: &mut Run) {
        if run.output().is_some_and(|o| o.bytes > MAX_RECORDED_BYTES) {
            let _ = self.store_output(op, run);
        }
    }

    /// The result of a `foreach` step: one entry for each item started, in order. Only the
    /// entry of an item that succeeded has a `result`.
    fn gather(&self, fan: &Fan) -> Result<Value, String> {
        let entries = fan.items.iter().enumerate().map(|(i, item)| {
            let result = item.output().map(|o| self.whole(o)).transpose()?;
            Ok(entry(i, item, result))
        });
        entries
            .collect::<Result<Vec<_>, String>>()
            .map(Value::Array)
    }

    /// A step's whole result, read back when it spilled.
    fn whole(&self, output: &Output) -> Result<Value, String> {
        match (&output.data, &output.handle) {
            (Some(data), _) => Ok(data.clone()),
            (None, Some(handle)) => Ok(self.stored_json(&mut self.lock(), handle)?.0),
            (None, None) => Ok(Value::Null),
        }
    }

    /// Stores a value and lists it in the evidence index, about `target`.
    fn keep_as(
        &self,
        label: &str,
        asked: &str,
        target: Option<String>,
        value: &Value,
    ) -> Result<(String, usize), String> {
        let (handle, file, bytes) = self.spill.keep(label, value)?;
        let mut inner = self.lock();
        about(&mut inner, asked, target);
        self.note_spill(&mut inner, &handle, &file, label, bytes, bytes);
        Ok((handle, bytes))
    }

    /// Builds the answer, which stays within the inline limit. `out` has what else it says.
    fn answer(
        &self,
        plan: &Plan,
        runs: &[Run],
        (record, kept, target): (Value, Value, Option<String>),
        mut out: Map<String, Value>,
    ) -> ReOutput {
        let count = |status: Status| runs.iter().filter(|run| run.status() == status).count();
        let (done, partial) = (count(Status::Ok), count(Status::Partial));
        out.insert("record".into(), kept);
        let ok = verdict(plan, runs, &mut out);

        let mut list: Vec<Value> = record["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .map(brief)
            .collect();
        if json!(list).to_string().len() > MAX_STEP_LIST_BYTES {
            let all = list.len();
            list.retain(|step| step["status"] == "failed" || step["status"] == "partial");
            // The last one is the step that ended the composition, if one did.
            while list.len() > 1 && json!(list).to_string().len() > MAX_STEP_LIST_BYTES {
                list.remove(0);
            }
            let mut counts = json!({"all": all, "ok": done, "see": "steps[*] of the record"});
            if partial > 0 {
                counts["partial"] = json!(partial);
            }
            out.insert("step_counts".into(), counts);
        }
        out.insert("steps".into(), json!(list));

        // Fields picked from a step that failed are not looked for in another.
        let wanted = match plan.from {
            Some(from) => Some(from),
            None if !plan.select.is_empty() => Some(plan.steps.len() - 1),
            None => runs.iter().rposition(|run| run.status() != Status::Failed),
        };
        let gave = |i: &usize| {
            runs.get(*i)
                .is_some_and(|run| run.status() != Status::Failed)
        };
        if let Some(i) = wanted.filter(gave) {
            out.insert("result_from".into(), json!(plan.steps[i].id));
            match self.result(plan, &runs[i]) {
                Ok((value, absent)) => {
                    if !absent.is_empty() {
                        out.insert("absent".into(), json!(absent));
                    }
                    let used = Value::Object(out.clone()).to_string().len() + 16;
                    let cap = self.spill.cap().min(query::MAX_INLINE_BYTES);
                    let room = cap.saturating_sub(used);
                    let capped = Spill::new(self.spill.dir(), room).cap_value(COMPOSE, &value);
                    if let (Some(handle), Some(path)) = (&capped.handle, &capped.path)
                        && runs[i].handle() != Some(handle)
                    {
                        let mut inner = self.lock();
                        about(&mut inner, &plan.steps[i].id, target);
                        self.note_spill(
                            &mut inner,
                            handle,
                            path,
                            COMPOSE,
                            capped.bytes,
                            capped.bytes,
                        );
                    }
                    out.insert("result".into(), capped.value);
                }
                Err(e) => {
                    out.insert("result_error".into(), json!(clip(&e, MAX_ERROR_CHARS)));
                }
            }
        }
        ReOutput {
            ok,
            content: Value::Object(out).to_string(),
        }
    }

    /// The result asked for, and which of the selected paths it does not have. From a
    /// `foreach` step, paths that start with an index or `[*]` read the array, and any other
    /// paths read each item's own result.
    fn result(&self, plan: &Plan, run: &Run) -> Result<(Value, Vec<String>), String> {
        let select = &plan.select;
        let fan = match &run.outcome {
            Outcome::One(Err(message)) => return Err(message.clone()),
            Outcome::One(Ok(output)) => return pick(select, self.whole(output)?, output.wrapped),
            Outcome::Each(fan) => fan,
        };
        let of_array = |path: &String| {
            let path = path.strip_prefix('$').unwrap_or(path);
            path.is_empty() || path.starts_with('[')
        };
        if select.is_empty() || select.iter().any(of_array) {
            return pick(select, self.gather(fan)?, false);
        }
        let mut entries = Vec::with_capacity(fan.items.len());
        // Absent is what no item has.
        let mut absent: Option<Vec<String>> = None;
        for (i, item) in fan.items.iter().enumerate() {
            let mut picked = None;
            if let Some(output) = item.output() {
                let (row, missing) = pick(select, self.whole(output)?, output.wrapped)?;
                picked = Some(row);
                match &mut absent {
                    Some(absent) => absent.retain(|path| missing.contains(path)),
                    None => absent = Some(missing),
                }
            }
            entries.push(entry(i, item, picked));
        }
        Ok((json!(entries), absent.unwrap_or_default()))
    }

    /// The execution record, where it is kept, and the one target it is about, if it is
    /// one. It holds no times, so the same steps with the same outcome share one handle.
    fn record(&self, plan: &Plan, runs: &mut [Run]) -> (Value, Value, Option<String>) {
        for (step, run) in plan.steps.iter().zip(runs.iter_mut()) {
            self.store_large(step.op, run);
        }
        let steps: Vec<Value> = plan
            .steps
            .iter()
            .enumerate()
            .map(|(i, step)| recorded(step, runs.get(i), runs))
            .collect();
        let failed = runs.iter().position(Run::ends);
        let partial = runs.iter().any(|run| run.status() == Status::Partial);
        let mut record = json!({
            "kind": COMPOSE,
            "version": 1,
            "status": match failed {
                Some(_) => "failed",
                None if partial => "partial",
                None => "completed",
            },
            "steps": steps,
        });
        if let Some(i) = failed {
            record["failed_step"] = json!(plan.steps[i].id);
        }
        let mut targets: Vec<&String> = runs.iter().flat_map(Run::targets).collect();
        targets.dedup();
        let target = match targets[..] {
            [only] => Some(only.clone()),
            _ => None,
        };
        let ids: Vec<&str> = plan.steps.iter().map(|step| step.id.as_str()).collect();
        let asked = clip(&ids.join(" "), 60);
        let kept = match self.keep_as(COMPOSE, &asked, target.clone(), &record) {
            Ok((handle, bytes)) => json!({"handle": handle, "bytes": bytes}),
            Err(e) => json!({"not_kept": clip(&e, 200)}),
        };
        (record, kept, target)
    }
}

/// Says in `out` whether every step succeeded, and if not, what went wrong.
fn verdict(plan: &Plan, runs: &[Run], out: &mut Map<String, Value>) -> bool {
    let ended = runs.iter().position(Run::ends);
    // A step that ended the composition speaks for it, or else the first incomplete one.
    let wrong = ended.or_else(|| runs.iter().position(|r| r.status() != Status::Ok));
    out.insert("ok".into(), json!(wrong.is_none()));
    if let Some((i, (item, message))) = wrong.and_then(|i| Some((i, runs[i].error()?))) {
        let step = &plan.steps[i];
        let class = failure::classify(message);
        let mut retryable = class.retryable;
        let mut what = "failed".to_string();
        let mut error = clip(message, MAX_ERROR_CHARS);
        if let (Outcome::Each(fan), Some(item)) = (&runs[i].outcome, item) {
            what = match fan.succeeded() {
                0 => "failed for every item it ran".into(),
                ok => format!("succeeded for only {ok} of {} items", fan.total),
            };
            error = format!("item {item}: {error}");
            retryable = fan
                .errors()
                .all(|(_, message)| failure::classify(message).retryable);
        }
        let code = match ended {
            Some(_) => "StepFailed",
            None => "ItemsFailed",
        };
        let done = runs.iter().filter(|r| r.status() == Status::Ok).count();
        out.insert("code".into(), json!(code));
        out.insert(
            "message".into(),
            json!(format!(
                "step `{}` ({}) {what}: {error}. {done} of {} steps succeeded; {} not run",
                step.id,
                step.op,
                plan.steps.len(),
                plan.steps.len() - runs.len(),
            )),
        );
        out.insert("fix".into(), json!(class.fix));
        out.insert("retryable".into(), json!(retryable));
    }
    wrong.is_none()
}

/// Sets what the next indexed file is said to be about.
fn about(inner: &mut Inner, asked: &str, target: Option<String>) {
    inner.asked = asked.to_string();
    inner.current = target;
}

/// The one value a path found, or with `[*]` all of them as an array.
fn gathered(path: &JsonPath, values: &[&Value]) -> Option<Value> {
    if path.has_wildcard() {
        return (!values.is_empty()).then(|| json!(values));
    }
    values.first().map(|value| (*value).clone())
}

/// The selected fields of a result, and which of them it does not have.
fn pick(select: &[String], mut data: Value, wrapped: bool) -> Result<(Value, Vec<String>), String> {
    if select.is_empty() {
        return Ok((data, Vec::new()));
    }
    let under_result = |path: &String| {
        path == "result" || path.starts_with("result.") || path.starts_with("result[")
    };
    if wrapped && data.get("result").is_none() && select.iter().any(under_result) {
        let whole = data.clone();
        if let Some(fields) = data.as_object_mut() {
            fields.insert("result".into(), whole);
        }
    }
    let query = Query::parse("", &json!({"select": select}))?;
    let mut rows = query.run(&data, None)?.into_rows();
    let row = rows.pop().unwrap_or_default();
    let absent = select.iter().filter(|path| row.get(path).is_none());
    let absent = absent.cloned().collect();
    Ok((row, absent))
}

/// An error as the tools' own envelope.
fn envelope(message: &str) -> Value {
    let class = failure::classify(message);
    json!({
        "ok": false,
        "code": class.code,
        "message": message,
        "fix": class.fix,
        "retryable": class.retryable,
    })
}

/// One item in the result of a `foreach` step.
fn entry(i: usize, item: &Run, result: Option<Value>) -> Value {
    let mut out = json!({"index": i, "ok": result.is_some()});
    if let Some(result) = result {
        out["result"] = result;
        if let Some(handle) = item.handle() {
            out["handle"] = json!(handle);
        }
    } else if let Some((_, message)) = item.error() {
        out["failure"] = envelope(message);
    }
    out
}

/// One step as the record keeps it.
fn recorded(step: &Step, run: Option<&Run>, runs: &[Run]) -> Value {
    let args = run.and_then(|run| run.args.as_ref()).unwrap_or(&step.given);
    let mut out = json!({"id": step.id, "op": step.op, "args": args});
    let source = |r: &Reference| {
        let mut from = json!({"from": r.from_id, "path": r.path.text()});
        let run = r.from.and_then(|from| runs.get(from));
        if let Some(handle) = run.and_then(Run::handle) {
            from["handle"] = json!(handle);
        }
        from
    };
    if let Some(foreach) = &step.foreach {
        out["foreach"] = source(foreach);
    }
    if !step.references.is_empty() {
        let references = step.references.iter().map(|r| {
            let mut from = source(r);
            from["arg"] = json!(r.at);
            from
        });
        out["references"] = references.collect();
    }
    match run.map(|run| (&run.outcome, run.status())) {
        None => out["status"] = json!("not_run"),
        Some((Outcome::One(result), _)) => record_outcome(&mut out, result),
        Some((Outcome::Each(fan), status)) => {
            out["status"] = json!(match status {
                Status::Ok => "ok",
                Status::Partial => "partial",
                Status::Failed => "failed",
            });
            out["counts"] = fan.counts();
            if let Some(handle) = &fan.handle {
                out["handle"] = json!(handle);
            }
            let items = (0..fan.total).map(|i| {
                let mut item = json!({"index": i, "status": "not_run"});
                if let Some(run) = fan.items.get(i) {
                    if let Some(args) = &run.args {
                        item["args"] = args.clone();
                    }
                    if let Outcome::One(result) = &run.outcome {
                        record_outcome(&mut item, result);
                    }
                }
                item
            });
            out["items"] = items.collect();
        }
    }
    out
}

/// Writes how one call went into its part of the record.
fn record_outcome(out: &mut Value, result: &Result<Output, String>) {
    match result {
        Ok(output) => {
            out["status"] = json!("ok");
            out["bytes"] = json!(output.bytes);
            if let Some(handle) = &output.handle {
                out["handle"] = json!(handle);
            }
            // Without a handle the output is here whatever its size, or it would be lost.
            if let Some(data) = output
                .data
                .as_ref()
                .filter(|_| output.bytes <= MAX_RECORDED_BYTES || output.handle.is_none())
            {
                out["output"] = data.clone();
            }
        }
        Err(message) => {
            out["status"] = json!("failed");
            out["failure"] = envelope(message);
        }
    }
}

/// One step of the record as the answer lists it.
fn brief(step: &Value) -> Value {
    let mut out = json!({"id": step["id"], "op": step["op"], "status": step["status"]});
    if step["handle"].is_string() {
        out["handle"] = step["handle"].clone();
    }
    if step["failure"].is_object() {
        let message = step["failure"]["message"].as_str().unwrap_or_default();
        out["failure"] = json!({
            "ok": false,
            "code": step["failure"]["code"],
            "message": clip(message, MAX_ERROR_CHARS),
            "fix": step["failure"]["fix"],
            "retryable": step["failure"]["retryable"],
        });
    }
    if let Some(items) = step["items"].as_array() {
        out["items"] = step["counts"].clone();
        let handles: Map<String, Value> = items
            .iter()
            .filter(|item| item["handle"].is_string())
            .map(|item| (item["index"].to_string(), item["handle"].clone()))
            .collect();
        if !handles.is_empty() {
            out["item_handles"] = json!(handles);
        }
        let failures: Vec<Value> = items
            .iter()
            .filter(|item| item["failure"].is_object())
            .take(MAX_LISTED_ITEMS)
            .map(|item| {
                let message = item["failure"]["message"].as_str().unwrap_or_default();
                json!({
                    "index": item["index"],
                    "code": item["failure"]["code"],
                    "message": clip(message, MAX_ITEM_ERROR_CHARS),
                })
            })
            .collect();
        if !failures.is_empty() {
            out["failed_items"] = json!(failures);
        }
    }
    out
}
