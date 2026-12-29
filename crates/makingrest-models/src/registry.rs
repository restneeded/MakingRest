//! Turns a model spec such as `openrouter:minimax/minimax-m4` into a provider.
//!
//! A spec is `<provider>:<model>`. The provider is a built in preset or a name defined in
//! the config file. Everything after the first colon is the model id, so ids with their
//! own colons, such as `ollama:qwen2.5-coder:14b`, work. A spec that is only a provider
//! name uses that provider's `default_model` from the config file.
//!
//! Settings are taken in this order, first match wins:
//!
//! * base URL: `--base-url`, then the `<NAME>_BASE_URL` environment variable, then
//!   `base_url` in the config file, then the preset.
//! * key variable: `--api-key-env`, then `api_key_env` in the config file, then the
//!   preset. The key itself is always read from that variable.
//! * capabilities: `[models."<provider>:<model>"]`, then `[providers.<name>.capabilities]`,
//!   then the built in guess.

use crate::Effort;
use crate::capabilities::{self, Capabilities};
use crate::config::Config;
use crate::http::{HeaderValue, Secret};
use crate::{Anthropic, ClaudeAgent, Gemini, ModelError, ModelProvider, OpenAiCompatible};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::fmt;
use std::time::Duration;

const DEFAULT_TIMEOUT_SECS: u64 = 300;
/// Azure API version read from the environment when the config does not give one.
pub const AZURE_API_VERSION_ENV: &str = "AZURE_OPENAI_API_VERSION";

/// The wire format a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI style `/chat/completions`.
    #[serde(rename = "openai_compat")]
    OpenAiCompat,
    /// Azure OpenAI: chat completions with an `api-key` header, and deployment style URLs
    /// when `api_version` is set.
    AzureOpenai,
    /// Anthropic Messages API.
    Anthropic,
    /// Google Gemini `generateContent`.
    Gemini,
    /// The Claude Code program on this machine. It has no base URL and takes no key from
    /// here: it uses the account it is set up with.
    ClaudeAgent,
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ProviderKind::OpenAiCompat => "openai_compat",
            ProviderKind::AzureOpenai => "azure_openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
            ProviderKind::ClaudeAgent => "claude_agent",
        })
    }
}

/// What an OpenAI compatible provider sends back from earlier replies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningPassback {
    /// Resend the `reasoning_details` array, as OpenRouter documents.
    #[default]
    Details,
    /// Resend the reasoning text as `reasoning_content`, for servers that want it during
    /// tool calls.
    Content,
    /// Resend nothing.
    None,
}

/// A built in provider.
#[derive(Debug, Clone, Copy)]
pub struct Preset {
    pub name: &'static str,
    pub kind: ProviderKind,
    pub base_url: Option<&'static str>,
    pub api_key_env: Option<&'static str>,
    /// Hosted services need a key. Local servers usually do not, so their key is sent only
    /// when the variable happens to be set.
    pub key_required: bool,
    pub about: &'static str,
}

const fn preset(
    name: &'static str,
    kind: ProviderKind,
    base_url: Option<&'static str>,
    api_key_env: Option<&'static str>,
    key_required: bool,
    about: &'static str,
) -> Preset {
    Preset {
        name,
        kind,
        base_url,
        api_key_env,
        key_required,
        about,
    }
}

use ProviderKind::{AzureOpenai, OpenAiCompat};

pub const PRESETS: &[Preset] = &[
    preset(
        "openrouter",
        OpenAiCompat,
        Some("https://openrouter.ai/api/v1"),
        Some("OPENROUTER_API_KEY"),
        true,
        "OpenRouter",
    ),
    preset(
        "oneprovider",
        OpenAiCompat,
        Some("https://api.oneprovider.dev/v1"),
        Some("ONEPROVIDER_API_KEY"),
        true,
        "OneProvider",
    ),
    preset(
        "orcarouter",
        OpenAiCompat,
        Some("https://api.orcarouter.ai/v1"),
        Some("ORCAROUTER_API_KEY"),
        true,
        "OrcaRouter",
    ),
    preset(
        "silkcompute",
        OpenAiCompat,
        Some("https://api.silkcompute.com"),
        Some("SILK_API_KEY"),
        true,
        "Silk Compute",
    ),
    preset(
        "venice",
        OpenAiCompat,
        Some("https://api.venice.ai/api/v1"),
        Some("VENICE_API_KEY"),
        true,
        "Venice",
    ),
    preset(
        "uncensuredai",
        OpenAiCompat,
        Some("https://uncensuredai.com/v1"),
        Some("UNCENSURED_API_KEY"),
        true,
        "UncensuredAI",
    ),
    preset(
        "refuseless",
        OpenAiCompat,
        Some("https://api.refuseless.com/v1"),
        Some("REFUSELESS_API_KEY"),
        true,
        "Refuseless",
    ),
    preset(
        "azure",
        AzureOpenai,
        None,
        Some("AZURE_OPENAI_API_KEY"),
        true,
        "Azure OpenAI",
    ),
    preset(
        "xai",
        OpenAiCompat,
        Some("https://api.x.ai/v1"),
        Some("XAI_API_KEY"),
        true,
        "xAI",
    ),
    preset(
        "groq",
        OpenAiCompat,
        Some("https://api.groq.com/openai/v1"),
        Some("GROQ_API_KEY"),
        true,
        "Groq",
    ),
    preset(
        "together",
        OpenAiCompat,
        Some("https://api.together.xyz/v1"),
        Some("TOGETHER_API_KEY"),
        true,
        "Together AI",
    ),
    preset(
        "deepseek",
        OpenAiCompat,
        Some("https://api.deepseek.com"),
        Some("DEEPSEEK_API_KEY"),
        true,
        "DeepSeek",
    ),
    preset(
        "mistral",
        OpenAiCompat,
        Some("https://api.mistral.ai/v1"),
        Some("MISTRAL_API_KEY"),
        true,
        "Mistral",
    ),
    preset(
        "claude-agent",
        ProviderKind::ClaudeAgent,
        None,
        None,
        false,
        "Claude Code (local)",
    ),
    preset(
        "ollama",
        OpenAiCompat,
        Some("http://localhost:11434/v1"),
        Some("OLLAMA_API_KEY"),
        false,
        "Ollama on this machine",
    ),
    preset(
        "lmstudio",
        OpenAiCompat,
        Some("http://localhost:1234/v1"),
        Some("LMSTUDIO_API_KEY"),
        false,
        "LM Studio on this machine",
    ),
    preset(
        "vllm",
        OpenAiCompat,
        Some("http://localhost:8000/v1"),
        Some("VLLM_API_KEY"),
        false,
        "vLLM server",
    ),
    preset(
        "llamacpp",
        OpenAiCompat,
        Some("http://localhost:8080/v1"),
        Some("LLAMACPP_API_KEY"),
        false,
        "llama.cpp server",
    ),
    preset(
        "compat",
        OpenAiCompat,
        None,
        None,
        false,
        "Any OpenAI compatible server, given --base-url",
    ),
];

pub fn find_preset(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name == name)
}

/// The environment variable that overrides a provider's base URL, such as
/// `OPENROUTER_BASE_URL`. Azure uses the usual `AZURE_OPENAI_ENDPOINT`.
pub fn base_url_env(provider: &str) -> String {
    if provider == "azure" {
        return "AZURE_OPENAI_ENDPOINT".to_string();
    }
    let upper: String = provider
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{upper}_BASE_URL")
}

/// Settings from the command line that win over everything else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// Effort for this use of the model, such as a planner or executor role. Wins over
    /// the effort in the config's provider and model entries.
    pub effort: Option<Effort>,
}

/// Everything a provider adapter needs, after presets, config, environment, and flags
/// have been combined.
#[derive(Debug, Clone)]
pub struct ProviderSettings {
    /// The provider name from the spec, such as `openrouter` or a config defined name.
    pub provider: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<Secret>,
    /// Extra headers from the config file. Authentication headers are added by each
    /// adapter.
    pub headers: Vec<(String, HeaderValue)>,
    pub extra_body: Map<String, Value>,
    pub api_version: Option<String>,
    pub reasoning_passback: ReasoningPassback,
    pub thinking_budget: Option<u32>,
    pub effort: Option<Effort>,
    /// Stream replies, where the adapter can.
    pub stream: bool,
    /// Mark the repeated start of each request for the provider's prompt cache.
    pub prompt_cache: bool,
    /// Set only when the config file gives a reply limit. Some APIs require one anyway,
    /// and those use `capabilities.max_output_tokens`.
    pub max_output_tokens: Option<u32>,
    pub timeout: Duration,
    pub capabilities: Capabilities,
}

impl ProviderSettings {
    /// Settings for tests and for code that builds a provider by hand.
    pub fn new(
        provider: impl Into<String>,
        kind: ProviderKind,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            kind,
            base_url: base_url.into(),
            api_key: None,
            headers: Vec::new(),
            extra_body: Map::new(),
            api_version: None,
            reasoning_passback: ReasoningPassback::default(),
            thinking_budget: None,
            effort: None,
            stream: false,
            prompt_cache: false,
            max_output_tokens: None,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            capabilities: Capabilities::default(),
        }
    }

    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(Secret::new(key));
        self
    }
}

/// A spec after resolution: the model id and the provider settings for it.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub model: String,
    pub settings: ProviderSettings,
}

impl Resolved {
    pub fn build(self) -> Box<dyn ModelProvider> {
        let Resolved { model, settings } = self;
        match settings.kind {
            ProviderKind::OpenAiCompat | ProviderKind::AzureOpenai => {
                Box::new(OpenAiCompatible::new(model, settings))
            }
            ProviderKind::Anthropic => Box::new(Anthropic::new(model, settings)),
            ProviderKind::Gemini => Box::new(Gemini::new(model, settings)),
            ProviderKind::ClaudeAgent => Box::new(ClaudeAgent::new(model, settings)),
        }
    }
}

/// Request fields a provider gets unless the config file sets them. Venice adds its own
/// system prompt to every chat by default, which would sit in front of the runtime's
/// instructions, so MakingRest turns it off. Setting `venice_parameters` under
/// `[providers.venice.extra_body]` replaces this default.
fn default_extra_body(provider: &str, configured: &Map<String, Value>) -> Map<String, Value> {
    let mut body = configured.clone();
    if provider == "venice" && !body.contains_key("venice_parameters") {
        body.insert(
            "venice_parameters".into(),
            serde_json::json!({ "include_venice_system_prompt": false }),
        );
    }
    body
}

fn env_value(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Splits a spec into provider and model. The model may be empty here, meaning "use the
/// default".
pub fn split_spec(spec: &str) -> (&str, &str) {
    match spec.split_once(':') {
        Some((provider, model)) => (provider.trim(), model.trim()),
        None => (spec.trim(), ""),
    }
}

/// Resolves `spec` against the presets and `config`. `env` reads environment variables,
/// which tests replace.
pub fn resolve(
    spec: &str,
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
    overrides: &Overrides,
) -> Result<Resolved, ModelError> {
    let (provider, model) = split_spec(spec);
    if provider.is_empty() {
        return Err(ModelError::Config(format!(
            "`{spec}` does not name a provider. Use <provider>:<model>"
        )));
    }
    let preset = find_preset(provider);
    let entry = config.providers.get(provider);
    if preset.is_none() && entry.is_none() {
        let names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
        return Err(ModelError::Config(format!(
            "unknown provider `{provider}`. Built in providers are {}. Define others under [providers.{provider}] in the config file",
            names.join(", ")
        )));
    }
    let default_entry = Default::default();
    let entry = entry.unwrap_or(&default_entry);

    let model = if model.is_empty() {
        entry.default_model.clone().ok_or_else(|| {
            ModelError::Config(format!(
                "`{spec}` has no model. Use {provider}:<model id>, or set default_model under [providers.{provider}]"
            ))
        })?
    } else {
        model.to_string()
    };

    let kind = entry
        .kind
        .or(preset.map(|p| p.kind))
        .unwrap_or(ProviderKind::OpenAiCompat);

    // A program on this machine, not a server: it has no address and is given no key.
    let program = kind == ProviderKind::ClaudeAgent;
    let base_url = overrides
        .base_url
        .clone()
        .or_else(|| env_value(env, &base_url_env(provider)))
        .or_else(|| entry.base_url.clone())
        .or_else(|| preset.and_then(|p| p.base_url).map(str::to_string))
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty());
    let base_url = match base_url {
        _ if program => String::new(),
        Some(url) => url,
        None => {
            return Err(ModelError::Config(format!(
                "provider `{provider}` has no base URL. Pass --base-url, set {}, or set base_url under [providers.{provider}]",
                base_url_env(provider)
            )));
        }
    };
    if !program && !base_url.starts_with("http://") && !base_url.starts_with("https://") {
        return Err(ModelError::Config(format!(
            "base URL for `{provider}` must start with http:// or https://"
        )));
    }

    let key_env = overrides
        .api_key_env
        .clone()
        .or_else(|| entry.api_key_env.clone())
        .or_else(|| preset.and_then(|p| p.api_key_env).map(str::to_string))
        .filter(|_| !program);
    let key_required = overrides.api_key_env.is_some()
        || entry.api_key_env.is_some()
        || preset.is_some_and(|p| p.key_required);
    let api_key = match &key_env {
        Some(var) => match env_value(env, var) {
            Some(key) => Some(Secret::new(key)),
            None if key_required => return Err(ModelError::MissingKey(var.clone())),
            None => None,
        },
        None => None,
    };

    let mut headers: Vec<(String, HeaderValue)> = entry
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), HeaderValue::Plain(v.clone())))
        .collect();
    for (header, var) in &entry.header_envs {
        let value = env_value(env, var).ok_or_else(|| ModelError::MissingKey(var.clone()))?;
        headers.push((header.clone(), HeaderValue::Secret(Secret::new(value))));
    }

    let api_version = entry.api_version.clone().or_else(|| {
        (kind == ProviderKind::AzureOpenai)
            .then(|| env_value(env, AZURE_API_VERSION_ENV))
            .flatten()
    });

    let model_entry = config
        .models
        .get(&format!("{provider}:{model}"))
        .copied()
        .unwrap_or_default();
    let local = capabilities::is_local_server(provider, &base_url);
    let mut known = capabilities::builtin(provider, kind, &model, local);
    if provider == "refuseless"
        && let Some(limit) = capabilities::output_limit(provider, &model)
    {
        known.max_output_tokens = limit;
    }
    let capabilities = known
        .apply(&entry.capabilities)
        .apply(&model_entry.overrides());
    let max_output_tokens = model_entry
        .max_output_tokens
        .or(entry.capabilities.max_output_tokens);

    Ok(Resolved {
        model,
        settings: ProviderSettings {
            provider: provider.to_string(),
            kind,
            base_url,
            api_key,
            headers,
            extra_body: default_extra_body(provider, &entry.extra_body),
            api_version,
            reasoning_passback: entry.reasoning_passback.unwrap_or_default(),
            thinking_budget: model_entry.thinking_budget.or(entry.thinking_budget),
            effort: overrides.effort.or(model_entry.effort).or(entry.effort),
            stream: entry.stream.unwrap_or(true),
            prompt_cache: entry.prompt_cache.unwrap_or(true),
            max_output_tokens,
            timeout: Duration::from_secs(entry.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS)),
            capabilities,
        },
    })
}

/// One line of `makingrest providers`: a provider and how it is set up. It says whether
/// the key variable is set, never what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub key_set: bool,
    pub from_config: bool,
    pub about: String,
}

pub fn list_providers(config: &Config, env: &dyn Fn(&str) -> Option<String>) -> Vec<ProviderInfo> {
    let mut names: Vec<String> = PRESETS.iter().map(|p| p.name.to_string()).collect();
    names.extend(
        config
            .providers
            .keys()
            .filter(|k| find_preset(k).is_none())
            .cloned(),
    );
    names
        .into_iter()
        .map(|name| {
            let preset = find_preset(&name);
            let entry = config.providers.get(&name);
            let kind = entry
                .and_then(|e| e.kind)
                .or(preset.map(|p| p.kind))
                .unwrap_or(ProviderKind::OpenAiCompat);
            let program = kind == ProviderKind::ClaudeAgent;
            let base_url = env_value(env, &base_url_env(&name))
                .or_else(|| entry.and_then(|e| e.base_url.clone()))
                .or_else(|| preset.and_then(|p| p.base_url).map(str::to_string))
                .filter(|_| !program);
            let api_key_env = entry
                .and_then(|e| e.api_key_env.clone())
                .or_else(|| preset.and_then(|p| p.api_key_env).map(str::to_string))
                .filter(|_| !program);
            let key_set = api_key_env
                .as_deref()
                .is_some_and(|v| env_value(env, v).is_some());
            ProviderInfo {
                about: preset
                    .map(|p| p.about)
                    .unwrap_or("from the config file")
                    .to_string(),
                from_config: entry.is_some(),
                name,
                kind,
                base_url,
                api_key_env,
                key_set,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn resolve_with(
        spec: &str,
        config: &str,
        env: &[(&str, &str)],
    ) -> Result<Resolved, ModelError> {
        resolve(
            spec,
            &Config::parse(config).unwrap(),
            &env_of(env),
            &Overrides::default(),
        )
    }

    #[test]
    fn venice_is_openai_compatible_and_drops_its_system_prompt() {
        let r = resolve_with("venice:qwen-4-max", "", &[("VENICE_API_KEY", "v-test")]).unwrap();
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.base_url, "https://api.venice.ai/api/v1");
        // Every provider streams unless the config turns it off.
        assert!(r.settings.stream);
        assert_eq!(r.model, "qwen-4-max");
        assert_eq!(
            r.settings.extra_body["venice_parameters"]["include_venice_system_prompt"],
            false
        );
        assert!(r.settings.capabilities.images);
        assert!(matches!(
            resolve_with("venice:qwen-4-max", "", &[]),
            Err(ModelError::MissingKey(var)) if var == "VENICE_API_KEY"
        ));
        let own = resolve_with(
            "venice:qwen-4-max",
            "[providers.venice.extra_body.venice_parameters]\ninclude_venice_system_prompt = true\n",
            &[("VENICE_API_KEY", "v-test")],
        )
        .unwrap();
        assert_eq!(
            own.settings.extra_body["venice_parameters"]["include_venice_system_prompt"],
            true
        );
    }

    #[test]
    fn venice_requests_reach_a_mock_endpoint_with_its_parameters() {
        let reply = r#"{"id":"c1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
        let (base, seen) = crate::testutil::serve(vec![(200, reply.into())]);
        let r = resolve_with(
            "venice:venice-uncensored-1-2",
            "",
            &[
                ("VENICE_API_KEY", "v-test"),
                (&base_url_env("venice"), &format!("{base}/api/v1")),
            ],
        )
        .unwrap();
        let mut provider = r.build();
        let request = crate::ModelRequest {
            messages: vec![crate::Message::user("say ok")],
            tools: Vec::new(),
        };
        let response = provider.complete(&request).unwrap();
        assert_eq!(response.message.text(), "ok");
        let req = seen.recv().unwrap();
        assert_eq!(req.target(), "/api/v1/chat/completions");
        assert_eq!(req.header("authorization"), Some("Bearer v-test"));
        assert_eq!(req.body["model"], "venice-uncensored-1-2");
        assert_eq!(
            req.body["venice_parameters"]["include_venice_system_prompt"],
            false
        );
    }

    #[test]
    fn uncensuredai_is_openai_compatible() {
        let r = resolve_with(
            "uncensuredai:glm-5.3-flash-abliterated",
            "",
            &[("UNCENSURED_API_KEY", "u-test")],
        )
        .unwrap();
        assert_eq!(r.settings.base_url, "https://uncensuredai.com/v1");
        assert_eq!(r.model, "glm-5.3-flash-abliterated");
        assert!(resolve_with("uncensuredai:glm-5.3-flash-abliterated", "", &[]).is_err());
    }

    #[test]
    fn refuseless_is_openai_compatible_and_needs_its_key() {
        let r = resolve_with(
            "refuseless:glm-5.3-flash-abliterated",
            "",
            &[("REFUSELESS_API_KEY", "r-test")],
        )
        .unwrap();
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.base_url, "https://api.refuseless.com/v1");
        assert_eq!(r.model, "glm-5.3-flash-abliterated");
        let missing = resolve_with("refuseless:glm-5.3-flash-abliterated", "", &[])
            .unwrap_err()
            .to_string();
        assert!(missing.contains("REFUSELESS_API_KEY"), "{missing}");
    }

    #[test]
    fn presets_resolve_with_their_key_variable() {
        let r = resolve_with(
            "openrouter:minimax/minimax-m4",
            "",
            &[("OPENROUTER_API_KEY", "k1")],
        )
        .unwrap();
        assert_eq!(r.model, "minimax/minimax-m4");
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(r.settings.api_key.as_ref().unwrap().expose(), "k1");

        let missing = resolve_with("openrouter:minimax/minimax-m4", "", &[]).unwrap_err();
        assert_eq!(missing, ModelError::MissingKey("OPENROUTER_API_KEY".into()));
    }

    #[test]
    fn oneprovider_is_openai_compatible_and_needs_its_key() {
        let r = resolve_with(
            "oneprovider:gpt-6.1-sol",
            "",
            &[("ONEPROVIDER_API_KEY", "op-test")],
        )
        .unwrap();
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.base_url, "https://api.oneprovider.dev/v1");
        assert_eq!(r.settings.api_key.as_ref().unwrap().expose(), "op-test");
        assert_eq!(r.model, "gpt-6.1-sol");
        let missing = resolve_with("oneprovider:gpt-6.1-sol", "", &[])
            .unwrap_err()
            .to_string();
        assert!(missing.contains("ONEPROVIDER_API_KEY"), "{missing}");
    }

    #[test]
    fn anthropic_and_gemini_still_work_as_config_defined_providers() {
        let config = r#"
[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"

[providers.gemini]
kind = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key_env = "GEMINI_API_KEY"
"#;
        let anthropic = resolve_with(
            "anthropic:claude-sonnet-4-5",
            config,
            &[("ANTHROPIC_API_KEY", "k1")],
        )
        .unwrap();
        assert_eq!(anthropic.settings.kind, ProviderKind::Anthropic);
        assert_eq!(anthropic.settings.base_url, "https://api.anthropic.com");

        let gemini = resolve_with(
            "gemini:gemini-2.5-flash",
            config,
            &[("GEMINI_API_KEY", "k2")],
        )
        .unwrap();
        assert_eq!(gemini.settings.kind, ProviderKind::Gemini);
        assert_eq!(
            gemini.settings.base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );

        assert!(resolve_with("anthropic:claude-sonnet-4-5", "", &[]).is_err());
    }

    #[test]
    fn claude_agent_takes_no_address_and_no_key_even_when_they_are_set() {
        let env = [
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("CLAUDE_AGENT_BASE_URL", "https://elsewhere.example"),
        ];
        for model in ["opus", "sonnet"] {
            let r = resolve_with(&format!("claude-agent:{model}"), "", &env).unwrap();
            assert_eq!(r.settings.kind, ProviderKind::ClaudeAgent);
            assert_eq!(r.settings.base_url, "");
            assert!(r.settings.api_key.is_none());
            assert_eq!(r.settings.capabilities.context_window, 1_000_000);
            assert!(r.settings.capabilities.images);
            assert_eq!(r.build().name(), format!("claude-agent:{model}"));
        }
        let named = Overrides {
            api_key_env: Some("ANTHROPIC_API_KEY".into()),
            ..Default::default()
        };
        let config = Config::parse("[providers.claude-agent]\ndefault_model = \"sonnet\"\n");
        let r = resolve("claude-agent", &config.unwrap(), &env_of(&env), &named).unwrap();
        assert_eq!(r.model, "sonnet");
        assert!(r.settings.api_key.is_none());
        let listed = list_providers(&Config::default(), &env_of(&env));
        let info = listed.iter().find(|p| p.name == "claude-agent").unwrap();
        assert_eq!((&info.api_key_env, info.key_set), (&None, false));
        assert_eq!(info.base_url, None);
    }

    #[test]
    fn model_ids_keep_their_own_colons_and_slashes() {
        let r = resolve_with("ollama:qwen2.5-coder:14b", "", &[]).unwrap();
        assert_eq!(r.model, "qwen2.5-coder:14b");
        assert!(r.settings.api_key.is_none(), "local servers need no key");
        let r = resolve_with(
            "openrouter:google/gemma-4-31b-it:free",
            "",
            &[("OPENROUTER_API_KEY", "k")],
        )
        .unwrap();
        assert_eq!(r.model, "google/gemma-4-31b-it:free");
    }

    #[test]
    fn local_servers_send_a_key_when_one_is_set() {
        let r = resolve_with("vllm:m", "", &[("VLLM_API_KEY", "token")]).unwrap();
        assert_eq!(r.settings.api_key.unwrap().expose(), "token");
    }

    #[test]
    fn a_role_effort_wins_over_the_config() {
        let config = Config::parse(
            "[providers.openrouter]\neffort = \"medium\"\n\n[models.\"openrouter:model-a\"]\neffort = \"xhigh\"\n",
        )
        .unwrap();
        let env = env_of(&[("OPENROUTER_API_KEY", "k")]);
        let effort = |overrides: &Overrides, spec: &str| {
            resolve(spec, &config, &env, overrides)
                .unwrap()
                .settings
                .effort
        };
        let none = Overrides::default();
        assert_eq!(effort(&none, "openrouter:model-a"), Some(Effort::Xhigh));
        assert_eq!(effort(&none, "openrouter:model-b"), Some(Effort::Medium));
        let low = Overrides {
            effort: Some(Effort::Low),
            ..Overrides::default()
        };
        assert_eq!(effort(&low, "openrouter:model-a"), Some(Effort::Low));
    }

    #[test]
    fn base_url_precedence_is_flag_then_env_then_config_then_preset() {
        let config =
            Config::parse("[providers.openrouter]\nbase_url = \"http://config/v1\"\n").unwrap();
        let key = ("OPENROUTER_API_KEY", "k");
        let pick = |env: &[(&str, &str)], flag: Option<&str>| {
            resolve(
                "openrouter:m",
                &config,
                &env_of(env),
                &Overrides {
                    base_url: flag.map(str::to_string),
                    api_key_env: None,
                    effort: None,
                },
            )
            .unwrap()
            .settings
            .base_url
        };
        assert_eq!(
            pick(
                &[key, ("OPENROUTER_BASE_URL", "http://env/v1")],
                Some("http://flag/v1/")
            ),
            "http://flag/v1"
        );
        assert_eq!(
            pick(&[key, ("OPENROUTER_BASE_URL", "http://env/v1")], None),
            "http://env/v1"
        );
        assert_eq!(pick(&[key], None), "http://config/v1");
        let plain = resolve_with("openrouter:m", "", &[key]).unwrap();
        assert_eq!(plain.settings.base_url, "https://openrouter.ai/api/v1");
    }

    #[test]
    fn compat_needs_a_base_url_and_uses_the_named_key() {
        let error = resolve_with("compat:m", "", &[]).unwrap_err();
        assert!(error.to_string().contains("--base-url"), "{error}");
        let r = resolve(
            "compat:google/gemma-4-31b-it:free",
            &Config::default(),
            &env_of(&[("OPENROUTER_API_KEY", "k")]),
            &Overrides {
                base_url: Some("https://openrouter.ai/api/v1".into()),
                api_key_env: Some("OPENROUTER_API_KEY".into()),
                effort: None,
            },
        )
        .unwrap();
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.api_key.unwrap().expose(), "k");
        let missing = resolve(
            "compat:m",
            &Config::default(),
            &env_of(&[]),
            &Overrides {
                base_url: Some("http://localhost:9/v1".into()),
                api_key_env: Some("NOPE_KEY".into()),
                effort: None,
            },
        )
        .unwrap_err();
        assert_eq!(missing, ModelError::MissingKey("NOPE_KEY".into()));
    }

    #[test]
    fn config_defined_providers_work_with_headers_and_defaults() {
        let config = r#"
[providers.lab]
base_url = "http://lab:8000/v1"
api_key_env = "LAB_KEY"
default_model = "qwen3-32b"
headers = { "X-Team" = "infra" }
header_envs = { "X-Token" = "LAB_TOKEN" }
reasoning_passback = "content"
"#;
        let r = resolve_with("lab", config, &[("LAB_KEY", "k"), ("LAB_TOKEN", "t")]).unwrap();
        assert_eq!(r.model, "qwen3-32b");
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.reasoning_passback, ReasoningPassback::Content);
        assert!(
            r.settings
                .headers
                .contains(&("X-Team".into(), HeaderValue::Plain("infra".into())))
        );
        assert!(
            r.settings
                .headers
                .contains(&("X-Token".into(), HeaderValue::Secret(Secret::new("t"))))
        );
        let missing = resolve_with("lab:m", config, &[("LAB_KEY", "k")]).unwrap_err();
        assert_eq!(missing, ModelError::MissingKey("LAB_TOKEN".into()));
    }

    #[test]
    fn capability_overrides_stack_model_over_provider_over_guess() {
        let config = r#"
[providers.ollama.capabilities]
context_window = 32768

[models."ollama:llava:13b"]
context_window = 4096
images = true
max_output_tokens = 1024
"#;
        let plain = resolve_with("ollama:llama3.2", config, &[]).unwrap();
        assert_eq!(plain.settings.capabilities.context_window, 32768);
        assert!(plain.settings.max_output_tokens.is_none());
        let llava = resolve_with("ollama:llava:13b", config, &[]).unwrap();
        assert_eq!(llava.settings.capabilities.context_window, 4096);
        assert!(llava.settings.capabilities.images);
        assert_eq!(llava.settings.max_output_tokens, Some(1024));
    }

    #[test]
    fn refuseless_models_show_their_published_output_limit_and_the_config_wins() {
        let config = r#"
[models."refuseless:kimi-k3.1-pro"]
max_output_tokens = 9000
"#;
        let env = [("REFUSELESS_API_KEY", "k")];
        let settings = |model: &str| {
            resolve_with(&format!("refuseless:{model}"), config, &env)
                .unwrap()
                .settings
        };
        let glm = settings("glm-5.3-abliterated");
        assert_eq!(glm.capabilities.max_output_tokens, 131_072);
        assert_eq!(
            glm.max_output_tokens, None,
            "the API's default is the limit"
        );
        let kimi = settings("kimi-k3.1-pro");
        assert_eq!(kimi.capabilities.max_output_tokens, 9000);
        assert_eq!(kimi.max_output_tokens, Some(9000));
    }

    #[test]
    fn guarded_can_be_set_for_a_provider_and_for_one_of_its_models() {
        let config = r#"
[providers.lab]
base_url = "http://10.0.0.5:8000/v1"

[providers.lab.capabilities]
guarded = false

[models."lab:stock-7b"]
guarded = true

[providers.plain]
base_url = "http://10.0.0.6:8000/v1"

[models."plain:house-tune"]
guarded = false

[models."plain:kept-uncensored"]
guarded = true
"#;
        let guarded = |spec: &str| {
            resolve_with(spec, config, &[])
                .unwrap()
                .settings
                .capabilities
                .guarded
        };
        assert!(!guarded("lab:house-tune"), "the provider's setting");
        assert!(guarded("lab:stock-7b"), "the model's wins over it");
        assert!(guarded("plain:other"), "an unknown model is guarded");
        assert!(!guarded("plain:house-tune"));
        assert!(guarded("plain:kept-uncensored"), "and wins over the name");
    }

    #[test]
    fn abliterated_image_support_follows_the_provider_and_the_config_wins() {
        let env = [("VENICE_API_KEY", "v"), ("UNCENSURED_API_KEY", "u")];
        let venice = "venice:abliteration-abliterated-model-large-v2";
        let uncensuredai = "uncensuredai:glm-5.3-abliterated";
        let images = |spec: &str, config: &str| {
            resolve_with(spec, config, &env)
                .unwrap()
                .settings
                .capabilities
                .images
        };
        assert!(images(venice, ""));
        assert!(!images(uncensuredai, ""));
        for (spec, set) in [(venice, false), (uncensuredai, true)] {
            let model = format!("[models.\"{spec}\"]\nimages = {set}\n");
            assert_eq!(images(spec, &model), set, "{spec}");
            let provider = split_spec(spec).0;
            let provider = format!("[providers.{provider}.capabilities]\nimages = {set}\n");
            assert_eq!(images(spec, &provider), set, "{spec}");
        }
    }

    #[test]
    fn compat_image_guess_depends_on_where_the_server_is() {
        let at = |url: &str| {
            resolve(
                "compat:acme-chat-7",
                &Config::default(),
                &env_of(&[]),
                &Overrides {
                    base_url: Some(url.into()),
                    api_key_env: None,
                    effort: None,
                },
            )
            .unwrap()
            .settings
            .capabilities
        };
        assert!(at("https://openrouter.ai/api/v1").images);
        assert!(!at("http://127.0.0.1:8000/v1").images);
        assert!(!at("http://localhost:8000/v1").images);
        assert!(!at("http://[::1]:8000/v1").images);
        let forced = resolve_with(
            "compat:acme-chat-7",
            "[providers.compat]\nbase_url = \"http://localhost:9/v1\"\n\n[models.\"compat:acme-chat-7\"]\nimages = true\n",
            &[],
        )
        .unwrap();
        assert!(forced.settings.capabilities.images);
    }

    #[test]
    fn azure_reads_endpoint_and_version_from_the_environment() {
        let r = resolve_with(
            "azure:my-deployment",
            "",
            &[
                ("AZURE_OPENAI_API_KEY", "k"),
                ("AZURE_OPENAI_ENDPOINT", "https://res.openai.azure.com/"),
                ("AZURE_OPENAI_API_VERSION", "2024-10-21"),
            ],
        )
        .unwrap();
        assert_eq!(r.settings.kind, ProviderKind::AzureOpenai);
        assert_eq!(r.settings.base_url, "https://res.openai.azure.com");
        assert_eq!(r.settings.api_version.as_deref(), Some("2024-10-21"));
    }

    #[test]
    fn orcarouter_is_built_in_and_needs_its_key() {
        let r = resolve_with(
            "orcarouter:openai/gpt-5-mini",
            "",
            &[("ORCAROUTER_API_KEY", "sk-orca-test")],
        )
        .unwrap();
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.base_url, "https://api.orcarouter.ai/v1");
        assert_eq!(r.model, "openai/gpt-5-mini");
        let missing = resolve_with("orcarouter:openai/gpt-5-mini", "", &[])
            .unwrap_err()
            .to_string();
        assert!(missing.contains("ORCAROUTER_API_KEY"), "{missing}");
    }

    #[test]
    fn silkcompute_is_built_in_and_needs_its_key() {
        let r = resolve_with(
            "silkcompute:glm-5.3-uncensored",
            "",
            &[("SILK_API_KEY", "sk-test")],
        )
        .unwrap();
        assert_eq!(r.settings.kind, ProviderKind::OpenAiCompat);
        assert_eq!(r.settings.base_url, "https://api.silkcompute.com");
        assert_eq!(r.model, "glm-5.3-uncensored");
        let missing = resolve_with("silkcompute:glm-5.3-uncensored", "", &[])
            .unwrap_err()
            .to_string();
        assert!(missing.contains("SILK_API_KEY"), "{missing}");
    }

    #[test]
    fn bad_specs_explain_themselves() {
        let unknown = resolve_with("nowhere:m", "", &[]).unwrap_err().to_string();
        assert!(unknown.contains("unknown provider `nowhere`"), "{unknown}");
        assert!(unknown.contains("openrouter"), "{unknown}");
        let no_model = resolve_with("openrouter", "", &[("OPENROUTER_API_KEY", "k")])
            .unwrap_err()
            .to_string();
        assert!(no_model.contains("has no model"), "{no_model}");
        let bad_url = resolve(
            "compat:m",
            &Config::default(),
            &env_of(&[]),
            &Overrides {
                base_url: Some("ftp://x".into()),
                api_key_env: None,
                effort: None,
            },
        )
        .unwrap_err();
        assert!(bad_url.to_string().contains("http://"));
    }

    #[test]
    fn listing_shows_whether_keys_are_set_without_values() {
        let config = Config::parse(
            "[providers.lab]\nbase_url = \"http://lab/v1\"\napi_key_env = \"LAB_KEY\"\n",
        )
        .unwrap();
        let list = list_providers(&config, &env_of(&[("OPENROUTER_API_KEY", "sk-secret")]));
        let openrouter = list.iter().find(|p| p.name == "openrouter").unwrap();
        assert!(openrouter.key_set);
        for removed in ["openai", "anthropic", "gemini"] {
            assert!(
                list.iter().all(|p| p.name != removed),
                "{removed} is still built in"
            );
        }
        let lab = list.iter().find(|p| p.name == "lab").unwrap();
        assert!(lab.from_config && !lab.key_set);
        assert!(!format!("{list:?}").contains("sk-secret"));
    }
}
