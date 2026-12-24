//! Canonical keys and near duplicate measures, from docs/memory-v2.md (data model).
//!
//! The canonical key (`ckey`) of a record is a hash of its trigger and action reduced to
//! a sorted set of word stems: lowercased, with paths, numbers, and stop words removed.
//! Two notes that say the same thing in a different order or tense get the same key.
//! Near duplicates that are not exact are found with token set Jaccard, and with
//! character trigram Jaccard for text that is mostly identifiers.

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Token or trigram Jaccard at or above this means two texts say the same thing.
/// A starting value from docs/memory-v2.md, to be fitted to logged data in phase 7.
pub const NEAR_DUPLICATE_JACCARD: f64 = 0.8;

/// Hex characters kept from the SHA 256 of the sorted tokens.
const CKEY_HEX_LEN: usize = 16;

/// Words that carry no meaning for dedupe.
const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "before", "but", "by", "can", "do", "does",
    "for", "from", "has", "have", "if", "in", "into", "is", "it", "its", "of", "on", "or", "so",
    "that", "the", "then", "there", "this", "to", "was", "when", "which", "while", "will", "with",
    "you", "your", "we", "our", "i", "my", "me", "should", "must", "always", "first", "after",
    "use", "using", "run", "running",
];

/// True for a token that names a file system location rather than a thing: anything
/// with a slash or backslash, a home folder, or a drive letter.
fn is_path(token: &str) -> bool {
    token.contains('/')
        || token.contains('\\')
        || token.starts_with('~')
        || (token.len() >= 2
            && token.as_bytes()[1] == b':'
            && token.as_bytes()[0].is_ascii_alphabetic())
}

/// A light suffix stemmer. It only has to make "builds", "building", and "built" close
/// enough to share neighbors, not to be linguistically right.
pub(crate) fn stem(word: &str) -> String {
    let w = word;
    let n = w.len();
    if n > 5 && w.ends_with("ing") {
        return w[..n - 3].to_string();
    }
    if n > 4 && w.ends_with("ies") {
        return format!("{}y", &w[..n - 3]);
    }
    if n > 4 && w.ends_with("ed") {
        return w[..n - 2].to_string();
    }
    if n > 4
        && ["ses", "xes", "ches", "shes"]
            .iter()
            .any(|s| w.ends_with(s))
    {
        return w[..n - 2].to_string();
    }
    if n > 3 && w.ends_with('s') && !w.ends_with("ss") {
        return w[..n - 1].to_string();
    }
    w.to_string()
}

/// The sorted, deduplicated word stems of `text`, as used for the canonical key and
/// token Jaccard.
pub fn ckey_tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = BTreeSet::new();
    for token in lower.split_whitespace() {
        if is_path(token) {
            continue;
        }
        for word in token.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            if word.len() < 2 || word.chars().all(|c| c.is_ascii_digit() || c == '_') {
                continue;
            }
            if STOP_WORDS.contains(&word) {
                continue;
            }
            out.insert(stem(word));
        }
    }
    out.into_iter().collect()
}

/// The canonical key of a trigger and action pair.
pub fn canonical_key(trigger: &str, action: &str) -> String {
    let mut tokens: BTreeSet<String> = ckey_tokens(trigger).into_iter().collect();
    tokens.extend(ckey_tokens(action));
    let joined = tokens.into_iter().collect::<Vec<_>>().join(" ");
    let digest = Sha256::digest(joined.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..CKEY_HEX_LEN].to_string()
}

fn jaccard<T: Ord>(a: &BTreeSet<T>, b: &BTreeSet<T>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let shared = a.intersection(b).count() as f64;
    let all = a.union(b).count() as f64;
    shared / all
}

/// Jaccard similarity of the two texts' token sets, from 0.0 to 1.0.
pub fn token_jaccard(a: &str, b: &str) -> f64 {
    let a: BTreeSet<String> = ckey_tokens(a).into_iter().collect();
    let b: BTreeSet<String> = ckey_tokens(b).into_iter().collect();
    jaccard(&a, &b)
}

fn trigrams(text: &str) -> BTreeSet<[char; 3]> {
    let chars: Vec<char> = text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    chars.windows(3).map(|w| [w[0], w[1], w[2]]).collect()
}

/// Jaccard similarity of the two texts' character trigrams, ignoring case, spaces, and
/// punctuation. Better than tokens for text like `cargo_fmt_check` versus `cargo fmt --check`.
pub fn trigram_jaccard(a: &str, b: &str) -> f64 {
    jaccard(&trigrams(a), &trigrams(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_drop_paths_numbers_and_stop_words_and_stem() {
        assert_eq!(
            ckey_tokens("Before running C:\\work\\build.ps1, create the ready.flag file 3 times"),
            vec!["create", "file", "flag", "ready", "time"]
        );
        assert_eq!(
            ckey_tokens("builds tests passing"),
            vec!["build", "pass", "test"]
        );
        assert!(ckey_tokens("the 42 / and").is_empty());
    }

    #[test]
    fn the_key_ignores_order_case_tense_and_paths() {
        let a = canonical_key("building the ui", "Run npm run build in crates/app/ui");
        let b = canonical_key("UI builds", "npm build in ./ui/");
        assert_eq!(a, b);
        assert_eq!(a.len(), CKEY_HEX_LEN);
        assert_ne!(a, canonical_key("building the ui", "use pnpm"));
    }

    #[test]
    fn jaccard_measures_overlap() {
        assert_eq!(token_jaccard("run the tests", "tests run"), 1.0);
        assert!(token_jaccard("cargo test workspace", "cargo test") < NEAR_DUPLICATE_JACCARD);
        assert!(token_jaccard("cargo test workspace", "cargo test") > 0.5);
        assert!(trigram_jaccard("cargo_fmt_check", "cargo fmt check") >= NEAR_DUPLICATE_JACCARD);
        assert!(trigram_jaccard("cargo fmt", "npm run lint") < 0.2);
        assert_eq!(trigram_jaccard("", ""), 1.0);
    }
}
