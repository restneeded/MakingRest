//! Token estimates for deciding when to compact.
//!
//! The runtime does not ship a tokenizer, since every model family counts differently.
//! The estimate is: one token per four characters of text (rounded up), four tokens of
//! overhead per message, 1,000 tokens per attached image, tool call names and arguments
//! counted as text, and the JSON of the tool definitions counted as text once. When the
//! provider reports how many tokens the last request used, the larger of the two numbers
//! wins. English prose and code usually come in at three to four characters per token,
//! so this tends to undercount dense text slightly. The default threshold leaves headroom
//! for that.

use makingrest_models::{ContentPart, Message, ToolSpec};

/// Compact when the conversation reaches this many tokens, unless a smaller limit applies.
pub const DEFAULT_COMPACT_AT: usize = 256_000;
/// Share of a model's context window to use as the threshold when the window is known.
pub const WINDOW_SHARE_PERCENT: usize = 80;
/// Tokens counted for each attached image.
pub const IMAGE_TOKENS: usize = 1_000;
const MESSAGE_OVERHEAD: usize = 4;

fn text_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

pub fn estimate_message(message: &Message) -> usize {
    let content: usize = message
        .content
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => text_tokens(text),
            ContentPart::ImageUrl(_) => IMAGE_TOKENS,
        })
        .sum();
    let calls: usize = message
        .tool_calls
        .iter()
        .map(|call| text_tokens(&call.name) + text_tokens(&call.arguments))
        .sum();
    MESSAGE_OVERHEAD + content + calls
}

/// The estimated size of a request: every message plus the tool definitions.
pub fn estimate_request(messages: &[Message], tools: &[ToolSpec]) -> usize {
    let tool_text: usize = tools
        .iter()
        .map(|t| {
            text_tokens(&t.name)
                + text_tokens(&t.description)
                + text_tokens(&t.parameters.to_string())
        })
        .sum();
    messages.iter().map(estimate_message).sum::<usize>() + tool_text
}

/// The token count that triggers compaction: `compact_at`, or 80 percent of the model's
/// context window when that is smaller.
pub fn compaction_threshold(compact_at: usize, context_window: Option<usize>) -> usize {
    match context_window {
        Some(window) => compact_at.min(window * WINDOW_SHARE_PERCENT / 100),
        None => compact_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_images_and_calls_are_counted() {
        let plain = Message::user("abcdefgh");
        assert_eq!(estimate_message(&plain), MESSAGE_OVERHEAD + 2);
        let with_image =
            Message::user_with_images("abcd", vec!["data:image/png;base64,AAAA".into()]);
        assert_eq!(
            estimate_message(&with_image),
            MESSAGE_OVERHEAD + 1 + IMAGE_TOKENS
        );
        let call = Message::assistant(
            None,
            vec![makingrest_models::ToolCall {
                id: "1".into(),
                name: "shell".into(),
                arguments: "{\"command\":\"ls\"}".into(),
            }],
        );
        assert_eq!(estimate_message(&call), MESSAGE_OVERHEAD + 2 + 4);
    }

    #[test]
    fn smaller_windows_lower_the_threshold() {
        assert_eq!(compaction_threshold(DEFAULT_COMPACT_AT, None), 256_000);
        assert_eq!(
            compaction_threshold(DEFAULT_COMPACT_AT, Some(1_000_000)),
            256_000
        );
        assert_eq!(
            compaction_threshold(DEFAULT_COMPACT_AT, Some(128_000)),
            102_400
        );
    }
}
