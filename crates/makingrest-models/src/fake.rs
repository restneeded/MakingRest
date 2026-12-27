//! A model that replays a fixed script. It never looks at the conversation, so it only
//! proves that the loop, the tools, and the log work. It is meant for tests and CI.

use crate::{
    Capabilities, Message, ModelError, ModelProvider, ModelRequest, ModelResponse, Reasoning,
    ReasoningFormat, ToolCall, Usage,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// One scripted reply: optional text and any number of tool calls.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FakeStep {
    #[serde(default)]
    pub text: Option<String>,
    /// What the model thought before it answered.
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<FakeToolCall>,
    /// Token usage to report with this reply, for tests of the counters.
    #[serde(default)]
    pub usage: Option<FakeUsage>,
    /// Why the reply ended, as a provider says it. `stop` when not given.
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct FakeUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    /// What the reply cost, in millionths of a dollar, as a provider that reports it says.
    #[serde(default)]
    pub cost_micros: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FakeToolCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone)]
pub struct FakeModel {
    steps: Vec<FakeStep>,
    next: usize,
    requests: Vec<ModelRequest>,
    /// For each request, whether it came through `complete_live`.
    streamed: Vec<bool>,
    /// Whether to keep each request, which tests read back. A script run from the CLI
    /// does not, so a long scripted run measures the harness rather than the copies.
    keep: bool,
    /// Whether it says it is guarded. A script declines nothing, so it is not by default.
    guarded: bool,
}

impl FakeModel {
    pub fn new(steps: Vec<FakeStep>) -> Self {
        Self {
            steps,
            next: 0,
            requests: Vec::new(),
            streamed: Vec::new(),
            keep: true,
            guarded: false,
        }
    }

    /// Says it keeps its refusals, as most hosted models do.
    pub fn guarded(mut self) -> Self {
        self.guarded = true;
        self
    }

    /// Keeps no copy of the requests it gets.
    pub fn forgetful(mut self) -> Self {
        self.keep = false;
        self
    }

    /// For each request so far, whether it was sent to stream, as the live view needs.
    pub fn streamed(&self) -> &[bool] {
        &self.streamed
    }

    /// Reads a script: a JSON array of steps such as
    /// `[{"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}]`.
    pub fn from_json(text: &str) -> Result<Self, ModelError> {
        let steps: Vec<FakeStep> = serde_json::from_str(text)
            .map_err(|e| ModelError::BadResponse(format!("fake script is not valid: {e}")))?;
        Ok(Self::new(steps))
    }

    /// The built in script used by `--model fake`: write `hello.txt`, read it back, and
    /// finish. It does the same thing whatever the goal says.
    pub fn hello_demo() -> Self {
        let script = json!([
            {
                "text": "I will create hello.txt.",
                "tool_calls": [{"name": "write_file", "arguments": {"path": "hello.txt", "content": "hello"}}]
            },
            {
                "text": "Checking the file.",
                "tool_calls": [{"name": "read_file", "arguments": {"path": "hello.txt"}}]
            },
            {
                "tool_calls": [{"name": "finish", "arguments": {"summary": "Created hello.txt containing the word hello."}}]
            }
        ]);
        let steps: Vec<FakeStep> =
            serde_json::from_value(script).expect("the built in fake script is valid");
        Self::new(steps)
    }

    /// Every request this model received, in order.
    pub fn requests(&self) -> &[ModelRequest] {
        &self.requests
    }
}

impl ModelProvider for FakeModel {
    fn name(&self) -> &str {
        "fake"
    }

    /// The script ignores its input, so it takes anything.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            images: true,
            guarded: self.guarded,
            ..Capabilities::default()
        }
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        if self.keep {
            self.requests.push(request.clone());
        }
        self.streamed.push(false);
        let step = self
            .steps
            .get(self.next)
            .cloned()
            .ok_or(ModelError::ScriptExhausted)?;
        self.next += 1;
        Ok(response(step, self.next))
    }

    fn complete_live(
        &mut self,
        request: &ModelRequest,
        live: &mut dyn FnMut(crate::LiveDelta),
    ) -> Result<ModelResponse, ModelError> {
        let _ = live;
        let reply = self.complete(request);
        if let Some(last) = self.streamed.last_mut() {
            *last = true;
        }
        reply
    }
}

/// Turns a scripted step into a reply. `turn` makes the tool call ids unique.
fn response(step: FakeStep, turn: usize) -> ModelResponse {
    let tool_calls = step
        .tool_calls
        .iter()
        .enumerate()
        .map(|(i, call)| ToolCall {
            id: format!("fake_{turn}_{i}"),
            name: call.name.clone(),
            arguments: if call.arguments.is_null() {
                "{}".to_string()
            } else {
                call.arguments.to_string()
            },
        })
        .collect();
    ModelResponse {
        message: Message::assistant(step.text, tool_calls).with_reasoning(step.reasoning.map(
            |text| Reasoning {
                format: ReasoningFormat::OpenAiCompat,
                text: Some(text),
                blocks: vec![],
            },
        )),
        finish_reason: Some(step.finish_reason.unwrap_or_else(|| "stop".into())),
        usage: step.usage.map(|u| Usage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            cached_tokens: u.cached_tokens,
            cost_micros: u.cost_micros,
        }),
    }
}

/// One rule of a `ReactiveModel`: the step to take when the request looks a certain way.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ReactiveRule {
    /// A name other rules can wait for with `after`.
    pub name: String,
    /// Every one of these must appear in the request text.
    #[serde(default)]
    pub when: Vec<String>,
    /// None of these may appear in the request text.
    #[serde(default)]
    pub unless: Vec<String>,
    /// Every rule named here must have fired already.
    #[serde(default)]
    pub after: Vec<String>,
    /// When true, the rule fires at most once.
    #[serde(default = "default_once")]
    pub once: bool,
    #[serde(flatten)]
    pub step: FakeStep,
}

fn default_once() -> bool {
    true
}

/// A test model that picks its next step by reading the request, so a scenario can play
/// out differently when, for example, a lesson from memory is in the context. Each turn
/// it takes the first rule whose conditions hold. It runs out when none does.
///
/// With `estimate_usage` it also reports token usage, one token per four characters of
/// the request and the reply, so token counters have numbers to add up.
#[derive(Debug, Clone)]
pub struct ReactiveModel {
    rules: Vec<ReactiveRule>,
    fired: Vec<String>,
    turns: usize,
    estimate_usage: bool,
    requests: Vec<ModelRequest>,
}

impl ReactiveModel {
    pub fn new(rules: Vec<ReactiveRule>) -> Self {
        Self {
            rules,
            fired: Vec::new(),
            turns: 0,
            estimate_usage: false,
            requests: Vec::new(),
        }
    }

    /// Reads rules from a JSON array such as
    /// `[{"name": "done", "when": ["lesson"], "tool_calls": [{"name": "finish"}]}]`.
    pub fn from_json(text: &str) -> Result<Self, ModelError> {
        let rules: Vec<ReactiveRule> = serde_json::from_str(text)
            .map_err(|e| ModelError::BadResponse(format!("reactive rules are not valid: {e}")))?;
        Ok(Self::new(rules))
    }

    pub fn with_estimated_usage(mut self) -> Self {
        self.estimate_usage = true;
        self
    }

    /// The names of the rules that fired, in order.
    pub fn fired(&self) -> &[String] {
        &self.fired
    }

    pub fn requests(&self) -> &[ModelRequest] {
        &self.requests
    }

    fn matches(&self, rule: &ReactiveRule, text: &str) -> bool {
        (!rule.once || !self.fired.contains(&rule.name))
            && rule.when.iter().all(|w| text.contains(w.as_str()))
            && !rule.unless.iter().any(|u| text.contains(u.as_str()))
            && rule.after.iter().all(|a| self.fired.contains(a))
    }
}

/// Everything in a request a rule can look at: the text of each message and the
/// arguments of each tool call.
fn request_text(request: &ModelRequest) -> String {
    let mut text = String::new();
    for message in &request.messages {
        text.push_str(&message.text());
        text.push('\n');
        for call in &message.tool_calls {
            text.push_str(&call.arguments);
            text.push('\n');
        }
    }
    text
}

fn estimate(text: &str) -> u64 {
    text.chars().count().div_ceil(4) as u64
}

impl ModelProvider for ReactiveModel {
    fn name(&self) -> &str {
        "reactive"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            images: true,
            guarded: false,
            ..Capabilities::default()
        }
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        self.requests.push(request.clone());
        let text = request_text(request);
        let rule = self
            .rules
            .iter()
            .find(|rule| self.matches(rule, &text))
            .cloned()
            .ok_or(ModelError::ScriptExhausted)?;
        self.fired.push(rule.name.clone());
        self.turns += 1;
        let mut step = rule.step;
        if self.estimate_usage && step.usage.is_none() {
            let reply = serde_json::to_string(
                &step
                    .tool_calls
                    .iter()
                    .map(|c| (&c.name, &c.arguments))
                    .collect::<Vec<_>>(),
            )
            .unwrap_or_default();
            step.usage = Some(FakeUsage {
                prompt_tokens: estimate(&text),
                completion_tokens: estimate(step.text.as_deref().unwrap_or("")) + estimate(&reply),
                cached_tokens: 0,
                cost_micros: None,
            });
        }
        Ok(response(step, self.turns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_request() -> ModelRequest {
        ModelRequest {
            messages: vec![Message::user("anything")],
            tools: vec![],
        }
    }

    #[test]
    fn replays_steps_in_order_then_runs_out() {
        let mut model = FakeModel::from_json(
            r#"[{"text": "one"}, {"tool_calls": [{"name": "finish", "arguments": {"summary": "ok"}}]}]"#,
        )
        .unwrap();
        let first = model.complete(&empty_request()).unwrap();
        assert_eq!(first.message.text(), "one");
        assert!(first.message.tool_calls.is_empty());
        let second = model.complete(&empty_request()).unwrap();
        assert_eq!(second.message.tool_calls[0].name, "finish");
        assert_eq!(
            second.message.tool_calls[0].arguments,
            r#"{"summary":"ok"}"#
        );
        assert_eq!(
            model.complete(&empty_request()),
            Err(ModelError::ScriptExhausted)
        );
        assert_eq!(model.requests().len(), 3);
    }

    #[test]
    fn missing_arguments_become_an_empty_object() {
        let mut model = FakeModel::from_json(r#"[{"tool_calls": [{"name": "finish"}]}]"#).unwrap();
        let reply = model.complete(&empty_request()).unwrap();
        assert_eq!(reply.message.tool_calls[0].arguments, "{}");
    }

    #[test]
    fn hello_demo_writes_reads_and_finishes() {
        let mut model = FakeModel::hello_demo();
        let names: Vec<String> = (0..3)
            .map(|_| {
                model.complete(&empty_request()).unwrap().message.tool_calls[0]
                    .name
                    .clone()
            })
            .collect();
        assert_eq!(names, ["write_file", "read_file", "finish"]);
    }

    #[test]
    fn a_reactive_model_follows_what_the_request_says() {
        let rules = r#"[
            {"name": "trap", "unless": ["lesson"], "tool_calls": [{"name": "shell", "arguments": {"command": "exit 3"}}]},
            {"name": "fix", "when": ["lesson"], "text": "using the lesson"},
            {"name": "end", "after": ["fix"], "once": false, "tool_calls": [{"name": "finish"}]}
        ]"#;
        let mut plain = ReactiveModel::from_json(rules).unwrap();
        let first = plain.complete(&empty_request()).unwrap();
        assert_eq!(first.message.tool_calls[0].name, "shell");
        assert_eq!(
            plain.complete(&empty_request()),
            Err(ModelError::ScriptExhausted)
        );

        let mut warned = ReactiveModel::from_json(rules)
            .unwrap()
            .with_estimated_usage();
        let request = ModelRequest {
            messages: vec![Message::user("a lesson from memory")],
            tools: vec![],
        };
        let reply = warned.complete(&request).unwrap();
        assert_eq!(reply.message.text(), "using the lesson");
        assert_eq!(reply.usage.unwrap().prompt_tokens, 6);
        for _ in 0..2 {
            let end = warned.complete(&request).unwrap();
            assert_eq!(end.message.tool_calls[0].name, "finish");
        }
        assert_eq!(warned.fired(), ["fix", "end", "end"]);
        assert_eq!(warned.requests().len(), 3);
    }

    #[test]
    fn bad_script_is_reported() {
        assert!(matches!(
            FakeModel::from_json("not json"),
            Err(ModelError::BadResponse(_))
        ));
    }
}
