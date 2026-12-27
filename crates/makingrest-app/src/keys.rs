//! Model keys from the Settings screen. Keys are saved in the system key store
//! (Windows Credential Manager) through the models crate, which the CLI reads too. The
//! window only ever learns whether a key is set and where it comes from.

use crate::backend::load_config;
use makingrest_models::config::Config;
use makingrest_models::keys::{self, KeySource};
use makingrest_models::registry::{self, ProviderKind};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

/// The model the OpenRouter test talks to: OpenRouter's own router over its free models, so
/// a test costs nothing and still works when any one free model is withdrawn.
pub const OPENROUTER_TEST_MODEL: &str = "openrouter/free";

pub fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// `env`, `saved`, or `missing`.
pub fn source_name(source: KeySource) -> &'static str {
    match source {
        KeySource::Environment => "env",
        KeySource::Saved => "saved",
        KeySource::Missing => "missing",
    }
}

fn key_var(config: &Config, provider: &str) -> Result<String, String> {
    keys::key_vars(config)
        .remove(provider)
        .ok_or_else(|| format!("{provider} takes no key."))
}

pub fn save_key(state_dir: &Path, provider: &str, key: &str) -> Result<(), String> {
    let config = load_config(state_dir)?;
    key_var(&config, provider)?;
    let key = key.trim();
    if key.is_empty() {
        return Err("Paste a key first.".into());
    }
    if key.chars().any(char::is_whitespace) {
        return Err("That key has spaces in it. Paste just the key.".into());
    }
    let store = keys::system_store();
    if !store.can_save() {
        return Err(format!(
            "Keys cannot be saved on this system yet. Set {} instead.",
            key_var(&config, provider)?
        ));
    }
    store.set(provider, key)
}

pub fn remove_key(provider: &str) -> Result<(), String> {
    keys::system_store().remove(provider)
}

#[derive(Debug, Clone, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
}

/// Makes the smallest call that proves the key works. OpenRouter gets a one word chat
/// with its free model. The others list their models, which costs nothing.
pub fn test_key(state_dir: &Path, provider: &str) -> Result<TestResult, String> {
    let config = load_config(state_dir)?;
    let var = key_var(&config, provider)?;
    let store = keys::system_store();
    let source = keys::key_source(&var, provider, store.as_ref(), &env_var);
    let env = keys::lookup(&config, store.as_ref(), &env_var);
    let github = provider == keys::GITHUB_SERVICE.0;
    let key = env(&var).or_else(|| {
        github
            .then(|| {
                env_var("GH_TOKEN")
                    .filter(|t| !t.trim().is_empty())
                    .or_else(makingrest_tools::github::gh_cli_token)
            })
            .flatten()
    });
    let Some(key) = key else {
        return Ok(TestResult {
            ok: false,
            message: "No key is set yet.".into(),
        });
    };
    if github {
        return Ok(match makingrest_tools::github::check_token(&key) {
            Ok(login) => TestResult {
                ok: true,
                message: format!("The token works. It signs in as {login}."),
            },
            Err(why) => TestResult {
                ok: false,
                message: format!("The token did not work: {why}."),
            },
        });
    }
    if keys::SEARCH_SERVICES
        .iter()
        .any(|(name, _)| *name == provider)
    {
        return Ok(
            match makingrest_tools::research::check_key(provider, &key) {
                Ok(()) => TestResult {
                    ok: true,
                    message: "The key works. A test search came back.".into(),
                },
                Err(why) => TestResult {
                    ok: false,
                    message: format!("The key did not work: {why}."),
                },
            },
        );
    }
    let info = registry::list_providers(&config, &env)
        .into_iter()
        .find(|p| p.name == provider)
        .ok_or_else(|| format!("No provider named {provider}."))?;
    let Some(base) = info.base_url else {
        return Ok(TestResult {
            ok: false,
            message: "This provider needs a base URL first.".into(),
        });
    };
    let api_version = env(registry::AZURE_API_VERSION_ENV);
    let from = match source {
        KeySource::Environment => format!(" (from {var})"),
        _ => String::new(),
    };
    Ok(
        match probe(provider, info.kind, &base, &key, api_version.as_deref()) {
            Ok(what) => TestResult {
                ok: true,
                message: format!("The key works{from}. {what}"),
            },
            Err(why) => TestResult {
                ok: false,
                message: format!("{why}{from}"),
            },
        },
    )
}

/// One small request to `base`. The key goes only into a header and never into a message.
pub fn probe(
    provider: &str,
    kind: ProviderKind,
    base: &str,
    key: &str,
    api_version: Option<&str>,
) -> Result<String, String> {
    let base = base.trim_end_matches('/');
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .build();
    let result = match (provider, kind) {
        ("openrouter", _) => agent
            .post(&format!("{base}/chat/completions"))
            .set("Authorization", &format!("Bearer {key}"))
            .set("Content-Type", "application/json")
            .send_string(
                &serde_json::json!({
                "model": OPENROUTER_TEST_MODEL,
                "messages": [{ "role": "user", "content": "Reply with the word ok." }],
                "max_tokens": 8
                })
                .to_string(),
            ),
        (_, ProviderKind::Anthropic) => agent
            .get(&format!("{base}/v1/models"))
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01")
            .call(),
        (_, ProviderKind::Gemini) => agent
            .get(&format!("{base}/models"))
            .set("x-goog-api-key", key)
            .call(),
        (_, ProviderKind::AzureOpenai) => agent
            .get(&format!(
                "{base}/openai/models?api-version={}",
                api_version.unwrap_or("2024-10-21")
            ))
            .set("api-key", key)
            .call(),
        (_, ProviderKind::OpenAiCompat) => agent
            .get(&format!("{base}/models"))
            .set("Authorization", &format!("Bearer {key}"))
            .call(),
        (_, ProviderKind::ClaudeAgent) => {
            return Err("Claude Code uses its own account and takes no key here.".into());
        }
    };
    match result {
        Ok(_) if provider == "openrouter" => Ok(format!("{OPENROUTER_TEST_MODEL} answered.")),
        Ok(_) => Ok("The model list came back.".into()),
        Err(ureq::Error::Status(401 | 403, _)) => {
            Err("The provider refused the key. Check it and save it again.".into())
        }
        Err(ureq::Error::Status(429, _)) => {
            Err("The key was accepted but the provider is rate limiting. Try again soon.".into())
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("The provider answered {code}.")),
        Err(ureq::Error::Transport(t)) => Err(format!(
            "Could not reach {base}: {}",
            t.message().unwrap_or("connection failed")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// Answers one request with `status` and hands back the request text.
    fn serve_once(status: u16) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 16384];
            let n = stream.read(&mut buf).unwrap_or(0);
            let mut text = String::from_utf8_lossy(&buf[..n]).to_string();
            if text.starts_with("POST") && !text.contains("\r\n\r\n{") {
                let n = stream.read(&mut buf).unwrap_or(0);
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            tx.send(text).unwrap();
            let body = "{}";
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
        });
        (format!("http://{addr}"), rx)
    }

    #[test]
    fn openrouter_test_uses_the_free_model() {
        let (base, seen) = serve_once(200);
        let ok = probe(
            "openrouter",
            ProviderKind::OpenAiCompat,
            &base,
            "k-test",
            None,
        )
        .unwrap();
        assert!(ok.contains(OPENROUTER_TEST_MODEL));
        let req = seen.recv().unwrap();
        assert!(req.starts_with("POST /chat/completions"));
        assert!(req.contains(OPENROUTER_TEST_MODEL));
    }

    #[test]
    fn other_providers_list_models_and_refusals_hide_the_key() {
        let (base, seen) = serve_once(401);
        let err = probe("venice", ProviderKind::OpenAiCompat, &base, "k-test", None).unwrap_err();
        assert!(err.contains("refused"));
        assert!(!err.contains("k-test"));
        assert!(seen.recv().unwrap().starts_with("GET /models"));

        let (base, seen) = serve_once(200);
        probe("anthropic", ProviderKind::Anthropic, &base, "k-test", None).unwrap();
        let req = seen.recv().unwrap().to_ascii_lowercase();
        assert!(req.starts_with("get /v1/models"));
        assert!(req.contains("anthropic-version"));
    }
}
