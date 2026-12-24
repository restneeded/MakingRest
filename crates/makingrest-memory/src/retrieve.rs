//! Memory v2 retrieval: candidates from four sources, one score, a floor, and a
//! diversity rule. See "Retrieval and the injection budget" in docs/memory-v2.md.
//!
//! Candidates come from an exact fingerprint match, BM25 over the full text index, path
//! globs that overlap the paths the run touched, and pinned records. Each gets
//! `relevance * value`, where relevance is 1.0 for an exact fingerprint and otherwise
//! `0.6 * bm25 + 0.2 * path + 0.2 * topic`, and value is
//! `confidence * usefulness * recency * scope weight`.

use crate::briefing::{estimate_tokens, render_compact_line, render_record_line};
use crate::curate::similarity;
use crate::sqlite::{CORE_RUNS, backend, query_scope_matches, recency_factor};
use crate::{
    Briefing, BriefingItem, Feedback, MemoryError, MemoryRecord, Query, RecordId, RecordStatus,
    Scope, SqliteStore, Stance, stance_for,
};
use rusqlite::params;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

/// Nothing below this score is injected. From docs/memory-v2.md. Phase 7 kept it: a
/// higher floor lifts golden corpus precision, but path relevance alone is 0.2 times
/// confidence, so above 0.15 a record found only by its path globs would need a
/// confidence of 1.0 to be shown. See docs/memory-v2-results.md.
pub const SCORE_FLOOR: f64 = 0.15;
/// A record this alike (by canonical key) to one already chosen is skipped. From
/// docs/memory-v2.md.
pub const DIVERSITY_SIMILARITY: f64 = 0.7;
/// Scope weight of a global record; project records weigh 1.0. From docs/memory-v2.md.
pub const GLOBAL_SCOPE_WEIGHT: f64 = 0.8;
/// Scope weight of a game-scoped record, above a workspace project record.
pub const GAME_SCOPE_WEIGHT: f64 = 1.15;
/// Scope weight of a record learned against the same target binary hash.
pub const TARGET_SCOPE_WEIGHT: f64 = 1.3;
/// Relevance weights. From docs/memory-v2.md.
pub const BM25_WEIGHT: f64 = 0.6;
pub const PATH_WEIGHT: f64 = 0.2;
pub const TOPIC_WEIGHT: f64 = 0.2;
/// Usefulness is the feedback weight divided by the weight of a record nobody has judged,
/// so an untried record counts 1.0, and it is capped here so a record with a good track
/// record cannot drown out relevance.
pub const MAX_USEFULNESS: f64 = 1.5;
/// Weight of the embedding term when an `Embedder` is attached. With none attached, the
/// default, the term is not there at all. From docs/memory-v2.md ("a fourth term").
pub const EMBEDDING_WEIGHT: f64 = 0.2;
/// Most rows full text search hands to scoring.
const FTS_CANDIDATES: i64 = 60;
/// Most query terms used, so a long goal does not turn into a huge match expression.
const MAX_TERMS: usize = 24;
/// A record is left out of ranked results (but still found by exact fingerprint) once
/// its recency factor drops below this, which is two half lives.
const DECAYED_BELOW: f64 = 0.25;

/// Words that carry no meaning for retrieval.
const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "onto", "are", "was", "were",
    "has", "have", "had", "not", "but", "you", "your", "its", "it's", "can", "will", "should",
    "would", "could", "then", "than", "when", "what", "which", "who", "how", "all", "any", "each",
    "make", "made", "does", "did", "done", "there", "their", "them", "they", "out", "about",
    "over", "only", "also", "just", "use", "using", "used", "run", "runs", "file", "files", "goal",
    "step", "sure", "every", "some", "more", "most", "very", "must", "need", "needs", "now", "one",
    "two", "via", "per", "let", "get", "got", "set",
];

/// The retrieval constants in one place, so an eval can try other values on the same
/// store. `Default` is the constants above, which are what every run uses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetrievalTuning {
    pub floor: f64,
    pub diversity: f64,
    pub bm25_weight: f64,
    pub path_weight: f64,
    pub topic_weight: f64,
}

impl Default for RetrievalTuning {
    fn default() -> Self {
        Self {
            floor: SCORE_FLOOR,
            diversity: DIVERSITY_SIMILARITY,
            bm25_weight: BM25_WEIGHT,
            path_weight: PATH_WEIGHT,
            topic_weight: TOPIC_WEIGHT,
        }
    }
}

/// Turns text into a vector for the optional embedding term. Off by default: no
/// embedder ships, and the config only accepts `embeddings = "off"`. If one is attached,
/// it adds `EMBEDDING_WEIGHT * cosine` to relevance for records the other sources found,
/// and nothing else changes. It never adds candidates of its own, so no vector store is
/// needed.
pub trait Embedder: Send + Sync {
    /// The vector for `text`, or None when it cannot embed it.
    fn embed(&self, text: &str) -> Option<Vec<f32>>;
}

/// Cosine similarity of two vectors, 0 when either is empty, zero, or they differ in
/// length, and never below 0.
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    (dot / (na.sqrt() * nb.sqrt())).max(0.0)
}

/// A record that cleared the floor, with how it was found and its score.
#[derive(Debug, Clone)]
pub struct Scored {
    pub record: MemoryRecord,
    /// Found by exact fingerprint.
    pub exact: bool,
    pub score: f64,
}

/// Splits text into retrieval terms: identifiers broken on case and underscores, stop
/// words and long numbers dropped, lowercased, each term once, in order.
pub fn query_terms(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        for part in split_identifier(word) {
            let lower = part.to_lowercase();
            let long_number = lower.len() >= 4 && lower.chars().all(|c| c.is_ascii_digit());
            if lower.chars().count() < 3 || long_number || STOP_WORDS.contains(&lower.as_str()) {
                continue;
            }
            if seen.insert(lower.clone()) {
                out.push(lower);
                if out.len() >= MAX_TERMS {
                    return out;
                }
            }
        }
    }
    out
}

/// Splits `camelCase` and `PascalCase` words. Underscores are already separators.
pub(crate) fn split_identifier(word: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let chars: Vec<(usize, char)> = word.char_indices().collect();
    for i in 1..chars.len() {
        let (at, c) = chars[i];
        let prev = chars[i - 1].1;
        if c.is_uppercase() && prev.is_lowercase() {
            parts.push(&word[start..at]);
            start = at;
        }
    }
    if start < word.len() {
        parts.push(&word[start..]);
    }
    parts
}

/// Whether a path glob matches a path. `**` matches any number of folders, `*` anything
/// within one folder, `?` one character. A glob with no wildcard also matches the files
/// under it, so `src/ui` covers `src/ui/app.ts`. Separators are normalized to `/`.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    let glob = glob.replace('\\', "/").to_lowercase();
    let path = path.replace('\\', "/").to_lowercase();
    let glob = glob.trim_start_matches("./");
    let path = path.trim_start_matches("./");
    if !glob.contains(['*', '?']) {
        let glob = glob.trim_end_matches('/');
        return path == glob || path.starts_with(&format!("{glob}/"));
    }
    let g: Vec<char> = glob.chars().collect();
    let p: Vec<char> = path.chars().collect();
    wildcard(&g, &p)
}

fn wildcard(g: &[char], p: &[char]) -> bool {
    match g.first() {
        None => p.is_empty(),
        Some('*') if g.get(1) == Some(&'*') => {
            let rest = if g.get(2) == Some(&'/') {
                &g[3..]
            } else {
                &g[2..]
            };
            if rest.is_empty() {
                return true;
            }
            (0..=p.len()).any(|i| (i == 0 || p[i - 1] == '/') && wildcard(rest, &p[i..]))
        }
        Some('*') => (0..=p.len())
            .take_while(|&i| i == 0 || p[i - 1] != '/')
            .any(|i| wildcard(&g[1..], &p[i..])),
        Some('?') => !p.is_empty() && p[0] != '/' && wildcard(&g[1..], &p[1..]),
        Some(c) => p.first() == Some(c) && wildcard(&g[1..], &p[1..]),
    }
}

/// How useful showing a record has been, 1.0 for a record nobody has judged.
fn usefulness(record: &MemoryRecord) -> f64 {
    (record.feedback.weight() / Feedback::default().weight()).min(MAX_USEFULNESS)
}

/// How much a record's scope counts for a query: a record learned against the same
/// target ranks above game-scoped ones, then projects, then global notes.
pub(crate) fn scope_weight(record: &MemoryRecord, query: &Query) -> f64 {
    if let Some(target) = &query.target_hash
        && record.target_hash.as_deref() == Some(target.as_str())
    {
        return TARGET_SCOPE_WEIGHT;
    }
    match record.body.scope {
        Scope::Global => GLOBAL_SCOPE_WEIGHT,
        Scope::Game(_) => GAME_SCOPE_WEIGHT,
        Scope::Project(_) => 1.0,
    }
}

/// The text the diversity rule compares: trigger and action. Not the canonical key,
/// which is a hash, so two different records always looked about 0 percent alike and
/// only exact canonical duplicates were cut. Fixed in phase 7.
fn diversity_key(record: &MemoryRecord) -> String {
    format!("{} {}", record.body.context, record.body.note)
}

/// What a record costs in a briefing, in the form it is shown.
pub fn line_cost(record: &MemoryRecord) -> usize {
    let stance = stance_for(record);
    if stance == Stance::ForbidsApproach {
        estimate_tokens(&render_record_line(record, stance))
    } else {
        estimate_tokens(&render_compact_line(record))
    }
}

impl SqliteStore {
    /// Uses other retrieval constants. For evals and tuning; runs keep the defaults.
    pub fn with_tuning(mut self, tuning: RetrievalTuning) -> Self {
        self.tuning = tuning;
        self
    }

    /// The retrieval constants in use.
    pub fn tuning(&self) -> RetrievalTuning {
        self.tuning
    }

    /// Attaches or detaches an embedder. Detached is the default.
    pub fn set_embedder(&mut self, embedder: Option<std::sync::Arc<dyn Embedder>>) {
        self.embedder = embedder;
    }

    /// When a record was last confirmed or used, in milliseconds.
    pub(crate) fn recency_at(&self, id: RecordId) -> Result<i64, MemoryError> {
        self.conn
            .query_row(
                "SELECT max(recency_at, coalesce(last_used_at, 0)) FROM records WHERE id = ?1",
                params![id.0 as i64],
                |row| row.get(0),
            )
            .map_err(backend)
    }

    /// The value part of a record's score: confidence, usefulness, recency and scope.
    pub(crate) fn value_of(&self, record: &MemoryRecord) -> Result<f64, MemoryError> {
        let age = self.clock.now_ms() - self.recency_at(record.id)?;
        let recency = recency_factor(record.body.kind, age, record.distinct_runs >= CORE_RUNS);
        Ok(f64::from(record.confidence.value())
            * usefulness(record)
            * recency
            * scope_weight(record, &Query::default()))
    }

    /// Ranked v2 retrieval. Exact fingerprint matches come first and are kept even below
    /// the floor, since the cross check needs them; everything else must clear
    /// the tuning floor (`SCORE_FLOOR` by default). Near duplicates of a record already chosen are skipped, and the
    /// result stops at `max_records` and `max_tokens`.
    pub fn retrieve(&self, query: &Query) -> Result<Vec<Scored>, MemoryError> {
        let mut exact = HashSet::new();
        let mut bm25: BTreeMap<i64, f64> = BTreeMap::new();
        let mut order: Vec<i64> = Vec::new();
        let push = |id: i64, order: &mut Vec<i64>| {
            if !order.contains(&id) {
                order.push(id);
            }
        };

        if let Some(fp) = &query.fingerprint {
            for id in self.ids(
                "SELECT id FROM records WHERE fingerprint = ?1 ORDER BY id DESC",
                params![fp.as_str()],
            )? {
                exact.insert(id);
                push(id, &mut order);
            }
        }
        let terms = query_terms(&query.text);
        if !terms.is_empty() {
            let expr = terms
                .iter()
                .map(|t| format!("\"{t}\"*"))
                .collect::<Vec<_>>()
                .join(" OR ");
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT rowid, bm25(records_fts) FROM records_fts WHERE records_fts MATCH ?1 ORDER BY rank LIMIT ?2",
                )
                .map_err(backend)?;
            let rows = stmt
                .query_map(params![expr, FTS_CANDIDATES], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?))
                })
                .map_err(backend)?;
            let rows = rows.collect::<Result<Vec<_>, _>>().map_err(backend)?;
            // FTS5 bm25 is negative, best first. Normalize against the best match.
            let best = rows.first().map_or(0.0, |r| r.1);
            for (id, rank) in rows {
                let n = if best < 0.0 { rank / best } else { 0.0 };
                bm25.insert(id, n.clamp(0.0, 1.0));
                push(id, &mut order);
            }
        }
        let query_vector = self.embedder.as_ref().and_then(|e| e.embed(&query.text));
        if !query.paths.is_empty() {
            for id in self.ids(
                "SELECT id FROM records WHERE paths != '' AND status IN ('active', 'flagged')",
                params![],
            )? {
                push(id, &mut order);
            }
        }
        for id in self.ids(
            "SELECT id FROM records WHERE pinned = 1 AND status IN ('active', 'flagged')",
            params![],
        )? {
            push(id, &mut order);
        }

        let mut found = Vec::new();
        for id in order {
            let record = self.get(RecordId(id as u64))?;
            if !query.include_inactive
                && matches!(
                    record.status,
                    RecordStatus::Retired | RecordStatus::Superseded
                )
            {
                continue;
            }
            if !query.kinds.is_empty() && !query.kinds.contains(&record.body.kind) {
                continue;
            }
            if !query_scope_matches(&record.body.scope, query) {
                continue;
            }
            if let Some(platform) = query.platform
                && !record.body.applies_on(platform)
            {
                continue;
            }
            let is_exact = exact.contains(&id);
            let age = self.clock.now_ms() - self.recency_at(record.id)?;
            let recency = recency_factor(record.body.kind, age, record.distinct_runs >= CORE_RUNS);
            if !is_exact && recency < DECAYED_BELOW {
                continue;
            }
            let relevance = if is_exact {
                1.0
            } else {
                let path = record
                    .body
                    .meta
                    .paths
                    .iter()
                    .any(|g| query.paths.iter().any(|p| glob_matches(g, p)));
                let topic = record
                    .body
                    .meta
                    .topic
                    .is_some_and(|t| query.topics.contains(&t));
                let tuning = &self.tuning;
                let embedded = match (&self.embedder, &query_vector) {
                    (Some(embedder), Some(q)) => embedder
                        .embed(&format!("{} {}", record.body.context, record.body.note))
                        .map_or(0.0, |r| EMBEDDING_WEIGHT * cosine(q, &r)),
                    _ => 0.0,
                };
                let words = tuning.bm25_weight * bm25.get(&id).copied().unwrap_or(0.0);
                // A path match with nothing else in common counts half (see
                // `Query::paths_alone`), which keeps it under the floor.
                let path_weight = if words > 0.0 || embedded > 0.0 || topic || query.paths_alone {
                    tuning.path_weight
                } else {
                    tuning.path_weight / 2.0
                };
                words
                    + path_weight * f64::from(u8::from(path))
                    + tuning.topic_weight * f64::from(u8::from(topic))
                    + embedded
            };
            let value = f64::from(record.confidence.value())
                * usefulness(&record)
                * recency
                * scope_weight(&record, query);
            let score = relevance * value;
            if !is_exact && score < self.tuning.floor {
                continue;
            }
            found.push(Scored {
                record,
                exact: is_exact,
                score,
            });
        }
        found.sort_by(|a, b| {
            b.exact
                .cmp(&a.exact)
                .then(b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal))
                .then(a.record.id.0.cmp(&b.record.id.0))
        });

        let mut chosen: Vec<Scored> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        let mut used = 0;
        for scored in found {
            if chosen.len() >= query.max_records {
                break;
            }
            let key = diversity_key(&scored.record);
            if !scored.exact
                && keys
                    .iter()
                    .any(|k| similarity(k, &key) >= self.tuning.diversity)
            {
                continue;
            }
            let cost = line_cost(&scored.record);
            if used + cost > query.max_tokens {
                continue;
            }
            used += cost;
            keys.push(key);
            chosen.push(scored);
        }
        Ok(chosen)
    }

    /// A briefing for a query: what `retrieve` finds, plus every record that forbids an
    /// approach in the query's scope and platform, forbidding lines first.
    pub fn briefing(&self, query: &Query) -> Result<Briefing, MemoryError> {
        let mut items: Vec<BriefingItem> = self
            .retrieve(query)?
            .into_iter()
            .map(|scored| BriefingItem {
                stance: stance_for(&scored.record),
                exact: scored.exact,
                record: scored.record,
            })
            .collect();
        if let (Some(scope), Some(platform)) = (&query.scope, query.platform) {
            for record in self.forbidding_records(scope, platform)? {
                if !items.iter().any(|item| item.record.id == record.id) {
                    items.push(BriefingItem {
                        stance: Stance::ForbidsApproach,
                        exact: false,
                        record,
                    });
                }
            }
        }
        items.sort_by_key(|item| (item.stance != Stance::ForbidsApproach, !item.exact));
        Ok(Briefing { items })
    }

    /// Live pinned records visible from `scope` on `platform`, oldest first.
    pub fn pinned_records(
        &self,
        scope: &Scope,
        platform: crate::PlatformTag,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let ids = self.ids(
            "SELECT id FROM records WHERE pinned = 1 AND status IN ('active', 'flagged') ORDER BY id",
            params![],
        )?;
        Ok(self
            .get_all(ids)?
            .into_iter()
            .filter(|r| {
                query_scope_matches(
                    &r.body.scope,
                    &Query {
                        scope: Some(scope.clone()),
                        ..Query::default()
                    },
                ) && r.body.applies_on(platform)
            })
            .collect())
    }

    /// Whether any live record in `scope` has a path glob covering `path`.
    pub fn has_path_records(&self, scope: &Scope, path: &str) -> Result<bool, MemoryError> {
        for id in self.ids(
            "SELECT id FROM records WHERE paths != '' AND status IN ('active', 'flagged')",
            params![],
        )? {
            let record = self.get(RecordId(id as u64))?;
            if query_scope_matches(
                &record.body.scope,
                &Query {
                    scope: Some(scope.clone()),
                    ..Query::default()
                },
            ) && record.body.meta.paths.iter().any(|g| glob_matches(g, path))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_terms_split_identifiers_and_drop_noise() {
        let terms = query_terms("Run cargo_test on parseConfig for the 20240611 build in src");
        assert_eq!(terms, ["cargo", "test", "parse", "config", "build", "src"]);
    }

    #[test]
    fn globs_match_folders_and_wildcards() {
        assert!(glob_matches("src/**/*.rs", "src/a/b/main.rs"));
        assert!(glob_matches("src/**/*.rs", "src/main.rs"));
        assert!(glob_matches("ui/src/**", "ui/src/app/main.ts"));
        assert!(!glob_matches("src/*.rs", "src/a/main.rs"));
        assert!(glob_matches("ui", "ui/src/app.ts"));
        assert!(glob_matches("ui\\src", "ui/src/app.ts"));
        assert!(!glob_matches("ui", "uix/app.ts"));
        assert!(glob_matches("*.toml", "Cargo.toml"));
        assert!(glob_matches("docs/?.md", "docs/a.md"));
    }
}
