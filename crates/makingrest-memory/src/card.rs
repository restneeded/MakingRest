//! The project card: the few stable things about a project worth having in every
//! request, kept in the system message so it stays byte identical across the steps of a
//! run and the provider's prompt cache can hit. See "Where and how much" in
//! docs/memory-v2.md.

use crate::briefing::{estimate_tokens, render_compact_line};
use crate::scan::sha;
use crate::sqlite::{CORE_RUNS, backend, project_id_of, scope_matches};
use crate::{
    MemoryError, MemoryRecord, PlatformTag, RecordId, RecordKind, Scope, SqliteStore, Topic,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Most tokens the card takes, headings included. From docs/memory-v2.md.
pub const CARD_TOKENS: usize = 450;

/// The card's sections, in the order they are shown, with their token quotas. From
/// docs/memory-v2.md: commands 120, layout 120, conventions 80, gotchas and decisions 80,
/// global preferences 50.
pub const CARD_SECTIONS: [(CardSection, usize); 5] = [
    (CardSection::Commands, 120),
    (CardSection::Layout, 120),
    (CardSection::Conventions, 80),
    (CardSection::GotchasAndDecisions, 80),
    (CardSection::GlobalPreferences, 50),
];

/// The first line of the card.
pub const CARD_HEADER: &str = "Project card from memory:";

/// A part of the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardSection {
    Commands,
    Layout,
    Conventions,
    GotchasAndDecisions,
    GlobalPreferences,
}

/// The order of the card's sections and the token quota of each, for one project. A
/// person can change both from the card editor. Saved in `meta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardLayout {
    pub sections: Vec<(CardSection, usize)>,
}

impl Default for CardLayout {
    fn default() -> Self {
        Self {
            sections: CARD_SECTIONS.to_vec(),
        }
    }
}

impl CardLayout {
    /// Checks that each section appears once and the quotas fit in `CARD_TOKENS`.
    pub fn check(&self) -> Result<(), String> {
        for (i, (section, _)) in self.sections.iter().enumerate() {
            if self.sections[..i].iter().any(|(s, _)| s == section) {
                return Err(format!("the {} section is listed twice", section.as_str()));
            }
        }
        let total: usize = self.sections.iter().map(|(_, q)| q).sum();
        if total > CARD_TOKENS {
            return Err(format!(
                "the quotas add up to {total} tokens, over the card's {CARD_TOKENS}"
            ));
        }
        Ok(())
    }
}

fn layout_key(scope: &Scope) -> String {
    format!("card_layout:{}", project_id_of(scope).unwrap_or("global"))
}

impl CardSection {
    pub const ALL: [CardSection; 5] = [
        CardSection::Commands,
        CardSection::Layout,
        CardSection::Conventions,
        CardSection::GotchasAndDecisions,
        CardSection::GlobalPreferences,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CardSection::Commands => "commands",
            CardSection::Layout => "layout",
            CardSection::Conventions => "conventions",
            CardSection::GotchasAndDecisions => "gotchas_and_decisions",
            CardSection::GlobalPreferences => "global_preferences",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == text)
    }

    fn heading(self) -> &'static str {
        match self {
            CardSection::Commands => "commands:",
            CardSection::Layout => "layout:",
            CardSection::Conventions => "conventions:",
            CardSection::GotchasAndDecisions => "gotchas and decisions:",
            CardSection::GlobalPreferences => "preferences:",
        }
    }

    /// The section a record belongs in, if any. Project preferences and process notes go
    /// with conventions; global preferences have their own small quota; game topics stay
    /// with the game.
    fn of(record: &MemoryRecord) -> Option<Self> {
        let global = record.body.scope == Scope::Global;
        Some(match record.body.meta.topic? {
            Topic::Command => CardSection::Commands,
            Topic::Layout => CardSection::Layout,
            Topic::Convention | Topic::Process => CardSection::Conventions,
            Topic::Preference if global => CardSection::GlobalPreferences,
            Topic::Preference => CardSection::Conventions,
            Topic::Gotcha | Topic::Decision => CardSection::GotchasAndDecisions,
            Topic::Target
            | Topic::Engine
            | Topic::AntiCheat
            | Topic::Recipe
            | Topic::Menu
            | Topic::Tooling => return None,
        })
    }
}

/// A built card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Card {
    /// The exact text that goes into the system message. Empty when memory has nothing
    /// for the card.
    pub text: String,
    pub tokens: usize,
    /// Each record on the card with the estimated tokens of its line.
    pub rows: Vec<(RecordId, usize)>,
    /// True when the text came from `card_cache` unchanged.
    pub cached: bool,
}

/// The record ids at the start of card lines, with each line's cost.
fn rows_of(text: &str) -> Vec<(RecordId, usize)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix('m')?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let id = digits.parse::<u64>().ok()?;
            Some((RecordId(id), estimate_tokens(&format!("\n{line}"))))
        })
        .collect()
}

impl SqliteStore {
    /// The card layout for `scope`: the saved one, or the default quotas.
    pub fn card_layout(&self, scope: &Scope) -> Result<CardLayout, MemoryError> {
        Ok(self
            .meta(&layout_key(scope))?
            .and_then(|text| serde_json::from_str::<CardLayout>(&text).ok())
            .filter(|layout| layout.check().is_ok())
            .unwrap_or_default())
    }

    /// Saves a card layout for `scope` after checking it.
    pub fn set_card_layout(
        &mut self,
        scope: &Scope,
        layout: &CardLayout,
    ) -> Result<(), MemoryError> {
        layout.check().map_err(MemoryError::Backend)?;
        let text =
            serde_json::to_string(layout).map_err(|e| MemoryError::Backend(e.to_string()))?;
        self.set_meta(&layout_key(scope), &text)
    }

    /// Live records that may go on the card for `scope` on `platform`: active (not
    /// doubtful), not failures, and with a topic.
    fn card_records(
        &self,
        scope: &Scope,
        platform: PlatformTag,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let ids = self.ids(
            "SELECT id FROM records WHERE status = 'active' AND kind != 'failure' AND topic IS NOT NULL AND topic != '' AND (project_id = ?1 OR scope = 'global') ORDER BY id",
            params![project_id_of(scope).unwrap_or("")],
        )?;
        Ok(self
            .get_all(ids)?
            .into_iter()
            .filter(|r| scope_matches(&r.body.scope, scope) && r.body.applies_on(platform))
            .filter(|r| r.body.kind != RecordKind::Failure)
            .collect())
    }

    /// The project card for `scope`, from `card_cache` when its inputs have not changed
    /// since it was built. Records go pinned first, then core, then by value, each
    /// section within its quota and the whole card within `CARD_TOKENS`.
    pub fn project_card(&self, scope: &Scope, platform: PlatformTag) -> Result<Card, MemoryError> {
        let records = self.card_records(scope, platform)?;
        let layout = self.card_layout(scope)?;
        let mut inputs = format!(
            "{} {} {}",
            scope.to_db(),
            platform.as_str(),
            serde_json::to_string(&layout).unwrap_or_default()
        );
        for r in &records {
            inputs.push_str(&format!(
                "|{}:{}:{:.2}:{}:{}:{}:{}",
                r.id.0,
                r.updated_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis()),
                r.confidence.value(),
                r.pinned,
                r.distinct_runs,
                r.feedback.helped,
                r.status,
            ));
        }
        let input_hash = sha(inputs.as_bytes());
        let key = project_id_of(scope).unwrap_or("").to_string();
        let cached: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT text, input_hash FROM card_cache WHERE project_id = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(backend)?;
        if let Some((text, hash)) = cached
            && hash == input_hash
        {
            return Ok(Card {
                tokens: estimate_tokens(&text),
                rows: rows_of(&text),
                text,
                cached: true,
            });
        }

        let mut ranked = Vec::new();
        for record in records {
            let value = self.value_of(&record)?;
            ranked.push((record, value));
        }
        ranked.sort_by(|a, b| {
            b.0.pinned
                .cmp(&a.0.pinned)
                .then((b.0.distinct_runs >= CORE_RUNS).cmp(&(a.0.distinct_runs >= CORE_RUNS)))
                .then(b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal))
                .then(a.0.id.0.cmp(&b.0.id.0))
        });

        let mut text = String::new();
        let mut total = 0;
        for (section, quota) in layout.sections {
            // Each line is counted with the newline before it, so the sum of the costs is
            // never less than the estimate for the joined text.
            let heading_cost = estimate_tokens(&format!("\n{}", section.heading()));
            let mut lines = Vec::new();
            let mut used = heading_cost;
            for (record, _) in ranked
                .iter()
                .filter(|(r, _)| CardSection::of(r) == Some(section))
            {
                let line = render_compact_line(record);
                let cost = estimate_tokens(&format!("\n{line}"));
                if used + cost > quota {
                    continue;
                }
                used += cost;
                lines.push(line);
            }
            if lines.is_empty() {
                continue;
            }
            if text.is_empty() {
                text.push_str(CARD_HEADER);
                total += estimate_tokens(CARD_HEADER);
            }
            if total + used > CARD_TOKENS {
                break;
            }
            total += used;
            text.push('\n');
            text.push_str(section.heading());
            for line in lines {
                text.push('\n');
                text.push_str(&line);
            }
        }
        if text == CARD_HEADER {
            text.clear();
        }
        self.conn
            .execute(
                "INSERT OR REPLACE INTO card_cache (project_id, text, tokens, input_hash, built_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![key, text, estimate_tokens(&text) as i64, input_hash, self.clock.now_ms()],
            )
            .map_err(backend)?;
        Ok(Card {
            tokens: estimate_tokens(&text),
            rows: rows_of(&text),
            text,
            cached: false,
        })
    }
}
