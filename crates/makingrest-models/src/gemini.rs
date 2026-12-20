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

use crate::http::{HeaderValue, Http, Secret, arguments_object, merge_extra};
use crate::media::{mime_from_url, parse_data_url};
use crate::registry::ProviderSettings;
use crate::{
    Capabilities, ContentPart, LiveDelta, Message, ModelError, ModelProvider, ModelRequest,
    ModelResponse, Reasoning, ReasoningFormat, Role, ToolCall, Usage, tool_choice_refused,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const MADE_UP_ID_PREFIX: &str = "gemini_call_";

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
    capabilities: Capabilities,
    /// Send `toolConfig` with mode `ANY` when tools are on offer.
    require_tool: bool,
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
            capabilities: settings.capabilities,
            require_tool: false,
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
        if let Some(limit) = self.max_output_tokens {
            generation.insert("maxOutputTokens".into(), json!(limit));
        }
        if let Some(budget) = self.thinking_budget {
            generation.insert(
                "thinkingConfig".into(),
                json!({ "thinkingBudget": budget, "includeThoughts": true }),
            );
        }
        if !generation.is_empty() {
            body["generationConfig"] = Value::Object(generation);
        }
        merge_extra(&mut body, &self.extra_body);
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

    fn complete_live(
        &mut self,
        request: &ModelRequest,
        live: &mut dyn FnMut(LiveDelta),
    ) -> Result<ModelResponse, ModelError> {
        let body = self.request_body(request);
        let answer = match self.send(&body, live) {
            Err(error) if body.get("toolConfig").is_some() && tool_choice_refused(&error) => {
                self.require_tool = false;
                let body = self.request_body(request);
                self.send(&body, live)
            }
            other => other,
        };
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
            .unwrap_or(0),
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
}
