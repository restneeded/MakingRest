//! The Anthropic Messages API.
//!
//! Differences from the OpenAI style API that matter here:
//!
//! * The system prompt is a top level field, and the conversation must alternate between
//!   user and assistant, so tool results go in user messages and runs of same role
//!   messages are merged.
//! * Tool results and images are content blocks.
//! * With extended thinking on, replies carry `thinking` blocks with signatures (or
//!   `redacted_thinking` blocks). These must come back unchanged in the assistant turn
//!   while tool use is going on, so the whole content array is kept and resent.
//! * Claude 4.6 and later take `thinking: {type: "adaptive"}` and an `effort`, and refuse a
//!   token budget. Earlier models take a budget. `capabilities::Claude` says which.
//! * Prompt caching matches on the start of the request, so the system prompt carries a
//!   cache marker and the request asks for automatic caching of the conversation so far.
//! * Replies stream as server sent events when `stream` is on. The events are put back
//!   together into the same JSON a plain request returns, so one parser reads both.

use crate::capabilities::{automatic_bound, raised_output_limit};
use crate::http::{HeaderValue, Http, Secret, arguments_object, merge_extra};
use crate::media::parse_data_url;
use crate::registry::ProviderSettings;
use crate::{
    AutomaticOutput, Capabilities, Claude, ClaudeThinking, ContentPart, Effort, LiveDelta, Message,
    ModelError, ModelProvider, ModelRequest, ModelResponse, Reasoning, ReasoningFormat, Role,
    ToolCall, Usage, claude_limit_refused, refused, thinking_mismatch, tool_choice_refused,
};
use serde_json::{Map, Value, json};

pub const API_VERSION: &str = "2023-06-01";

/// The smallest thinking budget the API takes.
const LEAST_THINKING: u32 = 1024;

#[derive(Debug)]
pub struct Anthropic {
    label: String,
    model: String,
    url: String,
    http: Http,
    extra_body: Map<String, Value>,
    thinking: ClaudeThinking,
    thinking_budget: Option<u32>,
    effort: Option<Effort>,
    /// The API's own reply limit for this model, when MakingRest knows it.
    output_limit: Option<u32>,
    /// Whether the config file sets the reply limit, which is then never raised.
    limit_configured: bool,
    /// The reply limit asked for after a reply was cut off.
    raised: Option<u32>,
    /// Ask for the least thinking in place of the configured amount.
    think_less: bool,
    /// Whether the model takes `output_config.effort`.
    takes_effort: bool,
    /// The limits the harness asked for, before the config has its say.
    automatic: AutomaticOutput,
    /// The server refused the automatic reply limit, or the automatic effort.
    automatic_bound_refused: bool,
    automatic_effort_refused: bool,
    stream: bool,
    prompt_cache: bool,
    capabilities: Capabilities,
    /// Send `tool_choice: {type: "any"}` when tools are on offer and thinking is off.
    require_tool: bool,
}

impl Anthropic {
    pub fn new(model: impl Into<String>, settings: ProviderSettings) -> Self {
        let model = model.into();
        let base = settings.base_url.trim_end_matches("/v1");
        let mut headers = vec![(
            "anthropic-version".to_string(),
            HeaderValue::Plain(API_VERSION.into()),
        )];
        if let Some(key) = &settings.api_key {
            headers.push((
                "x-api-key".to_string(),
                HeaderValue::Secret(Secret::new(key.expose())),
            ));
        }
        headers.extend(settings.headers);
        let mut capabilities = settings.capabilities;
        if let Some(limit) = settings.max_output_tokens {
            capabilities.max_output_tokens = limit;
        }
        let claude = Claude::parse(&model);
        Self {
            label: format!("{}:{model}", settings.provider),
            url: format!("{base}/v1/messages"),
            thinking: claude.thinking(),
            output_limit: claude.output_limit(),
            limit_configured: settings.max_output_tokens.is_some()
                || settings.extra_body.contains_key("max_tokens"),
            raised: None,
            think_less: false,
            takes_effort: claude.takes_effort(),
            automatic: AutomaticOutput::default(),
            automatic_bound_refused: false,
            automatic_effort_refused: false,
            model,
            http: Http::new(settings.timeout, headers).with_secret(settings.api_key.as_ref()),
            extra_body: settings.extra_body,
            thinking_budget: settings.thinking_budget,
            effort: settings.effort,
            stream: settings.stream,
            prompt_cache: settings.prompt_cache,
            capabilities,
            require_tool: false,
        }
    }

    /// The thinking budget the config puts into the request.
    fn configured_budget(&self) -> Option<u32> {
        match self.extra_body.get("thinking") {
            Some(thinking) => thinking["budget_tokens"]
                .as_u64()
                .and_then(|budget| u32::try_from(budget).ok()),
            None if matches!(self.thinking, ClaudeThinking::Adaptive { .. }) => None,
            None => self.thinking_budget,
        }
    }

    /// The automatic limits that go into the next request. The config wins over each.
    fn automatic(&self) -> AutomaticOutput {
        let effort_configured = self.effort.is_some()
            || self.thinking_budget.is_some()
            || self.extra_body.contains_key("thinking")
            || self
                .extra_body
                .get("output_config")
                .is_some_and(|config| !config.is_object() || config.get("effort").is_some());
        AutomaticOutput {
            max_output_tokens: self
                .automatic
                .max_output_tokens
                .filter(|_| !self.limit_configured && !self.automatic_bound_refused)
                .map(|bound| automatic_bound(bound, self.configured_budget(), self.output_limit)),
            low_reasoning: self.automatic.low_reasoning
                && self.takes_effort
                && self.capabilities.reasoning
                && !effort_configured
                && !self.automatic_effort_refused,
        }
    }

    pub fn request_body(&self, request: &ModelRequest) -> Value {
        let automatic = self.automatic();
        let mut system = Vec::new();
        let mut turns: Vec<(&'static str, Vec<Value>)> = Vec::new();
        for message in &request.messages {
            let (role, blocks) = match message.role {
                Role::System => {
                    system.push(message.text());
                    continue;
                }
                Role::User => ("user", user_blocks(&message.content)),
                Role::Tool => {
                    let mut block = json!({
                        "type": "tool_result",
                        "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                        "content": message.text(),
                    });
                    if message.is_error {
                        block["is_error"] = json!(true);
                    }
                    ("user", vec![block])
                }
                Role::Assistant => ("assistant", assistant_blocks(message)),
            };
            match turns.last_mut() {
                Some((last, existing)) if *last == role => existing.extend(blocks),
                _ => turns.push((role, blocks)),
            }
        }
        let messages: Vec<Value> = turns
            .into_iter()
            .map(|(role, content)| json!({ "role": role, "content": content }))
            .collect();

        let mut max_tokens = automatic
            .max_output_tokens
            .or(self.raised)
            .unwrap_or(self.capabilities.max_output_tokens);
        let mut body = json!({ "model": self.model, "messages": messages });
        if !system.is_empty() {
            let mut block = json!({ "type": "text", "text": system.join("\n\n") });
            if self.prompt_cache {
                // The tools and system prompt never change during a run, so they get a
                // marker of their own that later turns always read back.
                block["cache_control"] = json!({ "type": "ephemeral" });
            }
            body["system"] = json!([block]);
        }
        if self.prompt_cache {
            // Automatic caching moves a second marker to the end of each request, so every
            // turn reads the conversation before it from the cache.
            body["cache_control"] = json!({ "type": "ephemeral" });
        }
        match self.thinking {
            ClaudeThinking::Adaptive { summarize } => {
                body["thinking"] = if summarize {
                    // Without this the reasoning comes back empty, and the run view has
                    // nothing to show of what the model was thinking.
                    json!({ "type": "adaptive", "display": "summarized" })
                } else {
                    json!({ "type": "adaptive" })
                };
                if let Some(mut effort) = self.effort {
                    if self.think_less {
                        effort = Effort::Low;
                    }
                    body["output_config"] = json!({ "effort": effort.as_str() });
                }
            }
            ClaudeThinking::Budget | ClaudeThinking::None => {
                if let Some(mut budget) = self.thinking_budget {
                    if self.think_less {
                        budget = budget.min(LEAST_THINKING);
                    }
                    // The budget counts against max_tokens, so leave room for the visible
                    // reply, within what the model allows.
                    // An automatic limit already counts it.
                    let wanted = match automatic.max_output_tokens {
                        Some(total) => automatic_bound(total, Some(budget), None),
                        None => max_tokens.saturating_add(budget),
                    };
                    max_tokens = self.output_limit.map_or(wanted, |limit| wanted.min(limit));
                    // When the model's limit cut the total, the budget gives way so the
                    // reply keeps some room. The API needs the budget under max_tokens.
                    let budget = if max_tokens < wanted {
                        budget.min(max_tokens.saturating_sub(4096)).max(1024)
                    } else {
                        budget
                    };
                    body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
                }
            }
        }
        if let Some(limit) = self.output_limit {
            max_tokens = max_tokens.min(limit);
        }
        body["max_tokens"] = json!(max_tokens);
        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.parameters }))
                .collect();
            body["tools"] = Value::Array(tools);
            // The API refuses a forced tool choice while extended thinking is on.
            if self.require_tool && body.get("thinking").is_none() {
                body["tool_choice"] = json!({ "type": "any" });
            }
        }
        merge_extra(&mut body, &self.extra_body);
        if automatic.low_reasoning {
            // Next to whatever else the config has in `output_config`.
            body["output_config"]["effort"] = json!(Effort::Low.as_str());
        }
        body
    }
}

fn user_blocks(parts: &[ContentPart]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => json!({ "type": "text", "text": text }),
            ContentPart::ImageUrl(url) => match parse_data_url(url) {
                Some(image) => json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": image.mime, "data": image.base64 },
                }),
                None => json!({ "type": "image", "source": { "type": "url", "url": url } }),
            },
        })
        .collect()
}

fn assistant_blocks(message: &Message) -> Vec<Value> {
    if let Some(reasoning) = &message.reasoning
        && reasoning.format == ReasoningFormat::Anthropic
        && !reasoning.blocks.is_empty()
    {
        return reasoning.blocks.clone();
    }
    let mut blocks = Vec::new();
    let text = message.text();
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for call in &message.tool_calls {
        blocks.push(json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.name,
            "input": arguments_object(&call.arguments),
        }));
    }
    if blocks.is_empty() {
        // The API refuses an assistant turn with no content.
        blocks.push(json!({ "type": "text", "text": "(no reply)" }));
    }
    blocks
}

impl ModelProvider for Anthropic {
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

    /// Only up to a limit MakingRest knows, since the API refuses more. A reply that long
    /// needs streaming.
    fn raise_output_limit(&mut self, reply: &ModelResponse) -> Option<u32> {
        // An automatic bound stays where it was put.
        let bounded = self.automatic().max_output_tokens.is_some();
        if self.limit_configured || bounded || !self.stream {
            return None;
        }
        let used = reply.usage.map_or(0, |u| u.completion_tokens);
        let asked = self.raised.unwrap_or(self.capabilities.max_output_tokens);
        let limit = raised_output_limit(Some(self.output_limit?), Some(asked), used)?;
        self.raised = Some(limit);
        Some(limit)
    }

    fn think_less(&mut self, on: bool) -> bool {
        self.think_less = on
            && match self.thinking {
                ClaudeThinking::Adaptive { .. } => self.effort.is_some_and(|e| e != Effort::Low),
                ClaudeThinking::Budget | ClaudeThinking::None => {
                    self.thinking_budget.is_some_and(|b| b > LEAST_THINKING)
                }
            };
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
        let mut without_tool_choice = false;
        let mut without_thinking = false;
        // Every arm that goes again turns off what it matched on, so each runs once.
        let reply = loop {
            let mut body = self.request_body(request);
            if self.stream {
                body["stream"] = json!(true);
            }
            if without_tool_choice && let Some(map) = body.as_object_mut() {
                map.remove("tool_choice");
            }
            if without_thinking {
                strip_thinking(&mut body);
            }
            match self.send(&body, live) {
                Err(error) if body.get("tool_choice").is_some() && tool_choice_refused(&error) => {
                    self.require_tool = false;
                    without_tool_choice = true;
                }
                // The reasoning sent back no longer matches the conversation, because an
                // earlier message changed or another model wrote it. The API takes the
                // history without it, so try once more that way.
                Err(error) if !without_thinking && thinking_mismatch(&error) => {
                    without_thinking = true;
                }
                // The server does not take the automatic effort or limit. Go on with what
                // is sent without them.
                Err(error)
                    if self.automatic().low_reasoning
                        && (refused(&error, "effort") || refused(&error, "output_config")) =>
                {
                    self.automatic_effort_refused = true;
                }
                Err(error)
                    if self.automatic().max_output_tokens.is_some()
                        && claude_limit_refused(&error) =>
                {
                    self.automatic_bound_refused = true;
                }
                other => break other?,
            }
        };
        parse_response(&reply).map_err(|e| match e {
            ModelError::Rejected(m) => ModelError::Rejected(self.http.scrub(&m)),
            other => other,
        })
    }
}

impl Anthropic {
    fn send(&self, body: &Value, live: &mut dyn FnMut(LiveDelta)) -> Result<Value, ModelError> {
        if body.get("stream") == Some(&json!(true)) {
            let mut message = StreamedMessage::default();
            let plain = self.http.post_stream(&self.url, body, &mut |event, data| {
                message.add(event, data, live)
            })?;
            match plain {
                Some(reply) => Ok(reply),
                None => message.finish(),
            }
        } else {
            self.http.post_json(&self.url, body)
        }
    }
}

/// Removes every thinking block from the history. Each turn keeps its text and tool calls.
fn strip_thinking(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        content.retain(|block| {
            !matches!(
                block["type"].as_str(),
                Some("thinking" | "redacted_thinking")
            )
        });
        if content.is_empty() {
            content.push(json!({ "type": "text", "text": "(no reply)" }));
        }
    }
}

/// A streamed reply put back together into the JSON a plain request returns.
#[derive(Default)]
struct StreamedMessage {
    message: Option<Value>,
    blocks: Vec<Value>,
    /// The raw JSON text of each tool call's input, by block index.
    inputs: Vec<String>,
    stopped: bool,
}

impl StreamedMessage {
    fn add(
        &mut self,
        event: &str,
        data: Value,
        live: &mut dyn FnMut(LiveDelta),
    ) -> Result<(), ModelError> {
        let kind = data.get("type").and_then(Value::as_str).unwrap_or(event);
        match kind {
            "message_start" => self.message = data.get("message").cloned(),
            "content_block_start" => {
                let index = block_index(&data);
                let block = data.get("content_block").cloned().unwrap_or(Value::Null);
                if block["type"] == "tool_use"
                    && let Some(name) = block["name"].as_str()
                {
                    live(LiveDelta::ToolStart(name.to_string()));
                }
                if self.blocks.len() <= index {
                    self.blocks.resize(index + 1, Value::Null);
                    self.inputs.resize(index + 1, String::new());
                }
                self.blocks[index] = block;
            }
            "content_block_delta" => {
                let index = block_index(&data);
                let delta = &data["delta"];
                let Some(block) = self.blocks.get_mut(index) else {
                    return Ok(());
                };
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        let piece = delta["text"].as_str().unwrap_or_default();
                        append(block, "text", piece);
                        live(LiveDelta::Text(piece.to_string()));
                    }
                    Some("thinking_delta") => {
                        let piece = delta["thinking"].as_str().unwrap_or_default();
                        append(block, "thinking", piece);
                        live(LiveDelta::Thinking(piece.to_string()));
                    }
                    Some("signature_delta") => {
                        append(
                            block,
                            "signature",
                            delta["signature"].as_str().unwrap_or_default(),
                        );
                    }
                    Some("input_json_delta") => {
                        let piece = delta["partial_json"].as_str().unwrap_or_default();
                        self.inputs[index].push_str(piece);
                        live(LiveDelta::ToolInput(piece.to_string()));
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = block_index(&data);
                if let Some(block) = self.blocks.get_mut(index)
                    && block["type"] == "tool_use"
                    && !self.inputs[index].trim().is_empty()
                {
                    block["input"] = serde_json::from_str(&self.inputs[index]).map_err(|e| {
                        ModelError::BadResponse(format!("tool input is not JSON ({e})"))
                    })?;
                }
            }
            "message_delta" => {
                let message = self.message.get_or_insert_with(|| json!({}));
                if let Some(reason) = data["delta"].get("stop_reason") {
                    message["stop_reason"] = reason.clone();
                }
                if let Some(Value::Object(usage)) = data.get("usage") {
                    for (key, value) in usage {
                        if !value.is_null() {
                            message["usage"][key] = value.clone();
                        }
                    }
                }
            }
            "message_stop" => self.stopped = true,
            "error" => {
                let error = &data["error"];
                let message = error["message"].as_str().unwrap_or("no message given");
                // An error in the middle of a stream has no HTTP status of its own. Give
                // the ones that mean "try again" the status they would have had.
                let status = match error["type"].as_str() {
                    Some("overloaded_error") => 529,
                    Some("rate_limit_error") => 429,
                    Some("api_error") => 500,
                    _ => return Err(ModelError::Rejected(message.to_string())),
                };
                return Err(ModelError::Http {
                    status,
                    body: message.to_string(),
                    retry_after: None,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Value, ModelError> {
        if !self.stopped {
            return Err(ModelError::Transport(
                "the reply stream ended before the reply was complete".into(),
            ));
        }
        let mut message = self.message.unwrap_or_else(|| json!({}));
        message["content"] =
            Value::Array(self.blocks.into_iter().filter(|b| !b.is_null()).collect());
        Ok(message)
    }
}

fn block_index(data: &Value) -> usize {
    data["index"]
        .as_u64()
        .and_then(|i| usize::try_from(i).ok())
        .unwrap_or(0)
}

fn append(block: &mut Value, key: &str, piece: &str) {
    let mut text = block[key].as_str().unwrap_or_default().to_string();
    text.push_str(piece);
    block[key] = json!(text);
}

pub fn parse_response(value: &Value) -> Result<ModelResponse, ModelError> {
    if value.get("type").and_then(Value::as_str) == Some("error") {
        let message = value["error"]["message"]
            .as_str()
            .unwrap_or("no message given");
        return Err(ModelError::Rejected(message.to_string()));
    }
    let content = value
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| ModelError::BadResponse("response has no content".into()))?;

    let mut texts = Vec::new();
    let mut thoughts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut has_thinking = false;
    for block in content {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    texts.push(t.to_string());
                }
            }
            Some("thinking") => {
                has_thinking = true;
                if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                    thoughts.push(t.to_string());
                }
            }
            Some("redacted_thinking") => has_thinking = true,
            Some("tool_use") => {
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ModelError::BadResponse("tool_use block has no name".into()))?;
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("toolu_{}", tool_calls.len()));
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(ToolCall {
                    id,
                    name: name.to_string(),
                    arguments: input.to_string(),
                });
            }
            _ => {}
        }
    }

    let reasoning = has_thinking.then(|| Reasoning {
        format: ReasoningFormat::Anthropic,
        text: (!thoughts.is_empty()).then(|| thoughts.join("\n")),
        blocks: content.clone(),
    });
    let text = texts.join("\n");
    let usage = value.get("usage").map(|u| {
        let count = |key: &str| u.get(key).and_then(Value::as_u64).unwrap_or(0);
        let cached = count("cache_read_input_tokens");
        Usage {
            // Anthropic reports cached input apart from `input_tokens`.
            prompt_tokens: count("input_tokens") + cached + count("cache_creation_input_tokens"),
            completion_tokens: count("output_tokens"),
            cached_tokens: cached,
            cost_micros: None,
        }
    });
    Ok(ModelResponse {
        message: Message::assistant((!text.is_empty()).then_some(text), tool_calls)
            .with_reasoning(reasoning),
        finish_reason: value
            .get("stop_reason")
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

    fn provider(base: &str) -> Anthropic {
        let mut s =
            ProviderSettings::new("anthropic", ProviderKind::Anthropic, base).with_key("ant-key");
        s.capabilities.max_output_tokens = 1000;
        Anthropic::new("claude-test", s)
    }

    fn request() -> ModelRequest {
        ModelRequest {
            messages: vec![
                Message::system("be brief"),
                Message::user_with_images("look", vec!["data:image/jpeg;base64,/9j/AA==".into()]),
                Message::assistant(
                    Some("Reading both.".into()),
                    vec![
                        ToolCall {
                            id: "t1".into(),
                            name: "read_file".into(),
                            arguments: r#"{"path":"a"}"#.into(),
                        },
                        ToolCall {
                            id: "t2".into(),
                            name: "read_file".into(),
                            arguments: r#"{"path":"b"}"#.into(),
                        },
                    ],
                ),
                Message::tool_result("t1", "A"),
                Message::tool_result("t2", "B"),
                Message::user("keep going"),
            ],
            tools: vec![ToolSpec {
                name: "read_file".into(),
                description: "Read".into(),
                parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}, "additionalProperties": false}),
            }],
        }
    }

    #[test]
    fn builds_alternating_turns_with_tool_results_and_images() {
        let reply = json!({
            "type": "message",
            "content": [
                {"type": "text", "text": "Writing."},
                {"type": "tool_use", "id": "toolu_9", "name": "write_file", "input": {"path": "x", "content": "y"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 50, "output_tokens": 9}
        })
        .to_string();
        let (base, seen) = serve(vec![(200, reply)]);
        let mut p = provider(&base);
        let response = p.complete(&request()).unwrap();
        let req = seen.recv().unwrap();

        assert!(req.request_line.starts_with("POST /v1/messages "));
        assert_eq!(req.header("x-api-key"), Some("ant-key"));
        assert_eq!(req.header("anthropic-version"), Some(API_VERSION));
        let body = &req.body;
        assert_eq!(body["system"][0]["text"], "be brief");
        assert!(body["system"][0].get("cache_control").is_none());
        assert!(body.get("cache_control").is_none());
        assert!(body.get("thinking").is_none());
        assert!(body.get("stream").is_none());
        assert_eq!(body["max_tokens"], 1000);
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"][1]["type"], "image");
        assert_eq!(
            messages[0]["content"][1]["source"]["media_type"],
            "image/jpeg"
        );
        assert_eq!(messages[0]["content"][1]["source"]["data"], "/9j/AA==");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[1]["content"][1]["input"]["path"], "a");
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "t1");
        assert_eq!(messages[2]["content"][1]["tool_use_id"], "t2");
        assert_eq!(messages[2]["content"][2]["text"], "keep going");

        assert_eq!(response.message.text(), "Writing.");
        assert_eq!(response.message.tool_calls[0].id, "toolu_9");
        assert_eq!(
            response.message.tool_calls[0].arguments,
            r#"{"content":"y","path":"x"}"#
        );
        assert_eq!(response.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(response.usage.unwrap().prompt_tokens, 50);
        assert!(response.message.reasoning.is_none());
        assert_eq!(p.name(), "anthropic:claude-test");
    }

    #[test]
    fn thinking_blocks_with_signatures_are_sent_back_unchanged() {
        let content = json!([
            {"type": "thinking", "thinking": "Need to read a.", "signature": "sig-abc"},
            {"type": "redacted_thinking", "data": "enc-xyz"},
            {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "a"}}
        ]);
        let first =
            json!({"type": "message", "content": content, "stop_reason": "tool_use"}).to_string();
        let second = json!({"type": "message", "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn"}).to_string();
        let (base, seen) = serve(vec![(200, first), (200, second)]);
        let mut s =
            ProviderSettings::new("anthropic", ProviderKind::Anthropic, &base).with_key("k");
        s.thinking_budget = Some(2048);
        s.capabilities.max_output_tokens = 1000;
        let mut p = Anthropic::new("claude-test", s);

        let mut req = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        let reply = p.complete(&req).unwrap();
        let reasoning = reply.message.reasoning.clone().unwrap();
        assert_eq!(reasoning.format, ReasoningFormat::Anthropic);
        assert_eq!(reasoning.text.as_deref(), Some("Need to read a."));
        assert_eq!(reply.message.tool_calls[0].id, "toolu_1");

        req.messages.push(reply.message);
        req.messages.push(Message::tool_result("toolu_1", "A"));
        p.complete(&req).unwrap();
        let first_req = seen.recv().unwrap();
        assert_eq!(first_req.body["thinking"]["budget_tokens"], 2048);
        assert_eq!(first_req.body["max_tokens"], 3048);
        let resent = seen.recv().unwrap();
        assert_eq!(resent.body["messages"][1]["role"], "assistant");
        assert_eq!(resent.body["messages"][1]["content"], content);
    }

    fn current(model: &str, base: &str) -> Anthropic {
        let config = crate::config::Config::parse(
            "[providers.anthropic]\nkind = \"anthropic\"\nbase_url = \"https://api.anthropic.com\"\napi_key_env = \"ANTHROPIC_API_KEY\"\n",
        )
        .unwrap();
        let settings = crate::registry::resolve(
            &format!("anthropic:{model}"),
            &config,
            &|name| (name == "ANTHROPIC_API_KEY").then(|| "k".to_string()),
            &crate::registry::Overrides::default(),
        )
        .unwrap()
        .settings;
        let mut settings = settings;
        settings.base_url = base.to_string();
        Anthropic::new(model, settings)
    }

    #[test]
    fn current_models_get_adaptive_thinking_effort_caching_and_error_flags() {
        let mut p = current("claude-opus-5-5", "http://unused");
        p.thinking_budget = Some(8000);
        p.effort = Some(Effort::Xhigh);
        let mut req = request();
        req.messages[3] = Message::tool_error("t1", "no such file");
        let body = p.request_body(&req);
        assert_eq!(
            body["thinking"],
            json!({"type": "adaptive", "display": "summarized"})
        );
        assert_eq!(body["output_config"]["effort"], "xhigh");
        // A budget is refused by these models, so it is not sent.
        assert!(body["thinking"].get("budget_tokens").is_none());
        assert_eq!(body["max_tokens"], 64_000);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["cache_control"]["type"], "ephemeral");
        let results = &body["messages"][2]["content"];
        assert_eq!(results[0]["is_error"], true);
        assert!(results[1].get("is_error").is_none());
        assert!(p.stream);
    }

    #[test]
    fn opus_4_6_thinks_adaptively_without_asking_for_a_summary() {
        let body = current("claude-opus-4-6", "http://unused").request_body(&request());
        assert_eq!(body["thinking"], json!({"type": "adaptive"}));
        assert!(body.get("output_config").is_none());
    }

    #[test]
    fn a_cut_off_reply_raises_the_limit_within_what_the_model_allows() {
        let cut_off = |used: u64| ModelResponse {
            message: Message::assistant(None, vec![]),
            finish_reason: Some("max_tokens".into()),
            usage: Some(Usage {
                completion_tokens: used,
                ..Usage::default()
            }),
        };
        let mut p = current("claude-opus-4-6", "http://unused");
        p.stream = true;
        p.effort = Some(Effort::Max);
        assert_eq!(p.request_body(&request())["max_tokens"], 64_000);
        assert_eq!(p.raise_output_limit(&cut_off(64_000)), Some(128_000));
        assert!(p.think_less(true));
        let body = p.request_body(&request());
        assert_eq!(body["max_tokens"], 128_000);
        assert_eq!(body["output_config"]["effort"], "low");
        p.think_less(false);
        assert_eq!(p.request_body(&request())["output_config"]["effort"], "max");
        assert_eq!(p.raise_output_limit(&cut_off(128_000)), None);

        // Already at its limit, set in the config file, or a limit nobody knows.
        let mut full = current("claude-3-5-haiku-20241022", "http://unused");
        full.stream = true;
        assert_eq!(full.raise_output_limit(&cut_off(8_192)), None);
        let mut set = current("claude-opus-4-6", "http://unused");
        set.stream = true;
        set.limit_configured = true;
        assert_eq!(set.raise_output_limit(&cut_off(64_000)), None);
        let mut unknown = provider("http://unused");
        unknown.stream = true;
        unknown.output_limit = None;
        assert_eq!(unknown.raise_output_limit(&cut_off(1_000)), None);
    }

    #[test]
    fn a_thinking_budget_stays_inside_the_model_limit() {
        let mut p = current("claude-sonnet-4-5", "http://unused");
        p.thinking_budget = Some(8000);
        let body = p.request_body(&request());
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 8000);
        assert_eq!(body["max_tokens"], 64_000);
        // An old model without a budget gets no thinking field at all.
        let plain = current("claude-3-5-haiku-20241022", "http://unused").request_body(&request());
        assert!(plain.get("thinking").is_none());
        assert_eq!(plain["max_tokens"], 8_192);
    }

    fn sse(events: &[Value]) -> String {
        let mut out = String::new();
        for event in events {
            let name = event["type"].as_str().unwrap();
            out.push_str(&format!("event: {name}\ndata: {event}\n\n"));
        }
        out
    }

    #[test]
    fn a_streamed_reply_is_put_back_together_and_shown_as_it_arrives() {
        let stream = sse(&[
            json!({"type": "message_start", "message": {"type": "message", "role": "assistant", "content": [], "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Read a "}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "first."}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-1"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "ping"}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Reading."}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"path\":"}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"a\"}"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "content_block_start", "index": 3, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "list_dir", "input": {}}}),
            json!({"type": "content_block_stop", "index": 3}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 42}}),
            json!({"type": "message_stop"}),
        ]);
        let (base, seen) = serve(vec![(200, stream)]);
        let mut p = current("claude-opus-5-5", &base);
        let mut shown = Vec::new();
        let reply = p
            .complete_live(&request(), &mut |delta| shown.push(delta))
            .unwrap();
        assert_eq!(seen.recv().unwrap().body["stream"], true);

        assert_eq!(reply.message.text(), "Reading.");
        assert_eq!(reply.message.tool_calls.len(), 2);
        assert_eq!(reply.message.tool_calls[0].arguments, r#"{"path":"a"}"#);
        assert_eq!(reply.message.tool_calls[1].arguments, "{}");
        let reasoning = reply.message.reasoning.unwrap();
        assert_eq!(reasoning.text.as_deref(), Some("Read a first."));
        // The thinking block goes back with its signature, as the API needs.
        assert_eq!(reasoning.blocks[0]["signature"], "sig-1");
        assert_eq!(reasoning.blocks[2]["input"]["path"], "a");
        assert_eq!(reply.finish_reason.as_deref(), Some("tool_use"));
        let usage = reply.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.cached_tokens, 90);
        assert_eq!(usage.completion_tokens, 42);
        assert_eq!(
            shown,
            vec![
                LiveDelta::Thinking("Read a ".into()),
                LiveDelta::Thinking("first.".into()),
                LiveDelta::Text("Reading.".into()),
                LiveDelta::ToolStart("read_file".into()),
                LiveDelta::ToolInput("{\"path\":".into()),
                LiveDelta::ToolInput("\"a\"}".into()),
                LiveDelta::ToolStart("list_dir".into()),
            ]
        );
    }

    #[test]
    fn a_broken_or_overloaded_stream_can_be_tried_again() {
        let cut = sse(&[
            json!({"type": "message_start", "message": {"type": "message", "content": []}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ]);
        let overloaded = sse(&[
            json!({"type": "message_start", "message": {"type": "message", "content": []}}),
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ]);
        let invalid = sse(&[
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": "bad"}}),
        ]);
        let (base, _seen) = serve(vec![(200, cut), (200, overloaded), (200, invalid)]);
        let mut p = current("claude-sonnet-5-5", &base);
        let first = p.complete(&request()).unwrap_err();
        assert!(matches!(first, ModelError::Transport(_)), "{first:?}");
        assert!(first.is_retryable());
        let second = p.complete(&request()).unwrap_err();
        assert!(
            matches!(second, ModelError::Http { status: 529, .. }),
            "{second:?}"
        );
        assert!(second.is_retryable());
        let third = p.complete(&request()).unwrap_err();
        assert!(!third.is_retryable(), "{third:?}");
    }

    #[test]
    fn reasoning_the_api_will_not_take_back_is_stripped_and_tried_once_more() {
        let content = json!([
            {"type": "thinking", "thinking": "Need a.", "signature": "sig-abc"},
            {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "a"}}
        ]);
        let mismatch = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}}"#;
        let done = json!({"type": "message", "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"}).to_string();
        let (base, seen) = serve(vec![(400, mismatch.to_string()), (200, done)]);
        let mut p = provider(&base);
        let req = ModelRequest {
            messages: vec![
                Message::user("go"),
                Message::assistant(
                    None,
                    vec![ToolCall {
                        id: "toolu_1".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"a"}"#.into(),
                    }],
                )
                .with_reasoning(Some(Reasoning {
                    format: ReasoningFormat::Anthropic,
                    text: Some("Need a.".into()),
                    blocks: content.as_array().unwrap().clone(),
                })),
                Message::tool_result("toolu_1", "A"),
            ],
            tools: vec![],
        };
        assert_eq!(p.complete(&req).unwrap().message.text(), "ok");
        let first = seen.recv().unwrap();
        assert_eq!(first.body["messages"][1]["content"][0]["type"], "thinking");
        let second = seen.recv().unwrap();
        let resent = second.body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(resent.len(), 1);
        assert_eq!(resent[0]["type"], "tool_use");

        // Any other 400 is not retried.
        let (base, seen) = serve(vec![(
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad tools"}}"#
                .into(),
        )]);
        assert!(provider(&base).complete(&req).is_err());
        seen.recv().unwrap();
        assert!(seen.try_recv().is_err());
    }

    #[test]
    fn errors_map_and_hide_the_key() {
        for (status, retryable) in [(401, false), (429, true), (500, true), (529, true)] {
            let body = r#"{"type":"error","error":{"type":"x","message":"problem with ant-key"}}"#
                .to_string();
            let (base, _seen) = serve(vec![(status, body)]);
            let error = provider(&base).complete(&request()).unwrap_err();
            assert!(
                matches!(error, ModelError::Http { status: s, .. } if s == status),
                "{error:?}"
            );
            assert_eq!(error.is_retryable(), retryable);
            assert!(!error.to_string().contains("ant-key"), "{error}");
        }
        let transport = provider(&dead_address()).complete(&request()).unwrap_err();
        assert!(transport.is_retryable());
    }

    #[test]
    fn retry_after_header_reaches_the_error() {
        let (base, _seen) = crate::testutil::serve_with_headers(vec![(
            429,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow"}}"#.into(),
            vec![("retry-after", "3".into())],
        )]);
        let error = provider(&base).complete(&request()).unwrap_err();
        assert_eq!(error.retry_after(), Some(std::time::Duration::from_secs(3)));
    }

    #[test]
    fn https_images_use_url_sources_and_empty_turns_get_placeholder_text() {
        let blocks = user_blocks(&[ContentPart::ImageUrl("https://example.com/a.png".into())]);
        assert_eq!(blocks[0]["source"]["type"], "url");
        let empty = assistant_blocks(&Message::assistant(None, vec![]));
        assert_eq!(empty[0]["type"], "text");
    }

    #[test]
    fn base_url_with_v1_is_not_doubled() {
        let p = Anthropic::new(
            "m",
            ProviderSettings::new(
                "anthropic",
                ProviderKind::Anthropic,
                "https://api.anthropic.com/v1",
            ),
        );
        assert_eq!(p.url, "https://api.anthropic.com/v1/messages");
    }

    const AUTOMATIC: AutomaticOutput = AutomaticOutput {
        max_output_tokens: Some(16_000),
        low_reasoning: true,
    };

    fn claude(model: &str, base: &str, change: impl FnOnce(&mut ProviderSettings)) -> Anthropic {
        let mut s =
            ProviderSettings::new("anthropic", ProviderKind::Anthropic, base).with_key("ant-key");
        s.capabilities.reasoning = true;
        s.capabilities.max_output_tokens = 32_000;
        change(&mut s);
        Anthropic::new(model, s)
    }

    fn refusal(message: &str) -> (u16, String) {
        (
            400,
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
                .to_string(),
        )
    }

    fn finished(stop: &str) -> (u16, String) {
        (
            200,
            json!({"type": "message", "content": [{"type": "text", "text": "done"}], "stop_reason": stop,
                "usage": {"input_tokens": 5, "output_tokens": 16_000}})
            .to_string(),
        )
    }

    #[test]
    fn automatic_controls_are_sent_and_leave_nothing_behind() {
        let (base, seen) = serve(vec![finished("end_turn")]);
        let mut p = claude("claude-opus-5-6", &base, |_| {});
        let before = p.request_body(&request()).to_string();
        assert_eq!(p.automatic_output(AUTOMATIC), AUTOMATIC);
        p.complete(&request()).unwrap();
        let body = seen.recv().unwrap().body;
        assert_eq!(body["max_tokens"], 16_000);
        assert_eq!(body["output_config"], json!({ "effort": "low" }));
        assert_eq!(body["thinking"]["type"], "adaptive");

        p.automatic_output(AutomaticOutput::default());
        assert_eq!(p.request_body(&request()).to_string(), before);
    }

    #[test]
    fn low_effort_goes_only_to_models_that_take_it() {
        for (model, takes) in [
            ("claude-opus-5-6", true),
            ("claude-opus-4-5", true),
            ("claude-sonnet-4-5", false),
            ("claude-test", false),
        ] {
            let mut p = claude(model, "http://unused", |_| {});
            let applied = p.automatic_output(AUTOMATIC);
            assert_eq!(applied.low_reasoning, takes, "{model}");
            assert_eq!(applied.max_output_tokens, Some(16_000), "{model}");
            let body = p.request_body(&request());
            assert_eq!(body.get("output_config").is_some(), takes, "{model}");
            assert_eq!(body["max_tokens"], 16_000, "{model}");
        }
        let mut p = claude("claude-opus-4-5", "http://unused", |_| {});
        let limit = p.output_limit;
        assert!(limit.is_some());
        let applied = p.automatic_output(AutomaticOutput {
            max_output_tokens: Some(1_000_000),
            ..AUTOMATIC
        });
        assert_eq!(applied.max_output_tokens, limit, "the model's own limit");
    }

    #[test]
    fn configured_settings_win_over_automatic_ones_field_by_field() {
        type Configure = fn(&mut ProviderSettings);
        // What the config sets, then the limit and the effort sent.
        let cases: [(&str, Configure, u32, Value); 6] = [
            (
                "limit",
                |s| s.max_output_tokens = Some(50_000),
                50_000,
                json!("low"),
            ),
            (
                "effort",
                |s| s.effort = Some(Effort::High),
                16_000,
                json!("high"),
            ),
            (
                "extra limit",
                |s| {
                    s.extra_body.insert("max_tokens".into(), json!(3_000));
                },
                3_000,
                json!("low"),
            ),
            (
                "extra effort",
                |s| {
                    s.extra_body
                        .insert("output_config".into(), json!({ "effort": "max" }));
                },
                16_000,
                json!("max"),
            ),
            (
                "other output settings",
                |s| {
                    s.extra_body
                        .insert("output_config".into(), json!({ "format": 1 }));
                },
                16_000,
                json!("low"),
            ),
            (
                "extra thinking",
                |s| {
                    s.extra_body
                        .insert("thinking".into(), json!({ "type": "disabled" }));
                },
                16_000,
                Value::Null,
            ),
        ];
        for (name, configure, limit, effort) in cases {
            let mut p = claude("claude-opus-5-6", "http://unused", configure);
            let applied = p.automatic_output(AUTOMATIC);
            let body = p.request_body(&request());
            assert_eq!(body["max_tokens"], limit, "{name}");
            assert_eq!(body["output_config"]["effort"], effort, "{name}");
            assert_eq!(
                applied.max_output_tokens.is_some(),
                limit == 16_000,
                "{name}"
            );
            assert_eq!(applied.low_reasoning, effort == "low", "{name}");
            if name == "other output settings" {
                assert_eq!(body["output_config"]["format"], 1);
            }
        }
    }

    #[test]
    fn a_configured_thinking_budget_counts_inside_the_automatic_limit() {
        for (budget, total) in [(2_048, 16_000), (20_000, 24_096)] {
            let mut p = claude("claude-sonnet-4-5", "http://unused", |s| {
                s.thinking_budget = Some(budget);
            });
            let applied = p.automatic_output(AUTOMATIC);
            assert_eq!(applied.max_output_tokens, Some(total));
            let body = p.request_body(&request());
            assert_eq!(body["max_tokens"], total);
            assert_eq!(body["thinking"]["budget_tokens"], budget);
        }
    }

    #[test]
    fn refused_automatic_fields_are_dropped_one_by_one_and_not_sent_again() {
        let (base, seen) = serve(vec![
            refusal("output_config.effort: Extra inputs are not permitted"),
            refusal("max_tokens: 16000 > 8192, which is the maximum allowed"),
            finished("end_turn"),
            finished("end_turn"),
        ]);
        let mut p = claude("claude-opus-5-6", &base, |s| {
            s.capabilities.max_output_tokens = 8_192;
        });
        p.automatic_output(AUTOMATIC);
        p.complete(&request()).unwrap();
        assert_eq!(p.automatic_output(AUTOMATIC), AutomaticOutput::default());
        p.complete(&request()).unwrap();
        let sent: Vec<(Value, Value)> = (0..4)
            .map(|_| {
                let body = seen.recv().unwrap().body;
                (
                    body["max_tokens"].clone(),
                    body["output_config"]["effort"].clone(),
                )
            })
            .collect();
        assert_eq!(
            sent,
            [
                (json!(16_000), json!("low")),
                (json!(16_000), Value::Null),
                (json!(8_192), Value::Null),
                (json!(8_192), Value::Null),
            ]
        );
    }

    #[test]
    fn errors_that_no_automatic_field_caused_are_not_retried() {
        for message in [
            "input length and `max_tokens` exceed context limit: 199000 + 16000 > 200000",
            "messages: at least one message is required",
        ] {
            let (base, seen) = serve(vec![refusal(message)]);
            let mut p = claude("claude-opus-5-6", &base, |_| {});
            p.automatic_output(AUTOMATIC);
            assert!(p.complete(&request()).is_err());
            seen.recv().unwrap();
            assert!(seen.try_recv().is_err());
            assert_eq!(p.automatic_output(AUTOMATIC), AUTOMATIC, "{message}");
        }
        // Without automatic controls a refused configured effort is the caller's to see.
        let (base, seen) = serve(vec![refusal("effort is not supported")]);
        let mut p = claude("claude-opus-5-6", &base, |s| s.effort = Some(Effort::High));
        assert!(p.complete(&request()).is_err());
        seen.recv().unwrap();
        assert!(seen.try_recv().is_err());
    }

    #[test]
    fn a_reply_cut_off_at_the_automatic_limit_is_seen_and_the_limit_stays() {
        let (base, _seen) = serve(vec![finished("max_tokens")]);
        let mut p = claude("claude-opus-5-6", &base, |_| {});
        p.automatic_output(AUTOMATIC);
        let reply = p.complete(&request()).unwrap();
        assert!(reply.truncated());
        p.stream = true;
        assert_eq!(p.raise_output_limit(&reply), None);
        assert_eq!(p.request_body(&request())["max_tokens"], 16_000);
        // Once the bound is off, the limit can be raised as before.
        p.automatic_output(AutomaticOutput::default());
        assert!(p.raise_output_limit(&reply).is_some());
    }
}
