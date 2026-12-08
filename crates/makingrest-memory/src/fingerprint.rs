//! Failure fingerprints. The same failure on a different day, in a different temporary
//! folder, or with a different process id should get the same fingerprint, so memory can
//! recognize it as something it has seen before.

use crate::{ActionKind, Fingerprint};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

/// Volatile parts of error text and what replaces them, applied in order.
static VOLATILE: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?",
            "<time>",
        ),
        (r"\b\d{1,2}:\d{2}:\d{2}(?:\.\d+)?\b", "<time>"),
        (r#"(?i)\b[a-z]:\\[^\s'"<>|]*"#, "<path>"),
        (r#"\B/(?:[^\s/'":]+/)+[^\s'":]*"#, "<path>"),
        (r":\d+(?::\d+)?\b", ":<line>"),
        (r"(?i)\b(?:pid|process id|thread)[\s:=#]*\d+", "<pid>"),
        (r"(?i)\.?\btmp[A-Za-z0-9_.-]*", "<tmp>"),
        (r"\b0x[0-9a-fA-F]+\b", "<hex>"),
        (r"\b[0-9a-fA-F]{8,}\b", "<hex>"),
        (
            r"\b\d+(?:\.\d+)?\s?(?:ms|s|secs?|seconds|minutes?)\b",
            "<duration>",
        ),
        (r"\b\d{4,}\b", "<n>"),
    ]
    .into_iter()
    .map(|(pattern, placeholder)| {
        (
            Regex::new(pattern).expect("fingerprint pattern is valid"),
            placeholder,
        )
    })
    .collect()
});

/// Removes timestamps, absolute paths, line and column numbers, process ids, temporary
/// names, hex ids, durations, and long numbers, then collapses whitespace.
pub fn normalize_error(text: &str) -> String {
    let mut out = text.to_string();
    for (pattern, placeholder) in VOLATILE.iter() {
        out = pattern.replace_all(&out, *placeholder).into_owned();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The part of a command's output that says what went wrong.
///
/// Test runners get special treatment, because their output is long and the useful
/// identity of the failure is which tests failed. Recognized forms are libtest
/// (`test name ... FAILED`), pytest (`FAILED path::name`), and Go (`--- FAIL: name`).
/// Anything else uses up to six lines that mention an error, or the last three lines.
pub fn error_signature(output: &str) -> String {
    let mut failing: Vec<&str> = output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            line.strip_prefix("test ")
                .and_then(|rest| rest.strip_suffix(" ... FAILED"))
                .or_else(|| {
                    line.strip_prefix("FAILED ")
                        .and_then(|rest| rest.split(" - ").next())
                })
                .or_else(|| {
                    line.strip_prefix("--- FAIL: ")
                        .and_then(|rest| rest.split_whitespace().next())
                })
        })
        .collect();
    failing.sort_unstable();
    failing.dedup();
    if !failing.is_empty() {
        return format!("failing tests: {}", failing.join(", "));
    }
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    const ERROR_WORDS: [&str; 8] = [
        "error",
        "panicked",
        "failed",
        "exception",
        "not found",
        "cannot",
        "denied",
        "not recognized",
    ];
    let errorish: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            ERROR_WORDS.iter().any(|w| lower.contains(w))
        })
        .take(6)
        .collect();
    let picked = if errorish.is_empty() {
        lines[lines.len().saturating_sub(3)..].to_vec()
    } else {
        errorish
    };
    let normalized = normalize_error(&picked.join(" | "));
    normalized.chars().take(400).collect()
}

/// The program a command runs, with its subcommand when there is one, such as
/// `cargo test` or `git`. Paths and a trailing `.exe` are dropped.
pub fn program_of(command: &str) -> String {
    let command = command.trim_start();
    let command = command.strip_prefix('&').unwrap_or(command).trim_start();
    let (first, rest) = match command.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let inner = &command[1..];
            match inner.find(quote) {
                Some(end) => (&inner[..end], &inner[end + 1..]),
                None => (inner, ""),
            }
        }
        _ => command
            .split_once(char::is_whitespace)
            .unwrap_or((command, "")),
    };
    if first.is_empty() {
        return String::new();
    }
    let base = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let base = base.to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base).to_string();
    match rest.split_whitespace().next() {
        Some(sub)
            if !sub.starts_with('-')
                && sub
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') =>
        {
            format!("{base} {sub}")
        }
        _ => base,
    }
}

/// Builds the fingerprint of a failure from the action kind, the program, the exit code,
/// and the error signature. The result reads like `test:cargo-test:9f2c4a1b0d3e5f67`.
pub fn fingerprint(
    kind: ActionKind,
    program: &str,
    exit_code: Option<i32>,
    signature: &str,
) -> Fingerprint {
    let exit = exit_code.map_or_else(|| "none".to_string(), |code| code.to_string());
    let material = format!(
        "{}\n{program}\n{exit}\n{}",
        kind.as_str(),
        normalize_error(signature)
    );
    Fingerprint::from_normalized(format!(
        "{}:{}:{}",
        kind.as_str(),
        slug(program),
        short_hash(&material)
    ))
}

/// Fingerprint for an action that ran but changed nothing. There is no error text, so the
/// target description stands in for it.
pub fn no_effect_fingerprint(kind: ActionKind, target: &str) -> Fingerprint {
    let material = format!("no_effect\n{}\n{}", kind.as_str(), normalize_error(target));
    Fingerprint::from_normalized(format!(
        "{}:no-effect:{}",
        kind.as_str(),
        short_hash(&material)
    ))
}

/// The first 8 bytes of a SHA 256 hash, as 16 hex digits.
pub(crate) fn short_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn slug(program: &str) -> String {
    let slug: String = program
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    if slug.is_empty() {
        "unknown".into()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volatile_parts_are_replaced() {
        let a = normalize_error(
            "2026-12-07T14:31:00Z error at C:\\Users\\me\\AppData\\Local\\Temp\\.tmpAb12\\src\\lib.rs:5:9 pid 4312 took 1.25s",
        );
        let b = normalize_error(
            "2026-12-08T09:02:11Z error at C:\\Users\\me\\AppData\\Local\\Temp\\.tmpZz99\\src\\lib.rs:7:1 pid 99 took 0.10s",
        );
        assert_eq!(a, b);
        assert!(a.contains("<path>"), "{a}");
        let unix = normalize_error("cannot open /tmp/abc/file.txt: errno 13");
        assert_eq!(unix, "cannot open <path>: errno 13");
    }

    #[test]
    fn test_failures_are_named_by_test() {
        let out = "running 2 tests\ntest tests::adds ... FAILED\ntest tests::subs ... ok\n\nfailures:\n---- tests::adds stdout ----\nthread 'tests::adds' panicked at src/lib.rs:12:9:\nassertion `left == right` failed\n  left: -1\n right: 5\n";
        assert_eq!(error_signature(out), "failing tests: tests::adds");
        assert_eq!(
            error_signature("FAILED tests/test_a.py::test_one - AssertionError"),
            "failing tests: tests/test_a.py::test_one"
        );
    }

    #[test]
    fn other_output_keeps_error_lines() {
        let out = "Compiling demo\nerror[E0425]: cannot find value `x` in this scope\n --> src/main.rs:3:5\nnote: something";
        let sig = error_signature(out);
        assert!(sig.starts_with("error[E0425]: cannot find value"), "{sig}");
        assert_eq!(
            error_signature("one\ntwo\nthree\nfour"),
            "two | three | four"
        );
    }

    #[test]
    fn same_failure_same_fingerprint() {
        let a = fingerprint(
            ActionKind::Test,
            "cargo test",
            Some(101),
            "failing tests: tests::adds",
        );
        let b = fingerprint(
            ActionKind::Test,
            "cargo test",
            Some(101),
            "failing tests: tests::adds",
        );
        let other = fingerprint(
            ActionKind::Test,
            "cargo test",
            Some(101),
            "failing tests: tests::subs",
        );
        assert_eq!(a, b);
        assert_ne!(a, other);
        assert!(a.as_str().starts_with("test:cargo-test:"), "{a}");
        assert_ne!(
            no_effect_fingerprint(ActionKind::Edit, "write_file a.txt"),
            no_effect_fingerprint(ActionKind::Edit, "write_file b.txt")
        );
    }

    #[test]
    fn programs_are_found() {
        assert_eq!(program_of("cargo test --workspace"), "cargo test");
        assert_eq!(program_of("  git  "), "git");
        assert_eq!(
            program_of("& \"C:\\Program Files\\Git\\bin\\git.exe\" status"),
            "git status"
        );
        assert_eq!(program_of("/usr/bin/python3 -m pytest"), "python3");
        assert_eq!(program_of(""), "");
    }
}
