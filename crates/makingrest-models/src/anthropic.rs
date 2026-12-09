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

use crate::http::{HeaderValue, Http, Secret, arguments_object, merge_extra};
use crate::media::parse_data_url;
use crate::registry::ProviderSettings;
use crate::{
    Capabilities, ContentPart, Message, ModelError, ModelProvider, ModelRequest, ModelResponse,
    Reasoning, ReasoningFormat, Role, ToolCall, Usage,
};
use serde_json::{Map, Value, json};

pub const API_VERSION: &str = "2023-06-01";

#[derive(Debug)]
pub struct Anthropic {
    label: String,
    model: String,
    url: String,
    http: Http,
    extra_body: Map<String, Value>,
    thinking_budget: Option<u32>,
    capabilities: Capabilities,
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
        Self {
            label: format!("{}:{model}", settings.provider),
            url: format!("{base}/v1/messages"),
            model,
            http: Http::new(settings.timeout, headers).with_secret(settings.api_key.as_ref()),
            extra_body: settings.extra_body,
            thinking_budget: settings.thinking_budget,
            capabilities,
        }
    }

    pub fn request_body(&self, request: &ModelRequest) -> Value {
        let mut system = Vec::new();
        let mut turns: Vec<(&'static str, Vec<Value>)> = Vec::new();
        for message in &request.messages {
            let (role, blocks) = match message.role {
                Role::System => {
                    system.push(message.text());
                    continue;
                }
                Role::User => ("user", user_blocks(&message.content)),
                Role::Tool => (
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                        "content": message.text(),
                    })],
                ),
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

        let mut max_tokens = self.capabilities.max_output_tokens;
        let mut body = json!({ "model": self.model, "messages": messages });
        if !system.is_empty() {
            body["system"] = json!(system.join("\n\n"));
        }
        if let Some(budget) = self.thinking_budget {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
            // The budget counts against max_tokens, so leave room for the visible reply.
            max_tokens += budget;
        }
        body["max_tokens"] = json!(max_tokens);
        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.parameters }))
                .collect();
            body["tools"] = Value::Array(tools);
        }
        merge_extra(&mut body, &self.extra_body);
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
        let body = self.request_body(request);
        let reply = self.http.post_json(&self.url, &body)?;
        parse_response(&reply).map_err(|e| match e {
            ModelError::Rejected(m) => ModelError::Rejected(self.http.scrub(&m)),
            other => other,
        })
    }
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
        assert_eq!(body["system"], "be brief");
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
}
