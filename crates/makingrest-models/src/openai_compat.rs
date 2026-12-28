//! The OpenAI style `/chat/completions` API with tool calls and image parts. OpenAI,
//! OpenRouter, Azure OpenAI, xAI, Groq, Together, DeepSeek, Mistral, Ollama, LM Studio,
//! vLLM, and llama.cpp all speak it, with small differences handled here.
//!
//! Reasoning: OpenRouter returns `reasoning_details` (sometimes encrypted) and asks for it
//! back on later turns. Other servers return plain `reasoning` or `reasoning_content`
//! text. Both are kept on the message. What is sent back is set by `reasoning_passback`.
//!
//! Replies stream as server sent events when `stream` is on, so a long reply is not cut
//! off by a gateway that drops a connection that stays quiet for minutes. The chunks are
//! put back together into the reply a plain request returns.

use crate::capabilities::{output_limit, raised_output_limit};
use crate::http::{HeaderValue, Http, Secret, arguments_object, merge_extra};
use crate::registry::{ProviderKind, ProviderSettings, ReasoningPassback};
use crate::{
    AutomaticOutput, Capabilities, ContentPart, Effort, LiveDelta, Message, ModelError,
    ModelProvider, ModelRequest, ModelResponse, Reasoning, ReasoningFormat, Role, ToolCall, Usage,
    thinking_mismatch, tool_choice_refused,
};
use serde_json::{Map, Value, json};

#[derive(Debug)]
pub struct OpenAiCompatible {
    label: String,
    model: String,
    url: String,
    /// Azure deployment URLs name the model in the path, and the body leaves it out.
    send_model: bool,
    http: Http,
    extra_body: Map<String, Value>,
    passback: ReasoningPassback,
    /// `max_completion_tokens` for OpenAI and Azure, `max_tokens` elsewhere.
    max_tokens_field: &'static str,
    max_tokens: Option<u32>,
    /// The model's own reply limit, when its provider publishes it.
    output_limit: Option<u32>,
    /// The reply limit asked for after a reply was cut off, when the config sets none.
    raised: Option<u32>,
    /// The server refused a raised limit, so it is not asked for one again.
    raise_refused: bool,
    /// Ask for low effort in place of the configured one.
    think_less: bool,
    /// `reasoning_effort`, or OpenRouter's `reasoning.effort`, when the config sets one.
    effort: Option<(&'static str, &'static str)>,
    /// Where this provider reads the effort.
    effort_field: &'static str,
    /// The limits the harness asked for. `automatic` says which of them apply.
    automatic: AutomaticOutput,
    /// The server refused the automatic bound, or the automatic effort, so it is not sent
    /// again.
    automatic_bound_refused: bool,
    automatic_effort_refused: bool,
    capabilities: Capabilities,
    /// Send `tool_choice: "required"` when tools are on offer.
    require_tool: bool,
    stream: bool,
    /// Ask for the token counts at the end of a stream. Off once a server refuses it.
    stream_usage: bool,
}

impl OpenAiCompatible {
    pub fn new(model: impl Into<String>, settings: ProviderSettings) -> Self {
        let model = model.into();
        let azure = settings.kind == ProviderKind::AzureOpenai;
        let (url, send_model) = match (&settings.api_version, azure) {
            (Some(version), true) => (
                format!(
                    "{}/openai/deployments/{model}/chat/completions?api-version={version}",
                    settings.base_url
                ),
                false,
            ),
            _ => (format!("{}/chat/completions", settings.base_url), true),
        };
        let mut headers = Vec::new();
        if let Some(key) = &settings.api_key {
            if azure {
                headers.push(("api-key".to_string(), HeaderValue::Secret(key.clone())));
            } else {
                headers.push((
                    "Authorization".to_string(),
                    HeaderValue::Secret(Secret::new(format!("Bearer {}", key.expose()))),
                ));
            }
        }
        headers.extend(settings.headers);
        Self {
            label: format!("{}:{model}", settings.provider),
            max_tokens_field: if azure || settings.provider == "openai" {
                "max_completion_tokens"
            } else {
                "max_tokens"
            },
            output_limit: output_limit(&settings.provider, &model),
            raised: None,
            raise_refused: false,
            think_less: false,
            model,
            url,
            send_model,
            http: Http::new(settings.timeout, headers).with_secret(settings.api_key.as_ref()),
            extra_body: settings.extra_body,
            passback: settings.reasoning_passback,
            max_tokens: settings.max_output_tokens,
            effort: settings
                .effort
                .map(|e| (effort_field(&settings.provider), openai_effort(e))),
            effort_field: effort_field(&settings.provider),
            automatic: AutomaticOutput::default(),
            automatic_bound_refused: false,
            automatic_effort_refused: false,
            capabilities: settings.capabilities,
            require_tool: false,
            stream: settings.stream,
            stream_usage: true,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether the config sets the reply limit.
    fn limit_configured(&self) -> bool {
        self.max_tokens.is_some()
            || MAX_TOKENS_FIELDS
                .iter()
                .any(|field| self.extra_body.contains_key(*field))
    }

    /// The automatic limits that go into the next request. The config wins over each.
    fn automatic(&self) -> AutomaticOutput {
        let effort_configured = self.effort.is_some()
            || REASONING_SETTINGS
                .iter()
                .any(|field| self.extra_body.contains_key(*field));
        AutomaticOutput {
            max_output_tokens: self
                .automatic
                .max_output_tokens
                .filter(|_| !self.limit_configured() && !self.automatic_bound_refused)
                .map(|bound| self.output_limit.map_or(bound, |limit| bound.min(limit))),
            low_reasoning: self.automatic.low_reasoning
                && self.capabilities.reasoning
                && !effort_configured
                && !self.automatic_effort_refused,
        }
    }

    /// Builds the JSON body for `/chat/completions`.
    pub fn request_body(&self, request: &ModelRequest) -> Value {
        let mut body = request_body(
            self.send_model.then_some(self.model.as_str()),
            request,
            self.passback,
        );
        let automatic = self.automatic();
        if let Some(limit) = self
            .max_tokens
            .or(automatic.max_output_tokens)
            .or(self.raised)
        {
            body[self.max_tokens_field] = json!(limit);
        }
        if self.require_tool && !request.tools.is_empty() {
            body["tool_choice"] = json!("required");
        }
        let effort = match self.effort {
            Some((field, _)) if self.think_less => Some((field, openai_effort(Effort::Low))),
            None if automatic.low_reasoning => {
                Some((self.effort_field, openai_effort(Effort::Low)))
            }
            other => other,
        };
        match effort {
            Some(("reasoning", level)) => body["reasoning"] = json!({ "effort": level }),
            Some((field, level)) => body[field] = json!(level),
            None => {}
        }
        if self.stream {
            body["stream"] = json!(true);
            if self.stream_usage {
                body["stream_options"] = json!({ "include_usage": true });
            }
        }
        // The config file's own fields win over the effort setting.
        merge_extra(&mut body, &self.extra_body);
        body
    }
}

impl ModelProvider for OpenAiCompatible {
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

    fn raise_output_limit(&mut self, reply: &ModelResponse) -> Option<u32> {
        // An automatic bound stays where it was put.
        let bounded = self.automatic().max_output_tokens.is_some();
        if self.limit_configured() || bounded || self.raise_refused {
            return None;
        }
        let used = reply.usage.map_or(0, |u| u.completion_tokens);
        let limit = raised_output_limit(self.output_limit, self.raised, used)?;
        self.raised = Some(limit);
        Some(limit)
    }

    fn think_less(&mut self, on: bool) -> bool {
        let low = openai_effort(Effort::Low);
        self.think_less = on
            && self
                .effort
                .is_some_and(|(field, level)| level != low && !self.extra_body.contains_key(field));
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
        let mut tries = 0;
        let mut without_reasoning = false;
        let answer = loop {
            tries += 1;
            let mut body = self.request_body(request);
            if without_reasoning {
                strip_reasoning(&mut body);
            }
            match self.send(&body, live) {
                // This server does not take the usage request on a stream, or a tool
                // choice. Stop sending it and go again.
                Err(error)
                    if tries < 4
                        && body.get("stream_options").is_some()
                        && refused(&error, "stream_options") =>
                {
                    self.stream_usage = false;
                }
                Err(error)
                    if tries < 4
                        && body.get("tool_choice").is_some()
                        && tool_choice_refused(&error) =>
                {
                    self.require_tool = false;
                }
                // This server has the newer name for the reply limit.
                Err(error)
                    if self.max_tokens_field == "max_tokens"
                        && body.get("max_tokens").is_some()
                        && wants_newer_limit_field(&error) =>
                {
                    self.max_tokens_field = "max_completion_tokens";
                }
                // It does not take the automatic bound. A raised limit is the same field
                // with a higher number, so that goes too.
                Err(error)
                    if self.automatic().max_output_tokens.is_some() && limit_refused(&error) =>
                {
                    self.automatic_bound_refused = true;
                    self.raised = None;
                    self.raise_refused = true;
                }
                // It does not take the automatic effort.
                Err(error) if self.automatic().low_reasoning && effort_refused(&error) => {
                    self.automatic_effort_refused = true;
                }
                // It does not take the raised limit, or not one that high. Its default
                // was good enough for every reply before the one that was cut off. A limit
                // from the config file is never dropped like this.
                Err(error) if self.raised.is_some() && limit_refused(&error) => {
                    self.raised = None;
                    self.raise_refused = true;
                }
                // The model has no low effort. Go on with the configured one.
                Err(error)
                    if self.think_less
                        && (refused(&error, "effort") || refused(&error, "reasoning")) =>
                {
                    self.think_less = false;
                }
                // The reasoning sent back no longer matches the conversation. Send this
                // one request again without it; the next one carries it as usual.
                Err(error)
                    if !without_reasoning
                        && carries_reasoning(&body)
                        && thinking_mismatch(&error) =>
                {
                    without_reasoning = true;
                }
                other => break other,
            }
        };
        answer.map_err(|e| match e {
            ModelError::Rejected(m) => ModelError::Rejected(self.http.scrub(&m)),
            other => other,
        })
    }
}

impl OpenAiCompatible {
    fn send(
        &self,
        body: &Value,
        live: &mut dyn FnMut(LiveDelta),
    ) -> Result<ModelResponse, ModelError> {
        let reply = if body.get("stream") == Some(&json!(true)) {
            let mut chat = StreamedChat::default();
            let plain = self
                .http
                .post_stream(&self.url, body, &mut |_, data| chat.add(&data, live))?;
            match plain {
                Some(reply) => reply,
                None => chat.finish()?,
            }
        } else {
            self.http.post_json(&self.url, body)?
        };
        parse_response(&reply)
    }
}

/// Whether `error` is a server refusing a request field named `word`.
fn refused(error: &ModelError, word: &str) -> bool {
    match error {
        ModelError::Http {
            status: 400 | 422,
            body,
            ..
        } => body.to_ascii_lowercase().contains(word),
        ModelError::Rejected(message) => message.to_ascii_lowercase().contains(word),
        _ => false,
    }
}

/// The names of the reply limit in a request.
const MAX_TOKENS_FIELDS: [&str; 2] = ["max_tokens", "max_completion_tokens"];

/// Whether `error` says to send `max_completion_tokens` in place of `max_tokens`, as
/// OpenAI's reasoning models do. An error that only names both, about a limit that is too
/// high, does not count.
fn wants_newer_limit_field(error: &ModelError) -> bool {
    refused(error, "max_completion_tokens")
        && ["unsupported", "not supported", "instead"]
            .iter()
            .any(|word| refused(error, word))
}

/// Whether `error` is about the reply limit asked for. OpenRouter answers 402 when the
/// account cannot pay for a reply that long.
fn limit_refused(error: &ModelError) -> bool {
    let about_limit = |text: &str| {
        let text = text.to_ascii_lowercase();
        [
            "max_tokens",
            "max_completion_tokens",
            "max tokens",
            "output tokens",
            "in the completion",
        ]
        .iter()
        .any(|word| text.contains(word))
    };
    match error {
        ModelError::Http {
            status: 400 | 402 | 422,
            body,
            ..
        } => about_limit(body),
        ModelError::Rejected(message) => about_limit(message),
        _ => false,
    }
}

/// The request fields a config can set the thinking with. With any of them there, no
/// automatic effort is sent.
const REASONING_SETTINGS: [&str; 6] = [
    "reasoning_effort",
    "reasoning",
    "thinking",
    "thinking_budget",
    "enable_thinking",
    "chat_template_kwargs",
];

/// Whether `error` is about the effort asked for, and not about the reasoning sent back
/// with earlier replies.
fn effort_refused(error: &ModelError) -> bool {
    refused(error, "effort")
        // Ollama's words for a model that does not think.
        || refused(error, "not support thinking")
        || (refused(error, "reasoning")
            && !REASONING_FIELDS.iter().any(|field| refused(error, field))
            && !thinking_mismatch(error))
}

/// The message fields reasoning goes back in.
const REASONING_FIELDS: [&str; 2] = ["reasoning_details", "reasoning_content"];

fn carries_reasoning(body: &Value) -> bool {
    body["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .any(|m| REASONING_FIELDS.iter().any(|field| m.get(field).is_some()))
    })
}

/// Removes the reasoning from every earlier reply. Text, tool calls, and images stay.
/// Plain reasoning text goes too, since a gateway in front of Claude turns it into a
/// thinking block with no signature, which is refused just the same.
fn strip_reasoning(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages.iter_mut().filter_map(Value::as_object_mut) {
        for field in REASONING_FIELDS {
            message.remove(field);
        }
    }
}

/// A streamed `/chat/completions` reply put back together into the JSON a plain request
/// returns.
#[derive(Default)]
struct StreamedChat {
    text: String,
    reasoning: String,
    details: Vec<Value>,
    /// Each tool call as `{id, type, function: {name, arguments}}`, by its index.
    calls: Vec<Value>,
    finish: Option<Value>,
    usage: Option<Value>,
}

impl StreamedChat {
    fn add(&mut self, data: &Value, live: &mut dyn FnMut(LiveDelta)) -> Result<(), ModelError> {
        if let Some(error) = data.get("error").filter(|e| !e.is_null()) {
            return Err(stream_error(error));
        }
        if let Some(usage) = data.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(usage.clone());
        }
        let Some(choice) = data.get("choices").and_then(|c| c.get(0)) else {
            return Ok(());
        };
        if let Some(reason) = choice.get("finish_reason").filter(|r| !r.is_null()) {
            self.finish = Some(reason.clone());
        }
        let Some(delta) = choice.get("delta").or_else(|| choice.get("message")) else {
            return Ok(());
        };
        if let Some(piece) = delta.get("content").and_then(Value::as_str)
            && !piece.is_empty()
        {
            self.text.push_str(piece);
            live(LiveDelta::Text(piece.to_string()));
        }
        // Servers name the reasoning text one way or the other, and some send both.
        if let Some(piece) = ["reasoning", "reasoning_content"]
            .iter()
            .find_map(|key| delta.get(*key).and_then(Value::as_str))
            .filter(|piece| !piece.is_empty())
        {
            self.reasoning.push_str(piece);
            live(LiveDelta::Thinking(piece.to_string()));
        }
        if let Some(Value::Array(items)) = delta.get("reasoning_details") {
            for item in items {
                self.add_detail(item);
            }
        }
        if let Some(Value::Array(calls)) = delta.get("tool_calls") {
            for call in calls {
                let slot = self.slot(call);
                let entry = &mut self.calls[slot];
                if let Some(id) = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    entry["id"] = json!(id);
                }
                if let Some(name) = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    && entry["function"]["name"] == ""
                {
                    entry["function"]["name"] = json!(name);
                    live(LiveDelta::ToolStart(name.to_string()));
                }
                match call.pointer("/function/arguments") {
                    Some(Value::String(piece)) if !piece.is_empty() => {
                        let mut arguments = entry["function"]["arguments"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        arguments.push_str(piece);
                        entry["function"]["arguments"] = json!(arguments);
                        live(LiveDelta::ToolInput(piece.clone()));
                    }
                    Some(whole @ Value::Object(_)) => {
                        entry["function"]["arguments"] = json!(whole.to_string());
                        live(LiveDelta::ToolInput(whole.to_string()));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Where a piece of a tool call goes: its `index`, or else the call with its id, or
    /// else the call being written.
    fn slot(&mut self, call: &Value) -> usize {
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let index = match call.get("index").and_then(Value::as_u64) {
            Some(index) => usize::try_from(index).unwrap_or(0),
            None => match id {
                Some(id) => self
                    .calls
                    .iter()
                    .position(|c| c["id"] == id)
                    .unwrap_or(self.calls.len()),
                None => self.calls.len().saturating_sub(1),
            },
        };
        while self.calls.len() <= index {
            self.calls.push(json!({
                "id": "",
                "type": "function",
                "function": { "name": "", "arguments": "" },
            }));
        }
        index
    }

    /// OpenRouter streams `reasoning_details` in pieces. A piece with the `index` of one
    /// already seen, or with no index after one of the same type, adds to its text.
    fn add_detail(&mut self, item: &Value) {
        let same = self.details.iter().rposition(|seen| {
            seen.get("type") == item.get("type")
                && match (seen.get("index"), item.get("index")) {
                    (Some(a), Some(b)) => a == b,
                    (_, None) => true,
                    (None, Some(_)) => false,
                }
        });
        let Some(seen) = same.and_then(|i| self.details.get_mut(i)) else {
            self.details.push(item.clone());
            return;
        };
        let (Value::Object(seen), Value::Object(item)) = (seen, item) else {
            return;
        };
        for (key, value) in item {
            match (seen.get_mut(key), value) {
                (Some(Value::String(text)), Value::String(more))
                    if matches!(key.as_str(), "text" | "summary" | "data") =>
                {
                    text.push_str(more);
                }
                (_, Value::Null) => {}
                (_, value) => {
                    seen.insert(key.clone(), value.clone());
                }
            }
        }
    }

    fn finish(self) -> Result<Value, ModelError> {
        let Some(reason) = self.finish else {
            return Err(ModelError::Transport(
                "the reply stream ended before the reply was complete".into(),
            ));
        };
        let mut message = json!({
            "role": "assistant",
            "content": if self.text.is_empty() { Value::Null } else { json!(self.text) },
        });
        let calls: Vec<Value> = self
            .calls
            .into_iter()
            .filter(|call| call["function"]["name"] != "")
            .collect();
        if !calls.is_empty() {
            message["tool_calls"] = Value::Array(calls);
        }
        if !self.reasoning.is_empty() {
            message["reasoning"] = json!(self.reasoning);
        }
        if !self.details.is_empty() {
            message["reasoning_details"] = Value::Array(self.details);
        }
        let mut reply = json!({ "choices": [{ "message": message, "finish_reason": reason }] });
        if let Some(usage) = self.usage {
            reply["usage"] = usage;
        }
        Ok(reply)
    }
}

/// An error sent in the middle of a stream. It has no HTTP status of its own, so one in
/// its `code` is used when there is one, which keeps "try again" errors retried.
fn stream_error(error: &Value) -> ModelError {
    let message = crate::http::error_text(error).unwrap_or_else(|| "no message given".into());
    let status = error
        .get("code")
        .and_then(|code| code.as_u64().or_else(|| code.as_str()?.parse().ok()))
        .and_then(|code| u16::try_from(code).ok())
        .or_else(|| {
            (error.get("type").and_then(Value::as_str) == Some("server_error")).then_some(500)
        });
    match status {
        Some(status @ (408 | 429 | 500..=599)) => ModelError::Http {
            status,
            body: message,
            retry_after: None,
        },
        _ => ModelError::Rejected(message),
    }
}

/// OpenRouter takes `reasoning: {effort}`; OpenAI and most servers like it take
/// `reasoning_effort`.
fn effort_field(provider: &str) -> &'static str {
    if provider == "openrouter" {
        "reasoning"
    } else {
        "reasoning_effort"
    }
}

/// The chat completions effort levels stop at `high`.
fn openai_effort(effort: Effort) -> &'static str {
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High | Effort::Xhigh | Effort::Max => "high",
    }
}

/// Builds a chat completions body. `model` is left out when `None`.
pub fn request_body(
    model: Option<&str>,
    request: &ModelRequest,
    passback: ReasoningPassback,
) -> Value {
    let latest = request
        .messages
        .iter()
        .rposition(|m| m.role == Role::Assistant);
    let messages: Vec<Value> = request
        .messages
        .iter()
        .enumerate()
        .map(|(i, m)| message_json(m, passback, Some(i) == latest))
        .collect();
    let mut body = json!({ "messages": messages });
    if let Some(model) = model {
        body["model"] = json!(model);
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    body
}

fn content_json(parts: &[ContentPart]) -> Value {
    if let [ContentPart::Text(text)] = parts {
        return Value::String(text.clone());
    }
    let parts: Vec<Value> = parts
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => json!({ "type": "text", "text": text }),
            ContentPart::ImageUrl(url) => {
                json!({ "type": "image_url", "image_url": { "url": url } })
            }
        })
        .collect();
    Value::Array(parts)
}

/// Whether a `reasoning_details` block has to go back with an older reply: it is signed
/// or encrypted, so the provider checks it. Plain reasoning text is the model's own notes,
/// which an open model can write tens of thousands of tokens of in one reply; sent back
/// with every later request, one long think made every call after it that much bigger.
fn kept_with_older_reply(block: &Value) -> bool {
    let signed = block
        .get("signature")
        .is_some_and(|s| s.as_str().is_some_and(|s| !s.is_empty()));
    let encrypted = block.get("type").and_then(Value::as_str) == Some("reasoning.encrypted")
        || block.get("data").is_some_and(|d| !d.is_null());
    signed || encrypted
}

/// One message as the chat completions API takes it. `latest` is the most recent reply,
/// which goes back with all its reasoning; older replies keep only the reasoning blocks a
/// provider checks.
fn message_json(message: &Message, passback: ReasoningPassback, latest: bool) -> Value {
    match message.role {
        Role::System => json!({ "role": "system", "content": content_json(&message.content) }),
        Role::User => json!({ "role": "user", "content": content_json(&message.content) }),
        Role::Assistant => {
            let text = message.text();
            let mut value = json!({
                "role": "assistant",
                "content": if text.is_empty() { Value::Null } else { Value::String(text) },
            });
            if !message.tool_calls.is_empty() {
                let calls: Vec<Value> = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        // Arguments cut off in the middle are not JSON, and many servers
                        // refuse a conversation that has them.
                        let arguments = match serde_json::from_str::<Value>(&call.arguments) {
                            Ok(_) => call.arguments.clone(),
                            Err(_) => arguments_object(&call.arguments).to_string(),
                        };
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": { "name": call.name, "arguments": arguments },
                        })
                    })
                    .collect();
                value["tool_calls"] = Value::Array(calls);
            }
            if let Some(reasoning) = message
                .reasoning
                .as_ref()
                .filter(|r| r.format == ReasoningFormat::OpenAiCompat)
            {
                match passback {
                    ReasoningPassback::Details if !reasoning.blocks.is_empty() => {
                        let blocks: Vec<Value> = reasoning
                            .blocks
                            .iter()
                            .filter(|b| latest || kept_with_older_reply(b))
                            .cloned()
                            .collect();
                        if !blocks.is_empty() {
                            value["reasoning_details"] = Value::Array(blocks);
                        }
                    }
                    ReasoningPassback::Content => {
                        if let Some(text) = &reasoning.text {
                            value["reasoning_content"] = json!(text);
                        }
                    }
                    _ => {}
                }
            }
            value
        }
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
            "content": message.text(),
        }),
    }
}

/// Parses a `/chat/completions` reply.
pub fn parse_response(value: &Value) -> Result<ModelResponse, ModelError> {
    if let Some(error) = value.get("error") {
        let message =
            crate::http::error_text(error).unwrap_or_else(|| "no message given".to_string());
        return Err(ModelError::Rejected(message));
    }
    let choice = value
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| ModelError::BadResponse("response has no choices".into()))?;
    let message = choice
        .get("message")
        .ok_or_else(|| ModelError::BadResponse("choice has no message".into()))?;

    let text = match message.get("content") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(parts)) => {
            let joined: Vec<&str> = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            Some(joined.join("\n"))
        }
        _ => None,
    };

    let mut tool_calls = Vec::new();
    if let Some(Value::Array(calls)) = message.get("tool_calls") {
        for (i, call) in calls.iter().enumerate() {
            let function = call
                .get("function")
                .ok_or_else(|| ModelError::BadResponse("tool call has no function".into()))?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| ModelError::BadResponse("tool call has no name".into()))?;
            let arguments = match function.get("arguments") {
                Some(Value::String(raw)) if raw.trim().is_empty() => "{}".to_string(),
                Some(Value::String(raw)) => raw.clone(),
                None | Some(Value::Null) => "{}".to_string(),
                Some(other) => other.to_string(),
            };
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{i}"));
            tool_calls.push(ToolCall {
                id,
                name: name.to_string(),
                arguments,
            });
        }
    }

    let blocks = match message.get("reasoning_details") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    let reasoning_text = ["reasoning", "reasoning_content"]
        .iter()
        .find_map(|key| message.get(*key).and_then(Value::as_str))
        .map(str::to_string);
    let reasoning = Reasoning {
        format: ReasoningFormat::OpenAiCompat,
        text: reasoning_text,
        blocks,
    };

    let usage = value.get("usage").map(|u| Usage {
        prompt_tokens: u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
        completion_tokens: u
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cached_tokens: u
            .pointer("/prompt_tokens_details/cached_tokens")
            .or_else(|| u.get("cached_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        // OpenRouter reports what each request cost, in US dollars.
        cost_micros: u
            .get("cost")
            .and_then(Value::as_f64)
            .map(|dollars| (dollars.max(0.0) * 1e6).round() as u64),
    });

    Ok(ModelResponse {
        message: Message::assistant(text.filter(|t| !t.is_empty()), tool_calls)
            .with_reasoning(Some(reasoning)),
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolSpec;
    use crate::testutil::{dead_address, serve};
    use std::time::Duration;

    fn settings(provider: &str, base_url: &str) -> ProviderSettings {
        ProviderSettings::new(provider, ProviderKind::OpenAiCompat, base_url).with_key("test-key")
    }

    fn sample_request() -> ModelRequest {
        ModelRequest {
            messages: vec![
                Message::system("be brief"),
                Message::user_with_images(
                    "what is on screen?",
                    vec!["data:image/png;base64,iVBORw0KGgo=".into()],
                ),
                Message::assistant(
                    None,
                    vec![ToolCall {
                        id: "call_a".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"a.txt"}"#.into(),
                    }],
                ),
                Message::tool_result("call_a", "contents of a"),
            ],
            tools: vec![ToolSpec {
                name: "read_file".into(),
                description: "Read a file".into(),
                parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            }],
        }
    }

    fn tool_reply() -> String {
        json!({
            "id": "gen-1",
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_b",
                        "type": "function",
                        "function": {"name": "write_file", "arguments": "{\"path\":\"b.txt\",\"content\":\"hi\"}"}
                    }]
                }
            }],
            "usage": {"prompt_tokens": 120, "completion_tokens": 18, "cost": 0.000042}
        })
        .to_string()
    }

    #[test]
    fn sends_tools_images_and_auth_and_parses_tool_calls() {
        let (base, seen) = serve(vec![(200, tool_reply())]);
        let mut provider = OpenAiCompatible::new(
            "test/model",
            settings("openrouter", &format!("{base}/api/v1")),
        );

        let response = provider.complete(&sample_request()).unwrap();
        let req = seen.recv().unwrap();

        assert!(
            req.request_line
                .starts_with("POST /api/v1/chat/completions ")
        );
        assert_eq!(req.header("authorization"), Some("Bearer test-key"));
        let body = &req.body;
        assert_eq!(body["model"], "test/model");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
        assert_eq!(body["messages"][0]["content"], "be brief");
        assert_eq!(body["messages"][1]["content"][0]["type"], "text");
        assert_eq!(body["messages"][1]["content"][1]["type"], "image_url");
        assert_eq!(
            body["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
        assert_eq!(body["messages"][2]["content"], Value::Null);
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_call_id"], "call_a");
        assert!(body.get("max_tokens").is_none());

        assert_eq!(response.message.role, Role::Assistant);
        assert_eq!(response.message.tool_calls.len(), 1);
        assert_eq!(response.message.tool_calls[0].id, "call_b");
        assert_eq!(response.message.tool_calls[0].name, "write_file");
        assert_eq!(response.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(
            response.usage,
            Some(Usage {
                prompt_tokens: 120,
                completion_tokens: 18,
                cached_tokens: 0,
                cost_micros: Some(42),
            })
        );
        assert!(response.message.reasoning.is_none());
        assert_eq!(provider.name(), "openrouter:test/model");
    }

    #[test]
    fn a_forced_tool_call_is_dropped_for_good_when_the_server_refuses_it() {
        let reply = json!({"choices": [{"message": {"content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "finish", "arguments": "{}"}}]}}]}).to_string();
        let refused =
            json!({"error": {"message": "tool_choice 'required' is not supported"}}).to_string();
        let (base, seen) = serve(vec![(400, refused), (200, reply.clone()), (200, reply)]);
        let mut provider = OpenAiCompatible::new("m", settings("uncensuredai", &base));
        provider.require_tool_calls(true);
        let request = sample_request();
        provider.complete(&request).unwrap();
        assert_eq!(seen.recv().unwrap().body["tool_choice"], "required");
        assert!(seen.recv().unwrap().body.get("tool_choice").is_none());
        provider.complete(&request).unwrap();
        assert!(seen.recv().unwrap().body.get("tool_choice").is_none());
        // No tools on offer, no tool choice, even when asked for.
        let mut fresh = OpenAiCompatible::new("m", settings("uncensuredai", &base));
        fresh.require_tool_calls(true);
        let bare = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        assert!(fresh.request_body(&bare).get("tool_choice").is_none());
    }

    /// A reply cut off after `used` tokens of thinking.
    fn cut_off(used: u64) -> ModelResponse {
        parse_response(&json!({
            "choices": [{
                "finish_reason": "length",
                "message": { "content": null, "reasoning_content": "First I" }
            }],
            "usage": { "prompt_tokens": 70_000, "completion_tokens": used }
        }))
        .unwrap()
    }

    fn answer() -> String {
        json!({"choices": [{"finish_reason": "stop", "message": {"content": "ok"}}]}).to_string()
    }

    fn refusal(message: &str) -> String {
        json!({"error": {"message": message}}).to_string()
    }

    #[test]
    fn a_cut_off_reply_raises_the_limit_to_the_models_own_and_no_higher() {
        assert!(cut_off(900).only_thinking());
        let mut known = OpenAiCompatible::new(
            "gemma-4-26b-storyteller",
            settings("refuseless", "http://x"),
        );
        let request = sample_request();
        assert!(known.request_body(&request).get("max_tokens").is_none());
        assert_eq!(known.raise_output_limit(&cut_off(900)), Some(32_768));
        assert_eq!(known.request_body(&request)["max_tokens"], 32_768);
        // Already at the most the model allows.
        assert_eq!(known.raise_output_limit(&cut_off(32_768)), None);
        assert_eq!(known.request_body(&request)["max_tokens"], 32_768);

        let mut unknown = OpenAiCompatible::new("m", settings("silkcompute", "http://x"));
        assert_eq!(unknown.raise_output_limit(&cut_off(20_000)), Some(40_000));
        assert_eq!(unknown.request_body(&request)["max_tokens"], 40_000);
    }

    #[test]
    fn a_configured_limit_is_kept_when_a_reply_is_cut_off() {
        let mut s = settings("refuseless", "http://x");
        s.max_output_tokens = Some(2_000);
        let mut provider = OpenAiCompatible::new("glm-5.3-abliterated", s);
        assert_eq!(provider.raise_output_limit(&cut_off(2_000)), None);
        assert_eq!(
            provider.request_body(&sample_request())["max_tokens"],
            2_000
        );

        let mut s = settings("openrouter", "http://x");
        s.extra_body.insert("max_tokens".into(), json!(3_000));
        let mut provider = OpenAiCompatible::new("m", s);
        assert_eq!(provider.raise_output_limit(&cut_off(3_000)), None);
        assert_eq!(
            provider.request_body(&sample_request())["max_tokens"],
            3_000
        );
    }

    #[test]
    fn a_raised_limit_the_server_refuses_is_dropped_for_good() {
        for (status, message) in [
            (400, "Unsupported parameter: max_tokens"),
            (
                400,
                "'max_tokens' or 'max_completion_tokens' is too large: 32768. This model's maximum context length is 32768 tokens",
            ),
            (
                402,
                "This request requires more credits, or fewer max_tokens.",
            ),
        ] {
            let (base, seen) = serve(vec![(status, refusal(message)), (200, answer())]);
            let mut provider = OpenAiCompatible::new("m", settings("lab", &base));
            provider.raise_output_limit(&cut_off(900)).unwrap();
            let reply = provider.complete(&sample_request()).unwrap();
            assert_eq!(reply.message.text(), "ok");
            assert_eq!(seen.recv().unwrap().body["max_tokens"], 32_768);
            let again = seen.recv().unwrap().body;
            for field in MAX_TOKENS_FIELDS {
                assert!(again.get(field).is_none(), "{message}: {field}");
            }
            assert_eq!(provider.raise_output_limit(&cut_off(900)), None);
        }
    }

    #[test]
    fn a_configured_limit_moves_to_the_newer_field_but_is_never_dropped() {
        let newer = "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.";
        let (base, seen) = serve(vec![
            (400, refusal(newer)),
            (200, answer()),
            (400, refusal("max_completion_tokens is too large")),
        ]);
        let mut s = settings("lab", &base);
        s.max_output_tokens = Some(2_000);
        let mut provider = OpenAiCompatible::new("m", s);
        provider.complete(&sample_request()).unwrap();
        assert_eq!(seen.recv().unwrap().body["max_tokens"], 2_000);
        let again = seen.recv().unwrap().body;
        assert!(again.get("max_tokens").is_none());
        assert_eq!(again["max_completion_tokens"], 2_000);
        // The person set it, so they get to see that it does not work.
        assert!(provider.complete(&sample_request()).is_err());
    }

    #[test]
    fn thinking_less_lowers_a_configured_effort_and_gives_way_when_refused() {
        let (base, seen) = serve(vec![
            (
                400,
                refusal("reasoning_effort 'low' is not available for this model"),
            ),
            (200, answer()),
        ]);
        let mut s = settings("lab", &base);
        s.effort = Some(Effort::Max);
        let mut provider = OpenAiCompatible::new("m", s);
        assert!(provider.think_less(true));
        provider.complete(&sample_request()).unwrap();
        assert_eq!(seen.recv().unwrap().body["reasoning_effort"], "low");
        assert_eq!(seen.recv().unwrap().body["reasoning_effort"], "high");

        assert!(provider.think_less(true));
        provider.think_less(false);
        assert_eq!(
            provider.request_body(&sample_request())["reasoning_effort"],
            "high"
        );
        // With no effort configured the server may not take one, so none is sent.
        let mut plain = OpenAiCompatible::new("m", settings("lab", &base));
        assert!(!plain.think_less(true));
        assert!(
            plain
                .request_body(&sample_request())
                .get("reasoning_effort")
                .is_none()
        );
    }

    const AUTOMATIC: AutomaticOutput = AutomaticOutput {
        max_output_tokens: Some(16_000),
        low_reasoning: true,
    };

    /// A provider for a model known to reason, which takes both automatic fields.
    fn reasoner(provider: &str, base: &str) -> ProviderSettings {
        let mut s = settings(provider, base);
        s.capabilities.reasoning = true;
        s
    }

    #[test]
    fn requests_without_automatic_controls_keep_their_exact_bytes() {
        let request = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        let mut plain = OpenAiCompatible::new("m", reasoner("lab", "http://x"));
        let expected = json!({
            "messages": [{ "role": "user", "content": "go" }],
            "model": "m",
        })
        .to_string();
        assert_eq!(plain.request_body(&request).to_string(), expected);
        assert_eq!(
            plain.automatic_output(AutomaticOutput::default()),
            AutomaticOutput::default()
        );
        assert_eq!(plain.request_body(&request).to_string(), expected);

        let mut s = reasoner("lab", "http://x");
        s.max_output_tokens = Some(2_000);
        s.effort = Some(Effort::High);
        s.stream = true;
        s.extra_body.insert("temperature".into(), json!(0.5));
        let mut configured = OpenAiCompatible::new("m", s);
        let expected = json!({
            "messages": [{ "role": "user", "content": "go" }],
            "model": "m",
            "max_tokens": 2_000,
            "reasoning_effort": "high",
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": 0.5,
        })
        .to_string();
        assert_eq!(configured.request_body(&request).to_string(), expected);

        // Turning the controls on and off again leaves nothing behind, and with both
        // fields configured they change nothing even while on.
        plain.automatic_output(AUTOMATIC);
        plain.automatic_output(AutomaticOutput::default());
        let untouched = OpenAiCompatible::new("m", reasoner("lab", "http://x"));
        assert_eq!(
            plain.request_body(&request).to_string(),
            untouched.request_body(&request).to_string()
        );
        configured.automatic_output(AUTOMATIC);
        assert_eq!(configured.request_body(&request).to_string(), expected);
    }

    #[test]
    fn automatic_controls_go_only_where_they_are_supported() {
        let body = |provider: &str, model: &str, reasoning: bool, controls: AutomaticOutput| {
            let mut s = settings(provider, "http://x");
            s.capabilities.reasoning = reasoning;
            let mut p = OpenAiCompatible::new(model, s);
            let applied = p.automatic_output(controls);
            (p.request_body(&sample_request()), applied)
        };
        let (lab, applied) = body("lab", "m", true, AUTOMATIC);
        assert_eq!(lab["max_tokens"], 16_000);
        assert_eq!(lab["reasoning_effort"], "low");
        assert_eq!(applied, AUTOMATIC);

        let (openai, _) = body("openai", "o4", true, AUTOMATIC);
        assert_eq!(openai["max_completion_tokens"], 16_000);
        assert!(openai.get("max_tokens").is_none());
        assert_eq!(openai["reasoning_effort"], "low");

        let (router, _) = body("openrouter", "m", true, AUTOMATIC);
        assert_eq!(router["reasoning"], json!({ "effort": "low" }));
        assert!(router.get("reasoning_effort").is_none());

        // A model not known to reason gets the bound alone.
        let (plain, applied) = body("lab", "m", false, AUTOMATIC);
        assert_eq!(plain["max_tokens"], 16_000);
        assert!(plain.get("reasoning_effort").is_none());
        assert!(!applied.low_reasoning);

        // Each field works without the other.
        let bound = AutomaticOutput {
            low_reasoning: false,
            ..AUTOMATIC
        };
        let (only_bound, _) = body("lab", "m", true, bound);
        assert_eq!(only_bound["max_tokens"], 16_000);
        assert!(only_bound.get("reasoning_effort").is_none());
        let low = AutomaticOutput {
            max_output_tokens: None,
            ..AUTOMATIC
        };
        let (only_low, _) = body("lab", "m", true, low);
        assert!(only_low.get("max_tokens").is_none());
        assert_eq!(only_low["reasoning_effort"], "low");

        // Never above the model's own limit.
        let huge = AutomaticOutput {
            max_output_tokens: Some(1_000_000),
            ..AUTOMATIC
        };
        let (capped, applied) = body("refuseless", "gemma-4-26b-storyteller", false, huge);
        assert_eq!(capped["max_tokens"], 32_768);
        assert_eq!(applied.max_output_tokens, Some(32_768));
    }

    #[test]
    fn configured_output_settings_win_over_automatic_ones_field_by_field() {
        type Configure = fn(&mut ProviderSettings);
        // What the config sets, then the limit, the newer limit, and the effort sent.
        let cases: [(&str, Configure, Value, Value, Value); 7] = [
            ("nothing", |_| {}, json!(16_000), Value::Null, json!("low")),
            (
                "limit",
                |s| s.max_output_tokens = Some(50_000),
                json!(50_000),
                Value::Null,
                json!("low"),
            ),
            (
                "effort",
                |s| s.effort = Some(Effort::High),
                json!(16_000),
                Value::Null,
                json!("high"),
            ),
            (
                "both",
                |s| {
                    s.max_output_tokens = Some(50_000);
                    s.effort = Some(Effort::Medium);
                },
                json!(50_000),
                Value::Null,
                json!("medium"),
            ),
            (
                "extra limit",
                |s| {
                    s.extra_body.insert("max_tokens".into(), json!(3_000));
                },
                json!(3_000),
                Value::Null,
                json!("low"),
            ),
            (
                "extra limit under the other name",
                |s| {
                    s.extra_body
                        .insert("max_completion_tokens".into(), json!(3_000));
                },
                Value::Null,
                json!(3_000),
                json!("low"),
            ),
            (
                "extra effort",
                |s| {
                    s.extra_body
                        .insert("reasoning_effort".into(), json!("high"));
                },
                json!(16_000),
                Value::Null,
                json!("high"),
            ),
        ];
        for (name, configure, limit, newer, effort) in cases {
            let mut s = reasoner("lab", "http://x");
            configure(&mut s);
            let mut provider = OpenAiCompatible::new("m", s);
            let applied = provider.automatic_output(AUTOMATIC);
            let body = provider.request_body(&sample_request());
            assert_eq!(body["max_tokens"], limit, "{name}");
            assert_eq!(body["max_completion_tokens"], newer, "{name}");
            assert_eq!(body["reasoning_effort"], effort, "{name}");
            assert_eq!(
                applied.max_output_tokens.is_some(),
                limit == 16_000,
                "{name}"
            );
            assert_eq!(applied.low_reasoning, effort == "low", "{name}");
        }
        // Any other way of setting the thinking in the config counts too.
        for field in REASONING_SETTINGS {
            let mut s = reasoner("lab", "http://x");
            s.extra_body.insert(field.into(), json!({ "set": true }));
            let mut provider = OpenAiCompatible::new("m", s);
            assert!(!provider.automatic_output(AUTOMATIC).low_reasoning);
            let body = provider.request_body(&sample_request());
            assert_eq!(body[field], json!({ "set": true }), "{field}");
            assert!(field == "reasoning_effort" || body.get("reasoning_effort").is_none());
        }
    }

    #[test]
    fn an_automatic_bound_is_not_raised_and_replaces_a_raised_one() {
        let mut provider = OpenAiCompatible::new("m", settings("lab", "http://x"));
        assert_eq!(provider.raise_output_limit(&cut_off(900)), Some(32_768));
        provider.automatic_output(AUTOMATIC);
        assert_eq!(provider.raise_output_limit(&cut_off(16_000)), None);
        let request = sample_request();
        assert_eq!(provider.request_body(&request)["max_tokens"], 16_000);
        provider.automatic_output(AutomaticOutput::default());
        assert_eq!(provider.request_body(&request)["max_tokens"], 32_768);
    }

    #[test]
    fn a_refused_automatic_field_is_dropped_after_one_retry_and_the_other_kept() {
        for (message, dropped, kept) in [
            (
                "Unsupported parameter: max_tokens",
                "max_tokens",
                "reasoning_effort",
            ),
            (
                "max_tokens is too large: 16000",
                "max_tokens",
                "reasoning_effort",
            ),
            (
                "Unsupported parameter: 'reasoning_effort'",
                "reasoning_effort",
                "max_tokens",
            ),
            (
                "\"m\" does not support thinking",
                "reasoning_effort",
                "max_tokens",
            ),
        ] {
            let (base, seen) = serve(vec![
                (400, refusal(message)),
                (200, answer()),
                (200, answer()),
            ]);
            let mut provider = OpenAiCompatible::new("m", reasoner("lab", &base));
            provider.automatic_output(AUTOMATIC);
            assert_eq!(
                provider.complete(&sample_request()).unwrap().message.text(),
                "ok"
            );
            assert!(seen.recv().unwrap().body.get(dropped).is_some());
            let again = seen.recv().unwrap().body;
            assert!(again.get(dropped).is_none(), "{message}");
            assert!(again.get(kept).is_some(), "{message}");
            // Asking for it again does not send it again.
            let applied = provider.automatic_output(AUTOMATIC);
            assert_eq!(applied.max_output_tokens.is_none(), dropped == "max_tokens");
            assert_eq!(applied.low_reasoning, dropped == "max_tokens");
            provider.complete(&sample_request()).unwrap();
            assert!(
                seen.recv().unwrap().body.get(dropped).is_none(),
                "{message}"
            );
        }
    }

    #[test]
    fn automatic_fields_are_each_retried_once_and_configured_ones_never_dropped() {
        // Both refused in turn, then a refusal that no field is left to answer for.
        let (base, seen) = serve(vec![
            (400, refusal("reasoning_effort is not supported")),
            (400, refusal("max_tokens is not supported")),
            (400, refusal("max_tokens is not supported")),
        ]);
        let mut provider = OpenAiCompatible::new("m", reasoner("lab", &base));
        provider.automatic_output(AUTOMATIC);
        assert!(provider.complete(&sample_request()).is_err());
        assert!(seen.recv().unwrap().body.get("reasoning_effort").is_some());
        assert!(seen.recv().unwrap().body.get("max_tokens").is_some());
        let last = seen.recv().unwrap().body;
        assert!(last.get("max_tokens").is_none() && last.get("reasoning_effort").is_none());

        for message in [
            "max_tokens is too large",
            "reasoning_effort is not supported",
        ] {
            let (base, _seen) = serve(vec![(400, refusal(message)), (200, answer())]);
            let mut s = reasoner("lab", &base);
            s.max_output_tokens = Some(2_000);
            s.effort = Some(Effort::High);
            let mut provider = OpenAiCompatible::new("m", s);
            provider.automatic_output(AUTOMATIC);
            assert!(provider.complete(&sample_request()).is_err(), "{message}");
        }

        // An error about something else is not taken for a refused field.
        let (base, _seen) = serve(vec![(400, refusal("bad tool schema")), (200, answer())]);
        let mut provider = OpenAiCompatible::new("m", reasoner("lab", &base));
        assert_eq!(provider.automatic_output(AUTOMATIC), AUTOMATIC);
        assert!(provider.complete(&sample_request()).is_err());
        assert_eq!(provider.automatic_output(AUTOMATIC), AUTOMATIC);
    }

    #[test]
    fn an_automatic_bound_moves_to_the_newer_field() {
        let newer = "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.";
        let (base, seen) = serve(vec![(400, refusal(newer)), (200, answer())]);
        let mut provider = OpenAiCompatible::new("m", reasoner("lab", &base));
        provider.automatic_output(AUTOMATIC);
        provider.complete(&sample_request()).unwrap();
        assert_eq!(seen.recv().unwrap().body["max_tokens"], 16_000);
        let again = seen.recv().unwrap().body;
        assert!(again.get("max_tokens").is_none());
        assert_eq!(again["max_completion_tokens"], 16_000);
    }

    #[test]
    fn a_reply_cut_off_at_the_automatic_bound_is_seen_streamed_or_not() {
        let whole = |text: Value, reasoning: Value, reason: &str| {
            json!({"choices": [{
                "finish_reason": reason,
                "message": { "content": text, "reasoning_content": reasoning },
            }]})
            .to_string()
        };
        let streamed = |text: Value, reasoning: Value, reason: &str| {
            chunks(&[
                json!({"choices": [{"index": 0, "delta": { "content": text, "reasoning_content": reasoning }}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]}),
            ])
        };
        for stream in [false, true] {
            let reply = |text: Value, reasoning: Value, reason: &str| {
                let body = if stream {
                    streamed(text, reasoning, reason)
                } else {
                    whole(text, reasoning, reason)
                };
                (200, body)
            };
            let (base, seen) = serve(vec![
                reply(json!("The first half"), Value::Null, "length"),
                reply(Value::Null, json!("First I"), "length"),
                reply(json!("All of it"), Value::Null, "stop"),
            ]);
            let mut s = reasoner("lab", &base);
            s.stream = stream;
            let mut provider = OpenAiCompatible::new("m", s);
            provider.automatic_output(AUTOMATIC);

            let partial = provider.complete(&sample_request()).unwrap();
            assert!(partial.truncated() && !partial.only_thinking(), "{stream}");
            assert_eq!(partial.message.text(), "The first half");
            let thought = provider.complete(&sample_request()).unwrap();
            assert!(thought.truncated() && thought.only_thinking(), "{stream}");
            let done = provider.complete(&sample_request()).unwrap();
            assert!(!done.truncated(), "{stream}");

            let sent = seen.recv().unwrap().body;
            assert_eq!(sent.get("stream").is_some(), stream);
            assert_eq!(sent["max_tokens"], 16_000);
        }
    }

    #[test]
    fn arguments_cut_off_in_the_middle_go_back_as_valid_json() {
        let call = |id: &str, arguments: &str| ToolCall {
            id: id.into(),
            name: "write_file".into(),
            arguments: arguments.into(),
        };
        let whole = r#"{"path": "a.txt"}"#;
        let body = request_body(
            None,
            &ModelRequest {
                messages: vec![Message::assistant(
                    None,
                    vec![call("c1", whole), call("c2", r#"{"path": "b.txt", "cont"#)],
                )],
                tools: vec![],
            },
            ReasoningPassback::None,
        );
        let calls = &body["messages"][0]["tool_calls"];
        assert_eq!(calls[0]["function"]["arguments"], whole);
        assert_eq!(calls[1]["function"]["arguments"], "{}");
    }

    #[test]
    fn reasoning_details_are_kept_and_sent_back_verbatim() {
        let details = json!([{"type": "reasoning.encrypted", "data": "opaque==", "id": "r1", "format": "unknown", "index": 0}]);
        let first = json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": "Writing it.",
                    "reasoning": null,
                    "reasoning_details": details,
                    "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "finish", "arguments": "{}"}}]
                }
            }]
        })
        .to_string();
        let second = json!({"choices": [{"message": {"content": "done"}}]}).to_string();
        let (base, seen) = serve(vec![(200, first), (200, second)]);
        let mut provider = OpenAiCompatible::new("m", settings("openrouter", &base));

        let mut request = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        let reply = provider.complete(&request).unwrap();
        let reasoning = reply.message.reasoning.clone().unwrap();
        assert_eq!(reasoning.format, ReasoningFormat::OpenAiCompat);
        assert_eq!(Value::Array(reasoning.blocks.clone()), details);

        request.messages.push(reply.message);
        request.messages.push(Message::tool_result("c1", "ok"));
        provider.complete(&request).unwrap();
        let _ = seen.recv().unwrap();
        let resent = seen.recv().unwrap();
        assert_eq!(resent.body["messages"][1]["reasoning_details"], details);
        assert!(
            resent.body["messages"][1]
                .get("reasoning_content")
                .is_none()
        );
    }

    #[test]
    fn reasoning_content_is_resent_only_when_asked() {
        let reply = Message::assistant(Some("ok".into()), vec![]).with_reasoning(Some(Reasoning {
            format: ReasoningFormat::OpenAiCompat,
            text: Some("thinking it over".into()),
            blocks: vec![],
        }));
        let request = ModelRequest {
            messages: vec![reply],
            tools: vec![],
        };
        let content = request_body(None, &request, ReasoningPassback::Content);
        assert_eq!(
            content["messages"][0]["reasoning_content"],
            "thinking it over"
        );
        let details = request_body(None, &request, ReasoningPassback::Details);
        assert!(details["messages"][0].get("reasoning_content").is_none());
        assert!(details["messages"][0].get("reasoning_details").is_none());
        let none = request_body(None, &request, ReasoningPassback::None);
        assert!(none["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn older_replies_resend_only_the_reasoning_a_provider_checks() {
        let reply = |blocks: Vec<Value>| {
            Message::assistant(
                None,
                vec![ToolCall {
                    id: "c".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            )
            .with_reasoning(Some(Reasoning {
                format: ReasoningFormat::OpenAiCompat,
                text: Some("long notes".into()),
                blocks,
            }))
        };
        let plain = json!({"type": "reasoning.text", "text": "long notes", "format": "unknown", "index": 0});
        let signed = json!({"type": "reasoning.text", "text": "t", "signature": "sig", "index": 0});
        let sealed = json!({"type": "reasoning.encrypted", "data": "abc", "index": 1});
        let request = ModelRequest {
            messages: vec![
                Message::user("go"),
                reply(vec![plain.clone()]),
                Message::tool_result("c", "x"),
                reply(vec![signed.clone(), sealed.clone()]),
                Message::tool_result("c", "y"),
                reply(vec![plain.clone()]),
                Message::tool_result("c", "z"),
            ],
            tools: vec![],
        };
        let body = request_body(None, &request, ReasoningPassback::Details);
        let m = &body["messages"];
        // The older plain notes stay behind; signed and encrypted blocks go back.
        assert!(m[1].get("reasoning_details").is_none(), "{}", m[1]);
        assert_eq!(m[3]["reasoning_details"], json!([signed, sealed]));
        // The latest reply goes back whole.
        assert_eq!(m[5]["reasoning_details"], json!([plain]));
    }

    /// A conversation with an image, one signed reply that called a tool, and its result.
    fn signed_request(details: Value) -> ModelRequest {
        let mut request = sample_request();
        request.messages[2].content = vec![ContentPart::Text("Reading it.".into())];
        request.messages[2].reasoning = Some(Reasoning {
            format: ReasoningFormat::OpenAiCompat,
            text: Some("Need a.".into()),
            blocks: details.as_array().unwrap().clone(),
        });
        request
    }

    /// The error OpenRouter answers with when the upstream provider gives a 400.
    fn upstream_error(provider: &str, message: &str) -> String {
        let raw = json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}});
        json!({"error": {
            "message": "Provider returned error",
            "code": 400,
            "metadata": {"raw": raw.to_string(), "provider_name": provider},
        }})
        .to_string()
    }

    fn claude_details() -> Value {
        json!([{"type": "reasoning.text", "text": "Need a.", "signature": "sig", "format": "anthropic-claude-v1", "index": 0}])
    }

    const CLAUDE_MISMATCH: &str = "messages.1.content.0: Invalid `signature` in `thinking` block";

    #[test]
    fn openrouter_reasoning_refused_upstream_is_left_out_and_tried_once_more() {
        let gemini = json!([
            {"type": "reasoning.text", "text": "Need a.", "format": "google-gemini-v1", "index": 0},
            {"type": "reasoning.encrypted", "data": "c2ln", "id": "call_a", "format": "google-gemini-v1", "index": 1}
        ]);
        for (details, error) in [
            (
                claude_details(),
                upstream_error("Anthropic", CLAUDE_MISMATCH),
            ),
            (
                gemini,
                upstream_error("Google AI Studio", "Corrupted thought signature."),
            ),
        ] {
            let (base, seen) = serve(vec![(400, error), (200, tool_reply()), (200, tool_reply())]);
            let mut provider = OpenAiCompatible::new("m", settings("openrouter", &base));
            let request = signed_request(details.clone());
            let reply = provider.complete(&request).unwrap();
            assert_eq!(reply.message.tool_calls[0].name, "write_file");

            let mut first = seen.recv().unwrap().body;
            assert_eq!(first["messages"][2]["reasoning_details"], details);
            let second = seen.recv().unwrap().body;
            // Only the reasoning is gone: text, tool calls, images, and tools are the same.
            first["messages"][2]
                .as_object_mut()
                .unwrap()
                .remove("reasoning_details");
            assert_eq!(second, first);
            assert_eq!(second["messages"][2]["content"], "Reading it.");
            assert_eq!(second["messages"][2]["tool_calls"][0]["id"], "call_a");
            assert_eq!(second["messages"][1]["content"][1]["type"], "image_url");

            // The next request carries its reasoning as before.
            provider.complete(&request).unwrap();
            let third = seen.recv().unwrap().body;
            assert_eq!(third["messages"][2]["reasoning_details"], details);
        }
    }

    #[test]
    fn a_refusal_inside_a_stream_is_tried_again_without_the_reasoning() {
        let error: Value =
            serde_json::from_str(&upstream_error("Anthropic", CLAUDE_MISMATCH)).unwrap();
        let (base, seen) = serve(vec![(200, chunks(&[error])), (200, tool_reply())]);
        streaming("openrouter", &base)
            .complete(&signed_request(claude_details()))
            .unwrap();
        assert!(carries_reasoning(&seen.recv().unwrap().body));
        assert!(!carries_reasoning(&seen.recv().unwrap().body));
    }

    #[test]
    fn plain_reasoning_content_is_left_out_only_after_a_signature_error() {
        let mismatch = upstream_error("Anthropic", CLAUDE_MISMATCH);
        let (base, seen) = serve(vec![(400, mismatch), (200, tool_reply())]);
        let mut s = settings("gateway", &base);
        s.reasoning_passback = ReasoningPassback::Content;
        OpenAiCompatible::new("m", s)
            .complete(&signed_request(json!([])))
            .unwrap();
        let first = seen.recv().unwrap().body;
        assert_eq!(first["messages"][2]["reasoning_content"], "Need a.");
        assert!(!carries_reasoning(&seen.recv().unwrap().body));
    }

    #[test]
    fn reasoning_is_dropped_at_most_once_and_only_when_it_was_refused() {
        // Each server has answers left over, so a request too many would be counted.
        let attempts = |status: u16, error: String, request: &ModelRequest| {
            let (base, seen) = serve(vec![
                (status, error.clone()),
                (status, error),
                (200, tool_reply()),
            ]);
            let mut provider = OpenAiCompatible::new("m", settings("openrouter", &base));
            provider.complete(request).unwrap_err();
            std::iter::from_fn(|| seen.recv_timeout(Duration::from_millis(200)).ok()).count()
        };
        let signed = signed_request(claude_details());
        for (status, message) in [
            (401, "No auth credentials found"),
            (429, "Rate limit exceeded"),
            (400, "prompt is too long: 210000 tokens > 200000 maximum"),
            (
                400,
                "tools.0.custom.name: `signature_scan` is not a valid tool name",
            ),
            (400, "Thinking may not be enabled with these settings."),
            (503, CLAUDE_MISMATCH),
        ] {
            let error = upstream_error("Anthropic", message);
            assert_eq!(attempts(status, error, &signed), 1, "{message}");
        }
        // The second refusal is the answer.
        let mismatch = upstream_error("Anthropic", CLAUDE_MISMATCH);
        assert_eq!(attempts(400, mismatch.clone(), &signed), 2);
        // With no reasoning to leave out, sending the same thing again gains nothing.
        assert_eq!(attempts(400, mismatch, &sample_request()), 1);
    }

    #[test]
    fn reasoning_from_another_provider_is_not_resent() {
        let reply = Message::assistant(Some("ok".into()), vec![]).with_reasoning(Some(Reasoning {
            format: ReasoningFormat::Anthropic,
            text: Some("t".into()),
            blocks: vec![json!({"type": "thinking", "thinking": "t", "signature": "s"})],
        }));
        let body = request_body(
            None,
            &ModelRequest {
                messages: vec![reply],
                tools: vec![],
            },
            ReasoningPassback::Details,
        );
        assert!(body["messages"][0].get("reasoning_details").is_none());
    }

    #[test]
    fn effort_goes_where_each_provider_reads_it_and_the_config_wins() {
        let mut s = ProviderSettings::new("openai", ProviderKind::OpenAiCompat, "http://x");
        s.effort = Some(Effort::Xhigh);
        let body = OpenAiCompatible::new("o4", s).request_body(&sample_request());
        assert_eq!(body["reasoning_effort"], "high");

        let mut s = ProviderSettings::new("openrouter", ProviderKind::OpenAiCompat, "http://x");
        s.effort = Some(Effort::Low);
        let body = OpenAiCompatible::new("m", s).request_body(&sample_request());
        assert_eq!(body["reasoning"]["effort"], "low");

        let mut s = ProviderSettings::new("work", ProviderKind::OpenAiCompat, "http://x");
        s.effort = Some(Effort::Low);
        s.extra_body
            .insert("reasoning_effort".into(), json!("medium"));
        let body = OpenAiCompatible::new("m", s).request_body(&sample_request());
        assert_eq!(body["reasoning_effort"], "medium");

        let s = ProviderSettings::new("work", ProviderKind::OpenAiCompat, "http://x");
        let body = OpenAiCompatible::new("m", s).request_body(&sample_request());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn reasoning_content_text_is_parsed() {
        let value = json!({"choices": [{"message": {"content": "hi", "reasoning_content": "deep thought"}}]});
        let reply = parse_response(&value).unwrap();
        assert_eq!(
            reply.message.reasoning.unwrap().text.as_deref(),
            Some("deep thought")
        );
    }

    #[test]
    fn azure_uses_deployment_urls_and_the_api_key_header() {
        let (base, seen) = serve(vec![(200, tool_reply())]);
        let mut s =
            ProviderSettings::new("azure", ProviderKind::AzureOpenai, &base).with_key("az-key");
        s.api_version = Some("2024-10-21".into());
        s.max_output_tokens = Some(500);
        let mut provider = OpenAiCompatible::new("gpt4o-prod", s);
        provider.complete(&sample_request()).unwrap();
        let req = seen.recv().unwrap();
        assert_eq!(
            req.target(),
            "/openai/deployments/gpt4o-prod/chat/completions?api-version=2024-10-21"
        );
        assert_eq!(req.header("api-key"), Some("az-key"));
        assert!(req.header("authorization").is_none());
        assert!(req.body.get("model").is_none());
        assert_eq!(req.body["max_completion_tokens"], 500);
    }

    #[test]
    fn local_servers_get_no_auth_header_and_extra_body_is_merged() {
        let (base, seen) = serve(vec![(200, tool_reply())]);
        let mut s =
            ProviderSettings::new("ollama", ProviderKind::OpenAiCompat, format!("{base}/v1"));
        s.extra_body.insert("temperature".into(), json!(0.1));
        s.max_output_tokens = Some(256);
        s.headers
            .push(("X-Team".into(), HeaderValue::Plain("infra".into())));
        let mut provider = OpenAiCompatible::new("llama3.2", s);
        provider.complete(&sample_request()).unwrap();
        let req = seen.recv().unwrap();
        assert!(req.header("authorization").is_none());
        assert_eq!(req.header("x-team"), Some("infra"));
        assert_eq!(req.body["temperature"], 0.1);
        assert_eq!(req.body["max_tokens"], 256);
    }

    #[test]
    fn http_errors_map_to_retryable_or_not_and_hide_the_key() {
        for (status, retryable) in [
            (401, false),
            (400, false),
            (429, true),
            (500, true),
            (503, true),
        ] {
            let body = r#"{"error":{"message":"nope, key test-key","code":1}}"#.to_string();
            let (base, _seen) = serve(vec![(status, body)]);
            let mut provider = OpenAiCompatible::new("m", settings("openai", &base));
            let error = provider.complete(&sample_request()).unwrap_err();
            match &error {
                ModelError::Http {
                    status: s, body, ..
                } => {
                    assert_eq!(*s, status);
                    assert!(body.starts_with("nope"), "{body}");
                }
                other => panic!("expected an HTTP error, got {other:?}"),
            }
            assert_eq!(error.is_retryable(), retryable, "status {status}");
            assert!(!error.to_string().contains("test-key"), "{error}");
        }
    }

    #[test]
    fn retry_after_headers_reach_the_error() {
        let (base, _seen) = crate::testutil::serve_with_headers(vec![
            (
                429,
                r#"{"error":{"message":"slow"}}"#.into(),
                vec![("Retry-After", "7".into())],
            ),
            (
                503,
                "{}".into(),
                vec![
                    ("retry-after-ms", "1500".into()),
                    ("Retry-After", "9".into()),
                ],
            ),
            (429, "{}".into(), vec![]),
        ]);
        let mut provider = OpenAiCompatible::new("m", settings("openai", &base));
        let first = provider.complete(&sample_request()).unwrap_err();
        assert_eq!(first.retry_after(), Some(std::time::Duration::from_secs(7)));
        let second = provider.complete(&sample_request()).unwrap_err();
        assert_eq!(
            second.retry_after(),
            Some(std::time::Duration::from_millis(1500)),
            "retry-after-ms is more precise and wins"
        );
        let third = provider.complete(&sample_request()).unwrap_err();
        assert_eq!(third.retry_after(), None);
        assert!(third.is_retryable());
    }

    #[test]
    fn error_object_in_a_200_reply_is_a_rejection() {
        let (base, _seen) = serve(vec![(
            200,
            r#"{"error":{"message":"No endpoints found that support tool use"}}"#.into(),
        )]);
        let mut provider = OpenAiCompatible::new("m", settings("openrouter", &base));
        assert_eq!(
            provider.complete(&sample_request()),
            Err(ModelError::Rejected(
                "No endpoints found that support tool use".into()
            ))
        );
    }

    #[test]
    fn unreachable_server_is_a_retryable_transport_error() {
        let mut provider = OpenAiCompatible::new("m", settings("openrouter", &dead_address()));
        let error = provider.complete(&sample_request()).unwrap_err();
        assert!(matches!(error, ModelError::Transport(_)), "{error:?}");
        assert!(error.is_retryable());
        assert!(!error.to_string().contains("test-key"));
    }

    #[test]
    fn debug_output_hides_the_key() {
        let provider = OpenAiCompatible::new("m", settings("openai", "http://localhost"));
        let shown = format!("{provider:?}");
        assert!(!shown.contains("test-key"), "{shown}");
    }

    #[test]
    fn parses_text_content_parts_missing_ids_and_object_arguments() {
        let value = json!({
            "choices": [{
                "message": {
                    "content": [{"type": "text", "text": "first"}, {"type": "text", "text": "second"}],
                    "tool_calls": [
                        {"function": {"name": "finish", "arguments": {"summary": "ok"}}},
                        {"id": "", "function": {"name": "read_file", "arguments": ""}}
                    ]
                }
            }]
        });
        let response = parse_response(&value).unwrap();
        assert_eq!(response.message.text(), "first\nsecond");
        assert_eq!(response.message.tool_calls[0].id, "call_0");
        assert_eq!(
            response.message.tool_calls[0].arguments,
            r#"{"summary":"ok"}"#
        );
        assert_eq!(response.message.tool_calls[1].id, "call_1");
        assert_eq!(response.message.tool_calls[1].arguments, "{}");
        assert!(matches!(
            parse_response(&json!({})),
            Err(ModelError::BadResponse(_))
        ));
    }

    fn streaming(provider: &str, base: &str) -> OpenAiCompatible {
        let mut s = settings(provider, base);
        s.stream = true;
        OpenAiCompatible::new("test/model", s)
    }

    fn chunks(events: &[Value]) -> String {
        let mut out: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        out.push_str("data: [DONE]\n\n");
        out
    }

    #[test]
    fn a_streamed_reply_is_put_back_together_and_shown_as_it_arrives() {
        let stream = chunks(&[
            json!({"choices": [{"index": 0, "delta": {"role": "assistant", "reasoning": "Look ", "reasoning_details": [{"type": "reasoning.text", "text": "Look ", "index": 0}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"reasoning": "first.", "reasoning_details": [{"type": "reasoning.text", "text": "first.", "signature": "sig", "index": 0}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"content": "Reading "}}]}),
            json!({"choices": [{"index": 0, "delta": {"content": "now."}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": ""}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{\"path\":"}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"a\"}"}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 1, "id": "call_2", "function": {"name": "list_dir", "arguments": "{}"}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 50, "completion_tokens": 9, "cost": 0.00002}}),
        ]);
        let (base, seen) = serve(vec![(200, stream)]);
        let mut provider = streaming("openrouter", &base);
        let mut shown = Vec::new();
        let reply = provider
            .complete_live(&sample_request(), &mut |delta| shown.push(delta))
            .unwrap();
        let body = seen.recv().unwrap().body;
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);

        assert_eq!(reply.message.text(), "Reading now.");
        assert_eq!(reply.message.tool_calls.len(), 2);
        assert_eq!(reply.message.tool_calls[0].id, "call_1");
        assert_eq!(reply.message.tool_calls[0].arguments, r#"{"path":"a"}"#);
        assert_eq!(reply.message.tool_calls[1].name, "list_dir");
        let reasoning = reply.message.reasoning.unwrap();
        assert_eq!(reasoning.text.as_deref(), Some("Look first."));
        // OpenRouter's pieces become the one detail it wants back, signature and all.
        assert_eq!(reasoning.blocks.len(), 1);
        assert_eq!(reasoning.blocks[0]["text"], "Look first.");
        assert_eq!(reasoning.blocks[0]["signature"], "sig");
        assert_eq!(reply.finish_reason.as_deref(), Some("tool_calls"));
        let usage = reply.usage.unwrap();
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (50, 9));
        assert_eq!(usage.cost_micros, Some(20));
        assert_eq!(
            shown,
            vec![
                LiveDelta::Thinking("Look ".into()),
                LiveDelta::Thinking("first.".into()),
                LiveDelta::Text("Reading ".into()),
                LiveDelta::Text("now.".into()),
                LiveDelta::ToolStart("read_file".into()),
                LiveDelta::ToolInput("{\"path\":".into()),
                LiveDelta::ToolInput("\"a\"}".into()),
                LiveDelta::ToolStart("list_dir".into()),
                LiveDelta::ToolInput("{}".into()),
            ]
        );
    }

    #[test]
    fn a_server_that_refuses_the_usage_option_or_ignores_streaming_still_answers() {
        let refusal =
            json!({"error": {"message": "Unrecognized request argument supplied: stream_options"}});
        let (base, seen) = serve(vec![(400, refusal.to_string()), (200, tool_reply())]);
        let mut provider = streaming("azure-like", &base);
        let reply = provider.complete(&sample_request()).unwrap();
        assert!(seen.recv().unwrap().body.get("stream_options").is_some());
        let again = seen.recv().unwrap().body;
        assert_eq!(again["stream"], true);
        assert!(again.get("stream_options").is_none());
        // The second server answered with one plain JSON reply, which is read as such.
        assert_eq!(reply.message.tool_calls[0].name, "write_file");
    }

    #[test]
    fn a_broken_or_failed_stream_can_be_tried_again() {
        let cut =
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half\"}}]}\n\n".to_string();
        let upstream = chunks(&[
            json!({"choices": [{"index": 0, "delta": {"content": "x"}}]}),
            json!({"error": {"code": 502, "message": "upstream went away"}}),
        ]);
        let invalid = chunks(&[json!({"error": {"code": 400, "message": "bad request"}})]);
        let (base, _seen) = serve(vec![(200, cut), (200, upstream), (200, invalid)]);
        let mut provider = streaming("openrouter", &base);
        let first = provider.complete(&sample_request()).unwrap_err();
        assert!(matches!(first, ModelError::Transport(_)), "{first:?}");
        assert!(first.is_retryable());
        let second = provider.complete(&sample_request()).unwrap_err();
        assert!(
            matches!(second, ModelError::Http { status: 502, .. }),
            "{second:?}"
        );
        assert!(second.is_retryable());
        let third = provider.complete(&sample_request()).unwrap_err();
        assert!(matches!(third, ModelError::Rejected(_)), "{third:?}");
        assert!(!third.is_retryable());
    }
}
