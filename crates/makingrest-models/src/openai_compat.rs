//! The OpenAI style `/chat/completions` API with tool calls and image parts. OpenAI,
//! OpenRouter, Azure OpenAI, xAI, Groq, Together, DeepSeek, Mistral, Ollama, LM Studio,
//! vLLM, and llama.cpp all speak it, with small differences handled here.
//!
//! Reasoning: OpenRouter returns `reasoning_details` (sometimes encrypted) and asks for it
//! back on later turns. Other servers return plain `reasoning` or `reasoning_content`
//! text. Both are kept on the message. What is sent back is set by `reasoning_passback`.

use crate::http::{HeaderValue, Http, Secret, merge_extra};
use crate::registry::{ProviderKind, ProviderSettings, ReasoningPassback};
use crate::{
    Capabilities, ContentPart, Effort, Message, ModelError, ModelProvider, ModelRequest,
    ModelResponse, Reasoning, ReasoningFormat, Role, ToolCall, Usage, tool_choice_refused,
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
    /// `reasoning_effort`, or OpenRouter's `reasoning.effort`, when the config sets one.
    effort: Option<(&'static str, &'static str)>,
    capabilities: Capabilities,
    /// Send `tool_choice: "required"` when tools are on offer.
    require_tool: bool,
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
            capabilities: settings.capabilities,
            require_tool: false,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Builds the JSON body for `/chat/completions`.
    pub fn request_body(&self, request: &ModelRequest) -> Value {
        let mut body = request_body(
            self.send_model.then_some(self.model.as_str()),
            request,
            self.passback,
        );
        if let Some(limit) = self.max_tokens {
            body[self.max_tokens_field] = json!(limit);
        }
        if self.require_tool && !request.tools.is_empty() {
            body["tool_choice"] = json!("required");
        }
        match self.effort {
            Some(("reasoning", level)) => body["reasoning"] = json!({ "effort": level }),
            Some((field, level)) => body[field] = json!(level),
            None => {}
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
        let body = self.request_body(request);
        let answer = self
            .http
            .post_json(&self.url, &body)
            .and_then(|reply| parse_response(&reply));
        let answer = match answer {
            Err(error) if body.get("tool_choice").is_some() && tool_choice_refused(&error) => {
                // This server does not take a tool choice. Stop sending it and go again.
                self.require_tool = false;
                let body = self.request_body(request);
                self.http
                    .post_json(&self.url, &body)
                    .and_then(|reply| parse_response(&reply))
            }
            other => other,
        };
        answer.map_err(|e| match e {
            ModelError::Rejected(m) => ModelError::Rejected(self.http.scrub(&m)),
            other => other,
        })
    }

    fn require_tool_calls(&mut self, on: bool) {
        self.require_tool = on;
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
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|m| message_json(m, passback))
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

fn message_json(message: &Message, passback: ReasoningPassback) -> Value {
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
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": { "name": call.name, "arguments": call.arguments },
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
                        value["reasoning_details"] = Value::Array(reasoning.blocks.clone());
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
}
