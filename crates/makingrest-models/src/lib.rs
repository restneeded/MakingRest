//! Model providers for MakingRest.
//!
//! This crate holds the request and response types the agent loop uses, and one adapter
//! per wire format:
//!
//! * `OpenAiCompatible` speaks the OpenAI style `/chat/completions` API. It covers OpenAI,
//!   OpenRouter, Azure OpenAI, xAI, Groq, Together, DeepSeek, Mistral, and local servers
//!   such as Ollama, LM Studio, vLLM, and llama.cpp.
//! * `Anthropic` speaks the Anthropic Messages API.
//! * `Gemini` speaks the Google Gemini `generateContent` API.
//! * `ClaudeAgent` runs the person's own Claude Code install, with the account it has.
//! * `FakeModel` replays a script, for tests and CI.
//!
//! `registry` turns a `provider:model` spec and the optional config file into a ready
//! provider. API keys are read from environment variables, sent only in request headers,
//! and kept out of logs, debug output, and error messages.

mod anthropic;
pub mod capabilities;
mod claude_agent;
pub mod claude_cli;
pub mod config;
mod fake;
mod gemini;
mod http;
pub mod keys;
mod media;
mod openai_compat;
pub mod registry;
#[cfg(test)]
mod testutil;

pub use anthropic::Anthropic;
pub use capabilities::{Capabilities, Claude, ClaudeThinking};
pub use claude_agent::{ALIASES as CLAUDE_ALIASES, ClaudeAgent};
pub use config::Config;
pub use fake::{FakeModel, FakeStep, FakeToolCall, ReactiveModel, ReactiveRule};
pub use gemini::Gemini;
pub use http::Secret;
pub use openai_compat::OpenAiCompatible;
pub use registry::{ProviderKind, ProviderSettings, ReasoningPassback};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentPart {
    Text(String),
    /// An image given as an `https:` URL or a `data:` URL holding base64 bytes.
    ImageUrl(String),
}

/// A tool call as the model asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The arguments as raw JSON text, exactly as the model produced them.
    pub arguments: String,
}

/// Which wire format a `Reasoning` record is in. A provider only sends reasoning back in
/// its own format and ignores the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningFormat {
    /// `reasoning_details` and `reasoning` or `reasoning_content` from an OpenAI style API.
    #[serde(rename = "openai_compat")]
    OpenAiCompat,
    /// Anthropic content blocks, including `thinking` blocks with their signatures.
    Anthropic,
    /// Gemini content parts, including the `thoughtSignature` fields on them.
    Gemini,
}

/// Reasoning that came with an assistant reply.
///
/// Some providers sign or encrypt their reasoning and expect it back, unchanged, on the
/// following turns, mainly while tool calls are going on. The agent keeps the whole
/// assistant message in the conversation, so whatever is stored here is resent.
///
/// What `blocks` holds depends on the format. For `OpenAiCompat` it is the
/// `reasoning_details` array. For `Anthropic` and `Gemini` it is the whole assistant
/// content as the provider sent it, because the signatures are tied to the blocks or parts
/// around them, and resending it verbatim is the only safe way to keep them valid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reasoning {
    pub format: ReasoningFormat,
    /// Readable reasoning text, when the provider gives any. It is logged but only resent
    /// by OpenAI compatible providers set to `reasoning_passback = "content"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Value>,
}

impl Reasoning {
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.text.as_deref().is_none_or(str::is_empty)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentPart>,
    pub tool_calls: Vec<ToolCall>,
    /// Set on tool results: the id of the call this answers.
    pub tool_call_id: Option<String>,
    /// Set on assistant replies when the provider returned reasoning.
    pub reasoning: Option<Reasoning>,
    /// Set on tool results for a call that failed, so providers that can say so do.
    pub is_error: bool,
}

impl Message {
    fn plain(role: Role, text: String) -> Self {
        Self {
            role,
            content: vec![ContentPart::Text(text)],
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: None,
            is_error: false,
        }
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::plain(Role::System, text.into())
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::plain(Role::User, text.into())
    }

    pub fn user_with_images(text: impl Into<String>, image_urls: Vec<String>) -> Self {
        let mut message = Self::user(text);
        message
            .content
            .extend(image_urls.into_iter().map(ContentPart::ImageUrl));
        message
    }

    pub fn assistant(text: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: text.map(ContentPart::Text).into_iter().collect(),
            tool_calls,
            tool_call_id: None,
            reasoning: None,
            is_error: false,
        }
    }

    pub fn with_reasoning(mut self, reasoning: Option<Reasoning>) -> Self {
        self.reasoning = reasoning.filter(|r| !r.is_empty());
        self
    }

    pub fn tool_result(call_id: impl Into<String>, text: impl Into<String>) -> Self {
        let mut message = Self::plain(Role::Tool, text.into());
        message.tool_call_id = Some(call_id.into());
        message
    }

    /// A tool result for a call that failed.
    pub fn tool_error(call_id: impl Into<String>, text: impl Into<String>) -> Self {
        let mut message = Self::tool_result(call_id, text);
        message.is_error = true;
        message
    }

    /// A tool result, marked as an error when `ok` is false.
    pub fn tool_outcome(call_id: impl Into<String>, text: impl Into<String>, ok: bool) -> Self {
        if ok {
            Self::tool_result(call_id, text)
        } else {
            Self::tool_error(call_id, text)
        }
    }

    /// All text parts joined with newlines. Images are left out.
    pub fn text(&self) -> String {
        let parts: Vec<&str> = self
            .content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text(text) => Some(text.as_str()),
                ContentPart::ImageUrl(_) => None,
            })
            .collect();
        parts.join("\n")
    }

    pub fn has_images(&self) -> bool {
        self.content
            .iter()
            .any(|p| matches!(p, ContentPart::ImageUrl(_)))
    }
}

/// A tool the model may call, described with a JSON schema for its arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    /// Everything the provider read for the request, cached parts included.
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// The part of `prompt_tokens` served from the provider's cache, when it says so.
    pub cached_tokens: u64,
    /// What the request cost in millionths of a US dollar, when the provider says so.
    pub cost_micros: Option<u64>,
}

impl Usage {
    /// The cost the provider reported, or else the cost at `price`.
    pub fn cost_at(&self, price: Option<capabilities::Price>) -> Option<u64> {
        self.cost_micros.or_else(|| {
            price.map(|p| {
                p.cost_micros(
                    self.prompt_tokens,
                    self.cached_tokens,
                    self.completion_tokens,
                )
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelResponse {
    pub message: Message,
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
}

impl ModelResponse {
    /// The reply was cut off at the output token limit, so its text or the arguments of
    /// its last tool call may be incomplete.
    pub fn truncated(&self) -> bool {
        matches!(
            self.finish_reason
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref(),
            // Anthropic, OpenAI style, and Gemini spell it differently. Gemini says
            // `CONTINUATION` when one request may not write more and the reply goes on.
            Some("max_tokens" | "length" | "model_length" | "continuation")
        )
    }

    /// The reply was cut off before it said anything: no answer and no tool call, only
    /// thinking or nothing at all. Thinking and the answer share one output limit.
    pub fn only_thinking(&self) -> bool {
        let text = self.message.text();
        let text = text.trim();
        // Some local servers leave the thinking in the text, between tags.
        let unfinished_thought = text.starts_with("<think>") && !text.contains("</think>");
        self.truncated()
            && self.message.tool_calls.is_empty()
            && (text.is_empty() || unfinished_thought)
    }

    /// The provider declined to answer, for safety or policy reasons.
    pub fn refused(&self) -> bool {
        self.finish_reason.as_deref().is_some_and(is_refusal)
    }
}

/// Whether a finish reason says that the provider declined to answer.
pub fn is_refusal(finish_reason: &str) -> bool {
    matches!(
        finish_reason.to_ascii_lowercase().as_str(),
        "refusal"
            | "content_filter"
            | "safety"
            | "prohibited_content"
            | "blocklist"
            | "spii"
            | "recitation"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// The named environment variable is not set or is empty.
    MissingKey(String),
    /// The model spec or the config file does not describe a usable provider.
    Config(String),
    Transport(String),
    Http {
        status: u16,
        body: String,
        /// How long the provider asked us to wait before trying again, from a
        /// `Retry-After` header or the error body.
        retry_after: Option<Duration>,
    },
    /// The provider answered, but with an error object instead of a completion.
    Rejected(String),
    BadResponse(String),
    /// The caller asked to stop while the reply was being written.
    Stopped,
    ScriptExhausted,
}

impl ModelError {
    /// Network trouble, rate limits, and server errors are worth another try.
    pub fn is_retryable(&self) -> bool {
        match self {
            ModelError::Transport(_) => true,
            ModelError::Http { status: 429, .. } => !self.daily_limit(),
            ModelError::Http { status, .. } => *status >= 500,
            _ => false,
        }
    }

    /// Whether a rate limit is a quota for the whole day, such as OpenRouter's
    /// `free-models-per-day`, which waiting a few minutes does not lift.
    pub fn daily_limit(&self) -> bool {
        match self {
            ModelError::Http {
                status: 429, body, ..
            } => {
                let body = body.to_ascii_lowercase();
                ["per-day", "per day", "perday", "daily"]
                    .iter()
                    .any(|w| body.contains(w))
            }
            _ => false,
        }
    }

    /// The wait the provider asked for, if it asked.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            ModelError::Http { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

/// Whether `error` is a server refusing a request field named `word`.
pub(crate) fn refused(error: &ModelError, word: &str) -> bool {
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

/// Whether Claude refused the reply limit itself. An error about a conversation that no
/// longer fits names `max_tokens` too, and another limit does not help that.
pub(crate) fn claude_limit_refused(error: &ModelError) -> bool {
    refused(error, "max_tokens") && !refused(error, "context") && !refused(error, "input length")
}

/// The server refused the request because of the tool choice setting, so it should go
/// again without one.
pub(crate) fn tool_choice_refused(error: &ModelError) -> bool {
    let text = match error {
        ModelError::Http {
            status: 400 | 422,
            body,
            ..
        } => body,
        ModelError::Rejected(message) => message,
        _ => return false,
    };
    let text = text.to_ascii_lowercase();
    [
        "tool_choice",
        "tool choice",
        "toolconfig",
        "tool_config",
        "function_calling_config",
        "functioncallingconfig",
    ]
    .iter()
    .any(|word| text.contains(word))
}

/// The provider refused the reasoning sent back with earlier replies, because an earlier
/// message changed, a block is missing or out of order, or another model or upstream
/// wrote it. The request should go once more without that reasoning.
///
/// Only the providers' own words for this count, so an error about a tool, a setting, or
/// the size of the request is never taken for one.
pub(crate) fn thinking_mismatch(error: &ModelError) -> bool {
    let text = match error {
        ModelError::Http {
            status: 400 | 422,
            body,
            ..
        } => body,
        ModelError::Rejected(message) => message,
        _ => return false,
    };
    // Field names come in backticks or quotes, which are escaped when a gateway passes the
    // upstream error on as text.
    let text = text
        .to_ascii_lowercase()
        .replace(['`', '\'', '"', '\\'], "");
    let has = |words: &str| text.contains(words);
    // Claude, directly or through a gateway.
    (has("signature") && (has("thinking block") || has("thinking.signature")))
        || has("invalid data in redacted_thinking")
        || (has("redacted_thinking blocks") && has("cannot be modified"))
        || has("expected thinking or redacted_thinking")
        || has("final block in an assistant message cannot be thinking")
        // Gemini.
        || has("thought signature")
        || has("thought_signature")
        || has("thoughtsignature")
        // OpenAI models behind OpenRouter.
        || has("invalid_encrypted_content")
        || (has("encrypted content") && has("could not be verified"))
        || has("of type reasoning was provided without its required following item")
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::MissingKey(var) => write!(f, "the {var} environment variable is not set"),
            ModelError::Config(m) => write!(f, "{m}"),
            ModelError::Transport(m) => write!(f, "could not reach the model provider: {m}"),
            ModelError::Http { status, body, .. } => {
                write!(f, "model provider returned HTTP {status}: {body}")?;
                if *status == 401 || *status == 403 {
                    write!(f, " (check that the API key is valid for this provider)")?;
                }
                Ok(())
            }
            ModelError::Rejected(m) => write!(f, "model provider rejected the request: {m}"),
            ModelError::BadResponse(m) => {
                write!(f, "unexpected response from the model provider: {m}")
            }
            ModelError::Stopped => write!(f, "stopped before the model answered"),
            ModelError::ScriptExhausted => write!(f, "the fake model has no scripted replies left"),
        }
    }
}

impl std::error::Error for ModelError {}

/// How deeply a model thinks before it answers, where the provider lets the caller say.
/// Lower effort is cheaper and faster; higher effort is better at hard problems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Effort::Low),
            "medium" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            "xhigh" => Some(Effort::Xhigh),
            "max" => Some(Effort::Max),
            _ => None,
        }
    }
}

/// Limits the harness puts on a reply by itself, with nothing set by the person. Each
/// field only fills in for a setting the config leaves open. The default asks for nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AutomaticOutput {
    /// Most tokens one reply may take, thinking included. The model's own limit is used
    /// when it is known to be lower.
    pub max_output_tokens: Option<u32>,
    /// Ask for low effort, from a model known to take an effort setting.
    pub low_reasoning: bool,
}

/// A piece of a reply as it streams in, for showing the reply while it is written. The
/// finished `ModelResponse` is what the run acts on; these are only for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveDelta {
    Text(String),
    Thinking(String),
    /// The model started a tool call with this name.
    ToolStart(String),
    /// More of the current tool call's arguments, as raw JSON text.
    ToolInput(String),
}

/// One adapter per model provider implements this.
pub trait ModelProvider {
    /// A short label for logs, such as `fake` or `openrouter:<model id>`.
    fn name(&self) -> &str;
    /// What the model can take and how big its context is. The default suits a small
    /// text only model.
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError>;

    /// Asks the provider to make every reply that has tools on offer a tool call, when the
    /// API can say so. A run that ends with a `finish` tool loses nothing by it, and a
    /// reply with no tool call costs a whole request for nothing. Providers that cannot
    /// say it ignore this, and a provider whose server refuses it turns it off by itself.
    fn require_tool_calls(&mut self, on: bool) {
        let _ = on;
    }

    /// Asks for longer replies from the next request on, after `reply` was cut off at the
    /// output limit. Returns the new limit, or `None` when there is nothing to raise: the
    /// config file sets the limit, the model allows no more, or the API cannot say it.
    fn raise_output_limit(&mut self, reply: &ModelResponse) -> Option<u32> {
        let _ = reply;
        None
    }

    /// While on, asks for less thinking than the config file does, for the one retry after
    /// a reply that was all thinking. Returns whether requests change.
    fn think_less(&mut self, on: bool) -> bool {
        let _ = on;
        false
    }

    /// Sets the automatic limits for the requests that follow, until it is called again.
    /// Returns the ones that apply: a field the config sets, the model does not take, or
    /// the server has refused is left out. Providers without support apply none.
    fn automatic_output(&mut self, controls: AutomaticOutput) -> AutomaticOutput {
        let _ = controls;
        AutomaticOutput::default()
    }

    /// `complete`, passing pieces of the reply to `live` as they arrive when the provider
    /// streams. Providers that do not stream answer the same way `complete` does.
    fn complete_live(
        &mut self,
        request: &ModelRequest,
        live: &mut dyn FnMut(LiveDelta),
    ) -> Result<ModelResponse, ModelError> {
        let _ = live;
        self.complete(request)
    }

    /// `complete`, or `complete_live` when `live` is given, giving up with
    /// `ModelError::Stopped` soon after `stop` turns true. Providers that cannot break off
    /// a request finish it first.
    fn complete_until(
        &mut self,
        request: &ModelRequest,
        live: Option<&mut dyn FnMut(LiveDelta)>,
        stop: &dyn Fn() -> bool,
    ) -> Result<ModelResponse, ModelError> {
        let _ = stop;
        match live {
            Some(live) => self.complete_live(request, live),
            None => self.complete(request),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_text_skips_images() {
        let m =
            Message::user_with_images("look at this", vec!["data:image/png;base64,AAAA".into()]);
        assert_eq!(m.text(), "look at this");
        assert_eq!(m.content.len(), 2);
        assert!(m.has_images());
    }

    #[test]
    fn tool_result_carries_the_call_id() {
        let m = Message::tool_result("call_1", "done");
        assert_eq!(m.role, Role::Tool);
        assert_eq!(m.tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn empty_reasoning_is_dropped() {
        let empty = Reasoning {
            format: ReasoningFormat::OpenAiCompat,
            text: Some(String::new()),
            blocks: vec![],
        };
        let m = Message::assistant(None, vec![]).with_reasoning(Some(empty));
        assert!(m.reasoning.is_none());
    }

    #[test]
    fn cut_off_and_refused_replies_are_recognised_for_every_provider() {
        let reply = |reason: &str| ModelResponse {
            message: Message::assistant(None, vec![]),
            finish_reason: Some(reason.into()),
            usage: None,
        };
        for cut in ["max_tokens", "length", "MAX_TOKENS"] {
            assert!(reply(cut).truncated(), "{cut}");
            assert!(!reply(cut).refused(), "{cut}");
        }
        for no in ["refusal", "content_filter", "SAFETY", "PROHIBITED_CONTENT"] {
            assert!(reply(no).refused(), "{no}");
            assert!(!reply(no).truncated(), "{no}");
        }
        for fine in ["stop", "end_turn", "tool_use", "tool_calls", "STOP"] {
            assert!(!reply(fine).truncated() && !reply(fine).refused(), "{fine}");
        }
    }

    #[test]
    fn only_a_cut_off_reply_that_says_nothing_counts_as_only_thinking() {
        let reply = |text: Option<&str>, calls: Vec<ToolCall>, reason: &str| ModelResponse {
            message: Message::assistant(text.map(str::to_string), calls),
            finish_reason: Some(reason.into()),
            usage: None,
        };
        let call = ToolCall {
            id: "c".into(),
            name: "shell".into(),
            arguments: "{}".into(),
        };
        assert!(reply(None, vec![], "length").only_thinking());
        assert!(reply(Some(" \n"), vec![], "MAX_TOKENS").only_thinking());
        assert!(reply(Some("<think>so first"), vec![], "length").only_thinking());
        assert!(!reply(Some("<think>a</think>The answer"), vec![], "length").only_thinking());
        assert!(!reply(Some("The answer is"), vec![], "length").only_thinking());
        assert!(!reply(None, vec![call], "length").only_thinking());
        assert!(!reply(None, vec![], "stop").only_thinking());
    }

    #[test]
    fn only_transient_errors_are_retryable() {
        let http = |status| ModelError::Http {
            status,
            body: String::new(),
            retry_after: None,
        };
        assert!(ModelError::Transport("reset".into()).is_retryable());
        assert!(http(429).is_retryable());
        assert!(http(503).is_retryable());
        assert!(http(529).is_retryable());
        assert!(!http(401).is_retryable());
        assert!(!http(400).is_retryable());
        assert!(!ModelError::MissingKey("OPENAI_API_KEY".into()).is_retryable());
        assert!(!ModelError::ScriptExhausted.is_retryable());
        assert!(!ModelError::Stopped.is_retryable());
    }

    #[test]
    fn only_refused_reasoning_counts_as_a_thinking_mismatch() {
        let http = |status, body: &str| ModelError::Http {
            status,
            body: body.into(),
            retry_after: None,
        };
        for refused in [
            "messages.1.content.0: Invalid `signature` in `thinking` block",
            r#"Provider returned error: {"error":{"message":"messages.1.content.0: Invalid \"signature\" in \"thinking\" block"}}"#,
            "messages.1.content.0.thinking.signature: Field required",
            "messages.3.content.1: `thinking` or `redacted_thinking` blocks in the latest assistant message cannot be modified.",
            "messages.1.content.0.type: Expected `thinking` or `redacted_thinking`, but found `tool_use`.",
            "messages.5: The final block in an assistant message cannot be `thinking`.",
            "Unable to submit request because Thought signature is not valid.",
            "Corrupted thought signature.",
            "Function call is missing a thought_signature in functionCall parts.",
            "The encrypted content for item rs_1 could not be verified.",
            "Item 'rs_1' of type 'reasoning' was provided without its required following item.",
        ] {
            assert!(thinking_mismatch(&http(400, refused)), "{refused}");
            assert!(
                thinking_mismatch(&ModelError::Rejected(refused.into())),
                "{refused}"
            );
            for status in [401, 403, 429, 500, 503] {
                assert!(!thinking_mismatch(&http(status, refused)), "{status}");
            }
        }
        for other in [
            "invalid x-api-key",
            "Request had an invalid signature",
            "prompt is too long: 210000 tokens > 200000 maximum",
            "tools.3.custom.name: `signature_scan` is not a valid tool name",
            "Thinking may not be enabled when tool_choice forces tool use.",
            "`max_tokens` must be greater than `thinking.budget_tokens`",
            "adaptive thinking is not supported on this model",
            "The `reasoning_content` in the thinking mode must be passed back to the API.",
            "Encrypted function output content could not be decrypted or decoded.",
            "Provider returned error",
        ] {
            assert!(!thinking_mismatch(&http(400, other)), "{other}");
        }
        assert!(!thinking_mismatch(&ModelError::Transport(
            "Corrupted thought signature.".into()
        )));
    }

    #[test]
    fn auth_errors_say_to_check_the_key() {
        let shown = ModelError::Http {
            status: 401,
            body: "invalid x-api-key".into(),
            retry_after: None,
        }
        .to_string();
        assert!(shown.contains("HTTP 401"));
        assert!(shown.contains("check that the API key"));
    }

    #[test]
    fn a_daily_quota_is_not_waited_out() {
        let limit = |body: &str| ModelError::Http {
            status: 429,
            body: body.into(),
            retry_after: None,
        };
        assert!(limit("Rate limit exceeded: free-models-per-minute").is_retryable());
        let daily = limit("Rate limit exceeded: free-models-per-day-high-balance.");
        assert!(daily.daily_limit());
        assert!(!daily.is_retryable());
    }
}
