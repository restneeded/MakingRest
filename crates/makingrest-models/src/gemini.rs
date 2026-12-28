//! The Google Gemini `generateContent` API.
//!
//! Differences that matter here:
//!
//! * Roles are `user` and `model`. The system prompt goes in `systemInstruction`.
//! * Function calls may have no id, and function responses are matched by name, so the
//!   name of each call is looked up from the earlier assistant turn. Ids made up here start
//!   with `gemini_call_` and are never sent.
//! * Parameter schemas accept only part of JSON Schema, so unsupported keywords such as
//!   `additionalProperties` are removed.
//! * Thinking models attach a `thoughtSignature` to parts, and the signature must come
//!   back on the same part. The whole parts array of a reply is kept and resent as is.
//! * Replies stream from `streamGenerateContent` as server sent events when `stream` is
//!   on. Each event carries the next parts; text parts are joined back together.

use crate::capabilities::{automatic_bound, output_limit, raised_output_limit};
use crate::http::{HeaderValue, Http, Secret, arguments_object, merge_extra};
use crate::media::{mime_from_url, parse_data_url};
use crate::registry::ProviderSettings;
use crate::{
    AutomaticOutput, Capabilities, ContentPart, LiveDelta, Message, ModelError, ModelProvider,
    ModelRequest, ModelResponse, Reasoning, ReasoningFormat, Role, ToolCall, Usage, refused,
    thinking_mismatch, tool_choice_refused,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const MADE_UP_ID_PREFIX: &str = "gemini_call_";

/// Google's documented stand-in for a function call whose signature is lost. It costs some
/// quality, so it is only sent after the real signatures were refused.
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

/// Schema keywords Gemini's `parameters` field accepts.
const SCHEMA_KEYS: &[&str] = &[
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "enum",
    "maxItems",
    "minItems",
    "properties",
    "required",
    "minProperties",
    "maxProperties",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "anyOf",
    "propertyOrdering",
    "default",
    "items",
    "minimum",
    "maximum",
];

/// A thinking budget every Gemini model that thinks accepts.
const LITTLE_THINKING: u32 = 1024;

/// How a model is asked for low effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LowThinking {
    /// Gemini 3 and later: `thinkingLevel`.
    Level,
    /// Gemini 2.5, which refuses a level: a small `thinkingBudget`.
    Budget,
}

/// How `model` takes low effort, or `None` for one that is not known to think unless it is
/// asked to. A budget would turn thinking on for Flash-Lite 2.5, and image and speech
/// models do not all take a level.
fn low_thinking(model: &str) -> Option<LowThinking> {
    let m = model.to_ascii_lowercase();
    let starts = |names: &[&str]| names.iter().any(|name| m.starts_with(name));
    if ["image", "tts", "audio", "live"]
        .iter()
        .any(|other| m.contains(other))
    {
        None
    } else if starts(&["gemini-3", "gemini-4", "gemini-helium"]) {
        Some(LowThinking::Level)
    } else if starts(&["gemini-2.5-pro", "gemini-2.5-flash"]) && !m.contains("lite") {
        Some(LowThinking::Budget)
    } else {
        None
    }
}

/// The names `generationConfig` and its fields have. The API takes both spellings.
const GENERATION: [&str; 2] = ["generationConfig", "generation_config"];
const OUTPUT_LIMIT: [&str; 2] = ["maxOutputTokens", "max_output_tokens"];
const THINKING: [&str; 2] = ["thinkingConfig", "thinking_config"];
const THINKING_BUDGET: [&str; 2] = ["thinkingBudget", "thinking_budget"];

fn either<'a>(value: &'a Value, names: [&str; 2]) -> Option<&'a Value> {
    names.iter().find_map(|name| value.get(name))
}

#[derive(Debug)]
pub struct Gemini {
    label: String,
    url: String,
    /// `streamGenerateContent`, used when `stream` is on.
    stream_url: Option<String>,
    http: Http,
    extra_body: Map<String, Value>,
    thinking_budget: Option<u32>,
    max_output_tokens: Option<u32>,
    /// The model's own reply limit, when MakingRest knows it.
    output_limit: Option<u32>,
    /// The reply limit asked for after a reply was cut off, when the config sets none.
    raised: Option<u32>,
    /// Ask for little thinking in place of the configured budget.
    think_less: bool,
    /// Whether the config sets an effort, which this API has no field for.
    effort_configured: bool,
    low_thinking: Option<LowThinking>,
    /// The limits the harness asked for, before the config has its say.
    automatic: AutomaticOutput,
    /// The server refused the automatic reply limit, or the automatic low effort.
    automatic_bound_refused: bool,
    automatic_effort_refused: bool,
    capabilities: Capabilities,
    /// Send `toolConfig` with mode `ANY` when tools are on offer.
    require_tool: bool,
    /// Gemini 3 and later refuse a function call that has no signature.
    needs_signatures: bool,
}

impl Gemini {
    pub fn new(model: impl Into<String>, settings: ProviderSettings) -> Self {
        let model = model.into();
        let path_model = model.strip_prefix("models/").unwrap_or(&model).to_string();
        let mut headers = Vec::new();
        if let Some(key) = &settings.api_key {
            headers.push((
                "x-goog-api-key".to_string(),
                HeaderValue::Secret(Secret::new(key.expose())),
            ));
        }
        headers.extend(settings.headers);
        Self {
            label: format!("{}:{model}", settings.provider),
            url: format!("{}/models/{path_model}:generateContent", settings.base_url),
            stream_url: settings.stream.then(|| {
                format!(
                    "{}/models/{path_model}:streamGenerateContent?alt=sse",
                    settings.base_url
                )
            }),
            http: Http::new(settings.timeout, headers).with_secret(settings.api_key.as_ref()),
            extra_body: settings.extra_body,
            thinking_budget: settings.thinking_budget,
            max_output_tokens: settings.max_output_tokens,
            output_limit: output_limit(&settings.provider, &path_model),
            raised: None,
            think_less: false,
            effort_configured: settings.effort.is_some(),
            low_thinking: low_thinking(&path_model),
            automatic: AutomaticOutput::default(),
            automatic_bound_refused: false,
            automatic_effort_refused: false,
            capabilities: settings.capabilities,
            require_tool: false,
            needs_signatures: !["gemini-1", "gemini-2"]
                .iter()
                .any(|old| path_model.starts_with(old)),
        }
    }

    /// The config file's own `generationConfig`, which replaces the one built here, and the
    /// name it has there.
    fn own_generation(&self) -> Option<(&'static str, &Value)> {
        GENERATION
            .into_iter()
            .find_map(|name| Some((name, self.extra_body.get(name)?)))
    }

    /// The automatic limits that go into the next request. The config wins over each.
    fn automatic(&self) -> AutomaticOutput {
        let own = self.own_generation().map(|(_, own)| own);
        let own_has =
            |names| own.is_some_and(|own| !own.is_object() || either(own, names).is_some());
        let budget = match own {
            Some(own) => either(own, THINKING)
                .and_then(|thinking| either(thinking, THINKING_BUDGET))
                .and_then(Value::as_u64)
                .and_then(|budget| u32::try_from(budget).ok()),
            None => self.thinking_budget,
        };
        let limit_configured = self.max_output_tokens.is_some() || own_has(OUTPUT_LIMIT);
        let effort_configured =
            self.effort_configured || self.thinking_budget.is_some() || own_has(THINKING);
        AutomaticOutput {
            max_output_tokens: self
                .automatic
                .max_output_tokens
                .filter(|_| !limit_configured && !self.automatic_bound_refused)
                .map(|bound| automatic_bound(bound, budget, self.output_limit)),
            low_reasoning: self.automatic.low_reasoning
                && self.low_thinking.is_some()
                && self.capabilities.reasoning
                && !effort_configured
                && !self.automatic_effort_refused,
        }
    }

    pub fn request_body(&self, request: &ModelRequest) -> Value {
        let mut system = Vec::new();
        let mut call_names: HashMap<&str, &str> = HashMap::new();
        let mut contents: Vec<(&'static str, Vec<Value>)> = Vec::new();
        for message in &request.messages {
            let (role, parts) = match message.role {
                Role::System => {
                    system.push(message.text());
                    continue;
                }
                Role::User => ("user", user_parts(&message.content)),
                Role::Assistant => {
                    for call in &message.tool_calls {
                        call_names.insert(call.id.as_str(), call.name.as_str());
                    }
                    ("model", model_parts(message))
                }
                Role::Tool => {
                    let id = message.tool_call_id.as_deref().unwrap_or("");
                    let name = call_names.get(id).copied().unwrap_or("unknown");
                    let mut response = json!({
                        "name": name,
                        "response": { "result": message.text() },
                    });
                    if !id.is_empty() && !id.starts_with(MADE_UP_ID_PREFIX) {
                        response["id"] = json!(id);
                    }
                    ("user", vec![json!({ "functionResponse": response })])
                }
            };
            match contents.last_mut() {
                Some((last, existing)) if *last == role => existing.extend(parts),
                _ => contents.push((role, parts)),
            }
        }
        let contents: Vec<Value> = contents
            .into_iter()
            .map(|(role, parts)| json!({ "role": role, "parts": parts }))
            .collect();

        let mut body = json!({ "contents": contents });
        if !system.is_empty() {
            body["systemInstruction"] = json!({ "parts": [{ "text": system.join("\n\n") }] });
        }
        if !request.tools.is_empty() {
            let declarations: Vec<Value> = request
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": clean_schema(&t.parameters),
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": declarations }]);
            if self.require_tool {
                body["toolConfig"] = json!({ "functionCallingConfig": { "mode": "ANY" } });
            }
        }
        let mut generation = Map::new();
        let automatic = self.automatic();
        // An automatic limit goes in below.
        let raised = self
            .raised
            .filter(|_| automatic.max_output_tokens.is_none());
        if let Some(limit) = self.max_output_tokens.or(raised) {
            generation.insert("maxOutputTokens".into(), json!(limit));
        }
        if let Some(mut budget) = self.thinking_budget {
            if self.think_less {
                budget = budget.min(LITTLE_THINKING);
            }
            generation.insert(
                "thinkingConfig".into(),
                json!({ "thinkingBudget": budget, "includeThoughts": true }),
            );
        }
        if !generation.is_empty() {
            body["generationConfig"] = Value::Object(generation);
        }
        merge_extra(&mut body, &self.extra_body);
        // After the config file's fields, to go next to the ones it has.
        let name = self
            .own_generation()
            .map_or(GENERATION[0], |(name, _)| name);
        if let Some(limit) = automatic.max_output_tokens {
            body[name][OUTPUT_LIMIT[0]] = json!(limit);
        }
        if automatic.low_reasoning {
            body[name][THINKING[0]] = match self.low_thinking {
                Some(LowThinking::Budget) => json!({ "thinkingBudget": LITTLE_THINKING }),
                _ => json!({ "thinkingLevel": "LOW" }),
            };
        }
        body
    }
}

/// Copies a JSON schema, keeping only the keywords Gemini accepts.
pub fn clean_schema(schema: &Value) -> Value {
    let Value::Object(map) = schema else {
        return schema.clone();
    };
    let mut out = Map::new();
    for (key, value) in map {
        if !SCHEMA_KEYS.contains(&key.as_str()) {
            continue;
        }
        let cleaned = match key.as_str() {
            "properties" => match value {
                Value::Object(props) => Value::Object(
                    props
                        .iter()
                        .map(|(name, s)| (name.clone(), clean_schema(s)))
                        .collect(),
                ),
                other => other.clone(),
            },
            "items" => clean_schema(value),
            "anyOf" => match value {
                Value::Array(items) => Value::Array(items.iter().map(clean_schema).collect()),
                other => other.clone(),
            },
            _ => value.clone(),
        };
        out.insert(key.clone(), cleaned);
    }
    Value::Object(out)
}

fn user_parts(parts: &[ContentPart]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => json!({ "text": text }),
            ContentPart::ImageUrl(url) => match parse_data_url(url) {
                Some(image) => {
                    json!({ "inlineData": { "mimeType": image.mime, "data": image.base64 } })
                }
                None => json!({ "fileData": { "mimeType": mime_from_url(url), "fileUri": url } }),
            },
        })
        .collect()
}

fn model_parts(message: &Message) -> Vec<Value> {
    if let Some(reasoning) = &message.reasoning
        && reasoning.format == ReasoningFormat::Gemini
        && !reasoning.blocks.is_empty()
    {
        return reasoning.blocks.clone();
    }
    let mut parts = Vec::new();
    let text = message.text();
    if !text.is_empty() {
        parts.push(json!({ "text": text }));
    }
    for call in &message.tool_calls {
        let mut function_call =
            json!({ "name": call.name, "args": arguments_object(&call.arguments) });
        if !call.id.starts_with(MADE_UP_ID_PREFIX) {
            function_call["id"] = json!(call.id);
        }
        parts.push(json!({ "functionCall": function_call }));
    }
    if parts.is_empty() {
        parts.push(json!({ "text": "(no reply)" }));
    }
    parts
}

impl ModelProvider for Gemini {
    fn name(&self) -> &str {
        &self.label
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        self.complete_live(request, &mut |_| {})
    }

    fn require_tool_calls(&mut self, on: bool) {
        self.require_tool = on;
    }

    /// Only up to a limit MakingRest knows, since the API refuses more.
    fn raise_output_limit(&mut self, reply: &ModelResponse) -> Option<u32> {
        // An automatic bound stays where it was put, and `generationConfig` from the config
        // file replaces the one built here.
        if self.automatic().max_output_tokens.is_some()
            || self.max_output_tokens.is_some()
            || self.extra_body.contains_key("generationConfig")
        {
            return None;
        }
        let used = reply.usage.map_or(0, |u| u.completion_tokens);
        let limit = raised_output_limit(Some(self.output_limit?), self.raised, used)?;
        self.raised = Some(limit);
        Some(limit)
    }

    fn think_less(&mut self, on: bool) -> bool {
        self.think_less = on
            && !self.extra_body.contains_key("generationConfig")
            && self.thinking_budget.is_some_and(|b| b > LITTLE_THINKING);
        self.think_less
    }

    fn automatic_output(&mut self, controls: AutomaticOutput) -> AutomaticOutput {
        self.automatic = controls;
        self.automatic()
    }

    fn complete_live(
        &mut self,
        request: &ModelRequest,
        live: &mut dyn FnMut(LiveDelta),
    ) -> Result<ModelResponse, ModelError> {
        let mut body = self.request_body(request);
        let mut answer = self.send(&body, live);
        if let Err(error) = &answer
            && body.get("toolConfig").is_some()
            && tool_choice_refused(error)
        {
            self.require_tool = false;
            body = self.request_body(request);
            answer = self.send(&body, live);
        }
        // The model does not take the automatic effort or limit. Go on with what is sent
        // without them. Each is turned off here, so this ends.
        while let Err(error) = &answer {
            let automatic = self.automatic();
            if automatic.low_reasoning && refused(error, "thinking") && !thinking_mismatch(error) {
                self.automatic_effort_refused = true;
            } else if automatic.max_output_tokens.is_some() && limit_refused(error) {
                self.automatic_bound_refused = true;
            } else {
                break;
            }
            body = self.request_body(request);
            answer = self.send(&body, live);
        }
        // The signatures sent back no longer check out, or some are missing because old
        // reasoning was dropped. Send this one request again without them; the next one
        // carries them as usual.
        if let Err(error) = &answer
            && thinking_mismatch(error)
            && strip_signatures(&mut body, self.needs_signatures)
        {
            answer = self.send(&body, live);
        }
        answer.map_err(|e| match e {
            ModelError::Rejected(m) => ModelError::Rejected(self.http.scrub(&m)),
            other => other,
        })
    }
}

impl Gemini {
    fn send(
        &self,
        body: &Value,
        live: &mut dyn FnMut(LiveDelta),
    ) -> Result<ModelResponse, ModelError> {
        let reply = match &self.stream_url {
            Some(url) => {
                let mut content = StreamedContent::default();
                let plain = self
                    .http
                    .post_stream(url, body, &mut |_, data| content.add(&data, live))?;
                match plain {
                    Some(reply) => reply,
                    None => content.finish()?,
                }
            }
            None => self.http.post_json(&self.url, body)?,
        };
        parse_response(&reply)
    }
}

/// Whether `error` is about the reply limit asked for.
fn limit_refused(error: &ModelError) -> bool {
    ["maxoutputtokens", "max_output_tokens", "max output tokens"]
        .iter()
        .any(|word| refused(error, word))
}

/// Removes the thoughts and signatures from every earlier reply, which keeps its text and
/// function calls. With `placeholder`, the first call of each reply gets
/// `SKIP_SIGNATURE`, the only call of a step that needs a signature. Returns whether
/// anything changed.
fn strip_signatures(body: &mut Value, placeholder: bool) -> bool {
    let Some(contents) = body.get_mut("contents").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for content in contents.iter_mut().filter(|c| c["role"] == "model") {
        let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) else {
            continue;
        };
        let before = parts.clone();
        for part in parts.iter_mut().filter_map(Value::as_object_mut) {
            part.remove("thoughtSignature");
        }
        // A signature can come on a text part of its own, which is empty without it.
        parts.retain(|part| part["thought"] != true && part["text"] != "");
        if parts.is_empty() {
            parts.push(json!({ "text": "(no reply)" }));
        }
        if placeholder
            && let Some(call) = parts.iter_mut().find(|p| p.get("functionCall").is_some())
        {
            call["thoughtSignature"] = json!(SKIP_SIGNATURE);
        }
        changed |= *parts != before;
    }
    changed
}

/// A streamed `generateContent` reply put back together into the JSON a plain request
/// returns.
#[derive(Default)]
struct StreamedContent {
    parts: Vec<Value>,
    finish: Option<Value>,
    usage: Option<Value>,
    feedback: Option<Value>,
}

impl StreamedContent {
    fn add(&mut self, data: &Value, live: &mut dyn FnMut(LiveDelta)) -> Result<(), ModelError> {
        if let Some(error) = data.get("error").filter(|e| !e.is_null()) {
            let message =
                crate::http::error_text(error).unwrap_or_else(|| "no message given".into());
            let status = error
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|code| u16::try_from(code).ok());
            return Err(match status {
                Some(status @ (429 | 500..=599)) => ModelError::Http {
                    status,
                    body: message,
                    retry_after: None,
                },
                _ => ModelError::Rejected(message),
            });
        }
        if let Some(usage) = data.get("usageMetadata") {
            self.usage = Some(usage.clone());
        }
        if let Some(feedback) = data.get("promptFeedback") {
            self.feedback = Some(feedback.clone());
        }
        let Some(candidate) = data.get("candidates").and_then(|c| c.get(0)) else {
            return Ok(());
        };
        if let Some(reason) = candidate.get("finishReason").filter(|r| !r.is_null()) {
            self.finish = Some(reason.clone());
        }
        let Some(parts) = candidate["content"]["parts"].as_array() else {
            return Ok(());
        };
        for part in parts {
            let thought = part.get("thought").and_then(Value::as_bool) == Some(true);
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    live(if thought {
                        LiveDelta::Thinking(text.to_string())
                    } else {
                        LiveDelta::Text(text.to_string())
                    });
                }
                // The next piece of the same text joins the part before it, unless that
                // part is already closed by its signature.
                if let Some(last) = self.parts.last_mut()
                    && let Some(so_far) = last.get("text").and_then(Value::as_str)
                    && (last.get("thought").and_then(Value::as_bool) == Some(true)) == thought
                    && last.get("thoughtSignature").is_none()
                {
                    last["text"] = json!(format!("{so_far}{text}"));
                    if let Some(signature) = part.get("thoughtSignature") {
                        last["thoughtSignature"] = signature.clone();
                    }
                    continue;
                }
            }
            if let Some(call) = part.get("functionCall") {
                if let Some(name) = call.get("name").and_then(Value::as_str) {
                    live(LiveDelta::ToolStart(name.to_string()));
                }
                if let Some(args) = call.get("args") {
                    live(LiveDelta::ToolInput(args.to_string()));
                }
            }
            self.parts.push(part.clone());
        }
        Ok(())
    }

    fn finish(self) -> Result<Value, ModelError> {
        let Some(reason) = self.finish else {
            if self.parts.is_empty()
                && let Some(feedback) = self.feedback
            {
                // A blocked prompt comes back with feedback and no candidates.
                return Ok(json!({ "promptFeedback": feedback }));
            }
            return Err(ModelError::Transport(
                "the reply stream ended before the reply was complete".into(),
            ));
        };
        let mut reply = json!({
            "candidates": [{
                "content": { "role": "model", "parts": self.parts },
                "finishReason": reason,
            }],
        });
        if let Some(usage) = self.usage {
            reply["usageMetadata"] = usage;
        }
        Ok(reply)
    }
}

pub fn parse_response(value: &Value) -> Result<ModelResponse, ModelError> {
    if let Some(message) = value
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return Err(ModelError::Rejected(message.to_string()));
    }
    let Some(candidate) = value.get("candidates").and_then(|c| c.get(0)) else {
        let reason = value["promptFeedback"]["blockReason"].as_str();
        return Err(match reason {
            Some(reason) => ModelError::Rejected(format!("the prompt was blocked ({reason})")),
            None => ModelError::BadResponse("response has no candidates".into()),
        });
    };
    let parts: Vec<Value> = candidate["content"]["parts"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    let mut texts = Vec::new();
    let mut thoughts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut signed = false;
    for part in &parts {
        if part.get("thoughtSignature").is_some() {
            signed = true;
        }
        let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            if is_thought {
                thoughts.push(text.to_string());
            } else {
                texts.push(text.to_string());
            }
        }
        if let Some(call) = part.get("functionCall") {
            let name = call
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| ModelError::BadResponse("functionCall has no name".into()))?;
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{MADE_UP_ID_PREFIX}{}", tool_calls.len()));
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            tool_calls.push(ToolCall {
                id,
                name: name.to_string(),
                arguments: args.to_string(),
            });
        }
    }

    let reasoning = (signed || !thoughts.is_empty()).then(|| Reasoning {
        format: ReasoningFormat::Gemini,
        text: (!thoughts.is_empty()).then(|| thoughts.join("\n")),
        blocks: parts.clone(),
    });
    let text = texts.join("");
    let usage = value.get("usageMetadata").map(|u| Usage {
        prompt_tokens: u
            .get("promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        completion_tokens: u
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(
                u.get("thoughtsTokenCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            ),
        cached_tokens: u
            .get("cachedContentTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cost_micros: None,
    });
    Ok(ModelResponse {
        message: Message::assistant((!text.is_empty()).then_some(text), tool_calls)
            .with_reasoning(reasoning),
        finish_reason: candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .map(str::to_string),
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolSpec;
    use crate::registry::ProviderKind;
    use crate::testutil::{dead_address, serve};
    use std::time::Duration;

    fn provider(base: &str) -> Gemini {
        Gemini::new(
            "gemini-test",
            ProviderSettings::new("gemini", ProviderKind::Gemini, format!("{base}/v1beta"))
                .with_key("g-key"),
        )
    }

    fn tools() -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "read_file".into(),
            description: "Read".into(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string", "description": "p"}},
                "required": ["path"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }]
    }

    #[test]
    fn a_cut_off_reply_raises_the_limit_within_what_the_model_allows() {
        let cut_off = |used: u64| ModelResponse {
            message: Message::assistant(None, vec![]),
            finish_reason: Some("MAX_TOKENS".into()),
            usage: Some(Usage {
                completion_tokens: used,
                ..Usage::default()
            }),
        };
        let request = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        let model = |limit: Option<u32>| {
            let mut s = ProviderSettings::new("gemini", ProviderKind::Gemini, "http://unused");
            s.max_output_tokens = limit;
            s.thinking_budget = Some(20_000);
            Gemini::new("gemini-2.5-pro", s)
        };
        let mut p = model(None);
        let before = p.request_body(&request);
        assert!(before["generationConfig"].get("maxOutputTokens").is_none());
        assert_eq!(p.raise_output_limit(&cut_off(8_192)), Some(65_536));
        assert!(p.think_less(true));
        let generation = &p.request_body(&request)["generationConfig"];
        assert_eq!(generation["maxOutputTokens"], 65_536);
        assert_eq!(
            generation["thinkingConfig"]["thinkingBudget"],
            LITTLE_THINKING
        );
        assert_eq!(p.raise_output_limit(&cut_off(65_536)), None);

        let mut set = model(Some(2_000));
        assert_eq!(set.raise_output_limit(&cut_off(2_000)), None);
        assert_eq!(
            set.request_body(&request)["generationConfig"]["maxOutputTokens"],
            2_000
        );
        assert_eq!(
            provider("http://unused").raise_output_limit(&cut_off(900)),
            None,
            "a model whose limit is not known"
        );
    }

    #[test]
    fn sends_contents_tools_images_and_parses_calls() {
        let reply = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [
                    {"text": "Reading."},
                    {"functionCall": {"name": "read_file", "args": {"path": "a"}}}
                ]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 40, "candidatesTokenCount": 7}
        })
        .to_string();
        let (base, seen) = serve(vec![(200, reply)]);
        let mut p = provider(&base);
        let request = ModelRequest {
            messages: vec![
                Message::system("be brief"),
                Message::user_with_images("look", vec!["data:image/png;base64,iVBO".into()]),
            ],
            tools: tools(),
        };
        let response = p.complete(&request).unwrap();
        let req = seen.recv().unwrap();

        assert!(
            req.request_line
                .starts_with("POST /v1beta/models/gemini-test:generateContent ")
        );
        assert_eq!(req.header("x-goog-api-key"), Some("g-key"));
        assert!(
            !req.request_line.contains("g-key"),
            "the key never goes in the URL"
        );
        let body = &req.body;
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be brief");
        assert_eq!(body["contents"][0]["role"], "user");
        assert_eq!(
            body["contents"][0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
        let params = &body["tools"][0]["functionDeclarations"][0]["parameters"];
        assert_eq!(params["required"][0], "path");
        assert!(params.get("additionalProperties").is_none());
        assert!(params.get("$schema").is_none());
        assert_eq!(params["properties"]["path"]["description"], "p");

        assert_eq!(response.message.text(), "Reading.");
        let call = &response.message.tool_calls[0];
        assert_eq!(call.name, "read_file");
        assert!(call.id.starts_with(MADE_UP_ID_PREFIX));
        assert_eq!(response.usage.unwrap().completion_tokens, 7);
        assert!(response.message.reasoning.is_none());
    }

    #[test]
    fn completion_usage_counts_candidates_and_thoughts_once_each() {
        let response = parse_response(&json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "done"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 40,
                "candidatesTokenCount": 7,
                "thoughtsTokenCount": 11,
                "totalTokenCount": 58
            }
        }))
        .unwrap();
        assert_eq!(response.usage.unwrap().completion_tokens, 18);

        let without_thoughts = parse_response(&json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "done"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 40, "candidatesTokenCount": 7}
        }))
        .unwrap();
        assert_eq!(without_thoughts.usage.unwrap().completion_tokens, 7);
    }

    #[test]
    fn thought_signatures_come_back_on_the_same_parts_and_responses_find_their_names() {
        let parts = json!([
            {"text": "Considering the files.", "thought": true},
            {"functionCall": {"name": "read_file", "args": {"path": "a"}}, "thoughtSignature": "sig-1"},
            {"functionCall": {"name": "shell", "args": {"command": "ls"}}}
        ]);
        let first =
            json!({"candidates": [{"content": {"role": "model", "parts": parts}}]}).to_string();
        let second =
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "done"}]}}]})
                .to_string();
        let (base, seen) = serve(vec![(200, first), (200, second)]);
        let mut s = ProviderSettings::new("gemini", ProviderKind::Gemini, &base).with_key("k");
        s.thinking_budget = Some(1024);
        let mut p = Gemini::new("gemini-2.5-flash", s);

        let mut request = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        let reply = p.complete(&request).unwrap();
        let reasoning = reply.message.reasoning.clone().unwrap();
        assert_eq!(reasoning.format, ReasoningFormat::Gemini);
        assert_eq!(reasoning.text.as_deref(), Some("Considering the files."));
        assert_eq!(reply.message.text(), "", "thought text is not reply text");
        let ids: Vec<String> = reply
            .message
            .tool_calls
            .iter()
            .map(|c| c.id.clone())
            .collect();

        request.messages.push(reply.message);
        request.messages.push(Message::tool_result(&ids[0], "A"));
        request
            .messages
            .push(Message::tool_result(&ids[1], "files"));
        p.complete(&request).unwrap();
        let first_req = seen.recv().unwrap();
        assert_eq!(
            first_req.body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            1024
        );
        let resent = seen.recv().unwrap();
        let contents = resent.body["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"], parts);
        assert_eq!(contents[2]["role"], "user");
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );
        assert_eq!(contents[2]["parts"][1]["functionResponse"]["name"], "shell");
        assert_eq!(
            contents[2]["parts"][1]["functionResponse"]["response"]["result"],
            "files"
        );
        assert!(
            contents[2]["parts"][0]["functionResponse"]
                .get("id")
                .is_none()
        );
    }

    /// A conversation with an image, one reply that thought and called two tools, and
    /// their results. Without `parts` the reply has lost its reasoning.
    fn signed_request(parts: Option<&Value>) -> ModelRequest {
        let call = |id: &str, path: &str| ToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments: json!({ "path": path }).to_string(),
        };
        ModelRequest {
            messages: vec![
                Message::user_with_images("look", vec!["data:image/png;base64,iVBO".into()]),
                Message::assistant(
                    Some("Reading both.".into()),
                    vec![call("gemini_call_0", "a"), call("gemini_call_1", "b")],
                )
                .with_reasoning(parts.map(|parts| Reasoning {
                    format: ReasoningFormat::Gemini,
                    text: Some("Hm.".into()),
                    blocks: parts.as_array().unwrap().clone(),
                })),
                Message::tool_result("gemini_call_0", "A"),
                Message::tool_result("gemini_call_1", "B"),
            ],
            tools: tools(),
        }
    }

    fn signed_parts() -> Value {
        json!([
            {"text": "Hm.", "thought": true},
            {"text": "Reading both."},
            {"functionCall": {"name": "read_file", "args": {"path": "a"}}, "thoughtSignature": "sig-1"},
            {"functionCall": {"name": "read_file", "args": {"path": "b"}}},
            {"text": "", "thoughtSignature": "sig-2"}
        ])
    }

    fn refusal(message: &str) -> String {
        json!({"error": {"code": 400, "message": message, "status": "INVALID_ARGUMENT"}})
            .to_string()
    }

    fn done() -> String {
        json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "done"}]}, "finishReason": "STOP"}]})
            .to_string()
    }

    #[test]
    fn refused_signatures_are_left_out_and_the_request_tried_once_more() {
        let with_placeholder = json!([
            {"text": "Reading both."},
            {"functionCall": {"name": "read_file", "args": {"path": "a"}}, "thoughtSignature": SKIP_SIGNATURE},
            {"functionCall": {"name": "read_file", "args": {"path": "b"}}}
        ]);
        let mut bare = with_placeholder.clone();
        bare[1].as_object_mut().unwrap().remove("thoughtSignature");
        let signed = signed_parts();
        // Gemini 3 needs a signature on the first call of a step, and Gemini 2.5 does not.
        for (model, parts, error, expected) in [
            (
                "gemini-3-pro",
                Some(&signed),
                "Corrupted thought signature.",
                &with_placeholder,
            ),
            (
                "gemini-2.5-pro",
                Some(&signed),
                "Thought signature is not valid",
                &bare,
            ),
            (
                "gemini-3-pro",
                None,
                "Function call is missing a thought_signature in functionCall parts.",
                &with_placeholder,
            ),
        ] {
            let (base, seen) = serve(vec![(400, refusal(error)), (200, done()), (200, done())]);
            let s = ProviderSettings::new("gemini", ProviderKind::Gemini, &base).with_key("k");
            let mut p = Gemini::new(model, s);
            let request = signed_request(parts);
            assert_eq!(p.complete(&request).unwrap().message.text(), "done");

            let first = seen.recv().unwrap().body;
            assert_eq!(&first["contents"][1]["parts"], parts.unwrap_or(&bare));
            let second = seen.recv().unwrap().body;
            assert_eq!(&second["contents"][1]["parts"], expected, "{model}");
            // The image, the tool results, and the tools are the same.
            assert_eq!(second["contents"][0], first["contents"][0]);
            assert_eq!(second["contents"][2], first["contents"][2]);
            assert_eq!(second["tools"], first["tools"]);

            // The next request carries its signatures as before.
            p.complete(&request).unwrap();
            assert_eq!(seen.recv().unwrap().body, first);
        }
    }

    #[test]
    fn signatures_are_dropped_at_most_once_and_only_when_they_were_refused() {
        // Each server has answers left over, so a request too many would be counted.
        let attempts = |status: u16, message: &str| {
            let error = refusal(message);
            let (base, seen) = serve(vec![
                (status, error.clone()),
                (status, error),
                (200, done()),
            ]);
            provider(&base)
                .complete(&signed_request(Some(&signed_parts())))
                .unwrap_err();
            std::iter::from_fn(|| seen.recv_timeout(Duration::from_millis(200)).ok()).count()
        };
        for (status, message) in [
            (401, "API key not valid"),
            (429, "Resource has been exhausted"),
            (400, "The input token count exceeds the maximum"),
            (400, "Invalid function name: signature_scan"),
            (400, "Thinking level is not supported for this model."),
            (503, "Thought signature service is overloaded"),
        ] {
            assert_eq!(attempts(status, message), 1, "{message}");
        }
        // The second refusal is the answer.
        assert_eq!(attempts(400, "Corrupted thought signature."), 2);
    }

    #[test]
    fn errors_and_blocked_prompts_map_and_hide_the_key() {
        for (status, retryable) in [(401, false), (429, true), (500, true), (503, true)] {
            let body = r#"{"error":{"code":1,"message":"API key g-key not valid","status":"X"}}"#
                .to_string();
            let (base, _seen) = serve(vec![(status, body)]);
            let error = provider(&base)
                .complete(&ModelRequest {
                    messages: vec![Message::user("x")],
                    tools: vec![],
                })
                .unwrap_err();
            assert!(
                matches!(error, ModelError::Http { status: s, .. } if s == status),
                "{error:?}"
            );
            assert_eq!(error.is_retryable(), retryable);
            assert!(!error.to_string().contains("g-key"), "{error}");
        }
        let blocked =
            parse_response(&json!({"promptFeedback": {"blockReason": "SAFETY"}})).unwrap_err();
        assert!(matches!(blocked, ModelError::Rejected(m) if m.contains("SAFETY")));
        let transport = provider(&dead_address())
            .complete(&ModelRequest {
                messages: vec![Message::user("x")],
                tools: vec![],
            })
            .unwrap_err();
        assert!(transport.is_retryable());
    }

    #[test]
    fn retry_delay_in_the_error_body_reaches_the_error() {
        let body = r#"{"error":{"code":429,"message":"quota","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"12s"}]}}"#;
        let (base, _seen) = serve(vec![(429, body.into())]);
        let error = provider(&base)
            .complete(&ModelRequest {
                messages: vec![Message::user("x")],
                tools: vec![],
            })
            .unwrap_err();
        assert_eq!(
            error.retry_after(),
            Some(std::time::Duration::from_secs(12))
        );
    }

    #[test]
    fn empty_candidates_become_an_empty_reply() {
        let reply =
            parse_response(&json!({"candidates": [{"finishReason": "MALFORMED_FUNCTION_CALL"}]}))
                .unwrap();
        assert!(reply.message.tool_calls.is_empty());
        assert_eq!(
            reply.finish_reason.as_deref(),
            Some("MALFORMED_FUNCTION_CALL")
        );
    }

    #[test]
    fn real_ids_are_sent_and_https_images_use_file_data() {
        let parts = model_parts(&Message::assistant(
            None,
            vec![ToolCall {
                id: "fc_1".into(),
                name: "finish".into(),
                arguments: "{}".into(),
            }],
        ));
        assert_eq!(parts[0]["functionCall"]["id"], "fc_1");
        let user = user_parts(&[ContentPart::ImageUrl("https://x/y.jpg".into())]);
        assert_eq!(user[0]["fileData"]["mimeType"], "image/jpeg");
    }

    #[test]
    fn a_streamed_reply_comes_from_the_stream_endpoint_and_is_joined_back() {
        let events = [
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "Think", "thought": true}]}}]}),
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "ing.", "thought": true, "thoughtSignature": "sig"}]}}]}),
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "Hello "}]}}]}),
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "there."}]}}]}),
            json!({"candidates": [{"content": {"role": "model", "parts": [{"functionCall": {"name": "finish", "args": {"summary": "ok"}}}]}, "finishReason": "STOP"}], "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 3}}),
        ];
        let stream: String = events
            .iter()
            .map(|e| format!("data: {e}\r\n\r\n"))
            .collect();
        let (base, seen) = serve(vec![(200, stream)]);
        let mut settings =
            ProviderSettings::new("gemini", ProviderKind::Gemini, format!("{base}/v1beta"))
                .with_key("g-key");
        settings.stream = true;
        let mut gemini = Gemini::new("gemini-test", settings);
        let mut shown = Vec::new();
        let reply = gemini
            .complete_live(
                &ModelRequest {
                    messages: vec![Message::user("hi")],
                    tools: vec![],
                },
                &mut |delta| shown.push(delta),
            )
            .unwrap();
        assert_eq!(
            seen.recv().unwrap().target(),
            "/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
        );
        assert_eq!(reply.message.text(), "Hello there.");
        assert_eq!(reply.message.tool_calls[0].name, "finish");
        let reasoning = reply.message.reasoning.unwrap();
        assert_eq!(reasoning.text.as_deref(), Some("Thinking."));
        assert_eq!(reasoning.blocks[0]["thoughtSignature"], "sig");
        assert_eq!(reply.finish_reason.as_deref(), Some("STOP"));
        assert_eq!(reply.usage.unwrap().completion_tokens, 3);
        assert_eq!(shown[0], LiveDelta::Thinking("Think".into()));
        assert_eq!(shown[3], LiveDelta::Text("there.".into()));
        assert_eq!(shown[4], LiveDelta::ToolStart("finish".into()));
    }

    const AUTOMATIC: AutomaticOutput = AutomaticOutput {
        max_output_tokens: Some(16_000),
        low_reasoning: true,
    };

    fn thinker(model: &str, base: &str, change: impl FnOnce(&mut ProviderSettings)) -> Gemini {
        let mut s = ProviderSettings::new("gemini", ProviderKind::Gemini, format!("{base}/v1beta"))
            .with_key("g-key");
        s.capabilities.reasoning = true;
        change(&mut s);
        Gemini::new(model, s)
    }

    fn go() -> ModelRequest {
        ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        }
    }

    #[test]
    fn automatic_controls_are_sent_the_way_each_model_takes_them() {
        let level = json!({ "thinkingLevel": "LOW" });
        let budget = json!({ "thinkingBudget": LITTLE_THINKING });
        for (model, thinking) in [
            ("gemini-3-pro", level.clone()),
            ("gemini-4-neon", level),
            ("gemini-2.5-pro", budget.clone()),
            ("gemini-2.5-flash", budget),
            ("gemini-2.5-flash-lite", Value::Null),
            ("gemini-3-pro-image", Value::Null),
            ("gemini-test", Value::Null),
        ] {
            let (base, seen) = serve(vec![(200, done())]);
            let mut p = thinker(model, &base, |_| {});
            let before = p.request_body(&go()).to_string();
            let applied = p.automatic_output(AUTOMATIC);
            p.complete(&go()).unwrap();
            let generation = &seen.recv().unwrap().body["generationConfig"];
            assert_eq!(generation["maxOutputTokens"], 16_000, "{model}");
            assert_eq!(generation["thinkingConfig"], thinking, "{model}");
            assert_eq!(applied.max_output_tokens, Some(16_000), "{model}");
            assert_eq!(applied.low_reasoning, !thinking.is_null(), "{model}");
            p.automatic_output(AutomaticOutput::default());
            assert_eq!(p.request_body(&go()).to_string(), before, "{model}");
        }
        let mut p = thinker("gemini-2.5-pro", "http://unused", |_| {});
        let applied = p.automatic_output(AutomaticOutput {
            max_output_tokens: Some(1_000_000),
            ..AUTOMATIC
        });
        assert_eq!(applied.max_output_tokens, Some(65_536), "the model's own");
    }

    #[test]
    fn configured_settings_win_over_automatic_ones_field_by_field() {
        type Configure = fn(&mut ProviderSettings);
        let low = json!({ "thinkingLevel": "LOW" });
        // What the config sets, then the whole `generationConfig` sent.
        let cases: [(&str, Configure, Value); 6] = [
            (
                "limit",
                |s| s.max_output_tokens = Some(50_000),
                json!({ "maxOutputTokens": 50_000, "thinkingConfig": low }),
            ),
            (
                "small budget",
                |s| s.thinking_budget = Some(2_000),
                json!({ "maxOutputTokens": 16_000, "thinkingConfig": { "thinkingBudget": 2_000, "includeThoughts": true } }),
            ),
            (
                "large budget",
                |s| s.thinking_budget = Some(20_000),
                json!({ "maxOutputTokens": 24_096, "thinkingConfig": { "thinkingBudget": 20_000, "includeThoughts": true } }),
            ),
            (
                "extra limit",
                |s| {
                    s.extra_body.insert(
                        "generationConfig".into(),
                        json!({ "maxOutputTokens": 3_000 }),
                    );
                },
                json!({ "maxOutputTokens": 3_000, "thinkingConfig": low }),
            ),
            (
                "extra thinking",
                |s| {
                    s.extra_body.insert(
                        "generationConfig".into(),
                        json!({ "thinkingConfig": { "thinkingLevel": "HIGH" } }),
                    );
                },
                json!({ "maxOutputTokens": 16_000, "thinkingConfig": { "thinkingLevel": "HIGH" } }),
            ),
            (
                "other extra",
                |s| {
                    s.extra_body
                        .insert("generationConfig".into(), json!({ "temperature": 0.5 }));
                },
                json!({ "temperature": 0.5, "maxOutputTokens": 16_000, "thinkingConfig": low }),
            ),
        ];
        for (name, configure, expected) in cases {
            let mut p = thinker("gemini-3-pro", "http://unused", configure);
            let applied = p.automatic_output(AUTOMATIC);
            let sent = &p.request_body(&go())["generationConfig"];
            assert_eq!(sent, &expected, "{name}");
            assert_eq!(
                applied.max_output_tokens.is_some(),
                !name.ends_with("limit"),
                "{name}"
            );
            assert_eq!(applied.low_reasoning, expected["thinkingConfig"] == low);
        }
        // The other spelling the API takes counts as well.
        let mut p = thinker("gemini-3-pro", "http://unused", |s| {
            s.extra_body.insert(
                "generation_config".into(),
                json!({ "max_output_tokens": 3_000, "thinking_config": {} }),
            );
        });
        assert_eq!(p.automatic_output(AUTOMATIC), AutomaticOutput::default());
        assert!(p.request_body(&go()).get("generationConfig").is_none());
    }

    #[test]
    fn refused_automatic_fields_are_dropped_one_by_one_and_not_sent_again() {
        let (base, seen) = serve(vec![
            (
                400,
                refusal("Thinking level is not supported for this model."),
            ),
            (400, refusal("Invalid value for maxOutputTokens")),
            (200, done()),
            (200, done()),
        ]);
        let mut p = thinker("gemini-3-pro", &base, |_| {});
        p.automatic_output(AUTOMATIC);
        p.complete(&go()).unwrap();
        assert_eq!(p.automatic_output(AUTOMATIC), AutomaticOutput::default());
        p.complete(&go()).unwrap();
        let sent: Vec<Value> = (0..4)
            .map(|_| seen.recv().unwrap().body["generationConfig"].clone())
            .collect();
        assert_eq!(
            sent,
            [
                json!({ "maxOutputTokens": 16_000, "thinkingConfig": { "thinkingLevel": "LOW" } }),
                json!({ "maxOutputTokens": 16_000 }),
                Value::Null,
                Value::Null,
            ]
        );
    }

    #[test]
    fn a_reply_cut_off_at_the_automatic_limit_is_seen_and_the_limit_stays() {
        for reason in ["MAX_TOKENS", "CONTINUATION"] {
            let body = json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "half"}]}, "finishReason": reason}],
                "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 16_000}
            });
            let (base, _seen) = serve(vec![(200, body.to_string())]);
            let mut p = thinker("gemini-3-pro", &base, |_| {});
            p.automatic_output(AUTOMATIC);
            let reply = p.complete(&go()).unwrap();
            assert!(reply.truncated(), "{reason}");
            assert_eq!(p.raise_output_limit(&reply), None);
            assert_eq!(
                p.request_body(&go())["generationConfig"]["maxOutputTokens"],
                16_000
            );
            p.automatic_output(AutomaticOutput::default());
            assert_eq!(p.raise_output_limit(&reply), Some(65_536));
        }
    }
}
