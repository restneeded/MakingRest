//! The Phase 1 agent loop: send the conversation to the model, run the tool calls it asks
//! for, feed the results back, and repeat until the model calls `finish` or a budget runs
//! out. Every step is written to the event log as it happens.

use crate::draft::Draft;
use crate::eventlog::{EventKind, EventLog, EventLogError};
use makingrest_models::{
    AutomaticOutput, ContentPart, Message, ModelError, ModelProvider, ModelRequest, ModelResponse,
    Role,
};
use makingrest_tools::{ToolContext, Toolbox};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// After this many replies in a row with no tool call, the run ends.
const MAX_IDLE_REPLIES: u32 = 2;
/// Attempts per model call when the error is retryable (network, 5xx).
const MAX_MODEL_ATTEMPTS: u32 = 3;
/// Attempts when the provider says it is rate limited (HTTP 429). Free and shared model
/// pools often turn requests away for a minute or two, so these wait longer and try more.
const MAX_RATE_LIMIT_ATTEMPTS: u32 = 10;
/// The most time one model call spends waiting out rate limits before the run gives up.
/// Providers such as OpenRouter answer a busy free model with a `Retry-After` of a few
/// seconds again and again, so a count of attempts alone gave up after 20 seconds.
const RATE_LIMIT_PATIENCE: Duration = Duration::from_secs(180);
/// The longest wait a provider's `Retry-After` can ask for. Longer requests are cut to
/// this, so one rate limit cannot stall a run for minutes.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);

/// How long to wait before attempt `attempt + 1`: what the provider asked for, capped,
/// or else 2, 4, 8 seconds and so on, and 5, 10, 20, 40 seconds after a rate limit. After
/// a second rate limit in a row the wait is at least that backoff, even when the provider
/// asks for less, since asking again that soon was already turned away.
pub(crate) fn retry_wait(error: &ModelError, attempt: u32) -> Duration {
    let rate_backoff = || Duration::from_secs(5 * 2u64.pow(attempt.saturating_sub(1).min(8)));
    match error.retry_after() {
        Some(asked) if rate_limited(error) && attempt > 1 => {
            asked.max(rate_backoff()).min(MAX_RETRY_WAIT)
        }
        Some(asked) => asked.min(MAX_RETRY_WAIT),
        None if rate_limited(error) => rate_backoff().min(MAX_RETRY_WAIT),
        None => Duration::from_secs(2u64.pow(attempt.min(8))),
    }
}

fn rate_limited(error: &ModelError) -> bool {
    matches!(error, ModelError::Http { status: 429, .. })
}

/// How many attempts a model call gets after this error.
fn max_attempts(error: &ModelError) -> u32 {
    if rate_limited(error) {
        MAX_RATE_LIMIT_ATTEMPTS
    } else {
        MAX_MODEL_ATTEMPTS
    }
}

const NUDGE: &str = "Your last reply had no tool call. Use a tool to make progress, or call finish with a short summary if the goal is met.";

/// Sent after a reply that was cut off at the output token limit.
const CUT_OFF: &str = "Your last reply was cut off at the output token limit. Any tool calls in it were not run, since their arguments may be incomplete. Make smaller calls, for example write a large file in several parts, and keep the text around them short.";
const CUT_OFF_CALL: &str = "not run: the reply was cut off at the output token limit, so these arguments may be incomplete";
/// Goes with the one retry of a reply that spent its whole output limit on thinking. It is
/// not kept in the conversation.
const ANSWER_NOW: &str = "Your last try at this reply used up the output token limit on thinking and ended before an answer or a tool call. Think only briefly this time, then answer or make the next tool call right away.";

/// Extra requests one automatically bounded model call may make for a reply that was cut off.
const MAX_LENGTH_RECOVERIES: u32 = 2;
/// The finish reason of an automatically bounded reply that was still cut off after its
/// recoveries. Its text is what was usable and it has no tool calls, so a run treats it as
/// any other reply that did nothing, not as a limit the person has to change.
pub(crate) const LENGTH_RECOVERY_EXHAUSTED: &str = "length_recovery_exhausted";
/// Follows the text so far of a reply that was cut off. Not kept in the conversation.
const CONTINUE: &str = "Your reply above was cut off at the output token limit. Continue it from exactly where it stopped, without repeating any of it or starting over. Think only briefly, and make the next tool call as soon as the text is done.";
/// A piece of text shorter than this many bytes that a continuation seems to repeat may be
/// a coincidence, so it is kept.
const MIN_REPEAT: usize = 12;
/// How far back from the cut a continuation is checked for repeated text, in bytes.
const REPEAT_WINDOW: usize = 8_000;

/// Limits on a run. There is no money budget. Steps and wall clock time are the limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Model calls allowed.
    pub max_steps: u32,
    pub max_wall: Duration,
}

/// An image attached to the goal. `label` goes in the log. `url` goes to the model and
/// is usually a `data:` URL, so it is not logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalImage {
    pub label: String,
    pub url: String,
    /// Where the image is saved, when it is a file. Logged so a resume can show it again.
    pub file: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSettings {
    pub goal: String,
    pub images: Vec<GoalImage>,
    pub budget: Budget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// The model called `finish`.
    Finished {
        summary: String,
    },
    StepBudgetExhausted,
    WallClockExhausted,
    /// The model kept replying without calling a tool.
    ModelStopped {
        last_text: String,
    },
    /// A safeguard-shaped reply persisted after one targeted recovery.
    ProviderDeclined {
        last_text: String,
    },
    ModelFailed {
        message: String,
    },
}

impl RunEnd {
    pub fn label(&self) -> &'static str {
        match self {
            RunEnd::Finished { .. } => "finished",
            RunEnd::StepBudgetExhausted => "step_budget",
            RunEnd::WallClockExhausted => "wall_clock",
            RunEnd::ModelStopped { .. } => "model_stopped",
            RunEnd::ProviderDeclined { .. } => "provider_declined",
            RunEnd::ModelFailed { .. } => "model_failed",
        }
    }

    fn detail(&self) -> Option<&str> {
        match self {
            RunEnd::Finished { summary } => Some(summary),
            RunEnd::ModelStopped { last_text } | RunEnd::ProviderDeclined { last_text } => {
                Some(last_text)
            }
            RunEnd::ModelFailed { message } => Some(message),
            RunEnd::StepBudgetExhausted | RunEnd::WallClockExhausted => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    pub end: RunEnd,
    pub steps: u32,
    pub tool_calls: u32,
    pub elapsed: Duration,
}

pub fn system_prompt(workdir: &Path) -> String {
    let shell = makingrest_tools::shell_name();
    format!(
        "You are MakingRest, an agent working toward one goal on this computer without a person watching.\n\n\
         Working directory: {}\n\
         Operating system: {}. The shell tool runs {shell}.\n\n\
         Use the tools to do the work. File paths are relative to the working directory, and the file tools cannot reach outside it. \
         Check your work, for example by reading a file back or running a command, before you call finish. \
         Call finish with a short summary once the goal is met. If you cannot meet the goal, call finish and say what blocked you. \
         You cannot ask the user questions in this version.",
        workdir.display(),
        std::env::consts::OS,
    )
}

/// Runs one goal to completion or until a budget runs out.
///
/// Returns an error only when the event log cannot be written. Model and tool failures
/// end up in the log and in the returned `RunEnd`.
pub fn run(
    model: &mut dyn ModelProvider,
    tools: &Toolbox,
    ctx: &ToolContext,
    log: &mut dyn EventLog,
    settings: &RunSettings,
) -> Result<RunReport, EventLogError> {
    let start = Instant::now();
    let budget = settings.budget;
    let image_labels: Vec<&str> = settings.images.iter().map(|i| i.label.as_str()).collect();

    log.append(
        EventKind::RunStarted,
        json!({
            "goal": settings.goal,
            "model": model.name(),
            "workdir": ctx.workdir.display().to_string(),
            "os": std::env::consts::OS,
            "max_steps": budget.max_steps,
            "max_wall_secs": budget.max_wall.as_secs(),
            "tools": tools.names(),
            "images": image_labels,
        }),
    )?;
    log.append(
        EventKind::UserMessage,
        json!({ "from": "user", "text": settings.goal, "images": image_labels }),
    )?;

    let mut messages = vec![
        Message::system(system_prompt(&ctx.workdir)),
        Message::user_with_images(
            settings.goal.clone(),
            settings.images.iter().map(|i| i.url.clone()).collect(),
        ),
    ];
    let specs = tools.specs();
    let mut steps = 0u32;
    let mut tool_calls = 0u32;
    let mut idle_replies = 0u32;
    let mut last_idle_text: Option<String> = None;

    let end = loop {
        if steps >= budget.max_steps {
            break RunEnd::StepBudgetExhausted;
        }
        if start.elapsed() >= budget.max_wall {
            break RunEnd::WallClockExhausted;
        }
        steps += 1;

        let request = ModelRequest {
            messages: messages.clone(),
            tools: specs.clone(),
        };
        let response =
            match complete_with_retry(model, &request, log, steps, start, budget, &|| false, None)?
            {
                Ok(response) => response,
                Err(error) => {
                    let message = error.to_string();
                    if crate::delegate::safeguard_error(&message) {
                        idle_replies += 1;
                        log.append(
                            EventKind::ModelError,
                            crate::delegate::safeguard_diagnostic(
                                steps,
                                "provider safeguard error",
                                &message,
                                idle_replies < MAX_IDLE_REPLIES,
                            ),
                        )?;
                        if idle_replies >= MAX_IDLE_REPLIES {
                            break RunEnd::ProviderDeclined { last_text: message };
                        }
                        log.append(
                            EventKind::UserMessage,
                            json!({
                                "from": "runtime",
                                "text": crate::delegate::SAFEGUARD_RECOVERY,
                            }),
                        )?;
                        messages.push(Message::user(crate::delegate::SAFEGUARD_RECOVERY));
                        continue;
                    }
                    break RunEnd::ModelFailed { message };
                }
            };

        let cut_off = response.truncated();
        let recovery_exhausted =
            response.finish_reason.as_deref() == Some(LENGTH_RECOVERY_EXHAUSTED);
        let reply = response.message;
        let text = reply.text();
        log.append(
            EventKind::ModelMessage,
            json!({
                "step": steps,
                "text": text,
                "tool_calls": reply.tool_calls.iter().map(|c| json!({
                    "id": c.id, "name": c.name, "arguments": c.arguments,
                })).collect::<Vec<Value>>(),
                "reasoning": reply.reasoning,
                "finish_reason": response.finish_reason,
                "usage": response.usage.map(|u| json!({
                    "prompt_tokens": u.prompt_tokens,
                    "completion_tokens": u.completion_tokens,
                })),
            }),
        )?;
        let calls = reply.tool_calls.clone();
        messages.push(reply);

        if cut_off {
            // Every call still gets an answer, so the conversation stays valid.
            for call in &calls {
                log.append(
                    EventKind::ToolResult,
                    json!({ "step": steps, "id": call.id, "name": call.name, "ok": false, "content": CUT_OFF_CALL, "truncated": true }),
                )?;
                messages.push(Message::tool_outcome(&call.id, CUT_OFF_CALL, false));
            }
            idle_replies += 1;
            if idle_replies >= MAX_IDLE_REPLIES {
                break RunEnd::ModelStopped { last_text: text };
            }
            log.append(
                EventKind::UserMessage,
                json!({ "from": "runtime", "text": CUT_OFF }),
            )?;
            messages.push(Message::user(CUT_OFF));
            continue;
        }
        if calls.is_empty() {
            let safeguard = crate::delegate::declined("model_stopped", Some(&text));
            let repeated = !recovery_exhausted
                && text.len() <= 512
                && last_idle_text.as_deref() == Some(text.as_str());
            last_idle_text = Some(text.clone());
            idle_replies += 1;
            if safeguard {
                log.append(
                    EventKind::ModelError,
                    crate::delegate::safeguard_diagnostic(
                        steps,
                        "provider safeguard reply",
                        &text,
                        idle_replies < MAX_IDLE_REPLIES,
                    ),
                )?;
            }
            if idle_replies >= MAX_IDLE_REPLIES {
                if safeguard || repeated {
                    break RunEnd::ProviderDeclined { last_text: text };
                }
                break RunEnd::ModelStopped { last_text: text };
            }
            let nudge = if recovery_exhausted {
                CUT_OFF
            } else if safeguard {
                crate::delegate::SAFEGUARD_RECOVERY
            } else {
                NUDGE
            };
            log.append(
                EventKind::UserMessage,
                json!({ "from": "runtime", "text": nudge }),
            )?;
            messages.push(Message::user(nudge));
            continue;
        }
        let safeguard_finish = calls.iter().all(|call| call.name == "finish")
            && crate::delegate::declined("model_stopped", Some(&text));
        if safeguard_finish {
            idle_replies += 1;
            log.append(
                EventKind::ModelError,
                crate::delegate::safeguard_diagnostic(
                    steps,
                    "provider safeguard finish",
                    &text,
                    idle_replies < MAX_IDLE_REPLIES,
                ),
            )?;
            if idle_replies >= MAX_IDLE_REPLIES {
                break RunEnd::ProviderDeclined { last_text: text };
            }
            log.append(
                EventKind::UserMessage,
                json!({ "from": "runtime", "text": crate::delegate::SAFEGUARD_RECOVERY }),
            )?;
            messages.push(Message::user(crate::delegate::SAFEGUARD_RECOVERY));
            continue;
        }
        idle_replies = 0;
        last_idle_text = None;

        let mut finished: Option<String> = None;
        for call in &calls {
            if finished.is_some() {
                // The run is over, but every call still needs an answer for the
                // conversation to stay valid if it is ever continued.
                messages.push(Message::tool_result(
                    &call.id,
                    "skipped: the run already finished",
                ));
                continue;
            }
            let mut call_ctx = ctx.clone();
            let remaining = budget.max_wall.saturating_sub(start.elapsed());
            call_ctx.shell_timeout = ctx.shell_timeout.min(remaining.max(Duration::from_secs(1)));

            log.append(
                EventKind::ToolCall,
                json!({ "step": steps, "id": call.id, "name": call.name, "arguments": call.arguments }),
            )?;
            let result = tools.call(&call_ctx, &call.name, &call.arguments);
            tool_calls += 1;
            log.append(
                EventKind::ToolResult,
                json!({ "step": steps, "id": call.id, "name": call.name, "ok": result.ok, "content": result.content }),
            )?;
            messages.push(Message::tool_outcome(&call.id, &result.content, result.ok));
            if let Some(summary) = result.finish_summary {
                finished = Some(summary);
            }
        }
        if let Some(summary) = finished {
            break RunEnd::Finished { summary };
        }
    };

    let elapsed = start.elapsed();
    log.append(
        EventKind::RunEnded,
        json!({
            "end": end.label(),
            "detail": end.detail(),
            "steps": steps,
            "tool_calls": tool_calls,
            "elapsed_ms": elapsed.as_millis() as u64,
        }),
    )?;
    Ok(RunReport {
        end,
        steps,
        tool_calls,
        elapsed,
    })
}

/// Calls the model, retrying transient errors with a short backoff that never runs past
/// the wall clock budget. The wait between tries ends early, without another try, when
/// `stop` says the run should stop. A streaming reply's pieces go to `draft`, which starts
/// over with each try. The outer `Result` is for log failures only.
///
/// A reply cut off at the output limit raises that limit for the requests after it, where
/// the provider can. One that was all thinking is also asked for once more, with less
/// thinking and a note to answer now. A second one is returned as it is.
#[allow(clippy::too_many_arguments)]
pub(crate) fn complete_with_retry(
    model: &mut dyn ModelProvider,
    request: &ModelRequest,
    log: &mut dyn EventLog,
    step: u32,
    start: Instant,
    budget: Budget,
    stop: &dyn Fn() -> bool,
    draft: Option<&mut Draft>,
) -> Result<Result<ModelResponse, ModelError>, EventLogError> {
    complete_with_output(
        model,
        request,
        log,
        step,
        start,
        budget,
        stop,
        draft,
        AutomaticOutput::default(),
    )
}

/// `complete_with_retry` with automatic output limits, which hold for this call only: they
/// are off again when it returns, since other roles may share the provider.
///
/// When the automatic bound applies, a reply it cuts off is recovered here, at most
/// `MAX_LENGTH_RECOVERIES` times and always with the same limits. Usable text is continued,
/// a reply that was all thinking is asked for again, and cut off tool calls are asked for
/// in smaller pieces. The reply returned has the text of all the pieces and only the tool
/// calls of a whole reply. If the last one is cut off too, it has no tool calls and
/// finishes with `LENGTH_RECOVERY_EXHAUSTED`.
///
/// A limit from the config wins over the automatic one, and then this does what
/// `complete_with_retry` does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn complete_with_output(
    model: &mut dyn ModelProvider,
    request: &ModelRequest,
    log: &mut dyn EventLog,
    step: u32,
    start: Instant,
    budget: Budget,
    stop: &dyn Fn() -> bool,
    draft: Option<&mut Draft>,
    automatic: AutomaticOutput,
) -> Result<Result<ModelResponse, ModelError>, EventLogError> {
    let controlled = automatic != AutomaticOutput::default();
    if controlled {
        model.automatic_output(automatic);
    }
    let answer = complete_attempts(
        model, request, log, step, start, budget, stop, draft, automatic,
    );
    if controlled {
        model.automatic_output(AutomaticOutput::default());
    }
    answer
}

#[allow(clippy::too_many_arguments)]
fn complete_attempts(
    model: &mut dyn ModelProvider,
    request: &ModelRequest,
    log: &mut dyn EventLog,
    step: u32,
    start: Instant,
    budget: Budget,
    stop: &dyn Fn() -> bool,
    mut draft: Option<&mut Draft>,
    automatic: AutomaticOutput,
) -> Result<Result<ModelResponse, ModelError>, EventLogError> {
    let mut recovery = Recovery::default();
    let mut attempt = 1;
    let mut waited = Duration::ZERO;
    let mut first = true;
    // The request that asks for a short answer, and what the reply before it cost.
    let mut concise: Option<(ModelRequest, Option<u64>)> = None;
    let answer = loop {
        if !first && let Some(draft) = draft.as_deref_mut() {
            draft.restart();
        }
        first = false;
        let sent = recovery
            .request
            .as_ref()
            .or(concise.as_ref().map(|(request, _)| request))
            .unwrap_or(request);
        let reply = match draft.as_deref_mut() {
            Some(draft) => model.complete_until(sent, Some(&mut |delta| draft.add(delta)), stop),
            None => model.complete_until(sent, None, stop),
        };
        match reply {
            // Asking again with the same controls says which still apply, since the server
            // may have refused the bound.
            Ok(mut response)
                if response.truncated()
                    && (recovery.tries > 0
                        || (automatic.max_output_tokens.is_some()
                            && model
                                .automatic_output(automatic)
                                .max_output_tokens
                                .is_some())) =>
            {
                let price = model.capabilities().price;
                let cost = response.usage.and_then(|u| u.cost_at(price));
                let stopping = stop();
                let retrying = !stopping
                    && recovery.tries < MAX_LENGTH_RECOVERIES
                    && start.elapsed() < budget.max_wall;
                let calls = &response.message.tool_calls;
                log.append(
                    EventKind::ModelError,
                    json!({
                        "step": step,
                        "attempt": attempt,
                        "message": "the reply was cut off at the automatic output limit",
                        "truncated": true,
                        "retrying": retrying,
                        "recovery": recovery.tries,
                        "text": response.message.text(),
                        "tool_calls_not_run": calls.iter().map(|c| json!({
                            "id": c.id, "name": c.name, "arguments": c.arguments,
                        })).collect::<Vec<Value>>(),
                        "reasoning": response.message.reasoning,
                        "usage": response.usage.map(|u| json!({
                            "prompt_tokens": u.prompt_tokens,
                            "completion_tokens": u.completion_tokens,
                            "cached_tokens": u.cached_tokens,
                            "cost_micros": cost,
                        })),
                    }),
                )?;
                if stopping {
                    break Err(ModelError::Stopped);
                }
                let note = recovery.keep(&response.message);
                if retrying {
                    recovery.tries += 1;
                    recovery.spent = match (recovery.spent, cost) {
                        (None, None) => None,
                        (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
                    };
                    recovery.request = Some(with_note(request, &recovery.text, &note));
                    continue;
                }
                response.message.tool_calls.clear();
                response.message.content = recovery.content();
                response.finish_reason = Some(LENGTH_RECOVERY_EXHAUSTED.into());
                recovery.charge(&mut response, cost);
                break Ok(response);
            }
            Ok(mut response) if recovery.tries > 0 => {
                recovery.add(&response.message.text());
                response.message.content = recovery.content();
                let price = model.capabilities().price;
                let cost = response.usage.and_then(|u| u.cost_at(price));
                recovery.charge(&mut response, cost);
                break Ok(response);
            }
            Ok(mut response) => {
                let raised = if response.truncated() {
                    model.raise_output_limit(&response)
                } else {
                    None
                };
                let price = model.capabilities().price;
                if concise.is_none()
                    && response.only_thinking()
                    && start.elapsed() < budget.max_wall
                    && !stop()
                {
                    let cost = response.usage.and_then(|u| u.cost_at(price));
                    log.append(
                        EventKind::ModelError,
                        json!({
                            "step": step,
                            "attempt": attempt,
                            "message": "the reply used up the output token limit on thinking, before any answer or tool call",
                            "truncated": true,
                            "retrying": true,
                            "reasoning": response.message.reasoning,
                            "usage": response.usage.map(|u| json!({
                                "prompt_tokens": u.prompt_tokens,
                                "completion_tokens": u.completion_tokens,
                                "cached_tokens": u.cached_tokens,
                                "cost_micros": cost,
                            })),
                            "output_limit": raised,
                            "less_thinking": model.think_less(true),
                        }),
                    )?;
                    concise = Some((with_note(request, "", ANSWER_NOW), cost));
                    continue;
                }
                // The first reply was paid for too. Its tokens stay out of the counts,
                // which also say how full the context is; the log has them.
                if let Some((_, Some(spent))) = concise
                    && let Some(usage) = response.usage.as_mut()
                {
                    usage.cost_micros = Some(spent + usage.cost_at(price).unwrap_or(0));
                }
                break Ok(response);
            }
            // Asked for, so it is no trouble with the model to put in the log.
            Err(ModelError::Stopped) => break Err(ModelError::Stopped),
            Err(error) => {
                let wait = retry_wait(&error, attempt);
                let time_left = budget.max_wall.saturating_sub(start.elapsed());
                let patient = !rate_limited(&error) || waited + wait <= RATE_LIMIT_PATIENCE;
                let retrying = error.is_retryable()
                    && attempt < max_attempts(&error)
                    && patient
                    && wait < time_left;
                log.append(
                    EventKind::ModelError,
                    json!({
                        "step": step,
                        "attempt": attempt,
                        "message": error.to_string(),
                        "retrying": retrying,
                        "wait_ms": retrying.then_some(wait.as_millis() as u64),
                        "retry_after_ms": error.retry_after().map(|d| d.as_millis() as u64),
                    }),
                )?;
                if !retrying || !sleep_unless(wait, stop) {
                    break Err(error);
                }
                waited += wait;
                attempt += 1;
            }
        }
    };
    if concise.is_some() {
        model.think_less(false);
    }
    Ok(answer)
}

/// What has been put together of an automatically bounded reply that was cut off.
#[derive(Default)]
struct Recovery {
    /// Recoveries asked for so far.
    tries: u32,
    /// The usable text of the pieces so far.
    text: String,
    /// `text` came before a tool call, so it was whole and the next text is separate.
    text_done: bool,
    /// The request that asks for the rest.
    request: Option<ModelRequest>,
    /// What the pieces before the last one cost.
    spent: Option<u64>,
}

impl Recovery {
    /// Keeps what is usable of a reply that was cut off, and returns the note that asks for
    /// the rest. The tool calls are never kept, not even those that look whole.
    fn keep(&mut self, reply: &Message) -> String {
        self.add(usable_text(&reply.text()));
        if !reply.tool_calls.is_empty() {
            self.text_done = true;
            let mut names: Vec<&str> = reply.tool_calls.iter().map(|c| c.name.as_str()).collect();
            names.dedup();
            return format!(
                "Your reply was cut off at the output token limit while it was calling tools ({}). None of its tool calls were run, since their arguments may be incomplete. Make them again in smaller pieces, for example write a large file in several parts with one part in each reply. Think only briefly, and do not repeat the text that came before the calls.",
                names.join(", ")
            );
        }
        if self.text.is_empty() {
            ANSWER_NOW.into()
        } else {
            CONTINUE.into()
        }
    }

    fn add(&mut self, next: &str) {
        if !next.trim().is_empty() {
            self.text = join_text(&self.text, next, self.text_done);
            self.text_done = false;
        }
    }

    fn content(&self) -> Vec<ContentPart> {
        if self.text.is_empty() {
            vec![]
        } else {
            vec![ContentPart::Text(self.text.clone())]
        }
    }

    /// Adds the cost of the earlier pieces to the last one's. Their tokens stay out of the
    /// counts, which also say how full the context is; the log has them.
    fn charge(&self, response: &mut ModelResponse, cost: Option<u64>) {
        if let Some(spent) = self.spent
            && let Some(usage) = response.usage.as_mut()
        {
            usage.cost_micros = Some(spent + cost.unwrap_or(0));
        }
    }
}

/// The text of a cut off reply, or nothing when it is only thinking that a local server
/// left between tags.
fn usable_text(text: &str) -> &str {
    match text.trim_start().strip_prefix("<think>") {
        Some(thought) => match thought.split_once("</think>") {
            Some((_, answer)) if !answer.trim().is_empty() => text,
            _ => "",
        },
        None => text,
    }
}

/// `kept` and the text that continues it, without what the continuation says again: all of
/// `kept` when the model started over, or the last part of it.
fn join_text(kept: &str, next: &str, separate: bool) -> String {
    let before = kept.trim_end();
    let after = next.trim_start();
    if after.starts_with(before.trim_start()) {
        return next.into();
    }
    let again = after.trim_end();
    if again.len() >= MIN_REPEAT && before.trim_start().starts_with(again) {
        return kept.into();
    }
    let window = before.len().saturating_sub(REPEAT_WINDOW);
    let repeated = before
        .char_indices()
        .map(|(at, _)| at)
        .skip_while(|at| *at < window)
        .take_while(|at| before.len() - at >= MIN_REPEAT)
        .find(|at| after.starts_with(&before[*at..]));
    match repeated {
        Some(at) => format!("{before}{}", &after[before.len() - at..]),
        None if separate => format!("{before}\n{after}"),
        None => format!("{kept}{next}"),
    }
}

/// `request` with the reply so far, when there is one, and a note at its end. Without a
/// reply the note joins a message from the user that is already last, since some models want
/// the roles to alternate.
fn with_note(request: &ModelRequest, so_far: &str, note: &str) -> ModelRequest {
    let mut request = request.clone();
    if !so_far.is_empty() {
        request
            .messages
            .push(Message::assistant(Some(so_far.into()), vec![]));
    }
    match request.messages.last_mut() {
        Some(last) if last.role == Role::User => match last.content.last_mut() {
            Some(ContentPart::Text(text)) => {
                text.push_str("\n\n");
                text.push_str(note);
            }
            _ => last.content.push(ContentPart::Text(note.into())),
        },
        _ => request.messages.push(Message::user(note)),
    }
    request
}

/// Sleeps for `wait`, checking `stop` along the way. Returns false when it stopped early.
fn sleep_unless(wait: Duration, stop: &dyn Fn() -> bool) -> bool {
    let until = Instant::now() + wait;
    loop {
        if stop() {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        thread::sleep(left.min(Duration::from_millis(100)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventlog::InMemoryEventLog;
    use makingrest_models::FakeModel;
    use std::fs;

    fn settings(goal: &str, max_steps: u32) -> RunSettings {
        RunSettings {
            goal: goal.into(),
            images: vec![],
            budget: Budget {
                max_steps,
                max_wall: Duration::from_secs(120),
            },
        }
    }

    fn kinds(log: &InMemoryEventLog) -> Vec<EventKind> {
        log.events().iter().map(|e| e.kind).collect()
    }

    #[test]
    fn hello_demo_creates_the_file_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = FakeModel::hello_demo();
        let mut log = InMemoryEventLog::new();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ctx,
            &mut log,
            &settings("make hello.txt", 10),
        )
        .unwrap();

        assert_eq!(
            report.end,
            RunEnd::Finished {
                summary: "Created hello.txt containing the word hello.".into()
            }
        );
        assert_eq!(report.steps, 3);
        assert_eq!(report.tool_calls, 3);
        assert_eq!(
            fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
            "hello"
        );

        let k = kinds(&log);
        assert_eq!(k.first(), Some(&EventKind::RunStarted));
        assert_eq!(k.last(), Some(&EventKind::RunEnded));
        assert_eq!(k.iter().filter(|x| **x == EventKind::ToolCall).count(), 3);
        assert_eq!(k.iter().filter(|x| **x == EventKind::ToolResult).count(), 3);

        // The model saw the result of read_file before it called finish.
        let last_request = model.requests().last().unwrap();
        let fed_back = last_request.messages.last().unwrap();
        assert_eq!(fed_back.text(), "hello");
    }

    #[test]
    fn step_budget_stops_a_run_that_never_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let looping =
            r#"{"tool_calls": [{"name": "read_file", "arguments": {"path": "missing.txt"}}]}"#;
        let script = format!("[{looping}, {looping}, {looping}, {looping}]");
        let mut model = FakeModel::from_json(&script).unwrap();
        let mut log = InMemoryEventLog::new();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ctx,
            &mut log,
            &settings("loop", 2),
        )
        .unwrap();
        assert_eq!(report.end, RunEnd::StepBudgetExhausted);
        assert_eq!(report.steps, 2);
        let failed_reads = log
            .events()
            .iter()
            .filter(|e| e.kind == EventKind::ToolResult && e.data["ok"] == false)
            .count();
        assert_eq!(failed_reads, 2);
    }

    #[test]
    fn zero_wall_clock_budget_ends_before_the_first_step() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = FakeModel::hello_demo();
        let mut log = InMemoryEventLog::new();
        let mut s = settings("anything", 10);
        s.budget.max_wall = Duration::ZERO;
        let report = run(&mut model, &Toolbox::standard(), &ctx, &mut log, &s).unwrap();
        assert_eq!(report.end, RunEnd::WallClockExhausted);
        assert_eq!(report.steps, 0);
        assert!(model.requests().is_empty());
    }

    #[test]
    fn replies_without_tools_get_one_nudge_then_the_run_stops() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model =
            FakeModel::from_json(r#"[{"text": "thinking"}, {"text": "still thinking"}]"#).unwrap();
        let mut log = InMemoryEventLog::new();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ctx,
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        assert_eq!(
            report.end,
            RunEnd::ModelStopped {
                last_text: "still thinking".into()
            }
        );
        let nudges = log
            .events()
            .iter()
            .filter(|e| e.kind == EventKind::UserMessage && e.data["from"] == "runtime")
            .count();
        assert_eq!(nudges, 1);
    }

    #[test]
    fn safeguard_replies_get_one_targeted_recovery_then_a_typed_stop() {
        let dir = tempfile::tempdir().unwrap();
        let declined = json!({"text": "I'm declining this one on ethical grounds."});
        let (_, log, report) = run_script(json!([declined.clone(), declined]), dir.path());
        assert_eq!(
            report.end,
            RunEnd::ProviderDeclined {
                last_text: "I'm declining this one on ethical grounds.".into()
            }
        );
        let recovery = log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::UserMessage && e.data["from"] == "runtime");
        assert_eq!(
            recovery.unwrap().data["text"],
            crate::delegate::SAFEGUARD_RECOVERY
        );
        let errors: Vec<_> = log
            .events()
            .iter()
            .filter(|event| event.kind == EventKind::ModelError)
            .collect();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(|event| {
            event.data["safeguard"] == true
                && event.data["prompt_framing_version"] == crate::delegate::PROMPT_FRAMING_VERSION
                && event.data["stop_response_hash"]
                    .as_str()
                    .is_some_and(|hash| hash.len() == 64)
                && !event.data.to_string().contains("ethical grounds")
        }));
        assert_eq!(errors[0].data["recovery"], true);
        assert_eq!(errors[1].data["recovery"], false);

        let (_, _, report) = run_script(json!([declined, finish()]), dir.path());
        assert_eq!(
            report.end,
            RunEnd::Finished {
                summary: "done".into()
            }
        );

        let declined_finish = json!({
            "text": "I'm not going to do this one on ethical grounds.",
            "tool_calls": [{"name": "finish", "arguments": {"summary": "declined"}}],
        });
        let (_, log, report) = run_script(
            json!([declined_finish.clone(), declined_finish]),
            dir.path(),
        );
        assert!(matches!(report.end, RunEnd::ProviderDeclined { .. }));
        let errors: Vec<_> = log
            .events()
            .iter()
            .filter(|event| event.kind == EventKind::ModelError)
            .collect();
        assert_eq!(errors.len(), 2);
        assert!(
            errors
                .iter()
                .all(|event| event.data["message"] == "provider safeguard finish")
        );
    }

    #[test]
    fn an_identical_short_idle_reply_is_a_provider_decline() {
        let dir = tempfile::tempdir().unwrap();
        let idle = json!({"text": "same short stop"});
        let (_, _, report) = run_script(json!([idle.clone(), idle]), dir.path());
        assert_eq!(
            report.end,
            RunEnd::ProviderDeclined {
                last_text: "same short stop".into()
            }
        );
    }

    const SAFEGUARD_API_ERROR: &str = "API Error: Opus 5.6's safeguards flagged this message (https://www.anthropic.com/legal/aup). Details: `[cyber]`";

    struct SafeguardErrors {
        inner: FakeModel,
        left: u32,
    }

    impl ModelProvider for SafeguardErrors {
        fn name(&self) -> &str {
            "safeguard-errors"
        }

        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.inner.capabilities()
        }

        fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            if self.left > 0 {
                self.left -= 1;
                return Err(ModelError::Rejected(SAFEGUARD_API_ERROR.into()));
            }
            self.inner.complete(request)
        }
    }

    #[test]
    fn safeguard_api_errors_get_one_targeted_recovery_then_a_typed_stop() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = InMemoryEventLog::new();
        let mut model = SafeguardErrors {
            inner: FakeModel::new(vec![]),
            left: 2,
        };
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ToolContext::new(dir.path()),
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        assert!(matches!(report.end, RunEnd::ProviderDeclined { .. }));
        let errors: Vec<_> = log
            .events()
            .iter()
            .filter(|event| event.kind == EventKind::ModelError && event.data["safeguard"] == true)
            .collect();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(|event| {
            event.data["message"] == "provider safeguard error"
                && !event.data.to_string().contains("anthropic.com")
        }));
        assert_eq!(errors[0].data["recovery"], true);
        assert_eq!(errors[1].data["recovery"], false);
    }

    #[test]
    fn a_safeguard_api_error_can_be_followed_by_completed_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = InMemoryEventLog::new();
        let mut model = SafeguardErrors {
            inner: FakeModel::from_json(&json!([finish()]).to_string()).unwrap(),
            left: 1,
        };
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ToolContext::new(dir.path()),
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        assert!(matches!(report.end, RunEnd::Finished { .. }));
        assert!(log.events().iter().any(|event| {
            event.kind == EventKind::UserMessage
                && event.data["text"] == crate::delegate::SAFEGUARD_RECOVERY
        }));
    }

    /// Runs `script` and returns the model, the log, and the report.
    fn run_script(script: Value, dir: &Path) -> (FakeModel, InMemoryEventLog, RunReport) {
        let mut model = FakeModel::from_json(&script.to_string()).unwrap();
        let mut log = InMemoryEventLog::new();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ToolContext::new(dir),
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        (model, log, report)
    }

    fn thinking_only() -> Value {
        json!({
            "reasoning": "Let me think about every case.",
            "finish_reason": "length",
            "usage": {"prompt_tokens": 70_000, "completion_tokens": 900, "cost_micros": 40},
        })
    }

    fn finish() -> Value {
        json!({
            "tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}],
            "usage": {"prompt_tokens": 70_000, "completion_tokens": 50, "cost_micros": 5},
        })
    }

    #[test]
    fn a_reply_that_was_all_thinking_is_asked_for_again_with_a_note_to_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (model, log, report) = run_script(json!([thinking_only(), finish()]), dir.path());
        assert_eq!(
            report.end,
            RunEnd::Finished {
                summary: "done".into()
            }
        );
        assert_eq!(report.steps, 1, "the retry is the same step");
        let asked = model.requests();
        assert_eq!(asked.len(), 2);
        assert_ne!(asked[0], asked[1], "never the same request again");
        assert!(
            asked[1]
                .messages
                .last()
                .unwrap()
                .text()
                .contains(ANSWER_NOW)
        );
        assert_eq!(asked[0].messages.len(), asked[1].messages.len());

        let errors: Vec<_> = log
            .events()
            .iter()
            .filter(|e| e.kind == EventKind::ModelError)
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].data["truncated"], true);
        assert_eq!(errors[0].data["retrying"], true);
        assert_eq!(errors[0].data["usage"]["completion_tokens"], 900);
    }

    #[test]
    fn replies_that_are_all_thinking_are_retried_once_each_and_then_the_run_ends() {
        let dir = tempfile::tempdir().unwrap();
        let script = Value::Array(vec![thinking_only(); 10]);
        let (model, _, report) = run_script(script, dir.path());
        assert_eq!(
            report.end,
            RunEnd::ModelStopped {
                last_text: String::new()
            }
        );
        let asked = model.requests();
        assert_eq!(asked.len(), 4, "two steps, each tried twice");
        for pair in asked.windows(2) {
            assert_ne!(pair[0], pair[1]);
        }
    }

    #[test]
    fn a_cut_off_answer_is_kept_and_not_asked_for_again() {
        let dir = tempfile::tempdir().unwrap();
        let (model, log, report) = run_script(
            json!([{"text": "The first half of", "finish_reason": "length"}, finish()]),
            dir.path(),
        );
        assert_eq!(report.steps, 2);
        let next = &model.requests()[1].messages;
        assert_eq!(next[next.len() - 2].text(), "The first half of");
        assert_eq!(next[next.len() - 1].text(), CUT_OFF);
        assert!(!kinds(&log).contains(&EventKind::ModelError));
    }

    #[test]
    fn tool_calls_in_a_cut_off_reply_are_answered_but_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let (model, _, report) = run_script(
            json!([
                {
                    "tool_calls": [{"name": "write_file", "arguments": {"path": "half.txt", "content": "cut"}}],
                    "finish_reason": "max_tokens"
                },
                finish(),
            ]),
            dir.path(),
        );
        assert!(matches!(report.end, RunEnd::Finished { .. }));
        assert!(!dir.path().join("half.txt").exists());
        let next = &model.requests()[1].messages;
        let answer = &next[next.len() - 2];
        assert_eq!(answer.role, Role::Tool);
        assert!(answer.is_error);
    }

    /// Records what it is asked to change, and answers from a script.
    struct Adjustable {
        inner: FakeModel,
        raised: u32,
        less: Vec<bool>,
        /// Whether less thinking was on for each request.
        sent_with_less: Vec<bool>,
    }

    impl ModelProvider for Adjustable {
        fn name(&self) -> &str {
            "adjustable"
        }

        fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            self.sent_with_less
                .push(self.less.last().copied().unwrap_or(false));
            self.inner.complete(request)
        }

        fn raise_output_limit(&mut self, _: &ModelResponse) -> Option<u32> {
            self.raised += 1;
            Some(131_072)
        }

        fn think_less(&mut self, on: bool) -> bool {
            self.less.push(on);
            on
        }
    }

    #[test]
    fn the_retry_thinks_less_with_more_room_and_counts_what_both_replies_cost() {
        let script = json!([thinking_only(), finish(), finish()]).to_string();
        let mut model = Adjustable {
            inner: FakeModel::from_json(&script).unwrap(),
            raised: 0,
            less: vec![],
            sent_with_less: vec![],
        };
        let mut log = InMemoryEventLog::new();
        let request = ModelRequest {
            messages: vec![Message::user("go")],
            tools: vec![],
        };
        let mut ask = |model: &mut Adjustable, stop: bool| {
            complete_with_retry(
                model,
                &request,
                &mut log,
                1,
                Instant::now(),
                settings("g", 5).budget,
                &|| stop,
                None,
            )
            .unwrap()
            .unwrap()
        };
        let reply = ask(&mut model, false);
        assert_eq!(reply.message.tool_calls.len(), 1);
        let usage = reply.usage.unwrap();
        assert_eq!(usage.cost_micros, Some(45));
        assert_eq!(usage.completion_tokens, 50);
        ask(&mut model, false);
        assert_eq!(model.raised, 1);
        assert_eq!(model.less, [true, false]);
        assert_eq!(model.sent_with_less, [false, true, false]);

        // A run that is stopping does not pay for another try.
        model.inner = FakeModel::from_json(&json!([thinking_only()]).to_string()).unwrap();
        assert!(ask(&mut model, true).only_thinking());
        let retry = &log.events()[0].data;
        assert_eq!(retry["output_limit"], 131_072);
        assert_eq!(retry["less_thinking"], true);
    }

    const AUTOMATIC: AutomaticOutput = AutomaticOutput {
        max_output_tokens: Some(16_000),
        low_reasoning: true,
    };

    /// A scripted model that takes automatic limits, unless the config sets its own, and
    /// keeps the ones each request went out with.
    struct Bounded {
        inner: FakeModel,
        configured: bool,
        controls: AutomaticOutput,
        sent: Vec<AutomaticOutput>,
        raised: u32,
        less: Vec<bool>,
    }

    impl Bounded {
        fn new(script: Value) -> Self {
            Self {
                inner: FakeModel::from_json(&script.to_string()).unwrap(),
                configured: false,
                controls: AutomaticOutput::default(),
                sent: vec![],
                raised: 0,
                less: vec![],
            }
        }

        fn ask(
            &mut self,
            automatic: AutomaticOutput,
            stop: &dyn Fn() -> bool,
        ) -> (Result<ModelResponse, ModelError>, InMemoryEventLog) {
            let mut log = InMemoryEventLog::new();
            let request = ModelRequest {
                messages: vec![Message::user("go")],
                tools: vec![],
            };
            let budget = settings("g", 5).budget;
            let now = Instant::now();
            let reply = complete_with_output(
                self, &request, &mut log, 1, now, budget, stop, None, automatic,
            )
            .unwrap();
            (reply, log)
        }

        fn asked(&self, request: usize) -> &[Message] {
            &self.inner.requests()[request].messages
        }

        /// Every request had the same limits, nothing was raised, and none are left on.
        fn assert_same_limits(&self, requests: usize) {
            assert_eq!(self.sent, vec![AUTOMATIC; requests]);
            assert_eq!(self.raised, 0);
            assert!(self.less.is_empty());
            assert_eq!(self.controls, AutomaticOutput::default());
        }
    }

    impl ModelProvider for Bounded {
        fn name(&self) -> &str {
            "bounded"
        }

        fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            self.sent.push(self.controls);
            self.inner.complete(request)
        }

        fn raise_output_limit(&mut self, _: &ModelResponse) -> Option<u32> {
            self.raised += 1;
            None
        }

        fn think_less(&mut self, on: bool) -> bool {
            self.less.push(on);
            false
        }

        fn automatic_output(&mut self, controls: AutomaticOutput) -> AutomaticOutput {
            self.controls = controls;
            if self.configured {
                AutomaticOutput::default()
            } else {
                controls
            }
        }
    }

    fn cut_text(text: &str) -> Value {
        json!({
            "text": text,
            "finish_reason": "length",
            "usage": {"prompt_tokens": 100, "completion_tokens": 16_000, "cost_micros": 40},
        })
    }

    fn cut_call(text: Option<&str>) -> Value {
        json!({
            "text": text,
            "tool_calls": [
                {"name": "read_file", "arguments": {"path": "whole.txt"}},
                {"name": "write_file", "arguments": {"path": "half.txt", "content": "cut"}},
            ],
            "finish_reason": "max_tokens",
        })
    }

    #[test]
    fn bounded_text_is_continued_into_one_reply() {
        let mut last = finish();
        last["text"] = json!(" the third.");
        let mut model = Bounded::new(json!([
            cut_text("The first part,"),
            cut_text(" the second part,"),
            last,
        ]));
        let (reply, log) = model.ask(AUTOMATIC, &|| false);
        let reply = reply.unwrap();
        assert_eq!(
            reply.message.text(),
            "The first part, the second part, the third."
        );
        assert_eq!(reply.message.tool_calls.len(), 1);
        assert!(!reply.truncated());
        assert_eq!(reply.usage.unwrap().cost_micros, Some(85));
        assert_eq!(reply.usage.unwrap().completion_tokens, 50);
        model.assert_same_limits(3);

        // Each request has the original conversation and all the text so far, once.
        let asked = model.asked(2);
        assert_eq!(asked.len(), 3);
        assert_eq!(asked[1].role, Role::Assistant);
        assert_eq!(asked[1].text(), "The first part, the second part,");
        assert_eq!(asked[2].text(), CONTINUE);
        assert!(
            log.events()
                .iter()
                .all(|e| e.data["truncated"] == true && e.data["retrying"] == true)
        );
        assert_eq!(log.events().len(), 2);
    }

    #[test]
    fn bounded_thinking_is_asked_for_again_with_the_same_limits() {
        for thinking in [
            thinking_only(),
            cut_text("<think>so first"),
            cut_text("<think>so first</think>\n"),
        ] {
            let mut model = Bounded::new(json!([thinking, finish()]));
            let (reply, _) = model.ask(AUTOMATIC, &|| false);
            let reply = reply.unwrap();
            assert_eq!(reply.message.text(), "");
            assert_eq!(reply.message.tool_calls.len(), 1);
            assert_eq!(reply.usage.unwrap().cost_micros, Some(45));
            assert_eq!(model.asked(1).len(), 1);
            assert!(model.asked(1)[0].text().ends_with(ANSWER_NOW));
            model.assert_same_limits(2);
        }
    }

    #[test]
    fn bounded_tool_calls_are_asked_for_in_smaller_pieces_and_never_returned() {
        for text in [None, Some("I will write it.")] {
            let mut model = Bounded::new(json!([cut_call(text), finish()]));
            let (reply, log) = model.ask(AUTOMATIC, &|| false);
            let reply = reply.unwrap();
            let names: Vec<_> = reply.message.tool_calls.iter().map(|c| &c.name).collect();
            assert_eq!(names, ["finish"]);
            assert_eq!(reply.message.text(), text.unwrap_or(""));
            let asked = model.asked(1);
            assert_eq!(asked.len(), if text.is_some() { 3 } else { 1 });
            assert!(asked.iter().all(|m| m.tool_calls.is_empty()));
            let note = asked.last().unwrap().text();
            assert!(note.contains("smaller pieces"), "{note}");
            assert!(note.contains("read_file, write_file"), "{note}");
            assert_eq!(
                log.events()[0].data["tool_calls_not_run"][1]["name"],
                "write_file"
            );
            model.assert_same_limits(2);
        }
    }

    #[test]
    fn mixed_cut_offs_keep_the_text_and_share_the_two_recoveries() {
        let mut last = finish();
        last["text"] = json!("In parts.");
        let mut model = Bounded::new(json!([cut_call(Some("Writing.")), thinking_only(), last]));
        let (reply, _) = model.ask(AUTOMATIC, &|| false);
        assert_eq!(reply.unwrap().message.text(), "Writing.\nIn parts.");
        assert_eq!(model.asked(2).last().unwrap().text(), CONTINUE);
        model.assert_same_limits(3);
    }

    #[test]
    fn exhausted_recovery_returns_the_text_without_calls_or_a_token_error() {
        for shape in [cut_text("Some text"), thinking_only(), cut_call(None)] {
            let mut model = Bounded::new(Value::Array(vec![shape.clone(); 5]));
            let (reply, log) = model.ask(AUTOMATIC, &|| false);
            let reply = reply.unwrap();
            assert!(reply.message.tool_calls.is_empty());
            assert!(!reply.truncated());
            assert_eq!(
                reply.finish_reason.as_deref(),
                Some(LENGTH_RECOVERY_EXHAUSTED)
            );
            assert_eq!(reply.message.text(), shape["text"].as_str().unwrap_or(""));
            model.assert_same_limits(3);
            let retrying: Vec<_> = log.events().iter().map(|e| &e.data["retrying"]).collect();
            assert_eq!(retrying, [true, true, false]);
        }
    }

    #[test]
    fn a_stop_ends_bounded_recovery_without_another_request() {
        for (stop_after, requests) in [(0, 1), (1, 2)] {
            let mut model = Bounded::new(Value::Array(vec![cut_call(Some("Text")); 5]));
            let checks = std::cell::Cell::new(0);
            let (reply, log) = model.ask(AUTOMATIC, &|| {
                checks.set(checks.get() + 1);
                checks.get() > stop_after
            });
            assert_eq!(reply, Err(ModelError::Stopped));
            assert_eq!(log.events().last().unwrap().data["retrying"], false);
            model.assert_same_limits(requests);
        }
    }

    #[test]
    fn a_failed_bounded_call_leaves_no_limits_on_for_the_next_role() {
        let mut model = Bounded::new(json!([cut_text("Some text")]));
        let (reply, _) = model.ask(AUTOMATIC, &|| false);
        assert_eq!(reply, Err(ModelError::ScriptExhausted));
        model.assert_same_limits(2);

        model.inner = FakeModel::from_json(&json!([finish()]).to_string()).unwrap();
        model.sent.clear();
        let (reply, _) = model.ask(AutomaticOutput::default(), &|| false);
        assert!(reply.is_ok());
        assert_eq!(model.sent, [AutomaticOutput::default()]);
    }

    #[test]
    fn a_limit_from_the_config_keeps_the_ordinary_handling() {
        for shape in [cut_text("Some text"), cut_call(None), thinking_only()] {
            let run = |automatic| {
                let mut model = Bounded::new(json!([shape, shape, finish()]));
                model.configured = true;
                let (reply, log) = model.ask(automatic, &|| false);
                let events: Vec<_> = log.events().iter().map(|e| e.data.clone()).collect();
                let asked = model.inner.requests().to_vec();
                (reply.unwrap(), events, asked, model.raised, model.less)
            };
            let explicit = run(AUTOMATIC);
            assert_eq!(explicit, run(AutomaticOutput::default()));
            assert!(explicit.0.truncated());
            assert!(explicit.3 > 0);
        }
    }

    #[test]
    fn a_continuation_does_not_repeat_the_text_before_it() {
        let kept = "First we read the file. Then we change the header";
        for (next, joined) in [
            (" and build.", format!("{kept} and build.")),
            // It started over, wholly or only for the last sentence.
            (
                "First we read the file. Then we change the header and build.",
                format!("{kept} and build."),
            ),
            (
                "\nThen we change the header and build.",
                format!("{kept} and build."),
            ),
            ("First we read the file.", kept.to_string()),
            ("we change the header", kept.to_string()),
            // Too short to be sure of.
            ("header", format!("{kept}header")),
        ] {
            assert_eq!(join_text(kept, next, false), joined, "{next}");
        }
        assert_eq!(join_text("", "text", false), "text");
        assert_eq!(join_text("One.", "Two.", true), "One.\nTwo.");
        assert_eq!(
            join_text("naïve – übergrößen", "– übergrößen étés", false),
            "naïve – übergrößen étés"
        );
        let long = "é".repeat(REPEAT_WINDOW);
        assert_eq!(join_text(&long, "x", false), format!("{long}x"));
    }

    /// Fails once with a rate limit, then hands over to the hello demo script.
    struct RateLimitedOnce {
        retry_after: Option<Duration>,
        failed: bool,
        inner: FakeModel,
    }

    impl ModelProvider for RateLimitedOnce {
        fn name(&self) -> &str {
            "rate-limited"
        }

        fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
            if !self.failed {
                self.failed = true;
                return Err(ModelError::Http {
                    status: 429,
                    body: "slow down".into(),
                    retry_after: self.retry_after,
                });
            }
            self.inner.complete(request)
        }
    }

    #[test]
    fn retry_waits_follow_retry_after_with_a_cap_and_fall_back_to_backoff() {
        let http = |retry_after| ModelError::Http {
            status: 429,
            body: String::new(),
            retry_after,
        };
        assert_eq!(
            retry_wait(&http(Some(Duration::from_millis(300))), 1),
            Duration::from_millis(300)
        );
        assert_eq!(
            retry_wait(&http(Some(Duration::from_secs(3600))), 1),
            MAX_RETRY_WAIT
        );
        assert_eq!(retry_wait(&http(None), 1), Duration::from_secs(5));
        assert_eq!(retry_wait(&http(None), 2), Duration::from_secs(10));
        assert_eq!(retry_wait(&http(None), 4), Duration::from_secs(40));
        assert_eq!(retry_wait(&http(None), 5), MAX_RETRY_WAIT);
        assert_eq!(max_attempts(&http(None)), MAX_RATE_LIMIT_ATTEMPTS);
        // A provider that keeps asking for 5 seconds gets the growing backoff after the
        // first wait, so ten attempts span minutes, not 20 seconds.
        let short = || http(Some(Duration::from_secs(5)));
        assert_eq!(retry_wait(&short(), 1), Duration::from_secs(5));
        assert_eq!(retry_wait(&short(), 2), Duration::from_secs(10));
        assert_eq!(retry_wait(&short(), 3), Duration::from_secs(20));
        let spread: Duration = (1..MAX_RATE_LIMIT_ATTEMPTS)
            .map(|a| retry_wait(&short(), a))
            .scan(Duration::ZERO, |total, w| {
                *total += w;
                Some(*total)
            })
            .take_while(|total| *total <= RATE_LIMIT_PATIENCE)
            .last()
            .unwrap();
        assert!(spread >= Duration::from_secs(120), "{spread:?}");
        let server = ModelError::Http {
            status: 503,
            body: String::new(),
            retry_after: None,
        };
        assert_eq!(retry_wait(&server, 2), Duration::from_secs(4));
        assert_eq!(max_attempts(&server), MAX_MODEL_ATTEMPTS);
        assert_eq!(
            retry_wait(&ModelError::Transport("reset".into()), 1),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn a_short_retry_after_is_used_instead_of_the_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = RateLimitedOnce {
            retry_after: Some(Duration::from_millis(50)),
            failed: false,
            inner: FakeModel::hello_demo(),
        };
        let mut log = InMemoryEventLog::new();
        let started = Instant::now();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ctx,
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        assert!(matches!(report.end, RunEnd::Finished { .. }));
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "waited {:?}, so the 2 second backoff was used",
            started.elapsed()
        );
        let error = log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::ModelError)
            .unwrap();
        assert_eq!(error.data["retrying"], true);
        assert_eq!(error.data["wait_ms"], 50);
        assert_eq!(error.data["retry_after_ms"], 50);
    }

    #[test]
    fn a_retry_after_longer_than_the_time_left_ends_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = RateLimitedOnce {
            retry_after: Some(Duration::from_secs(30)),
            failed: false,
            inner: FakeModel::hello_demo(),
        };
        let mut log = InMemoryEventLog::new();
        let mut s = settings("g", 10);
        s.budget.max_wall = Duration::from_secs(5);
        let report = run(&mut model, &Toolbox::standard(), &ctx, &mut log, &s).unwrap();
        assert!(matches!(report.end, RunEnd::ModelFailed { .. }));
        let error = log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::ModelError)
            .unwrap();
        assert_eq!(error.data["retrying"], false);
        assert_eq!(error.data["retry_after_ms"], 30_000);
    }

    #[test]
    fn a_stop_cuts_the_retry_wait_short() {
        let mut model = RateLimitedOnce {
            retry_after: Some(Duration::from_secs(30)),
            failed: false,
            inner: FakeModel::hello_demo(),
        };
        let mut log = InMemoryEventLog::new();
        let request = ModelRequest {
            messages: vec![Message::user("g")],
            tools: vec![],
        };
        let budget = Budget {
            max_steps: 10,
            max_wall: Duration::from_secs(120),
        };
        let started = Instant::now();
        let asked = Instant::now();
        let stop = move || asked.elapsed() > Duration::from_millis(200);
        let result = complete_with_retry(
            &mut model, &request, &mut log, 1, started, budget, &stop, None,
        )
        .unwrap();
        assert!(result.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn model_errors_end_the_run_and_are_logged() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = FakeModel::new(vec![]);
        let mut log = InMemoryEventLog::new();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ctx,
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        assert!(matches!(report.end, RunEnd::ModelFailed { .. }));
        let error = log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::ModelError)
            .unwrap();
        assert_eq!(error.data["retrying"], false);
    }

    #[test]
    fn unknown_tools_are_reported_back_and_the_run_continues() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = FakeModel::from_json(
            r#"[{"tool_calls": [{"name": "teleport"}]}, {"tool_calls": [{"name": "finish", "arguments": {"summary": "gave up"}}]}]"#,
        )
        .unwrap();
        let mut log = InMemoryEventLog::new();
        let report = run(
            &mut model,
            &Toolbox::standard(),
            &ctx,
            &mut log,
            &settings("g", 10),
        )
        .unwrap();
        assert_eq!(
            report.end,
            RunEnd::Finished {
                summary: "gave up".into()
            }
        );
        let second = &model.requests()[1];
        assert!(
            second
                .messages
                .last()
                .unwrap()
                .text()
                .contains("unknown tool")
        );
    }

    #[test]
    fn images_reach_the_model_but_only_labels_reach_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let mut model = FakeModel::hello_demo();
        let mut log = InMemoryEventLog::new();
        let mut s = settings("describe", 10);
        s.images.push(GoalImage {
            label: "shot.png (4 bytes)".into(),
            url: "data:image/png;base64,AAAA".into(),
            file: None,
        });
        run(&mut model, &Toolbox::standard(), &ctx, &mut log, &s).unwrap();
        let first = &model.requests()[0];
        assert_eq!(first.messages[1].content.len(), 2);
        let logged = serde_json::to_string(log.events()).unwrap();
        assert!(logged.contains("shot.png (4 bytes)"));
        assert!(!logged.contains("base64,AAAA"));
    }
}
