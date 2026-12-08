//! Secret redaction. Everything the runtime stores in memory goes through `redact` first.
//!
//! This is a best effort filter. It knows common key formats (OpenAI style `sk-` keys,
//! GitHub, Slack, AWS, and Google keys, JWTs, private key blocks), credentials inside URLs,
//! `name=value` pairs whose name suggests a secret, and the values of environment
//! variables whose names suggest a secret. It cannot promise to catch every secret, which
//! is why the design keeps a manual purge for anything that slips through.

use crate::RedactedText;
use regex::Regex;
use std::sync::LazyLock;

const MASK: &str = "[redacted]";

static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
            "[redacted private key]",
        ),
        (r"\bsk-[A-Za-z0-9_\-]{16,}", MASK),
        (r"\bgh[pousr]_[A-Za-z0-9]{20,}", MASK),
        (r"\bgithub_pat_[A-Za-z0-9_]{20,}", MASK),
        (r"\bxox[abprs]-[A-Za-z0-9-]{10,}", MASK),
        (r"\bAKIA[0-9A-Z]{16}\b", MASK),
        (r"\bAIza[0-9A-Za-z_\-]{30,}", MASK),
        (
            r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
            MASK,
        ),
        (
            r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=\-]{12,}",
            "${1} [redacted]",
        ),
        (r"(?i)(https?://)[^/\s:@]+:[^/\s@]+@", "${1}[redacted]@"),
        (
            r#"(?i)\b([\w.-]*(?:api[_-]?key|apikey|secret|token|password|passwd|pwd|access[_-]?key|credential)[\w.-]*\s*[:=]\s*)(["']?)[^\s"',;&]{4,}"#,
            "${1}${2}[redacted]",
        ),
    ]
    .into_iter()
    .map(|(pattern, replacement)| {
        (
            Regex::new(pattern).expect("redaction pattern is valid"),
            replacement,
        )
    })
    .collect()
});

/// Names of environment variables whose values are treated as secrets.
const SECRET_ENV_WORDS: [&str; 6] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];

/// Replaces anything that looks like a secret with a marker.
pub fn redact(text: &str) -> RedactedText {
    redact_with(text, &secret_env_values())
}

fn secret_env_values() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            let value = value.into_string().ok()?;
            let secret = SECRET_ENV_WORDS.iter().any(|w| name.contains(w));
            (secret && value.len() >= 8).then_some(value)
        })
        .collect()
}

fn redact_with(text: &str, secrets: &[String]) -> RedactedText {
    let mut out = text.to_string();
    for secret in secrets {
        if out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), MASK);
        }
    }
    for (pattern, replacement) in PATTERNS.iter() {
        out = pattern.replace_all(&out, *replacement).into_owned();
    }
    RedactedText::from_redacted(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(text: &str) -> String {
        redact_with(text, &[]).as_str().to_string()
    }

    #[test]
    fn known_key_formats_are_masked() {
        let key = format!("sk-or-v1-{}", "a1b2c3d4".repeat(6));
        let out = r(&format!("401 from provider with key {key}"));
        assert!(!out.contains(&key), "{out}");
        assert!(out.contains("[redacted]"));
        let gh = format!("ghp_{}", "Abc123".repeat(6));
        assert!(!r(&gh).contains(&gh));
        assert_eq!(
            r("Authorization: Bearer abcdefghijklmnop123"),
            "Authorization: Bearer [redacted]"
        );
    }

    #[test]
    fn name_value_pairs_and_urls_are_masked() {
        assert_eq!(
            r("password=hunter2x and more"),
            "password=[redacted] and more"
        );
        assert_eq!(r("API_KEY: \"abcd1234\""), "API_KEY: \"[redacted]\"");
        assert_eq!(
            r("cloning https://user:pa55word@example.com/repo.git"),
            "cloning https://[redacted]@example.com/repo.git"
        );
        let block = "-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----";
        assert_eq!(r(block), "[redacted private key]");
    }

    #[test]
    fn environment_secrets_are_masked_by_value() {
        let out = redact_with(
            "curl failed with token zq9Lm3Xp7Rw2 in the url",
            &["zq9Lm3Xp7Rw2".into()],
        );
        assert_eq!(out.as_str(), "curl failed with token [redacted] in the url");
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        let text = "error[E0425]: cannot find value `x` in this scope";
        assert_eq!(r(text), text);
    }
}
