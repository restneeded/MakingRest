//! The live model catalog. For each provider that has a key, this asks the provider's own
//! models endpoint what it offers and returns every model, so the pickers are never
//! limited to a short built in list.
//!
//! Each provider answers differently: OpenAI style servers return `{"data": [...]}`,
//! Anthropic pages with `after_id`, and Gemini pages with `pageToken` and names its models
//! `models/<id>`. A failure for one provider is reported on that provider only.

use crate::backend::load_config;
use crate::claude_setup;
use crate::keys::env_var;
use makingrest_models::claude_cli::{self, ClaudeStatus};
use makingrest_models::keys;
use makingrest_models::registry::{self, ProviderKind};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// Providers sometimes page. This stops a server that never ends from looping forever.
const MAX_PAGES: usize = 50;
const PAGE_SIZE: &str = "1000";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelEntry {
    /// The id to put after `provider:`.
    pub id: String,
    /// A friendlier name, when the provider gives one.
    pub name: Option<String>,
    /// A short note, such as the kind of model, when it is not plain text chat.
    pub note: Option<String>,
}

impl ModelEntry {
    fn plain(id: &str) -> Self {
        ModelEntry {
            id: id.to_string(),
            name: None,
            note: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderModels {
    pub provider: String,
    pub about: String,
    pub models: Vec<ModelEntry>,
    /// Why the list could not be loaded. Never carries a key.
    pub error: Option<String>,
    /// A plain remark that is not an error.
    pub note: Option<String>,
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Models from an OpenAI style reply. Most servers send `{"data": [...]}`. Some send
/// `{"models": [...]}` or a bare array. Entries are objects with an `id`, or plain strings.
pub fn parse_openai(body: &Value) -> Vec<ModelEntry> {
    let list = body
        .get("data")
        .or_else(|| body.get("models"))
        .unwrap_or(body);
    let Some(items) = list.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            if let Some(id) = item.as_str() {
                return Some(ModelEntry::plain(id));
            }
            let id = text(item, "id").or_else(|| text(item, "name"))?;
            let name = text(item, "name").filter(|n| *n != id);
            // Venice marks image, embedding and other kinds with `type`.
            let note = text(item, "type").filter(|t| t != "text" && t != "model");
            Some(ModelEntry { id, name, note })
        })
        .collect()
}

/// One page of Anthropic models and the id to continue from, when there are more.
pub fn parse_anthropic(body: &Value) -> (Vec<ModelEntry>, Option<String>) {
    let models = body
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| {
                    let id = text(m, "id")?;
                    let name = text(m, "display_name").filter(|n| *n != id);
                    Some(ModelEntry {
                        id,
                        name,
                        note: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let more = body.get("has_more").and_then(Value::as_bool) == Some(true);
    (models, more.then(|| text(body, "last_id")).flatten())
}

/// One page of Gemini models and the token for the next page. Gemini names models
/// `models/<id>`, and the id is what goes after `gemini:`.
pub fn parse_gemini(body: &Value) -> (Vec<ModelEntry>, Option<String>) {
    let models = body
        .get("models")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| {
                    let full = text(m, "name")?;
                    let id = full.strip_prefix("models/").unwrap_or(&full).to_string();
                    let name = text(m, "displayName").filter(|n| *n != id);
                    let chat = m
                        .get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                        .map(|methods| {
                            methods
                                .iter()
                                .filter_map(Value::as_str)
                                .any(|s| s == "generateContent")
                        })
                        .unwrap_or(true);
                    Some(ModelEntry {
                        id,
                        name,
                        note: (!chat).then(|| "not for chat".to_string()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (models, text(body, "nextPageToken"))
}

/// Same model once, first seen wins, in the order the provider gave.
fn dedupe(models: Vec<ModelEntry>) -> Vec<ModelEntry> {
    let mut seen = std::collections::HashSet::new();
    models
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .collect()
}

fn describe_failure(err: ureq::Error, base: &str) -> String {
    match err {
        ureq::Error::Status(401 | 403, _) => {
            "The provider refused the key. Check it in Settings.".to_string()
        }
        ureq::Error::Status(429, _) => {
            "The provider is rate limiting. Try Refresh in a moment.".to_string()
        }
        ureq::Error::Status(code, _) => format!("The provider answered {code} to the model list."),
        ureq::Error::Transport(t) => format!(
            "Could not reach {base}: {}",
            t.message().unwrap_or("connection failed")
        ),
    }
}

fn get_json(request: ureq::Request, base: &str) -> Result<Value, String> {
    let body = request
        .call()
        .map_err(|e| describe_failure(e, base))?
        .into_string()
        .map_err(|_| "The model list could not be read.".to_string())?;
    serde_json::from_str(&body)
        .map_err(|_| "The provider sent a model list that is not JSON.".to_string())
}

/// Fetches every model `base` offers, following pages. The key goes only into a header.
pub fn fetch(
    kind: ProviderKind,
    base: &str,
    key: Option<&str>,
    api_version: Option<&str>,
) -> Result<Vec<ModelEntry>, String> {
    let base = base.trim_end_matches('/');
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(25))
        .build();
    let models = match kind {
        ProviderKind::OpenAiCompat => {
            let mut request = agent.get(&format!("{base}/models"));
            if let Some(key) = key {
                request = request.set("Authorization", &format!("Bearer {key}"));
            }
            parse_openai(&get_json(request, base)?)
        }
        ProviderKind::AzureOpenai => {
            let url = format!(
                "{base}/openai/models?api-version={}",
                api_version.unwrap_or("2024-10-21")
            );
            let mut request = agent.get(&url);
            if let Some(key) = key {
                request = request.set("api-key", key);
            }
            parse_openai(&get_json(request, base)?)
        }
        ProviderKind::Anthropic => {
            let mut all = Vec::new();
            let mut after: Option<String> = None;
            for _ in 0..MAX_PAGES {
                let mut request = agent
                    .get(&format!("{base}/v1/models"))
                    .query("limit", PAGE_SIZE)
                    .set("anthropic-version", "2023-06-01");
                if let Some(key) = key {
                    request = request.set("x-api-key", key);
                }
                if let Some(id) = &after {
                    request = request.query("after_id", id);
                }
                let (page, next) = parse_anthropic(&get_json(request, base)?);
                all.extend(page);
                match next {
                    Some(id) => after = Some(id),
                    None => break,
                }
            }
            all
        }
        ProviderKind::Gemini => {
            let mut all = Vec::new();
            let mut token: Option<String> = None;
            for _ in 0..MAX_PAGES {
                let mut request = agent
                    .get(&format!("{base}/models"))
                    .query("pageSize", PAGE_SIZE);
                if let Some(key) = key {
                    request = request.set("x-goog-api-key", key);
                }
                if let Some(t) = &token {
                    request = request.query("pageToken", t);
                }
                let (page, next) = parse_gemini(&get_json(request, base)?);
                all.extend(page);
                match next {
                    Some(t) => token = Some(t),
                    None => break,
                }
            }
            all
        }
        // It is a program and has no address to ask. See `claude_models`.
        ProviderKind::ClaudeAgent => Vec::new(),
    };
    Ok(dedupe(models))
}

struct Job {
    provider: String,
    about: String,
    kind: ProviderKind,
    base: String,
    key: Option<String>,
    api_version: Option<String>,
    /// A server that may simply not be running, so a failure is not worth reporting.
    quiet: bool,
}

fn is_local(name: &str) -> bool {
    matches!(name, "ollama" | "lmstudio" | "vllm" | "llamacpp")
}

fn run_job(job: &Job) -> Option<ProviderModels> {
    let mut out = ProviderModels {
        provider: job.provider.clone(),
        about: job.about.clone(),
        models: Vec::new(),
        error: None,
        note: None,
    };
    if job.kind == ProviderKind::AzureOpenai {
        // Azure runs your own deployments by name, and the list endpoint shows base
        // models instead, so listing it would offer names that do not work.
        out.note = Some("Azure uses your deployment names. Type yours in the box.".into());
        return Some(out);
    }
    match fetch(
        job.kind,
        &job.base,
        job.key.as_deref(),
        job.api_version.as_deref(),
    ) {
        Ok(models) => out.models = models,
        Err(_) if job.quiet => return None,
        Err(e) => out.error = Some(e),
    }
    Some(out)
}

/// The models of Claude Code when it is installed and signed in, and nothing otherwise.
fn claude_models(status: &ClaudeStatus, about: &str) -> Option<ProviderModels> {
    let models = claude_setup::models(status)?;
    Some(ProviderModels {
        provider: "claude-agent".into(),
        about: about.into(),
        models: models
            .iter()
            .map(|(id, name)| ModelEntry {
                name: Some(name.to_string()),
                ..ModelEntry::plain(id)
            })
            .collect(),
        error: None,
        note: Some(
            "Uses the account Claude Code is set up with, which decides which of these work."
                .into(),
        ),
    })
}

/// Lists the models of every provider that is ready: hosted ones that have a key, local
/// servers that are running, and Claude Code when it is signed in. All are asked at the
/// same time.
pub fn list_all(state_dir: &Path) -> Result<Vec<ProviderModels>, String> {
    let config = load_config(state_dir)?;
    let store = keys::system_store();
    let env = keys::lookup(&config, store.as_ref(), &env_var);
    let vars = keys::key_vars(&config);
    let api_version = env(registry::AZURE_API_VERSION_ENV);
    let providers = registry::list_providers(&config, &env);
    let claude = providers
        .iter()
        .find(|p| p.kind == ProviderKind::ClaudeAgent)
        .map(|p| p.about.clone());
    let jobs: Vec<Job> = providers
        .into_iter()
        .filter_map(|info| {
            let base = info.base_url.clone()?;
            let key = vars.get(&info.name).and_then(|var| env(var));
            // Hosted providers need a key. Local servers and servers from the config
            // file with no key variable are tried without one, and stay quiet if down.
            let quiet = is_local(&info.name)
                || (registry::find_preset(&info.name).is_none() && !vars.contains_key(&info.name));
            if key.is_none() && !quiet {
                return None;
            }
            Some(Job {
                provider: info.name,
                about: info.about,
                kind: info.kind,
                base,
                key,
                api_version: api_version.clone(),
                quiet,
            })
        })
        .collect();
    let results: Vec<Option<ProviderModels>> = std::thread::scope(|scope| {
        let claude =
            claude.map(|about| scope.spawn(move || claude_models(&claude_cli::status(), &about)));
        let handles: Vec<_> = jobs
            .iter()
            .map(|job| scope.spawn(move || run_job(job)))
            .collect();
        claude
            .into_iter()
            .chain(handles)
            .map(|h| h.join().unwrap_or(None))
            .collect()
    });
    Ok(results.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A tiny server. `handler` gets the request line and headers and returns
    /// `(status, body)`. It runs until the test ends, and keeps every request it saw.
    fn serve(
        handler: impl Fn(&str) -> (u16, String) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = handler(&request);
                log.lock().unwrap().push(request);
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn ids(models: &[ModelEntry]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn openai_style_lists_every_model_not_just_a_few() {
        let data: Vec<Value> = (0..600)
            .map(|i| json!({"id": format!("vendor/model-{i}"), "object": "model"}))
            .collect();
        let body = json!({"object": "list", "data": data}).to_string();
        let (base, seen) = serve(move |_| (200, body.clone()));
        let models = fetch(ProviderKind::OpenAiCompat, &base, Some("k-secret"), None).unwrap();
        assert_eq!(models.len(), 600);
        assert_eq!(models[599].id, "vendor/model-599");
        let req = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(req.starts_with("get /models"));
        assert!(req.contains("authorization: bearer k-secret"));
    }

    #[test]
    fn openai_shapes_and_notes() {
        let venice = json!({"data": [
            {"id": "qwen-4-max", "type": "text"},
            {"id": "flux-dev", "type": "image"},
            {"id": "qwen-4-max", "type": "text"}
        ]});
        let parsed = dedupe(parse_openai(&venice));
        assert_eq!(ids(&parsed), ["qwen-4-max", "flux-dev"]);
        assert_eq!(parsed[0].note, None);
        assert_eq!(parsed[1].note.as_deref(), Some("image"));

        let router = json!({"data": [{"id": "openrouter/free", "name": "Free Models Router"}]});
        assert_eq!(
            parse_openai(&router)[0].name.as_deref(),
            Some("Free Models Router")
        );

        assert_eq!(ids(&parse_openai(&json!(["a", "b"]))), ["a", "b"]);
        assert_eq!(ids(&parse_openai(&json!({"models": [{"id": "m"}]}))), ["m"]);
        assert!(parse_openai(&json!({"error": "nope"})).is_empty());
    }

    #[test]
    fn anthropic_follows_every_page() {
        let (base, seen) = serve(|req| {
            if req.contains("after_id=claude-b") {
                let page = json!({"data": [{"id": "claude-c", "display_name": "Claude C"}], "has_more": false});
                (200, page.to_string())
            } else {
                let page = json!({"data": [{"id": "claude-a"}, {"id": "claude-b"}], "has_more": true, "last_id": "claude-b"});
                (200, page.to_string())
            }
        });
        let models = fetch(ProviderKind::Anthropic, &base, Some("k-secret"), None).unwrap();
        assert_eq!(ids(&models), ["claude-a", "claude-b", "claude-c"]);
        assert_eq!(models[2].name.as_deref(), Some("Claude C"));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let first = requests[0].to_ascii_lowercase();
        assert!(first.starts_with("get /v1/models?limit=1000"));
        assert!(first.contains("x-api-key: k-secret"));
        assert!(first.contains("anthropic-version"));
    }

    #[test]
    fn gemini_follows_pages_and_strips_the_models_prefix() {
        let (base, seen) = serve(|req| {
            if req.contains("pageToken=next-1") {
                let page = json!({"models": [{"name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"]}]});
                (200, page.to_string())
            } else {
                let page = json!({"models": [
                    {"name": "models/gemini-2.5-pro", "displayName": "Gemini 2.5 Pro", "supportedGenerationMethods": ["generateContent"]}
                ], "nextPageToken": "next-1"});
                (200, page.to_string())
            }
        });
        let models = fetch(ProviderKind::Gemini, &base, Some("k-secret"), None).unwrap();
        assert_eq!(ids(&models), ["gemini-2.5-pro", "text-embedding-004"]);
        assert_eq!(models[0].note, None);
        assert_eq!(models[1].note.as_deref(), Some("not for chat"));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let first = requests[0].to_ascii_lowercase();
        assert!(first.contains("pagesize=1000"));
        assert!(first.contains("x-goog-api-key: k-secret"));
    }

    #[test]
    fn azure_sends_the_api_version_and_key_header() {
        let (base, seen) = serve(|_| (200, json!({"data": [{"id": "gpt-4o"}]}).to_string()));
        fetch(
            ProviderKind::AzureOpenai,
            &base,
            Some("k-secret"),
            Some("2025-01-01"),
        )
        .unwrap();
        let req = seen.lock().unwrap()[0].to_ascii_lowercase();
        assert!(req.starts_with("get /openai/models?api-version=2025-01-01"));
        assert!(req.contains("api-key: k-secret"));
    }

    #[test]
    fn failures_are_plain_and_never_show_the_key() {
        let (base, _) = serve(|_| (401, "{}".into()));
        let err = fetch(ProviderKind::OpenAiCompat, &base, Some("k-secret"), None).unwrap_err();
        assert!(err.contains("refused the key"));
        assert!(!err.contains("k-secret"));

        let (base, _) = serve(|_| (500, "oops".into()));
        let err = fetch(ProviderKind::OpenAiCompat, &base, Some("k-secret"), None).unwrap_err();
        assert!(err.contains("500"));

        let (base, _) = serve(|_| (200, "<html>".into()));
        let err = fetch(ProviderKind::OpenAiCompat, &base, None, None).unwrap_err();
        assert!(err.contains("not JSON"));

        let err = fetch(
            ProviderKind::OpenAiCompat,
            "http://127.0.0.1:1",
            Some("k-secret"),
            None,
        )
        .unwrap_err();
        assert!(err.contains("Could not reach"));
        assert!(!err.contains("k-secret"));
    }

    #[test]
    fn claude_models_are_listed_only_when_it_is_signed_in() {
        use makingrest_models::claude_cli::ClaudeState;
        let mut status = ClaudeStatus {
            state: ClaudeState::NotSignedIn,
            version: None,
            plan: None,
            account: None,
        };
        assert!(claude_models(&status, "Claude").is_none());
        status.state = ClaudeState::Ready;
        let listed = claude_models(&status, "Claude").unwrap();
        assert_eq!(listed.provider, "claude-agent");
        assert!(ids(&listed.models).starts_with(&["opus", "sonnet"]));
        assert_eq!(
            listed.models[0].name.as_deref(),
            Some("Claude Opus, latest")
        );
    }

    #[test]
    fn one_failing_provider_does_not_hide_the_others() {
        let good = Job {
            provider: "venice".into(),
            about: "Venice".into(),
            kind: ProviderKind::OpenAiCompat,
            base: serve(|_| {
                (
                    200,
                    json!({"data": [{"id": "m1"}, {"id": "m2"}]}).to_string(),
                )
            })
            .0,
            key: Some("k".into()),
            api_version: None,
            quiet: false,
        };
        let bad = Job {
            provider: "openai".into(),
            about: "OpenAI".into(),
            kind: ProviderKind::OpenAiCompat,
            base: serve(|_| (401, "{}".into())).0,
            key: Some("k".into()),
            api_version: None,
            quiet: false,
        };
        let down_local = Job {
            provider: "ollama".into(),
            about: "Ollama".into(),
            kind: ProviderKind::OpenAiCompat,
            base: "http://127.0.0.1:1".into(),
            key: None,
            api_version: None,
            quiet: true,
        };
        let azure = Job {
            provider: "azure".into(),
            about: "Azure OpenAI".into(),
            kind: ProviderKind::AzureOpenai,
            base: "http://127.0.0.1:1".into(),
            key: Some("k".into()),
            api_version: None,
            quiet: false,
        };
        let good = run_job(&good).unwrap();
        assert_eq!(good.models.len(), 2);
        assert!(good.error.is_none());
        let bad = run_job(&bad).unwrap();
        assert!(bad.models.is_empty());
        assert!(bad.error.unwrap().contains("refused"));
        assert!(run_job(&down_local).is_none());
        let azure = run_job(&azure).unwrap();
        assert!(azure.error.is_none() && azure.note.is_some());
    }
}
