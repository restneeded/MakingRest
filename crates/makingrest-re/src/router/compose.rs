//! Schema lookup for the analysis operations, and running several of them in one call.
//!
//! A composition is data only: a list of steps, each one an existing operation with its
//! arguments, where an argument may name a value in an earlier step's output. There is no
//! expression language and no loop. Every step goes through the same code as a call of its
//! own, so its answer, its errors, and what it caches are the same.
//!
//! Everything that can be checked against the operations' own schemas is checked before the
//! first step runs. A step may only refer to steps before it, so a cycle cannot be written.

use super::{Inner, ReOutput, ReSpec, ReToolkit, asked_for, object, operation_specs};
use crate::query::{self, JsonPath, Query};
use crate::spill::{self, Spill};
use crate::{clip, failure};
use serde_json::{Map, Value, json};
use std::path::Path;

#[cfg(test)]
mod tests;

pub(super) const SCHEMA: &str = "re_analysis_schema";
pub(super) const COMPOSE: &str = "re_analysis_compose";

const MAX_STEPS: usize = 32;
const MAX_ID_CHARS: usize = 32;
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

pub(super) fn tool_specs() -> [ReSpec; 2] {
    [
        ReSpec {
            name: SCHEMA,
            description: "Argument schema of the operations re_analysis_compose runs: every other re_* tool. Without op, each one's argument names and types.",
            parameters: object(
                json!({"op": {"type": "string", "description": "One operation, for its full schema."}}),
                &[],
            ),
        },
        ReSpec {
            name: COMPOSE,
            description: "Run up to 32 re_* operations in order in one call, when later arguments come from earlier results. An argument that is exactly \"$id.path\", such as \"$find.procedures[0].rva\", or {from: id, path}, takes that value from an earlier step's full result; [*] gives an array, and $id.handle its rs_ handle. {literal: text} passes text as it is. All steps are checked before any runs; the first failure stops the rest and keeps what succeeded. record.handle has every step's output.",
            parameters: object(
                json!({
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {"type": "string", "description": "Unique: a letter, then letters, digits, _ or -."},
                                "op": {"type": "string", "description": "Such as re_search."},
                                "args": {"type": "object", "description": "As for the tool itself."}
                            },
                            "required": ["id", "op"],
                            "additionalProperties": false
                        }
                    },
                    "result": {
                        "type": "object",
                        "description": "What to return. Default the last step's whole result.",
                        "properties": {
                            "from": {"type": "string", "description": "Step id."},
                            "select": {"type": "array", "items": {"type": "string"}, "description": "Only these paths of it."}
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
fn check(schema: &Value, value: &Value, at: &str, open: &[&str]) -> Result<(), String> {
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

/// A place in a step's arguments that takes its value from an earlier step.
#[derive(Debug)]
struct Reference {
    /// JSON pointer to the place.
    at: String,
    /// Which step it reads, by position.
    from: usize,
    from_id: String,
    path: JsonPath,
}

impl Reference {
    fn text(&self) -> String {
        format!("`{}` of step `{}`", self.path.text(), self.from_id)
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
        let mut references = Vec::new();
        let args = template(&given, "", i, ids, &mut references)?;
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
        })
    }
}

/// Copies arguments, taking out each reference and unwrapping each literal.
fn template(
    value: &Value,
    at: &str,
    step: usize,
    ids: &[&str],
    found: &mut Vec<Reference>,
) -> Result<Value, String> {
    let mut refer = |id: &str, path: &str| -> Result<Value, String> {
        let from = ids.iter().position(|known| *known == id).ok_or_else(|| {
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
            from,
            from_id: id.to_string(),
            path: JsonPath::parse(path)?,
        });
        Ok(Value::Null)
    };
    match value {
        Value::String(text) => match split_reference(text) {
            Some((id, path)) => refer(id, &format!("${path}")),
            None => Ok(value.clone()),
        },
        // No operation has an argument field called `from` or `literal`.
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
                Ok((key.clone(), template(field, &at, step, ids, found)?))
            })
            .collect::<Result<Map<_, _>, String>>()
            .map(Value::Object),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| template(item, &format!("{at}/{i}"), step, ids, found))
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

/// A step that was started.
struct Run {
    /// The arguments it ran with, or `None` when a reference could not be filled in.
    args: Option<Value>,
    target: Option<String>,
    outcome: Result<Output, String>,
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
        let mut runs: Vec<Run> = Vec::with_capacity(plan.steps.len());
        for step in &plan.steps {
            let mut run = Run {
                args: None,
                target: None,
                outcome: Err("the composition was cancelled before this step".into()),
            };
            if !cancel() {
                match self.fill_in(step, &mut runs) {
                    Ok(args) => {
                        let (answer, target) = self.run(finder, step.op, &args, workdir, cancel);
                        run = Run {
                            args: Some(args),
                            target,
                            outcome: answer.map(Output::of),
                        };
                    }
                    Err(message) => run.outcome = Err(message),
                }
            }
            let failed = run.outcome.is_err();
            runs.push(run);
            if failed {
                break;
            }
        }
        self.answer(&plan, runs)
    }

    /// The step's arguments with every reference replaced by the value it names.
    fn fill_in(&self, step: &Step, runs: &mut [Run]) -> Result<Value, String> {
        let mut args = step.args.clone();
        for reference in &step.references {
            let value = self.look_up(reference, runs)?;
            let size = value.to_string().len();
            if size > MAX_REFERENCE_BYTES {
                return Err(format!(
                    "reference to {} is too large: {size} bytes, at most {MAX_REFERENCE_BYTES}",
                    reference.text()
                ));
            }
            // A null argument is an absent one, which could widen a search unasked. Inside a
            // filter, null is a value to compare with.
            if value.is_null() && !reference.at.trim_start_matches('/').contains('/') {
                return Err(format!("reference to {} gives null", reference.text()));
            }
            if let Some(place) = args.pointer_mut(&reference.at) {
                *place = value;
            }
        }
        let size = args.to_string().len();
        if !step.references.is_empty() && size > MAX_ARGS_BYTES {
            return Err(format!(
                "reference values make the arguments too large: {size} bytes, at most {MAX_ARGS_BYTES}"
            ));
        }
        check(&step.parameters, &args, "", &[])
            .map_err(|why| format!("malformed step `{}`: {why}", step.id))?;
        Ok(args)
    }

    fn look_up(&self, reference: &Reference, runs: &mut [Run]) -> Result<Value, String> {
        // Only earlier steps are referred to, and those all succeeded.
        let run = &mut runs[reference.from];
        let output = run
            .outcome
            .as_mut()
            .map_err(|_| format!("reference to {}: that step failed", reference.text()))?;
        let data = self.whole(output)?;
        let path = &reference.path;
        let mut values = path.values(&data);
        let wrapper;
        if values.is_empty() && output.wrapped && path.starts_with("result") {
            wrapper = json!({"result": data});
            values = path.values(&wrapper);
            if let Some(value) = gathered(path, &values) {
                return Ok(value);
            }
        }
        if let Some(value) = gathered(path, &values) {
            return Ok(value);
        }
        if path.text() != "handle" {
            return Err(format!(
                "reference to {} found nothing: {}",
                reference.text(),
                path.nearest(&data)
            ));
        }
        // A small result has no handle until one is asked for.
        if output.handle.is_none() {
            let asked = asked_for(run.args.as_ref().unwrap_or(&Value::Null));
            let (handle, _) = self.keep_as(COMPOSE, &asked, run.target.clone(), &data)?;
            output.handle = Some(handle);
        }
        Ok(json!(output.handle))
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

    /// Writes the record and builds the answer, which stays within the inline limit.
    fn answer(&self, plan: &Plan, mut runs: Vec<Run>) -> ReOutput {
        let (record, kept, target) = self.record(plan, &mut runs);
        let failed = runs.iter().position(|run| run.outcome.is_err());
        let done = failed.unwrap_or(runs.len());

        let mut out = Map::new();
        out.insert("ok".into(), json!(failed.is_none()));
        out.insert("record".into(), kept);
        if let Some((i, message)) = failed.and_then(|i| Some((i, runs[i].outcome.as_ref().err()?)))
        {
            let step = &plan.steps[i];
            let class = failure::classify(message);
            out.insert("code".into(), json!("StepFailed"));
            out.insert(
                "message".into(),
                json!(format!(
                    "step `{}` ({}) failed: {}. {done} of {} steps succeeded; {} not run",
                    step.id,
                    step.op,
                    clip(message, MAX_ERROR_CHARS),
                    plan.steps.len(),
                    plan.steps.len() - runs.len(),
                )),
            );
            out.insert("fix".into(), json!(class.fix));
            out.insert("retryable".into(), json!(class.retryable));
        }

        let mut list: Vec<Value> = record["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .map(brief)
            .collect();
        if json!(list).to_string().len() > MAX_STEP_LIST_BYTES {
            let all = list.len();
            list.retain(|step| step["status"] == "failed");
            out.insert(
                "step_counts".into(),
                json!({"all": all, "ok": done, "see": "steps[*] of the record"}),
            );
        }
        out.insert("steps".into(), json!(list));

        // Fields picked from a step that failed are not looked for in another.
        let wanted = match plan.from {
            Some(from) => Some(from),
            None if !plan.select.is_empty() => Some(plan.steps.len() - 1),
            None => done.checked_sub(1),
        };
        if let Some(i) = wanted.filter(|i| *i < done) {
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
                    if let (Some(handle), Some(path)) = (&capped.handle, &capped.path) {
                        let known = runs[i]
                            .outcome
                            .as_ref()
                            .ok()
                            .and_then(|o| o.handle.as_ref());
                        if known != Some(handle) {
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
                    }
                    out.insert("result".into(), capped.value);
                }
                Err(e) => {
                    out.insert("result_error".into(), json!(clip(&e, MAX_ERROR_CHARS)));
                }
            }
        }
        ReOutput {
            ok: failed.is_none(),
            content: Value::Object(out).to_string(),
        }
    }

    /// The result asked for, and which of the selected paths it does not have.
    fn result(&self, plan: &Plan, run: &Run) -> Result<(Value, Vec<String>), String> {
        let output = run.outcome.as_ref().map_err(String::clone)?;
        let mut data = self.whole(output)?;
        if plan.select.is_empty() {
            return Ok((data, Vec::new()));
        }
        let under_result = |path: &String| {
            path == "result" || path.starts_with("result.") || path.starts_with("result[")
        };
        if output.wrapped && data.get("result").is_none() && plan.select.iter().any(under_result) {
            let whole = data.clone();
            if let Some(fields) = data.as_object_mut() {
                fields.insert("result".into(), whole);
            }
        }
        let query = Query::parse("", &json!({"select": plan.select}))?;
        let mut rows = query.run(&data, None)?.into_rows();
        let row = rows.pop().unwrap_or_default();
        let absent = plan.select.iter().filter(|path| row.get(path).is_none());
        let absent = absent.cloned().collect();
        Ok((row, absent))
    }

    /// The execution record, where it is kept, and the one target it is about, if it is
    /// one. It holds no times, so the same steps with the same outcome share one handle.
    fn record(&self, plan: &Plan, runs: &mut [Run]) -> (Value, Value, Option<String>) {
        for (step, run) in plan.steps.iter().zip(runs.iter_mut()) {
            if let Ok(output) = &mut run.outcome
                && output.handle.is_none()
                && output.bytes > MAX_RECORDED_BYTES
                && let Some(data) = &output.data
            {
                let asked = asked_for(run.args.as_ref().unwrap_or(&Value::Null));
                output.handle = self
                    .keep_as(step.op, &asked, run.target.clone(), data)
                    .ok()
                    .map(|(handle, _)| handle);
            }
        }
        let steps: Vec<Value> = plan
            .steps
            .iter()
            .enumerate()
            .map(|(i, step)| recorded(step, runs.get(i), runs))
            .collect();
        let failed = runs.iter().position(|run| run.outcome.is_err());
        let mut record = json!({
            "kind": COMPOSE,
            "version": 1,
            "status": if failed.is_some() { "failed" } else { "completed" },
            "steps": steps,
        });
        if let Some(i) = failed {
            record["failed_step"] = json!(plan.steps[i].id);
        }
        let mut targets: Vec<&String> = runs.iter().filter_map(|r| r.target.as_ref()).collect();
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

/// One step as the record keeps it.
fn recorded(step: &Step, run: Option<&Run>, runs: &[Run]) -> Value {
    let args = run.and_then(|run| run.args.as_ref()).unwrap_or(&step.given);
    let mut out = json!({"id": step.id, "op": step.op, "args": args});
    if !step.references.is_empty() {
        let references: Vec<Value> = step
            .references
            .iter()
            .map(|r| {
                let mut from = json!({"arg": r.at, "from": r.from_id, "path": r.path.text()});
                let source = runs.get(r.from).and_then(|run| run.outcome.as_ref().ok());
                if let Some(handle) = source.and_then(|output| output.handle.as_ref()) {
                    from["handle"] = json!(handle);
                }
                from
            })
            .collect();
        out["references"] = json!(references);
    }
    match run.map(|run| &run.outcome) {
        None => out["status"] = json!("not_run"),
        Some(Ok(output)) => {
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
        Some(Err(message)) => {
            let class = failure::classify(message);
            out["status"] = json!("failed");
            out["failure"] = json!({
                "ok": false,
                "code": class.code,
                "message": message,
                "fix": class.fix,
                "retryable": class.retryable,
            });
        }
    }
    out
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
    out
}
