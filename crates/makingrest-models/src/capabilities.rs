//! What a model can do and how much it can hold. The agent uses this to refuse inputs a
//! model cannot take, and later phases will use the context window to decide when to
//! compact. The built in table is a best guess from the model name. Anything it gets wrong
//! can be fixed in the config file.

use crate::registry::ProviderKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    /// Accepts tool definitions and returns tool calls. MakingRest needs this.
    pub tools: bool,
    /// Accepts image input.
    pub images: bool,
    /// Produces reasoning that may need to be sent back on later turns.
    pub reasoning: bool,
    /// Tokens the model can take in, prompt and reply together.
    pub context_window: u32,
    /// Tokens to allow for one reply, where the API asks for a limit.
    pub max_output_tokens: u32,
    /// What the model costs, when it is known: free models, local servers, and prices
    /// set in the config file. A provider that reports the cost of each reply, as
    /// OpenRouter does, needs none.
    pub price: Option<Price>,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            tools: true,
            images: false,
            reasoning: false,
            context_window: 32_768,
            max_output_tokens: 4_096,
            price: None,
        }
    }
}

/// Prices per million tokens, in millionths of a US dollar, so $3.00 is 3_000_000.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    /// For input read from the provider's cache. None charges it as plain input.
    pub cached: Option<u64>,
}

impl Price {
    pub const FREE: Price = Price {
        input: 0,
        output: 0,
        cached: None,
    };

    /// From dollars per million tokens, as the config file and price pages give them.
    pub fn from_dollars(input: f64, output: f64, cached: Option<f64>) -> Self {
        let micros = |d: f64| (d.max(0.0) * 1e6).round() as u64;
        Self {
            input: micros(input),
            output: micros(output),
            cached: cached.map(micros),
        }
    }

    /// The cost of one reply, in millionths of a dollar. `cached` is the part of `input`
    /// served from the cache.
    pub fn cost_micros(&self, input: u64, cached: u64, output: u64) -> u64 {
        let cached = cached.min(input);
        let per = |tokens: u64, price: u64| u128::from(tokens) * u128::from(price);
        let total = per(input - cached, self.input)
            + per(cached, self.cached.unwrap_or(self.input))
            + per(output, self.output);
        u64::try_from((total + 500_000) / 1_000_000).unwrap_or(u64::MAX)
    }
}

/// Values from the config file. Each one that is set replaces the built in guess.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityOverrides {
    pub tools: Option<bool>,
    pub images: Option<bool>,
    pub reasoning: Option<bool>,
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
    /// Set from the prices on a model's config entry, not read on its own.
    #[serde(skip)]
    pub price: Option<Price>,
}

impl Capabilities {
    pub fn apply(mut self, o: &CapabilityOverrides) -> Self {
        if let Some(v) = o.tools {
            self.tools = v;
        }
        if let Some(v) = o.images {
            self.images = v;
        }
        if let Some(v) = o.reasoning {
            self.reasoning = v;
        }
        if let Some(v) = o.context_window {
            self.context_window = v;
        }
        if let Some(v) = o.max_output_tokens {
            self.max_output_tokens = v;
        }
        if let Some(v) = o.price {
            self.price = Some(v);
        }
        self
    }

    /// A short description such as `tools, images, 200000 token context`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.tools {
            parts.push("tools".to_string());
        } else {
            parts.push("no tools".to_string());
        }
        if self.images {
            parts.push("images".to_string());
        }
        if self.reasoning {
            parts.push("reasoning".to_string());
        }
        parts.push(format!("{} token context", self.context_window));
        parts.join(", ")
    }
}

fn caps(
    images: bool,
    reasoning: bool,
    context_window: u32,
    max_output_tokens: u32,
) -> Capabilities {
    Capabilities {
        tools: true,
        images,
        reasoning,
        context_window,
        max_output_tokens,
        price: None,
    }
}

/// Built in providers that run on the user's own machine.
pub fn is_local_preset(provider: &str) -> bool {
    matches!(provider, "ollama" | "lmstudio" | "vllm" | "llamacpp")
}

/// True for a local preset, or for any provider whose base URL points at this machine
/// (`localhost`, `127.x.x.x`, `::1`, or `0.0.0.0`).
pub fn is_local_server(provider: &str, base_url: &str) -> bool {
    is_local_preset(provider) || is_loopback_url(base_url)
}

fn is_loopback_url(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.starts_with("127.")
        || host == "::1"
        || host == "0.0.0.0"
}

/// The built in guess for `model`. `local` says whether the server runs on this machine,
/// as `is_local_server` decides.
///
/// Models the table does not know are assumed to take images on hosted providers, which
/// refuse the request themselves when a model cannot. On local servers they are assumed
/// to be text only, because some local servers drop images without saying so. The context
/// window of a local server depends on how it was started, so the guess there is small.
pub fn builtin(kind: ProviderKind, model: &str, local: bool) -> Capabilities {
    let mut found = builtin_shape(kind, model, local);
    // A model on this machine costs nothing per token, and OpenRouter's `:free` variants
    // cost nothing. Other prices change too often to keep a table of them here.
    if local || model.to_ascii_lowercase().ends_with(":free") {
        found.price = Some(Price::FREE);
    }
    found
}

fn builtin_shape(kind: ProviderKind, model: &str, local: bool) -> Capabilities {
    let full = model.to_ascii_lowercase();
    // OpenRouter and similar use `vendor/model`. The part after the slash names the model.
    let m = full.rsplit('/').next().unwrap_or(&full).to_string();
    let has = |needle: &str| m.contains(needle);

    if kind == ProviderKind::Anthropic || has("claude") {
        let claude = Claude::parse(&m);
        return caps(
            true,
            claude.reasoning(),
            claude.context_window(),
            claude.max_output(),
        );
    }
    if kind == ProviderKind::Gemini || has("gemini") {
        let reasoning = has("2.5") || has("gemini-3") || has("thinking");
        return caps(true, reasoning, 1_048_576, 8_192);
    }
    if has("gpt-5") {
        return caps(true, true, 400_000, 16_384);
    }
    if has("gpt-4.1") {
        return caps(true, false, 1_047_576, 16_384);
    }
    if has("gpt-4o") {
        return caps(true, false, 128_000, 16_384);
    }
    if m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        return caps(!m.starts_with("o1-mini"), true, 200_000, 16_384);
    }
    if has("gpt-3.5") {
        return caps(false, false, 16_385, 4_096);
    }
    if has("grok") {
        let reasoning = has("grok-4") || has("mini") || has("reasoning");
        let images = has("grok-4") || has("vision");
        let window = if has("grok-4") { 256_000 } else { 131_072 };
        return caps(images, reasoning, window, 8_192);
    }
    // UncensuredAI's models: only GLM Flash takes pictures there.
    if has("abliterated") {
        let images = has("glm") && has("flash");
        let reasoning = has("kimi") || has("deepseek") || has("qwen");
        return caps(images, reasoning, 128_000, 8_192);
    }
    if has("deepseek") {
        let reasoning = has("reasoner") || has("r1");
        return caps(false, reasoning, 128_000, 8_192);
    }

    let images = has("vision")
        || has("llava")
        || has("-vl")
        || has("vl-")
        || has("pixtral")
        || has("gemma3")
        || has("gemma-3")
        || has("llama-4")
        || has("llama4")
        || has("minicpm-v")
        || has("moondream");
    let reasoning = has("qwq") || has("qwen3") || has("r1") || has("thinking") || has("magistral");

    if local {
        return caps(images, reasoning, 8_192, 4_096);
    }
    caps(true, reasoning, 128_000, 8_192)
}

/// How a Claude model takes its thinking settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeThinking {
    /// Claude 4.6 and later: `{type: "adaptive"}`, with depth set by `effort`. A token
    /// budget is refused. `summarize` says the model hides its reasoning unless asked for
    /// a summary with `display: "summarized"`.
    Adaptive { summarize: bool },
    /// Earlier models: `{type: "enabled", budget_tokens}`, only when a budget is set.
    Budget,
    /// Models without extended thinking.
    None,
}

/// A Claude model as its id names it: family and version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claude {
    family: ClaudeFamily,
    /// Major and minor version, such as (4, 5). (0, 0) when the id has none.
    version: (u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeFamily {
    Opus,
    Sonnet,
    Haiku,
    /// Fable and Mythos, which are newer than any version number says.
    Frontier,
    Unknown,
}

impl Claude {
    /// Reads ids such as `claude-opus-5-5`, `claude-sonnet-4-5-20250929`,
    /// `claude-3-7-sonnet-20250219`, `anthropic.claude-haiku-4-5-v1:0`, or
    /// `anthropic/claude-sonnet-4.5`. Dates and other long numbers are skipped.
    pub fn parse(model: &str) -> Self {
        let m = model.to_ascii_lowercase();
        let family = if m.contains("fable") || m.contains("mythos") {
            ClaudeFamily::Frontier
        } else if m.contains("opus") {
            ClaudeFamily::Opus
        } else if m.contains("sonnet") {
            ClaudeFamily::Sonnet
        } else if m.contains("haiku") {
            ClaudeFamily::Haiku
        } else {
            ClaudeFamily::Unknown
        };
        let after = m.find("claude").map_or(m.as_str(), |i| &m[i..]);
        let numbers: Vec<u32> = after
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty() && t.len() <= 2 && t.chars().all(|c| c.is_ascii_digit()))
            .filter_map(|t| t.parse().ok())
            .collect();
        let version = match numbers.as_slice() {
            [major, minor, ..] => (*major, *minor),
            [major] => (*major, 0),
            [] => (0, 0),
        };
        Self { family, version }
    }

    /// Claude 4.6 and later, Haiku 5 and later, and Fable and Mythos.
    fn adaptive(self) -> bool {
        match self.family {
            ClaudeFamily::Frontier => true,
            ClaudeFamily::Haiku => self.version >= (5, 0),
            ClaudeFamily::Opus | ClaudeFamily::Sonnet | ClaudeFamily::Unknown => {
                self.version >= (4, 6)
            }
        }
    }

    pub fn thinking(self) -> ClaudeThinking {
        if self.adaptive() {
            // Claude Opus 4.6 and Sonnet 4.6 summarize by default. Later models do not.
            let summarize = self.family == ClaudeFamily::Frontier || self.version >= (4, 7);
            ClaudeThinking::Adaptive { summarize }
        } else if self.reasoning() {
            ClaudeThinking::Budget
        } else {
            ClaudeThinking::None
        }
    }

    fn reasoning(self) -> bool {
        self.adaptive() || self.version >= (4, 0) || self.version == (3, 7)
    }

    fn context_window(self) -> u32 {
        if self.adaptive() { 1_000_000 } else { 200_000 }
    }

    /// The most the API allows in one reply, or `None` for an id MakingRest does not
    /// recognise.
    pub fn output_limit(self) -> Option<u32> {
        match (self.family, self.version) {
            _ if self.adaptive() => Some(128_000),
            (ClaudeFamily::Opus, (4, 0) | (4, 1)) => Some(32_000),
            (_, v) if v >= (4, 0) || v == (3, 7) => Some(64_000),
            (_, (3, 5)) => Some(8_192),
            (_, (3, _)) => Some(4_096),
            _ => None,
        }
    }

    /// The reply limit asked for by default. Current models allow up to 128K, but replies
    /// that long are rare in an agent loop and need streaming, so 64K leaves room for
    /// thinking and a large file without reserving the whole budget.
    fn max_output(self) -> u32 {
        match (self.family, self.version) {
            _ if self.adaptive() => 64_000,
            (ClaudeFamily::Opus, (4, 0) | (4, 1)) => 32_000,
            (_, v) if v >= (4, 0) || v == (3, 7) => 64_000,
            (_, (3, 5)) => 8_192,
            (_, (3, _)) => 4_096,
            // An id without a version that MakingRest recognises.
            _ => 16_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_and_local_models_cost_nothing_and_others_have_no_guessed_price() {
        let free = builtin(
            ProviderKind::OpenAiCompat,
            "nvidia/nemotron-3.5-lightning:free",
            false,
        );
        assert_eq!(free.price, Some(Price::FREE));
        assert_eq!(
            builtin(ProviderKind::OpenAiCompat, "qwen3:8b", true).price,
            Some(Price::FREE)
        );
        assert_eq!(
            builtin(ProviderKind::OpenAiCompat, "openai/gpt-5", false).price,
            None
        );
    }

    #[test]
    fn a_price_charges_cached_input_at_its_own_rate_and_rounds_to_a_millionth() {
        let price = Price::from_dollars(3.0, 15.0, Some(0.3));
        // 1M input of which 400k cached, 100k output: 1.8 + 0.12 + 1.5 dollars.
        assert_eq!(price.cost_micros(1_000_000, 400_000, 100_000), 3_420_000);
        let plain = Price::from_dollars(3.0, 15.0, None);
        assert_eq!(plain.cost_micros(1_000_000, 400_000, 0), 3_000_000);
        // 100 tokens at $0.10 per million is 10 millionths.
        assert_eq!(
            Price::from_dollars(0.1, 0.0, None).cost_micros(100, 0, 0),
            10
        );
        assert_eq!(Price::FREE.cost_micros(5_000, 0, 500), 0);
    }

    #[test]
    fn known_families_get_sensible_guesses() {
        let claude = builtin(ProviderKind::Anthropic, "claude-sonnet-4-5", false);
        assert!(claude.images && claude.reasoning);
        assert_eq!(claude.context_window, 200_000);

        let gemini = builtin(ProviderKind::Gemini, "gemini-2.5-flash", false);
        assert!(gemini.images && gemini.reasoning);

        let o4 = builtin(ProviderKind::OpenAiCompat, "o4-mini", false);
        assert!(o4.reasoning);

        let llama = builtin(ProviderKind::OpenAiCompat, "llama3.2", true);
        assert!(!llama.images);
        assert_eq!(llama.context_window, 8_192);

        let vision = builtin(ProviderKind::OpenAiCompat, "llama3.2-vision", true);
        assert!(vision.images);
        // UncensuredAI: only GLM Flash takes pictures.
        assert!(
            builtin(
                ProviderKind::OpenAiCompat,
                "glm-5.3-flash-abliterated",
                false
            )
            .images
        );
        assert!(
            !builtin(
                ProviderKind::OpenAiCompat,
                "qwen4-35b-a3b-abliterated",
                false
            )
            .images
        );
        assert!(
            !builtin(
                ProviderKind::OpenAiCompat,
                "kimi-k3.1-pro-abliterated",
                false
            )
            .images
        );

        let routed = builtin(
            ProviderKind::OpenAiCompat,
            "google/gemma-4-31b-it:free",
            false,
        );
        assert!(routed.images && routed.tools);
    }

    #[test]
    fn claude_ids_give_the_right_window_limit_and_thinking() {
        let cases = [
            (
                "claude-opus-5-5",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "claude-sonnet-5-5",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "claude-haiku-5-5",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "claude-fable-5-2",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "claude-mythos-5-2",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "claude-opus-4-8",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "claude-opus-4-6",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: false },
            ),
            (
                "claude-sonnet-4-6",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: false },
            ),
            (
                "claude-sonnet-4-5-20250929",
                200_000,
                64_000,
                ClaudeThinking::Budget,
            ),
            ("claude-haiku-4-5", 200_000, 64_000, ClaudeThinking::Budget),
            (
                "claude-opus-4-1-20250805",
                200_000,
                32_000,
                ClaudeThinking::Budget,
            ),
            (
                "claude-opus-4-20250514",
                200_000,
                32_000,
                ClaudeThinking::Budget,
            ),
            (
                "claude-3-7-sonnet-20250219",
                200_000,
                64_000,
                ClaudeThinking::Budget,
            ),
            (
                "claude-3-5-haiku-20241022",
                200_000,
                8_192,
                ClaudeThinking::None,
            ),
            (
                "claude-3-opus-20240229",
                200_000,
                4_096,
                ClaudeThinking::None,
            ),
            (
                "anthropic.claude-sonnet-5-5",
                1_000_000,
                64_000,
                ClaudeThinking::Adaptive { summarize: true },
            ),
            (
                "anthropic/claude-sonnet-4.5",
                200_000,
                64_000,
                ClaudeThinking::Budget,
            ),
        ];
        for (id, window, out, thinking) in cases {
            let c = builtin(ProviderKind::Anthropic, id, false);
            assert_eq!(c.context_window, window, "{id}");
            assert_eq!(c.max_output_tokens, out, "{id}");
            assert_eq!(c.reasoning, thinking != ClaudeThinking::None, "{id}");
            assert_eq!(Claude::parse(id).thinking(), thinking, "{id}");
        }
    }

    #[test]
    fn unknown_models_take_images_when_hosted_but_not_when_local() {
        let hosted = builtin(ProviderKind::OpenAiCompat, "acme-chat-7", false);
        assert!(hosted.images);
        assert_eq!(hosted.context_window, 128_000);
        let local = builtin(ProviderKind::OpenAiCompat, "acme-chat-7", true);
        assert!(!local.images);
        assert_eq!(local.context_window, 8_192);
        // Families known to be text only stay that way when hosted.
        assert!(!builtin(ProviderKind::OpenAiCompat, "deepseek-chat", false).images);
        assert!(!builtin(ProviderKind::OpenAiCompat, "gpt-3.5-turbo", false).images);
        assert!(builtin(ProviderKind::OpenAiCompat, "gpt-4o-mini", false).images);
    }

    #[test]
    fn loopback_addresses_count_as_local() {
        for url in [
            "http://localhost:8000/v1",
            "http://127.0.0.1:11434/v1",
            "http://[::1]:8080/v1",
            "http://0.0.0.0:1234",
            "https://user@LOCALHOST/v1",
            "http://api.localhost/v1",
        ] {
            assert!(is_local_server("compat", url), "{url}");
        }
        for url in [
            "https://openrouter.ai/api/v1",
            "http://10.0.0.5:8000/v1",
            "https://localhost.example.com/v1",
            "https://api.x.ai/v1",
        ] {
            assert!(!is_local_server("compat", url), "{url}");
        }
        assert!(is_local_server("ollama", "http://gpu-box:11434/v1"));
    }

    #[test]
    fn overrides_replace_only_what_they_set() {
        let base = builtin(ProviderKind::OpenAiCompat, "qwen2.5-coder", true);
        let changed = base.apply(&CapabilityOverrides {
            context_window: Some(32_768),
            images: Some(true),
            ..Default::default()
        });
        assert_eq!(changed.context_window, 32_768);
        assert!(changed.images);
        assert_eq!(changed.tools, base.tools);
        assert_eq!(changed.max_output_tokens, base.max_output_tokens);
    }

    #[test]
    fn summary_reads_plainly() {
        let c = caps(true, false, 1000, 10);
        assert_eq!(c.summary(), "tools, images, 1000 token context");
    }
}
