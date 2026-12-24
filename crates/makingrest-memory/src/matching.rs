//! How a query matches the structured fields of a target fact or crash.
//!
//! Keys are identifiers (`Player.health`, `m_iHealth`, `0x401000`) and queries are words a
//! model or person typed, so both are broken into the same lowercase words first. A match
//! says how much of the key was named and how much of the query was found. It does not
//! look at status or freshness, which the caller ranks by after it.

use crate::ckey::stem;
use crate::normalize_key;
use crate::retrieve::split_identifier;

/// Words that say nothing about which fact is meant. Kept short: `run`, `set`, and `use`
/// are noise in a note but can be part of a field name.
const STOP_WORDS: &[&str] = &[
    "a", "about", "an", "and", "are", "as", "at", "be", "by", "do", "does", "for", "from", "how",
    "i", "in", "is", "it", "its", "me", "my", "of", "on", "or", "our", "that", "the", "there",
    "this", "to", "was", "we", "what", "when", "where", "which", "who", "why", "with", "you",
    "your",
];
/// Most distinct words of a query that count, so a long goal stays cheap to match.
const MAX_TERMS: usize = 24;
/// Shorter words only match whole: `hp` must not find `graphpool`.
const MIN_PART: usize = 3;

/// Text as lowercase words: split on punctuation, underscores, and case, with hex
/// addresses kept whole and without leading zeros.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let digits = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X"));
        if digits.is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_hexdigit())) {
            out.push(normalize_key(word));
        } else {
            out.extend(split_identifier(word).into_iter().map(str::to_lowercase));
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Hit {
    None,
    /// The term is inside a longer word, as `health` is in `ihealth`.
    Part,
    Whole,
}

fn hit(term: &str, words: &[String]) -> Hit {
    let same = |word: &String| word == term || stem(word) == stem(term);
    if words.iter().any(same) {
        Hit::Whole
    } else if term.chars().count() >= MIN_PART && words.iter().any(|word| word.contains(term)) {
        Hit::Part
    } else {
        Hit::None
    }
}

/// How well a fact answers a query. Orders from worst to best.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Match {
    /// 2 when the query is the key, 1 when it names a key of several words among others.
    exact: u8,
    /// Query terms found in the key, the value, or a label.
    pub covered: usize,
    /// How much of that was in the key. A whole word counts twice.
    in_key: usize,
}

impl Match {
    /// Whether the query names this very key, alone or among other words.
    pub fn names_the_key(self) -> bool {
        self.exact > 0
    }
}

/// A query broken into terms once, to match against many facts.
#[derive(Debug, Default)]
pub(crate) struct FactQuery {
    /// The query as typed, lowercased, so text that has no words can still be found.
    phrase: String,
    /// Every word joined, to compare identifiers whose case was lost.
    compact: String,
    terms: Vec<String>,
}

impl FactQuery {
    pub fn new(text: &str) -> Self {
        let all = words(text);
        let mut terms: Vec<String> = Vec::new();
        for word in &all {
            if !STOP_WORDS.contains(&word.as_str()) && !terms.contains(word) {
                terms.push(word.clone());
            }
        }
        if terms.is_empty() {
            terms = all.clone();
        }
        terms.truncate(MAX_TERMS);
        Self {
            phrase: normalize_key(text),
            compact: all.concat(),
            terms,
        }
    }

    /// True when there is nothing to match, so every fact is wanted.
    pub fn is_empty(&self) -> bool {
        self.phrase.is_empty()
    }

    /// Whether a match found more than half of the query.
    pub fn is_mostly_covered(&self, found: Match) -> bool {
        found.covered * 2 > self.terms.len()
    }

    /// Matches one fact. `labels` are fields that narrow a query without being part of the
    /// key, such as the kind and the module: `client.dll health offset` is still an exact
    /// match for the offset `health`.
    pub fn score(&self, key: &str, value: &str, labels: &[&str]) -> Match {
        let key_words = words(key);
        let value_words = words(value);
        let label_words: Vec<String> = labels.iter().flat_map(|label| words(label)).collect();
        let mut found = Match::default();
        let mut only_the_key = true;
        for term in &self.terms {
            let in_key = hit(term, &key_words);
            let in_label = hit(term, &label_words);
            found.in_key += in_key as usize;
            if in_key.max(in_label).max(hit(term, &value_words)) > Hit::None {
                found.covered += 1;
            }
            only_the_key &= in_key == Hit::Whole || in_label > Hit::None;
        }
        let has_phrase = |text: &str| text.to_lowercase().contains(&self.phrase);
        if !self.phrase.is_empty() && (has_phrase(key) || has_phrase(value)) {
            found.covered = self.terms.len().max(1);
        }

        let mut named = key_words
            .iter()
            .filter(|word| !STOP_WORDS.contains(&word.as_str()))
            .peekable();
        let whole_key = named.peek().is_some() && named.all(|w| hit(w, &self.terms) == Hit::Whole);
        found.exact = if (!key_words.is_empty() && key_words.concat() == self.compact)
            || (whole_key && only_the_key)
        {
            2
        } else if whole_key && key_words.len() > 1 {
            1
        } else {
            0
        };
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, key: &str, value: &str) -> Match {
        FactQuery::new(query).score(key, value, &["offset", "client.dll"])
    }

    #[test]
    fn keys_and_queries_split_into_the_same_words() {
        assert_eq!(words("Player.maxHealth"), ["player", "max", "health"]);
        assert_eq!(words("m_iHealth"), ["m", "i", "health"]);
        assert_eq!(words("+0x0010 f32"), ["0x10", "f32"]);
        assert_eq!(words("0xAbCd"), ["0xabcd"]);
    }

    #[test]
    fn a_key_is_exact_however_it_is_written() {
        for query in [
            "player health",
            "Player.health",
            "PlayerHealth",
            "health of the player",
            "player health offset",
            "client.dll player health",
        ] {
            assert_eq!(score(query, "player.health", "+0x10").exact, 2, "{query}");
        }
        assert_eq!(
            score("m_iHealth", "m_ihealth", "+0x10").exact,
            2,
            "lost case"
        );
        assert_eq!(
            score("player health regen", "player.health", "+0x10").exact,
            1
        );
        assert_eq!(score("player health", "player", "+0x10").exact, 0);
        assert_eq!(
            score("player health", "player.health.max", "+0x10").exact,
            0
        );
    }

    #[test]
    fn more_of_the_query_beats_less_and_the_key_beats_the_value() {
        let both = score("player health", "player.health.max", "+0x10");
        let in_value = score("player health", "hud", "draws player health");
        let one = score("player health", "player.ammo", "+0x10");
        assert!(both > in_value && in_value > one, "{both:?} {in_value:?}");
        assert_eq!(one.covered, 1);
        assert_eq!(score("mana", "player.health", "+0x10"), Match::default());
    }

    #[test]
    fn short_words_match_whole_and_literal_text_still_matches() {
        assert_eq!(score("hp ammo", "graphpool", "+0x10").covered, 0);
        assert_eq!(score("hp", "player_hp", "+0x10").covered, 1);
        assert_eq!(score("??", "sig", "48 8b ?? ??").covered, 1);
        assert!(FactQuery::new("  ").is_empty());
    }
}
