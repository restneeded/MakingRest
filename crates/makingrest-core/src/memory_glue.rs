//! The memory pieces the supervisor calls into, kept here so `supervisor.rs` does not
//! grow with every memory feature. See docs/memory-v2.md.

use makingrest_memory::{
    ADMISSION_CORROBORATED, CORROBORATION_STEPS, CurateLevel, Evidence, InjectionPhase, Ledger,
    MemoryError, NewCandidate, Origin, Pass, Placed, PromotionReport, Proposed, ReDigestLine,
    RecordId, RecordKind, RecordStatus, Reflection, Reflector, Rendered, Scope, SqliteStore,
    SweepReport, Topic, cheat_command_slot, command_slot, detect_correction, estimate_tokens,
    find_admissions, is_approval, is_git_revert, is_undoing_edit, redact, render_compact_line,
    scan_project,
};
use makingrest_memory::{Briefing, CandidateState, FeedbackMap, PlatformTag, Stance};
use makingrest_models::{Message, ModelProvider, ModelRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Most tokens the carry block takes after a reset. From docs/memory-v2.md.
pub(crate) const CARRY_TOKENS: usize = 800;
/// The carry block's first line.
pub(crate) const CARRY_HEADER: &str = "Memory carried over from before the reset:";
/// Stands in for a carry block that has nothing left to say after a resume.
pub(crate) const CARRY_HEADER_EMPTY: &str = "Memory carried over from before the reset: none.";
/// Most characters of a candidate's text in the carry block.
const CARRY_CANDIDATE_CHARS: usize = 160;
/// Most characters of a requirement and of the reason it is open in the carry block.
const REQUIREMENT_CHARS: usize = 60;
const REASON_CHARS: usize = 120;
/// Most refuted facts named after a reset, and most characters naming them takes.
const CARRY_REFUTED: usize = 6;
const CARRY_REFUTED_CHARS: usize = 280;
/// Most saved results listed after a reset.
const CARRY_HANDLES: usize = 12;

/// How the line of a game brief starts that says whether a visual goal has its data.
pub(crate) const VISUAL_DATA: &str = "Visual data: ";

/// The percent of the carry block kept for each part, so a full part never pushes out
/// another. What a part leaves unused goes to the others, the earlier ones first.
const REQUIREMENTS_SHARE: usize = 20;
const FACTS_SHARE: usize = 25;
const FINDINGS_SHARE: usize = 15;
const SCRATCH_SHARE: usize = 20;
const HANDLES_SHARE: usize = 10;
const PROFILE_SHARE: usize = 10;

/// What the carry block is built from.
pub(crate) struct CarryInput<'a> {
    pub run_id: &'a str,
    /// The active game and target, whose current facts and findings go first.
    pub game_id: Option<&'a str>,
    pub target_hash: Option<&'a str>,
    /// Requirements not met yet, each with why, from the last finish audit.
    pub requirements: &'a [String],
    pub scratch: &'a [String],
    /// What showing each record did in this run.
    pub feedback: &'a FeedbackMap,
    /// Records already in the system message on the card.
    pub in_card: &'a [u64],
    pub scope: &'a Scope,
    pub platform: PlatformTag,
    /// The game brief, rendered from the store for this reset.
    pub game_brief: Option<&'a str>,
    /// The last tool-profile update note, kept across a reset.
    pub profile: Option<&'a str>,
}

/// One line of the carry block.
struct CarryLine {
    /// The record it shows, when it shows one.
    record: Option<RecordId>,
    /// The fact it states, so the brief and the findings do not both state it.
    claim: Option<String>,
    /// Set for a line that goes before every share: what it says when it does not fit.
    short: Option<String>,
    text: String,
}

impl CarryLine {
    fn new(text: impl Into<String>) -> Self {
        Self {
            record: None,
            claim: None,
            short: None,
            text: text.into(),
        }
    }

    fn record(record: &makingrest_memory::MemoryRecord) -> Self {
        Self {
            record: Some(record.id),
            ..Self::new(render_compact_line(record))
        }
    }

    fn fact(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            claim: claim_in(&text),
            ..Self::new(text)
        }
    }

    fn cost(&self) -> usize {
        line_cost(&self.text)
    }
}

fn line_cost(text: &str) -> usize {
    estimate_tokens(&format!("\n{text}"))
}

/// The `kind key = value` part of a line about a fact, without its status and labels.
fn claim_in(line: &str) -> Option<String> {
    let line = line.trim_start_matches(['-', ' ']);
    let end = ["confirmed", "inferred", "observed"]
        .iter()
        .filter_map(|status| line.rfind(&format!(" ({status}")))
        .max()?;
    let claim = &line[..end];
    claim.contains(" = ").then(|| claim.to_string())
}

/// A part of the carry block and which of its lines made it in.
struct CarrySection {
    heading: String,
    share: usize,
    /// Most important first.
    lines: Vec<CarryLine>,
    /// The lines run from new to old, and are shown from old to new.
    newest_first: bool,
    /// What to say, after a count, when lines are left out.
    rest: Option<&'static str>,
    /// Lines already left out of `lines`, counted with the rest.
    unlisted: usize,
    picked: Vec<usize>,
    used: usize,
}

impl CarrySection {
    fn new(heading: impl Into<String>, share: usize, lines: Vec<CarryLine>) -> Self {
        Self {
            heading: heading.into(),
            share,
            lines,
            newest_first: false,
            rest: None,
            unlisted: 0,
            picked: Vec::new(),
            used: 0,
        }
    }

    fn rest(mut self, rest: &'static str) -> Self {
        self.rest = Some(rest);
        self
    }

    /// Picks the lines that go before every share, in their short form where the whole one
    /// does not fit. Only the first may take more than half of `room` whole.
    fn reserve(&mut self, room: usize) {
        for (index, line) in self.lines.iter_mut().enumerate() {
            let Some(short) = line.short.clone() else {
                continue;
            };
            let first = self.picked.is_empty();
            let heading = if first { line_cost(&self.heading) } else { 0 };
            let whole = if first { room } else { room / 2 };
            if self.used + heading + line.cost() > whole {
                line.text = short;
            }
            let cost = heading + line.cost();
            if self.used + cost <= room {
                self.used += cost;
                self.picked.push(index);
            }
        }
    }

    /// Picks the lines that still fit in `room` tokens, heading included.
    fn fill(&mut self, room: usize, claims: &mut Vec<String>) {
        for (index, line) in self.lines.iter().enumerate() {
            if self.picked.contains(&index)
                || line.claim.as_ref().is_some_and(|c| claims.contains(c))
            {
                continue;
            }
            let heading = if self.picked.is_empty() {
                line_cost(&self.heading)
            } else {
                0
            };
            let cost = line.cost() + heading;
            if self.used + cost > room {
                continue;
            }
            self.used += cost;
            self.picked.push(index);
            claims.extend(line.claim.clone());
        }
    }

    /// Lines left out that no other part shows.
    fn left_out(&self, claims: &[String]) -> usize {
        (0..self.lines.len())
            .filter(|index| !self.picked.contains(index))
            .filter(|index| {
                let claim = &self.lines[*index].claim;
                !claim.as_ref().is_some_and(|c| claims.contains(c))
            })
            .count()
            + self.unlisted
    }

    /// Says how many lines are left out, dropping the least important ones shown until
    /// that fits too. Returns the tokens of `spare` that are still free.
    fn note_rest(&mut self, claims: &mut Vec<String>, mut spare: usize) -> (Option<String>, usize) {
        let Some(rest) = self.rest else {
            return (None, spare);
        };
        loop {
            let left = self.left_out(claims);
            if left == 0 || self.picked.is_empty() {
                return (None, spare);
            }
            let note = format!("- {left} more {rest}");
            let cost = line_cost(&note);
            if cost <= spare {
                self.used += cost;
                return (Some(note), spare - cost);
            }
            self.picked.sort_unstable();
            let last = self
                .picked
                .iter()
                .rposition(|index| self.lines[*index].short.is_none());
            let Some(last) = last.filter(|_| self.picked.len() > 1) else {
                return (None, spare);
            };
            let dropped = &self.lines[self.picked.remove(last)];
            claims.retain(|c| Some(c) != dropped.claim.as_ref());
            self.used -= dropped.cost();
            spare += dropped.cost();
        }
    }
}

/// Names the facts refuted lately on the game's current builds and the run's binaries,
/// so a value the model still has in mind is not used again. The value is not repeated.
pub(crate) fn refuted_line(
    store: &SqliteStore,
    run_id: &str,
    game_id: Option<&str>,
) -> Result<Option<String>, MemoryError> {
    let mut names = String::new();
    for name in store.re_refuted_names(run_id, game_id, CARRY_REFUTED)? {
        if names.chars().count() + name.chars().count() > CARRY_REFUTED_CHARS {
            break;
        }
        if !names.is_empty() {
            names.push_str(", ");
        }
        names.push_str(&name);
    }
    Ok((!names.is_empty())
        .then(|| format!("- Refuted, so do not use a value seen earlier for: {names}")))
}

/// The game brief's heading and its lines that hold for the current builds. Lines about
/// stale facts, and the brief's own headings and count of what it left out, are dropped.
/// The line about the visual data goes first, so a reset short of room keeps it.
fn brief_lines(brief: &str) -> (String, Vec<CarryLine>) {
    let mut heading = String::new();
    let mut lines = Vec::new();
    for line in brief.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if heading.is_empty() {
            heading = line.to_string();
        } else if line.starts_with(VISUAL_DATA) {
            lines.insert(0, CarryLine::new(line));
        } else if line.starts_with("- ")
            && !line.contains(" [stale]")
            && !line.contains(" [old version]")
        {
            lines.push(CarryLine::fact(line));
        }
    }
    (heading, lines)
}

/// The carry block: what a run keeps across a compaction or a fresh context, within
/// `max_tokens` (never more than `CARRY_TOKENS`). In order: requirements not met and why,
/// the game's current facts and what was refuted, findings about the binaries the run
/// touched (the active one first, each with its investigation case), the run's scratch
/// notes, handles of saved results, the tool profile, records that helped in this run, records this run wrote (newest first),
/// pinned records not on the card, and the candidates this run staged that are not yet
/// promoted. The id, revision, and next action of each case are placed before anything else.
/// The first six parts each have a reserved share, and what is left over goes to the
/// earlier parts first. Facts, findings, and handles are read from the store, so nothing
/// refuted or replaced since comes back. See "Surviving compaction" in docs/memory-v2.md.
pub(crate) fn carry_block(
    store: &SqliteStore,
    input: &CarryInput<'_>,
    max_tokens: usize,
) -> Result<Rendered, MemoryError> {
    let max = max_tokens.min(CARRY_TOKENS);
    let bullets = |lines: Vec<String>| -> Vec<CarryLine> {
        lines
            .into_iter()
            .map(|line| CarryLine::new(format!("- {line}")))
            .collect()
    };
    let mut sections: Vec<CarrySection> = Vec::new();

    sections.push(
        CarrySection::new(
            "Not shown to be met at the last finish audit, and why:",
            REQUIREMENTS_SHARE,
            bullets(input.requirements.to_vec()),
        )
        .rest("are open; see what the goal asks for"),
    );

    let (heading, mut facts) = brief_lines(input.game_brief.unwrap_or_default());
    if let Some(refuted) = refuted_line(store, input.run_id, input.game_id)? {
        facts.insert(0, CarryLine::new(refuted));
    }
    let heading = if heading.is_empty() {
        "Corrected facts:".to_string()
    } else if facts.is_empty() {
        // Nothing is known about the game yet, but which one it is still matters.
        facts.push(CarryLine::new(heading));
        "Active game:".to_string()
    } else {
        heading
    };
    sections.push(
        CarrySection::new(heading, FACTS_SHARE, facts)
            .rest("are in memory; memory_search finds them"),
    );

    // What RE mode saved about the binaries this run touched. Nothing for other runs.
    let mut findings = Vec::new();
    let mut unlisted = 0;
    for line in store.re_digest(
        input.run_id,
        input.target_hash,
        crate::re_profile::DIGEST_LINES,
    )? {
        let bullet = |text: &str| format!("- {}", text.trim_start());
        findings.push(match line {
            ReDigestLine::Finding(text) => CarryLine::fact(bullet(&text)),
            ReDigestLine::CaseDetail(text) => CarryLine::new(bullet(&text)),
            ReDigestLine::Case { text, short } => CarryLine {
                short: Some(bullet(&short)),
                ..CarryLine::new(bullet(&text))
            },
            ReDigestLine::CaseOmitted { count, .. } => {
                unlisted += count;
                continue;
            }
        });
    }
    let mut findings = CarrySection::new(
        "Reverse engineering findings saved so far (re_evidence with the path lists all):",
        FINDINGS_SHARE,
        findings,
    )
    .rest("lines did not fit; re_analysis_case show and re_evidence have them");
    findings.unlisted = unlisted;
    sections.push(findings);

    let mut scratch = CarrySection::new(
        "Your scratch notes for this run:",
        SCRATCH_SHARE,
        bullets(input.scratch.iter().rev().cloned().collect()),
    )
    .rest("scratch notes did not fit after this reset");
    scratch.newest_first = true;
    sections.push(scratch);

    let handles = store.re_handle_lines(input.run_id, input.target_hash, CARRY_HANDLES)?;
    sections.push(CarrySection::new(
        "Saved results (re_evidence with the handle reads one):",
        HANDLES_SHARE,
        bullets(handles),
    ));

    let profile = input
        .profile
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(CarryLine::new)
        .collect();
    sections.push(CarrySection::new("Tool profile:", PROFILE_SHARE, profile));

    let mut helped: Vec<(u32, RecordId)> = input
        .feedback
        .iter()
        .filter(|(id, f)| f.helped > 0 && !input.in_card.contains(id))
        .map(|(id, f)| (f.helped, RecordId(*id)))
        .collect();
    helped.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.0.cmp(&b.1.0)));
    let mut listed: Vec<RecordId> = Vec::new();
    let mut lines = Vec::new();
    for (_, id) in helped {
        let Ok(record) = store.get(id) else {
            continue;
        };
        if matches!(
            record.status,
            RecordStatus::Retired | RecordStatus::Superseded
        ) {
            continue;
        }
        listed.push(id);
        lines.push(CarryLine::record(&record));
    }
    sections.push(CarrySection::new(
        "Notes that helped in this run:",
        0,
        lines,
    ));

    // Notes this run already wrote to memory, such as a lesson promoted at a checkpoint.
    // They are safe in the store, but the reset takes them out of the model's sight.
    // Failures are left out: the brief lists the open ones.
    let mut written = Vec::new();
    for record in store.records_for_run(input.run_id)?.into_iter().rev() {
        if listed.contains(&record.id)
            || record.body.kind == RecordKind::Failure
            || input.in_card.contains(&record.id.0)
            || matches!(
                record.status,
                RecordStatus::Retired | RecordStatus::Superseded
            )
        {
            continue;
        }
        listed.push(record.id);
        written.push(CarryLine::record(&record));
    }
    sections.push(CarrySection::new(
        "Notes written to memory in this run:",
        0,
        written,
    ));

    let pinned = store
        .pinned_records(input.scope, input.platform)?
        .iter()
        .filter(|r| !input.in_card.contains(&r.id.0) && !listed.contains(&r.id))
        .map(CarryLine::record)
        .collect();
    sections.push(CarrySection::new("Pinned notes:", 0, pinned));

    let waiting = store
        .candidates_for_run(input.run_id)?
        .into_iter()
        .filter(|c| c.state == CandidateState::New)
        .map(|c| {
            CarryLine::new(format!(
                "c{} {}: {}",
                c.id,
                c.body.kind,
                cap(&c.body.action, CARRY_CANDIDATE_CHARS)
            ))
        })
        .collect();
    sections.push(CarrySection::new(
        "Notes staged in this run, reviewed at run end:",
        0,
        waiting,
    ));

    let room = max.saturating_sub(estimate_tokens(CARRY_HEADER));
    let mut claims = Vec::new();
    let mut shared = room;
    for section in &mut sections {
        section.reserve(shared);
        shared -= section.used;
    }
    for section in &mut sections {
        section.fill(section.used + shared * section.share / 100, &mut claims);
    }
    let mut spare = room - sections.iter().map(|s| s.used).sum::<usize>();
    for section in &mut sections {
        let before = section.used;
        section.fill(before + spare, &mut claims);
        spare -= section.used - before;
    }

    let mut text = String::from(CARRY_HEADER);
    let mut rows = Vec::new();
    for mut section in sections {
        let (rest, free) = section.note_rest(&mut claims, spare);
        spare = free;
        if section.picked.is_empty() {
            continue;
        }
        section.picked.sort_unstable();
        if section.newest_first {
            section.picked.reverse();
        }
        text.push_str(&format!("\n{}", section.heading));
        for index in &section.picked {
            let line = &section.lines[*index];
            text.push_str(&format!("\n{}", line.text));
            if let Some(id) = line.record {
                rows.push((id, line.cost()));
            }
        }
        if let Some(rest) = rest {
            text.push_str(&format!("\n{rest}"));
        }
    }
    if text == CARRY_HEADER {
        return Ok(Rendered::default());
    }
    Ok(Rendered { text, rows })
}

/// A carry line for a requirement that is still open: what it asks for, cut short since
/// the goal message has it in full, and why it is open.
pub(crate) fn open_requirement(text: &str, why: &str) -> String {
    format!(
        "{}: {}",
        shorten(text, REQUIREMENT_CHARS),
        shorten(why, REASON_CHARS)
    )
}

/// Like `cap`, but shows that something was cut.
fn shorten(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    format!("{}…", cap(&flat, max - 1))
}

/// The data of the `Memory` event written for each injection. `tokens` is the estimate
/// for the whole text the model got, headings included, so the per phase totals in the
/// usage stats add up to what memory cost.
pub(crate) fn injected_event(
    step: u32,
    phase: InjectionPhase,
    text: &str,
    rows: &[(RecordId, usize)],
) -> Value {
    let records: Vec<u64> = rows.iter().map(|(id, _)| id.0).collect();
    json!({
        "step": step,
        "action": "injected",
        "phase": phase.as_str(),
        "records": records,
        "tokens": estimate_tokens(text),
    })
}

/// Most tokens the run scratch block holds. Older notes drop first, and the model is told
/// which. From docs/memory-v2.md.
pub(crate) const SCRATCH_TOKENS: usize = 600;
/// Most win candidates one run stages (fixes, verified approaches, commands found).
/// From docs/memory-v2.md.
pub(crate) const WINS_PER_RUN: u32 = 5;
/// Weight of a win candidate. From docs/memory-v2.md.
const WIN_WEIGHT: f64 = 0.7;
/// Weight of a command found to work.
const COMMAND_WEIGHT: f64 = 0.7;
/// Weight of a lesson from an approach that was reverted after a failing check.
const REVERT_WEIGHT: f64 = 0.6;
/// Starting weight of a correction from the person: their starting confidence.
const CORRECTION_WEIGHT: f64 = 0.8;
/// Weight of a note the model saves on purpose, and of a decision.
const NOTE_WEIGHT: f64 = 0.7;
const DECISION_WEIGHT: f64 = 0.8;
/// Weight of a note written right after reading a web page. From docs/memory-v2.md.
const WEB_NOTE_WEIGHT: f64 = 0.5;
/// Weight of a scratch line distilled at run end. Below the promotion bar, so a scratch
/// line only becomes memory if it recurs.
const SCRATCH_WEIGHT: f64 = 0.5;
/// Steps back the person's approval reaches. From docs/memory-v2.md.
const APPROVAL_STEPS: u32 = 5;
/// Steps a file or page stays a source a note must not copy word for word.
const SOURCE_STEPS: u32 = 3;
/// Characters of each source kept for that comparison.
const SOURCE_CHARS: usize = 50_000;
/// A note shorter than this is never treated as a copy.
const COPY_MIN_CHARS: usize = 20;
/// Length caps for every write path. From docs/memory-v2.md (safety).
pub(crate) const TRIGGER_CHARS: usize = 140;
pub(crate) const ACTION_CHARS: usize = 240;
pub(crate) const WHY_CHARS: usize = 160;

/// Which capture signals are on and how much curation runs, from the `[memory]` config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryCapture {
    pub self_admissions: bool,
    pub corrections: bool,
    pub wins: bool,
    pub scan_project: bool,
    pub scan_reasoning: bool,
    pub curate: CurateLevel,
    /// Token budgets for what memory injects.
    pub budgets: MemoryBudgets,
}

/// Token budgets for memory injections, from the `[memory]` config. Defaults are the
/// starting values in docs/memory-v2.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryBudgets {
    /// The run start pack: the project card plus the goal records.
    pub start: usize,
    /// One step briefing.
    pub step: usize,
    /// One stuck rung.
    pub stuck: usize,
    /// The memory part of the brief after a compaction.
    pub compaction: usize,
    /// The whole run, also limited to a share of the context window.
    pub run: usize,
}

impl Default for MemoryBudgets {
    fn default() -> Self {
        Self {
            start: 1_200,
            step: 300,
            stuck: 600,
            compaction: 1_500,
            run: 12_000,
        }
    }
}

/// A handoff's task without what the runtime added to it: the team brief and the area.
pub fn bare_task(task: &str) -> &str {
    let cut = [
        "\n\nThis is one part of a larger goal",
        "\n\nThe team:",
        "\n\nThis step's area",
        "\n\nYou own only",
        "\n\nAbout the project, for every executor",
        "\n\nWhy this step, and how it fits",
        "\n\nYour plan for this step",
        "\n\nYour area is",
        "\n\nThis is part of phase",
        "\n\nWhy this work, and how it fits",
        "\n\nYour plan, in order",
    ]
    .iter()
    .filter_map(|m| task.find(m))
    .min()
    .unwrap_or(task.len());
    &task[..cut]
}

/// Most goal records in the start pack, and their tokens. From docs/memory-v2.md.
pub(crate) const GOAL_RECORDS: usize = 6;
pub(crate) const GOAL_TOKENS: usize = 600;
/// Most records in one step briefing. From docs/memory-v2.md.
pub(crate) const STEP_RECORDS: usize = 3;
/// Most records in a stuck or compaction briefing. The spec gives only a token budget
/// for these, so this matches the goal briefing.
pub(crate) const BRIEF_RECORDS: usize = 6;
/// What `memory_search` returns at most. From docs/memory-v2.md.
pub(crate) const PULL_RECORDS: usize = 5;
pub(crate) const PULL_TOKENS: usize = 400;
/// A record the model followed this many times in a run is treated as learned and is not
/// shown again in that run. From docs/memory-v2.md.
pub(crate) const LEARNED_AFTER: u32 = 2;
/// Steps back that count as "paths touched lately" for a query. From docs/memory-v2.md.
pub(crate) const TOUCHED_STEPS: u32 = 5;

impl Default for MemoryCapture {
    fn default() -> Self {
        Self {
            self_admissions: true,
            corrections: true,
            wins: true,
            scan_project: true,
            scan_reasoning: false,
            curate: CurateLevel::default(),
            budgets: MemoryBudgets::default(),
        }
    }
}

/// Tier 2 reflection through a model: the run's own, or the one `reflect_model` names.
pub(crate) struct ModelReflector<'a>(pub &'a mut dyn ModelProvider);

impl Reflector for ModelReflector<'_> {
    fn reflect(&mut self, prompt: &str) -> Result<Reflection, String> {
        let request = ModelRequest {
            messages: vec![Message::user(prompt)],
            tools: Vec::new(),
        };
        let response = self.0.complete(&request).map_err(|e| e.to_string())?;
        let text = response.message.text();
        let (input_tokens, output_tokens) = match response.usage {
            Some(usage) => (usage.prompt_tokens, usage.completion_tokens),
            None => (
                estimate_tokens(prompt) as u64,
                estimate_tokens(&text) as u64,
            ),
        };
        Ok(Reflection {
            text,
            input_tokens,
            output_tokens,
        })
    }
}

/// Cuts text to `max` characters at a word boundary.
pub(crate) fn cap(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max).collect();
    match cut.rfind(' ') {
        Some(at) if at > max / 2 => cut[..at].to_string(),
        _ => cut,
    }
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PendingAdmission {
    candidate: i64,
    step: u32,
    corroborated: bool,
}

/// A win seen during the run. It is only staged at run end, if its check still holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingWin {
    pub origin: String,
    /// The check it belongs to, 0 when the run has none.
    pub criterion: u32,
    pub trigger: String,
    pub action: String,
    pub step: u32,
    pub seq: u64,
}

/// A file read or web page fetched recently. Kept out of the saved state.
#[derive(Debug, Clone, PartialEq)]
struct SourceText {
    step: u32,
    tool: String,
    text: String,
}

/// Capture state for one run. Saved with the run, so a resume picks up where it was,
/// except the recent sources, which are only needed for a few steps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CaptureState {
    /// The run scratch block: lines the model keeps for itself. Never stored.
    pub scratch: Vec<String>,
    last_failure_step: Option<u32>,
    admissions: Vec<PendingAdmission>,
    /// (old text, new text) of each edit, by path, to spot an edit being undone.
    edits: BTreeMap<String, Vec<(String, String)>>,
    /// Content hashes each file has had in this run, by path.
    hashes: BTreeMap<String, Vec<String>>,
    /// The last action that changed each path, for revert lessons.
    last_edit: BTreeMap<String, String>,
    pub pending_wins: Vec<PendingWin>,
    failed_criteria: Vec<u32>,
    /// The step at which each check last passed.
    pub verified_at: BTreeMap<u32, u32>,
    /// The last step that changed anything.
    pub last_change_step: u32,
    wins_staged: u32,
    #[serde(skip)]
    sources: Vec<SourceText>,
}

/// What the capture hooks need from the run.
pub(crate) struct Ctx<'a> {
    pub store: &'a mut SqliteStore,
    pub run_id: &'a str,
    pub project_id: Option<&'a str>,
    /// The active game and target, when a cheat run has detected one.
    pub game_id: Option<&'a str>,
    pub target_hash: Option<&'a str>,
    pub step: u32,
    pub seq: u64,
    pub switches: MemoryCapture,
}

impl Ctx<'_> {
    fn stage(
        &mut self,
        kind: RecordKind,
        origin: Origin,
        trigger: &str,
        action: &str,
        weight: f64,
    ) -> Result<Option<i64>, MemoryError> {
        self.stage_with(kind, origin, trigger, action, weight, |_| {})
    }

    fn stage_with(
        &mut self,
        kind: RecordKind,
        origin: Origin,
        trigger: &str,
        action: &str,
        weight: f64,
        more: impl FnOnce(&mut NewCandidate),
    ) -> Result<Option<i64>, MemoryError> {
        let mut candidate = NewCandidate {
            run_id: self.run_id.to_string(),
            project_id: if self.game_id.is_some() {
                None
            } else {
                self.project_id.map(str::to_string)
            },
            game_id: self.game_id.map(str::to_string),
            target_hash: self.target_hash.map(str::to_string),
            step: self.step,
            origin,
            kind,
            topic: None,
            slot: None,
            trigger: cap(trigger, TRIGGER_CHARS),
            action: cap(action, ACTION_CHARS),
            why: None,
            paths: Vec::new(),
            weight,
            evidence: vec![
                Evidence::Run(self.run_id.to_string()),
                Evidence::Event(self.seq),
            ],
        };
        more(&mut candidate);
        candidate.why = candidate.why.map(|w| cap(&w, WHY_CHARS));
        self.store.stage_candidate(candidate)
    }
}

fn captured(step: u32, what: &str, candidate: Option<i64>, detail: Value) -> Value {
    json!({"step": step, "action": "candidate_staged", "signal": what, "candidate": candidate, "detail": detail})
}

/// True when a shell result reports exit code 0, or carries no exit code at all.
fn exit_ok(content: &str) -> bool {
    match content
        .strip_prefix("exit code ")
        .and_then(|rest| rest.split_whitespace().next())
    {
        Some(code) => code == "0",
        None => true,
    }
}

impl CaptureState {
    /// Reads the model's message for admissions of a mistake. `recent` holds the
    /// descriptions of the run's last actions, newest last.
    pub fn on_model_text(
        &mut self,
        ctx: &mut Ctx<'_>,
        text: &str,
        reasoning: Option<&str>,
        recent: &[String],
    ) -> Result<Vec<Value>, MemoryError> {
        if !ctx.switches.self_admissions {
            return Ok(Vec::new());
        }
        let previous_failed = self.last_failure_step.is_some_and(|s| s + 1 >= ctx.step);
        let mut found = find_admissions(text, previous_failed);
        if ctx.switches.scan_reasoning
            && let Some(reasoning) = reasoning
        {
            found.extend(find_admissions(reasoning, previous_failed));
        }
        let mut out = Vec::new();
        let context: Vec<&str> = recent
            .iter()
            .rev()
            .take(2)
            .rev()
            .map(String::as_str)
            .collect();
        let trigger = if context.is_empty() {
            "at the start of the work".to_string()
        } else {
            format!("after {}", context.join("; then "))
        };
        for admission in found {
            let score = admission.score
                + if previous_failed {
                    ADMISSION_CORROBORATED
                } else {
                    0.0
                };
            let action = admission
                .correction
                .clone()
                .unwrap_or_else(|| admission.wrong.clone());
            let wrong = admission.wrong.clone();
            let id = ctx.stage_with(
                RecordKind::Mistake,
                Origin::SelfAdmission,
                &trigger,
                &action,
                score.min(1.0),
                |c| {
                    c.why = Some(wrong);
                    c.topic = Some(Topic::Gotcha);
                },
            )?;
            if let Some(id) = id {
                self.admissions.push(PendingAdmission {
                    candidate: id,
                    step: ctx.step,
                    corroborated: previous_failed,
                });
            }
            out.push(captured(
                ctx.step,
                "self_admission",
                id,
                json!({"score": score, "corrected": admission.correction.is_some()}),
            ));
        }
        Ok(out)
    }

    /// Notes a failing result in this step, which corroborates an admission that follows.
    pub fn on_failure(&mut self, step: u32) {
        self.last_failure_step = Some(step);
    }

    /// Notes a check that failed, so passing it later counts as a verified approach.
    pub fn on_check_failed(&mut self, step: u32, criterion: u32) {
        self.on_failure(step);
        if !self.failed_criteria.contains(&criterion) {
            self.failed_criteria.push(criterion);
        }
    }

    /// A check passed. When it had failed before in this run, the approach that got it
    /// there is a win to confirm at run end: the top three ledger entries by effect.
    pub fn on_check_passed(
        &mut self,
        step: u32,
        seq: u64,
        criterion: u32,
        description: &str,
        ledger: &Ledger,
    ) {
        self.verified_at.insert(criterion, step);
        if !self.failed_criteria.contains(&criterion) {
            return;
        }
        let mut entries: Vec<_> = ledger
            .entries()
            .iter()
            .filter(|e| e.criterion == criterion && e.effects > 0 && e.failures == 0)
            .filter(|e| !only_reads(&e.description))
            .collect();
        if entries.is_empty() {
            return;
        }
        entries.sort_by(|a, b| {
            b.effects
                .cmp(&a.effects)
                .then(b.last_step.cmp(&a.last_step))
        });
        let approach: Vec<&str> = entries
            .iter()
            .take(3)
            .map(|e| e.description.as_str())
            .collect();
        self.failed_criteria.retain(|c| *c != criterion);
        self.pending_wins
            .retain(|w| !(w.origin == "win_check" && w.criterion == criterion));
        self.pending_wins.push(PendingWin {
            origin: "win_check".into(),
            criterion,
            trigger: format!("to make the check \"{description}\" pass"),
            action: format!("this worked: {}", approach.join("; ")),
            step,
            seq,
        });
    }

    /// A failure was fixed by the actions taken since it. A win to confirm at run end.
    pub fn on_fixed(
        &mut self,
        step: u32,
        seq: u64,
        criterion: u32,
        failure: &str,
        worked: &[String],
    ) {
        if worked.is_empty() {
            return;
        }
        self.pending_wins.push(PendingWin {
            origin: "win_fix".into(),
            criterion,
            trigger: format!("when {failure}"),
            action: format!("this fixed it: {}", worked.join("; ")),
            step,
            seq,
        });
    }

    /// Looks at an action that ran: reverts, commands that worked, files and pages read.
    /// `hashes` is the content hash of the action's target before and after, and
    /// `failing` describes a check or action that is failing right now, if any.
    #[allow(clippy::too_many_arguments)] // Each value is one plain fact about the action.
    pub fn on_action(
        &mut self,
        ctx: &mut Ctx<'_>,
        tool: &str,
        args: &Value,
        description: &str,
        ok: bool,
        content: &str,
        hashes: (Option<&str>, Option<&str>),
        failing: Option<&str>,
    ) -> Result<Vec<Value>, MemoryError> {
        let mut out = Vec::new();
        let step = ctx.step;
        let changed = matches!(hashes, (Some(a), Some(b)) if a != b);
        if !ok {
            self.on_failure(step);
        }
        if changed {
            self.last_change_step = step;
        }
        if ok
            && matches!(
                tool,
                "read_file"
                    | "web_fetch"
                    | "web_search"
                    | "git_show"
                    | "git_diff"
                    | "git_log"
                    | "github"
            )
        {
            self.sources.push(SourceText {
                step,
                tool: tool.to_string(),
                text: content.chars().take(SOURCE_CHARS).collect(),
            });
        }
        self.sources.retain(|s| s.step + SOURCE_STEPS > step);

        let path = args.get("path").and_then(Value::as_str).map(str::to_string);
        let mut reverted = false;
        match tool {
            "shell" => {
                let command = args.get("command").and_then(Value::as_str).unwrap_or("");
                if ok && is_git_revert(command) {
                    reverted = true;
                }
                if ok && ctx.switches.wins && exit_ok(content) && self.wins_staged < WINS_PER_RUN {
                    if let Some(cheat) = cheat_command_slot(command) {
                        let id = ctx.stage_with(
                            RecordKind::Fact,
                            Origin::CommandFound,
                            cheat.slot,
                            command,
                            COMMAND_WEIGHT,
                            |c| {
                                c.slot = Some(cheat.slot.to_string());
                                c.topic = Some(cheat.topic);
                            },
                        )?;
                        if id.is_some() {
                            self.wins_staged += 1;
                        }
                        out.push(captured(
                            step,
                            "cheat_command_found",
                            id,
                            json!({"slot": cheat.slot}),
                        ));
                    } else if let Some(slot) = command_slot(command) {
                        let id = ctx.stage_with(
                            RecordKind::Fact,
                            Origin::CommandFound,
                            slot,
                            command,
                            COMMAND_WEIGHT,
                            |c| {
                                c.slot = Some(slot.to_string());
                                c.topic = Some(Topic::Command);
                            },
                        )?;
                        if id.is_some() {
                            self.wins_staged += 1;
                        }
                        out.push(captured(step, "command_found", id, json!({"slot": slot})));
                    }
                }
            }
            "edit_file" if ok => {
                if let Some(path) = &path {
                    let old = args.get("old_text").and_then(Value::as_str).unwrap_or("");
                    let new = args.get("new_text").and_then(Value::as_str).unwrap_or("");
                    let earlier = self.edits.entry(path.clone()).or_default();
                    if is_undoing_edit(earlier, old, new) {
                        reverted = true;
                    }
                    earlier.push((old.to_string(), new.to_string()));
                }
            }
            _ => {}
        }
        // A file that comes back to a content it had earlier in the run was put back.
        if let (Some(path), (Some(before), Some(after))) = (&path, hashes)
            && before != after
        {
            let seen = self.hashes.entry(path.clone()).or_default();
            if seen.is_empty() {
                seen.push(before.to_string());
            }
            if seen.iter().any(|h| h == after) {
                reverted = true;
            }
            seen.push(after.to_string());
        }

        if reverted {
            for admission in &mut self.admissions {
                if !admission.corroborated && step <= admission.step + CORROBORATION_STEPS {
                    admission.corroborated = true;
                    ctx.store
                        .raise_candidate(admission.candidate, ADMISSION_CORROBORATED)?;
                    out.push(json!({"step": step, "action": "candidate_raised", "candidate": admission.candidate, "by": ADMISSION_CORROBORATED, "signal": "revert"}));
                }
            }
            if let Some(failing) = failing {
                let approach = path
                    .as_ref()
                    .and_then(|p| self.last_edit.get(p).cloned())
                    .unwrap_or_else(|| "the last change".to_string());
                let id = ctx.stage(
                    RecordKind::Lesson,
                    Origin::Revert,
                    &format!("working on {failing}"),
                    &format!("{approach} did not work and was reverted"),
                    REVERT_WEIGHT,
                )?;
                out.push(captured(step, "revert", id, json!({"approach": approach})));
            }
        } else if changed && let Some(path) = &path {
            self.last_edit.insert(path.clone(), description.to_string());
        }
        Ok(out)
    }

    /// Reads a message the person typed into the run for a correction or an approval.
    /// `shown` lists (record, step) for records shown so far. Returns the events and the
    /// records the approval marked as helped.
    pub fn on_person_message(
        &mut self,
        ctx: &mut Ctx<'_>,
        text: &str,
        last_action: Option<&str>,
        shown: &[(u64, u32)],
    ) -> Result<(Vec<Value>, Vec<RecordId>), MemoryError> {
        let mut out = Vec::new();
        let mut helped = Vec::new();
        if !ctx.switches.corrections {
            return Ok((out, helped));
        }
        if let Some(correction) = detect_correction(text) {
            let global = correction.global_preference;
            let (kind, trigger) = if global {
                (RecordKind::Preference, "in every project".to_string())
            } else {
                (
                    RecordKind::Lesson,
                    match last_action {
                        Some(a) => format!("after {a}"),
                        None => "in this project".to_string(),
                    },
                )
            };
            let id = ctx.stage_with(
                kind,
                Origin::UserCorrection,
                &trigger,
                &correction.text,
                CORRECTION_WEIGHT,
                |c| {
                    if global {
                        c.project_id = None;
                        c.game_id = None;
                        c.target_hash = None;
                        c.topic = Some(Topic::Preference);
                    }
                },
            )?;
            out.push(captured(
                ctx.step,
                "user_correction",
                id,
                json!({"global": global}),
            ));
        } else if is_approval(text) {
            let from = ctx.step.saturating_sub(APPROVAL_STEPS);
            let mut ids: Vec<u64> = shown
                .iter()
                .filter(|(_, s)| *s >= from)
                .map(|(id, _)| *id)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            for id in ids {
                let id = RecordId(id);
                if ctx.store.note_feedback(id, true, true).is_ok() {
                    helped.push(id);
                }
            }
            out.push(json!({"step": ctx.step, "action": "approval", "helped": helped.iter().map(|i| i.0).collect::<Vec<_>>()}));
        }
        Ok((out, helped))
    }

    /// The tool whose recent output `text` repeats word for word, if any.
    pub fn copies_a_source(&self, text: &str) -> Option<String> {
        let note = normalized(text);
        if note.chars().count() < COPY_MIN_CHARS {
            return None;
        }
        self.sources
            .iter()
            .find(|s| normalized(&s.text).contains(&note))
            .map(|s| s.tool.clone())
    }

    /// True when a web page or search result was read in the last two steps.
    pub fn after_web(&self, step: u32) -> bool {
        self.sources
            .iter()
            .any(|s| s.tool != "read_file" && s.step + 2 > step)
    }

    /// Adds a note to the scratch block. Returns the oldest notes, which were dropped to
    /// stay within the cap, or as an error the length of a note that is too long to keep.
    pub fn add_scratch(&mut self, note: &str) -> Result<Vec<String>, usize> {
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        let length = note.chars().count();
        if length > ACTION_CHARS {
            return Err(length);
        }
        self.scratch.push(note);
        let mut dropped = Vec::new();
        while self.scratch.len() > 1 && estimate_tokens(&self.scratch.join("\n")) > SCRATCH_TOKENS {
            dropped.push(self.scratch.remove(0));
        }
        Ok(dropped)
    }

    /// The checks the pending wins belong to, which must be confirmed at run end.
    pub fn criteria_to_confirm(&self) -> Vec<u32> {
        let mut out: Vec<u32> = self.pending_wins.iter().map(|w| w.criterion).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// True when nothing changed after the check last passed, so it still holds without
    /// running it again.
    pub fn held_since_verified(&self, criterion: u32) -> bool {
        self.verified_at
            .get(&criterion)
            .is_some_and(|at| *at >= self.last_change_step)
    }

    /// Run end: a pinned menu template becomes the game's `wb.menu` recipe slot.
    pub fn on_menu_template(
        &mut self,
        ctx: &mut Ctx<'_>,
        template: &str,
    ) -> Result<Vec<Value>, MemoryError> {
        if ctx.game_id.is_none() || template.trim().is_empty() {
            return Ok(Vec::new());
        }
        let step = ctx.step;
        let id = ctx.stage_with(
            RecordKind::Fact,
            Origin::Note,
            "menu template for this game",
            &format!("use the pinned menu template `{}`", template.trim()),
            0.8,
            |c| {
                c.slot = Some("wb.menu".into());
                c.topic = Some(Topic::Recipe);
            },
        )?;
        Ok(vec![captured(
            step,
            "menu_template",
            id,
            json!({"template": template.trim()}),
        )])
    }

    /// Run end: stages the wins whose check still holds, distills the scratch block, and
    /// clears both. `holds` says, per criterion, whether its check passes now.
    pub fn finish(
        &mut self,
        ctx: &mut Ctx<'_>,
        holds: &BTreeMap<u32, bool>,
    ) -> Result<Vec<Value>, MemoryError> {
        let mut out = Vec::new();
        for win in std::mem::take(&mut self.pending_wins) {
            let held = holds.get(&win.criterion).copied().unwrap_or(false);
            if !held || !ctx.switches.wins {
                out.push(json!({"step": ctx.step, "action": "win_not_kept", "signal": win.origin, "criterion": win.criterion, "reason": if held { "wins are off" } else { "the check no longer passes" }}));
                continue;
            }
            if self.wins_staged >= WINS_PER_RUN {
                break;
            }
            let origin = if win.origin == "win_fix" {
                Origin::WinFix
            } else {
                Origin::WinCheck
            };
            let seq = ctx.seq;
            ctx.seq = win.seq;
            let staged = ctx.stage(
                RecordKind::Win,
                origin,
                &win.trigger,
                &win.action,
                WIN_WEIGHT,
            );
            ctx.seq = seq;
            let id = staged?;
            if id.is_some() {
                self.wins_staged += 1;
            }
            out.push(captured(
                ctx.step,
                &win.origin,
                id,
                json!({"criterion": win.criterion}),
            ));
        }
        for line in std::mem::take(&mut self.scratch) {
            let id = ctx.stage(
                RecordKind::Lesson,
                Origin::Note,
                "noted in a run's scratch",
                &line,
                SCRATCH_WEIGHT,
            )?;
            out.push(captured(ctx.step, "scratch", id, json!({})));
        }
        Ok(out)
    }
}

fn refused(step: u32, reason: &str, reply: &str) -> (bool, String, Value) {
    (
        false,
        reply.to_string(),
        json!({"step": step, "action": "note_refused", "reason": reason}),
    )
}

/// Keeps a scratch note whole or refuses it, and says which older notes made way for it.
fn scratch_note(state: &mut CaptureState, step: u32, text: &str) -> (bool, String, Value) {
    let dropped = match state.add_scratch(redact(text).as_str()) {
        Ok(dropped) => dropped,
        Err(length) => {
            return refused(
                step,
                "length",
                &format!(
                    "error: not kept: a scratch note holds at most {ACTION_CHARS} characters and this one has {length}. Send it as {} or more shorter notes that each make sense alone.",
                    length.div_ceil(ACTION_CHARS)
                ),
            );
        }
    };
    let lines = state.scratch.len();
    let mut reply = format!(
        "kept in this run's scratch notes ({lines} lines). Scratch is not saved to long term memory."
    );
    if !dropped.is_empty() {
        reply.push_str(&format!(
            " Scratch is full, so the oldest {} dropped to make room. Save as a lesson or fact what you still need of:",
            if dropped.len() == 1 { "note was" } else { "notes were" }
        ));
        for note in &dropped {
            reply.push_str(&format!("\n- {note}"));
        }
    }
    (
        true,
        reply,
        json!({"step": step, "action": "scratch", "lines": lines, "dropped": dropped}),
    )
}

/// Handles a `memory_note` call: a scratch line, a candidate, or feedback on a record.
/// Returns whether it worked, the reply for the model, and the event data.
pub(crate) fn memory_note(
    state: &mut CaptureState,
    ctx: &mut Ctx<'_>,
    args: &Value,
) -> Result<(bool, String, Value), MemoryError> {
    let kind_text = args.get("kind").and_then(Value::as_str).unwrap_or("");
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let step = ctx.step;
    let usage = "error: memory_note needs kind (lesson, fact, failure, preference, decision, or scratch) and text, and optionally topic (command, layout, convention, gotcha, decision, preference, process, target, engine, anti_cheat, recipe, menu, tooling), scope (project, game, global), and about with verdict (wrong or helped)";
    if kind_text == "scratch" && !text.is_empty() {
        return Ok(scratch_note(state, step, text));
    }
    if text.is_empty() || text.chars().count() > 2_000 {
        return Ok(refused(
            step,
            "length",
            "error: the note text must be between 1 and 2000 characters",
        ));
    }
    let kind = match kind_text {
        "lesson" => RecordKind::Lesson,
        "fact" => RecordKind::Fact,
        "failure" => RecordKind::Failure,
        "preference" => RecordKind::Preference,
        "decision" => RecordKind::Decision,
        _ => {
            return Ok(refused(
                step,
                "kind",
                &format!("{usage}. Received kind `{kind_text}`"),
            ));
        }
    };
    #[derive(Clone, Copy, PartialEq)]
    enum NoteScope {
        Project,
        Game,
        Global,
    }
    let scope = match args.get("scope").and_then(Value::as_str) {
        None | Some("project") => NoteScope::Project,
        Some("global") => NoteScope::Global,
        Some("game") => {
            if ctx.game_id.is_none() {
                return Ok(refused(
                    step,
                    "scope",
                    "error: no game is active in this run yet; probe a target binary first or use scope project or global",
                ));
            }
            NoteScope::Game
        }
        Some(_) => return Ok(refused(step, "scope", usage)),
    };
    // With a game active, an unspecified note belongs to the game rather than the folder.
    let scope = if args.get("scope").is_none() && ctx.game_id.is_some() {
        NoteScope::Game
    } else {
        scope
    };
    let topic = match args.get("topic").and_then(Value::as_str) {
        None => None,
        Some(t) => match Topic::parse(t) {
            Some(t) => Some(t),
            None => {
                return Ok(refused(
                    step,
                    "topic",
                    &format!("{usage}. Received topic `{t}`"),
                ));
            }
        },
    };
    if let Some(tool) = state.copies_a_source(text) {
        let reply = format!(
            "not saved: the note repeats text from {tool} word for word. Memory keeps what you learned, in your own words, not copies of files or pages."
        );
        let mut out = refused(step, "copied", &reply);
        out.2["source"] = json!(tool);
        return Ok(out);
    }
    let mut feedback = None;
    if let Some(about) = args.get("about") {
        let helped = match args.get("verdict").and_then(Value::as_str) {
            Some("helped") => Some(true),
            Some("wrong") => Some(false),
            _ => None,
        };
        let (Some(id), Some(helped)) = (about.as_u64(), helped) else {
            return Ok(refused(step, "about", usage));
        };
        let id = RecordId(id);
        if ctx.store.get(id).is_err() {
            return Ok(refused(
                step,
                "unknown record",
                &format!("error: there is no memory {id}"),
            ));
        }
        ctx.store.note_feedback(id, true, helped)?;
        feedback = Some((id, helped));
    }
    let weight = if state.after_web(step) {
        WEB_NOTE_WEIGHT
    } else if kind == RecordKind::Decision {
        DECISION_WEIGHT
    } else {
        NOTE_WEIGHT
    };
    let origin = if kind == RecordKind::Decision {
        Origin::Decision
    } else {
        Origin::Note
    };
    let trigger = match (topic, kind) {
        (Some(t), _) if scope == NoteScope::Game => format!("{} for this game", t.as_str()),
        (Some(t), _) => format!("{} for this project", t.as_str()),
        (None, RecordKind::Decision) if scope == NoteScope::Game => {
            "a decision for this game".to_string()
        }
        (None, RecordKind::Decision) => "a decision for this project".to_string(),
        _ => format!("noted during run {}", ctx.run_id),
    };
    let redacted = redact(text);
    let default_project = ctx.project_id.map(str::to_string);
    let default_game = ctx.game_id.map(str::to_string);
    let default_target = ctx.target_hash.map(str::to_string);
    let id = ctx.stage_with(kind, origin, &trigger, redacted.as_str(), weight, |c| {
        c.topic = topic.or((kind == RecordKind::Decision).then_some(Topic::Decision));
        match scope {
            NoteScope::Global => {
                c.project_id = None;
                c.game_id = None;
                c.target_hash = None;
            }
            NoteScope::Project => {
                c.project_id = default_project;
                c.game_id = None;
                c.target_hash = None;
            }
            NoteScope::Game => {
                c.project_id = None;
                c.game_id = default_game;
                c.target_hash = default_target;
            }
        }
    })?;
    let scope_label = match scope {
        NoteScope::Global => "global",
        NoteScope::Project => "project",
        NoteScope::Game => "game",
    };
    let mut reply = match id {
        Some(id) => format!(
            "noted as candidate {id} ({kind}, {scope_label}). It becomes memory when the run ends, if it holds up."
        ),
        None => {
            "not saved: this run already has as many memory candidates as it may keep.".to_string()
        }
    };
    if let Some((record, helped)) = feedback {
        reply.push_str(&format!(
            " Memory {record} was marked as {}.",
            if helped { "helpful" } else { "wrong" }
        ));
    }
    Ok((
        id.is_some(),
        reply,
        json!({
            "step": step,
            "action": "note_saved",
            "candidate": id,
            "kind": kind.as_str(),
            "scope": scope_label,
            "weight": weight,
            "about": feedback.map(|(r, _)| r.0),
            "verdict": feedback.map(|(_, h)| if h { "helped" } else { "wrong" }),
        }),
    ))
}

/// Scans the project on its first run and again when its manifests change, and writes
/// what it finds as scan facts. Returns the event data, or None when no scan ran.
pub(crate) fn maybe_scan(
    store: &mut SqliteStore,
    run_id: &str,
    project_id: &str,
    root: &Path,
) -> Result<Option<Value>, MemoryError> {
    let Some(project) = store.project(project_id)? else {
        return Ok(None);
    };
    let report = scan_project(root);
    if project.manifest_hash.as_deref() == Some(report.manifest_hash.as_str()) {
        return Ok(None);
    }
    let mut written = 0;
    let mut confirmed = 0;
    for fact in &report.facts {
        let placed = store.place(Proposed {
            run_id: run_id.to_string(),
            project_id: Some(project_id.to_string()),
            game_id: None,
            target_hash: None,
            kind: RecordKind::Fact,
            origin: Origin::Scan,
            topic: Some(fact.topic),
            slot: fact.slot.clone(),
            trigger: cap(&fact.trigger, TRIGGER_CHARS),
            action: cap(&fact.action, ACTION_CHARS),
            why: None,
            paths: Vec::new(),
            check: fact.check.clone(),
            evidence: Vec::new(),
        })?;
        match placed {
            Placed::Confirmed(_) => confirmed += 1,
            _ => written += 1,
        }
    }
    store.mark_scanned(project_id, &report.manifest_hash)?;
    Ok(Some(json!({
        "action": "project_scanned",
        "facts": report.facts.len(),
        "written": written,
        "confirmed": confirmed,
        "files_visited": report.files_visited,
        "truncated": report.truncated,
    })))
}

/// Scans a project again now, whether or not its manifests changed, as the Rescan button
/// and `makingrest memory scan` ask. Returns the scan's event data.
pub fn rescan_project(
    store: &mut SqliteStore,
    project_id: &str,
    root: &Path,
) -> Result<Value, MemoryError> {
    store.mark_scanned(project_id, "")?;
    Ok(
        maybe_scan(store, "rescan", project_id, root)?.unwrap_or_else(
            || json!({ "action": "project_scanned", "facts": 0, "written": 0, "confirmed": 0 }),
        ),
    )
}

/// Drops the records of a pre action briefing that only echo what the run is doing:
/// advice whose action text names the action about to run, or one this run already did
/// with success in its recent steps. The briefing is found with the action's own words,
/// so these always match, and showing them costs tokens to say what the model already
/// chose or already did. Worse, the cross check would then count the action as following
/// their advice, so they would earn credit for nothing. Warnings, forbid lines, exact
/// fingerprint matches, and facts stay. Tuned in phase 7 from the learn then avoid logs.
pub(crate) fn without_echoes(briefing: Briefing, actions: &[String]) -> Briefing {
    let actions: Vec<String> = actions
        .iter()
        .map(|a| a.trim().to_lowercase())
        .filter(|a| !a.is_empty())
        .collect();
    if actions.is_empty() {
        return briefing;
    }
    Briefing {
        items: briefing
            .items
            .into_iter()
            .filter(|item| {
                if item.stance != Stance::SuggestsFix || item.exact {
                    return true;
                }
                let note = item.record.body.note.to_lowercase();
                let context = item.record.body.context.to_lowercase();
                !actions
                    .iter()
                    .any(|a| note.contains(a.as_str()) && !context.contains(a.as_str()))
            })
            .collect(),
    }
}

fn report_fields(report: &PromotionReport) -> Value {
    let ids = |list: &[RecordId]| list.iter().map(|r| r.0).collect::<Vec<_>>();
    json!({
        "promoted": report.promoted.len(),
        "merged": report.merged.len(),
        "dropped": report.dropped.len(),
        "superseded": ids(&report.superseded),
        "flagged": ids(&report.flagged),
        "related": report.related.len(),
        "conflicts": report.conflicts.len(),
        "fates": candidate_fates(report),
    })
}

/// What became of each candidate in a curation pass, for the run view's Memory card.
fn candidate_fates(report: &PromotionReport) -> Vec<Value> {
    let mut out = Vec::new();
    for (candidate, record) in &report.promoted {
        out.push(json!({"candidate": candidate, "fate": "kept", "record": record.0}));
    }
    for (candidate, record) in &report.merged {
        out.push(json!({"candidate": candidate, "fate": "merged", "record": record.0}));
    }
    for candidate in &report.dropped {
        out.push(json!({"candidate": candidate, "fate": "dropped"}));
    }
    for candidate in &report.weak {
        out.push(json!({"candidate": candidate, "fate": "too weak"}));
    }
    out
}

/// Tier 1 during a run: a check passed, a compaction is coming, or the candidates weigh
/// enough. Strong candidates become records now; the rest wait for run end.
pub(crate) fn curate_checkpoint(
    store: &mut SqliteStore,
    run_id: &str,
    step: u32,
    why: &str,
) -> Result<Option<Value>, MemoryError> {
    if store.uncurated_weight(run_id)? <= 0.0 {
        return Ok(None);
    }
    let report = store.curate_candidates(run_id, Pass::Checkpoint)?;
    if report.is_empty() {
        return Ok(None);
    }
    let mut data = report_fields(&report);
    data["step"] = json!(step);
    data["action"] = json!("candidates_curated");
    data["pass"] = json!("checkpoint");
    data["why"] = json!(why);
    Ok(Some(data))
}

fn sweep_fields(report: &SweepReport) -> Value {
    json!({
        "normalized": report.normalized,
        "merged": report.merged,
        "flagged": report.flagged.iter().map(|r| r.0).collect::<Vec<_>>(),
        "retired": report.retired.iter().map(|(id, why)| json!({"record": id.0, "why": why})).collect::<Vec<_>>(),
        "capped": report.capped,
        "core": report.core,
        "promoted": report.promoted.iter().map(|r| r.0).collect::<Vec<_>>(),
        "rescan": report.rescan,
    })
}

/// The sweep at run start, when the last tidy is more than a week old.
pub(crate) fn sweep_at_start(
    store: &mut SqliteStore,
    project_id: Option<&str>,
    root: Option<&Path>,
) -> Result<Option<Value>, MemoryError> {
    Ok(store.sweep_if_due(project_id, root)?.map(|report| {
        let mut data = sweep_fields(&report);
        data["action"] = json!("swept");
        data["when"] = json!("run start");
        data
    }))
}

/// Run end curation: the last tier 1 pass with the run's outcome, at most one
/// reflection call, and the sweep. Returns the memory events to log. The run's result
/// never depends on any of it.
#[allow(clippy::too_many_arguments)] // Each value is one plain fact about the run's end.
pub(crate) fn curate_run_end(
    store: &mut SqliteStore,
    run_id: &str,
    project_id: Option<&str>,
    step: u32,
    verified: bool,
    level: CurateLevel,
    reflector: Option<&mut dyn Reflector>,
    root: Option<&Path>,
) -> Result<Vec<Value>, MemoryError> {
    let mut out = Vec::new();
    let staged = store.candidates_for_run(run_id)?;
    let report = store.curate_candidates(run_id, Pass::RunEnd { verified })?;
    if !staged.is_empty() {
        let outcome: Vec<Value> = store
            .candidates_for_run(run_id)?
            .iter()
            .map(|c| {
                let record = report
                    .promoted
                    .iter()
                    .chain(report.merged.iter())
                    .find(|(cid, _)| *cid == c.id)
                    .map(|(_, r)| r.0);
                json!({"candidate": c.id, "kind": c.body.kind.as_str(), "origin": c.body.origin.as_str(), "weight": c.body.weight, "state": c.state.as_str(), "record": record})
            })
            .collect();
        let mut data = report_fields(&report);
        data["step"] = json!(step);
        data["action"] = json!("candidates_curated");
        data["pass"] = json!("run end");
        data["candidates"] = json!(outcome);
        out.push(data);
    }
    if let Some(reflector) = reflector
        && let Some(plan) = store.reflection_plan(run_id, project_id, &report, level)?
    {
        match reflector.reflect(&plan.prompt) {
            Ok(reflection) => {
                let applied = store.apply_reflection(&plan, &reflection.text)?;
                out.push(json!({
                    "step": step,
                    "action": "reflected",
                    "curation_tokens": {"input": reflection.input_tokens, "output": reflection.output_tokens},
                    "records_shown": plan.records.len(),
                    "candidates_shown": plan.candidates,
                    "applied": applied.applied,
                    "skipped": applied.skipped.iter().map(|(i, why)| json!({"op": i, "why": why})).collect::<Vec<_>>(),
                    "ignored": applied.ignored,
                }));
            }
            Err(e) => out.push(json!({"step": step, "action": "reflection_failed", "error": e})),
        }
    }
    store.remove_candidates(run_id)?;
    if level != CurateLevel::Off {
        let mut sweeps = Vec::new();
        if let Some(project) = project_id {
            sweeps.push(("project", store.sweep(Some(project), root)?));
        }
        sweeps.push(("global", store.sweep(None, None)?));
        for (scope, report) in sweeps {
            if !report.is_empty() {
                let mut data = sweep_fields(&report);
                data["step"] = json!(step);
                data["action"] = json!("swept");
                data["scope"] = json!(scope);
                out.push(data);
            }
        }
    }
    Ok(out)
}

/// Whether an action, as the ledger describes it, only looked: read a file, searched, or
/// ran a command that changes nothing. Such actions run without failing, so the ledger
/// counts them as having worked, but they are not what made a check pass, and a win that
/// says "this worked: read_file a; read_file b" teaches nothing.
fn only_reads(description: &str) -> bool {
    #[cfg(feature = "agent")]
    if let Some(command) = description.strip_prefix("shell: ") {
        return crate::supervisor::is_read_only_command(command);
    }
    #[cfg(not(feature = "agent"))]
    if description.starts_with("shell: ") {
        return false;
    }
    matches!(
        description.split_whitespace().next().unwrap_or(""),
        "read_file"
            | "grep"
            | "list_dir"
            | "diff_since"
            | "job_output"
            | "memory_search"
            | "web_search"
            | "web_fetch"
            | "git_status"
            | "git_diff"
            | "git_log"
            | "git_show"
            | "screenshot"
            | "record_screen"
            | "ui_tree"
            | "update_plan"
            | "mark_step"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_and_job_output_are_reads_but_ending_a_job_is_not() {
        for read in [
            r#"grep {"pattern":"needle"}"#,
            "list_dir {}",
            r#"diff_since {"step":1}"#,
            r#"job_output {"job_id":"job-1"}"#,
        ] {
            assert!(only_reads(read), "{read}");
        }
        for acts in [
            r#"job_kill {"job_id":"job-1"}"#,
            "start background job: npm run dev",
        ] {
            assert!(!only_reads(acts), "{acts}");
        }
    }

    #[cfg(feature = "agent")]
    #[test]
    fn a_win_names_what_changed_things_not_what_was_read() {
        use makingrest_memory::Verdict;
        let mut ledger = Ledger::default();
        let note = |ledger: &mut Ledger, key: &str, step| {
            ledger.note(key, key, 1, step, Verdict::Worked, None, None, None);
        };
        note(&mut ledger, "read_file calc/ops.py", 1);
        note(&mut ledger, "shell: git status", 2);
        let mut state = CaptureState::default();
        state.on_check_failed(1, 1);
        state.on_check_passed(3, 9, 1, "python check.py", &ledger);
        assert!(state.pending_wins.is_empty(), "{:?}", state.pending_wins);
        note(
            &mut ledger,
            "edit_file calc/ops.py: replace \"a\" with \"b\"",
            4,
        );
        state.on_check_failed(5, 1);
        state.on_check_passed(6, 12, 1, "python check.py", &ledger);
        assert_eq!(state.pending_wins.len(), 1);
        let action = &state.pending_wins[0].action;
        assert!(
            action.starts_with("this worked: edit_file calc/ops.py"),
            "{action}"
        );
        assert!(!action.contains("read_file"), "{action}");
    }

    #[test]
    fn the_event_counts_the_whole_text() {
        let data = injected_event(
            4,
            InjectionPhase::Stuck,
            "12345678",
            &[(RecordId(3), 1), (RecordId(9), 1)],
        );
        assert_eq!(data["phase"], "stuck");
        assert_eq!(data["tokens"], 2);
        assert_eq!(data["records"], json!([3, 9]));
        assert_eq!(data["step"], 4);
    }

    fn note_body(scope: &Scope, text: &str) -> makingrest_memory::RecordBody {
        makingrest_memory::RecordBody {
            kind: RecordKind::Lesson,
            source: makingrest_memory::Source::Runtime,
            scope: scope.clone(),
            platforms: vec![],
            fingerprint: None,
            context: String::new(),
            error: None,
            note: text.into(),
            attempted_fix: None,
            outcome: makingrest_memory::FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta: makingrest_memory::RecordMeta::new(Origin::Note),
        }
    }

    fn stage(store: &mut SqliteStore, run: &str, text: &str) -> Option<i64> {
        store
            .stage_candidate(NewCandidate {
                run_id: run.into(),
                project_id: Some("p".into()),
                game_id: None,
                target_hash: None,
                step: 1,
                origin: Origin::Note,
                kind: RecordKind::Lesson,
                topic: None,
                slot: None,
                trigger: String::new(),
                action: text.into(),
                why: None,
                paths: vec![],
                weight: 0.5,
                evidence: vec![Evidence::Event(1)],
            })
            .unwrap()
    }

    #[test]
    fn the_carry_block_keeps_order_skips_the_card_and_is_empty_when_there_is_nothing() {
        let mut store = SqliteStore::in_memory().unwrap();
        let scope = Scope::Project("p".into());
        let platform = PlatformTag::current();
        let helped = store
            .record_with_confidence(
                note_body(&scope, "run the linter before the tests"),
                makingrest_memory::Confidence::new(0.7),
            )
            .unwrap();
        let on_card = store
            .record_with_confidence(
                note_body(&scope, "already on the card"),
                makingrest_memory::Confidence::new(0.7),
            )
            .unwrap();
        let pinned = store
            .record_with_confidence(
                note_body(&scope, "never touch the vendor folder"),
                makingrest_memory::Confidence::new(0.7),
            )
            .unwrap();
        store.set_pinned(pinned, true).unwrap();
        stage(&mut store, "r1", "the port is 4417");
        let mut feedback = FeedbackMap::new();
        feedback.entry(helped.0).or_default().helped();
        feedback.entry(on_card.0).or_default().helped();
        let scratch = vec!["decided to keep the sqlite backend".to_string()];
        let in_card = vec![on_card.0];
        let input = CarryInput {
            run_id: "r1",
            game_id: None,
            target_hash: None,
            requirements: &[],
            scratch: &scratch,
            feedback: &feedback,
            in_card: &in_card,
            scope: &scope,
            platform,
            game_brief: None,
            profile: None,
        };
        let carried = carry_block(&store, &input, CARRY_TOKENS).unwrap();
        let text = &carried.text;
        assert!(text.starts_with(CARRY_HEADER));
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {text}"))
        };
        assert!(at("sqlite backend") < at("run the linter"));
        assert!(at("run the linter") < at("vendor folder"));
        assert!(at("vendor folder") < at("port is 4417"));
        assert!(!text.contains("already on the card"));
        assert_eq!(
            carried.rows.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [helped, pinned]
        );

        let empty = CarryInput {
            run_id: "nothing",
            game_id: None,
            target_hash: None,
            requirements: &[],
            scratch: &[],
            feedback: &FeedbackMap::new(),
            in_card: &[],
            scope: &Scope::Project("other".into()),
            platform,
            game_brief: None,
            profile: None,
        };
        assert!(
            carry_block(&store, &empty, CARRY_TOKENS)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn game_brief_is_carried_across_a_reset() {
        let store = SqliteStore::in_memory().unwrap();
        let scope = Scope::Project("p".into());
        let feedback = FeedbackMap::new();
        let input = CarryInput {
            run_id: "r1",
            game_id: None,
            target_hash: None,
            requirements: &[],
            scratch: &[],
            feedback: &feedback,
            in_card: &[],
            scope: &scope,
            platform: PlatformTag::current(),
            game_brief: Some(
                "Game memory: Demo (demo.exe) | target sha256:abc\n- offset Player.hp = +0x10",
            ),
            profile: None,
        };
        let carried = carry_block(&store, &input, CARRY_TOKENS).unwrap();
        assert!(
            carried.text.contains("Game memory: Demo"),
            "{}",
            carried.text
        );
        assert!(
            carried.text.contains("offset Player.hp = +0x10"),
            "{}",
            carried.text
        );
    }

    #[test]
    fn reverse_engineering_findings_survive_the_reset() {
        let store = SqliteStore::in_memory().unwrap();
        let hash = "c0ffee".repeat(10) + "abcd";
        store
            .re_upsert_target(
                &makingrest_memory::ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\game.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 1,
                },
                Some("r1"),
            )
            .unwrap();
        store
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.hp",
                value: "+0x10 f32",
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: None,
                run_id: Some("r1"),
            })
            .unwrap();
        let scope = Scope::Project("p".into());
        let feedback = FeedbackMap::new();
        let input = |run_id| CarryInput {
            run_id,
            game_id: None,
            target_hash: None,
            requirements: &[],
            scratch: &[],
            feedback: &feedback,
            in_card: &[],
            scope: &scope,
            platform: PlatformTag::current(),
            game_brief: None,
            profile: None,
        };
        let carried = carry_block(&store, &input("r1"), CARRY_TOKENS).unwrap();
        assert!(
            carried.text.contains("Reverse engineering findings"),
            "{}",
            carried.text
        );
        assert!(
            carried
                .text
                .contains("offset player.hp = +0x10 f32 (confirmed)"),
            "{}",
            carried.text
        );
        assert!(
            carry_block(&store, &input("r2"), CARRY_TOKENS)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_case_keeps_its_exact_next_action_in_a_crowded_carry_block() {
        use makingrest_memory::{ReCaseChange, ReCaseStatus};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.db");
        let hash = "c0ffee".repeat(10) + "abcd";
        let next = "n".repeat(1000);
        let text = "why ".repeat(100);
        let store = SqliteStore::open(&path).unwrap();
        let case = store.re_create_case(&hash, "t", Some("r1")).unwrap();
        let ids: Vec<String> = (0..12).map(|i| format!("c{i}")).collect();
        let mut changes = vec![ReCaseChange::SetNextAction(Some(&next))];
        for id in &ids {
            changes.push(ReCaseChange::AddCandidate { id, text: &text });
            let status = ReCaseStatus::Eliminated;
            changes.push(ReCaseChange::SetStatus { id, status });
        }
        store
            .re_update_case(&case.case_id, 1, &changes, Some("r1"))
            .unwrap();
        drop(store);

        let store = SqliteStore::open(&path).unwrap();
        let mut state = CaptureState::default();
        for i in 0..30 {
            state
                .add_scratch(&format!("scratch {i} {}", "word ".repeat(20)))
                .unwrap();
        }
        let scope = Scope::Project("p".into());
        let feedback = FeedbackMap::new();
        let input = CarryInput {
            run_id: "r1",
            game_id: None,
            target_hash: Some(&hash),
            requirements: &[],
            scratch: &state.scratch,
            feedback: &feedback,
            in_card: &[],
            scope: &scope,
            platform: PlatformTag::current(),
            game_brief: None,
            profile: None,
        };
        let id = format!("case {} revision 2", case.case_id);
        let carried = carry_block(&store, &input, CARRY_TOKENS).unwrap();
        let text = &carried.text;
        assert!(carried.tokens() <= CARRY_TOKENS);
        assert!(text.contains(&id), "{text}");
        assert!(text.contains(&format!("next_action: {next}\n")), "{text}");
        assert!(text.contains("- eliminated candidate c0: why"), "{text}");
        assert!(text.contains("12 candidates (12 eliminated)"), "{text}");
        assert!(text.contains("more lines did not fit"), "{text}");
        assert!(text.contains("scratch 29"), "{text}");

        // With no room for it, the block says so and never shows part of it.
        let carried = carry_block(&store, &input, 100).unwrap();
        let text = &carried.text;
        assert!(carried.tokens() <= 100);
        assert!(text.contains(&id), "{text}");
        assert!(
            text.contains("next_action (1000 characters) did not fit"),
            "{text}"
        );
        assert!(!text.contains("nnnn"), "{text}");
    }

    /// The carry block never exceeds 800 tokens, whatever the run holds and whatever
    /// budget the caller passes.
    #[test]
    fn the_carry_block_never_exceeds_its_cap() {
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n.max(1)
        };
        for trial in 0..10 {
            let mut store = SqliteStore::in_memory().unwrap();
            let scope = Scope::Project("p".into());
            let run = format!("r{trial}");
            let mut state = CaptureState::default();
            for i in 0..next(40) {
                state
                    .add_scratch(&format!(
                        "scratch line {i} {}",
                        "word ".repeat(next(30) as usize)
                    ))
                    .unwrap();
            }
            let mut feedback = FeedbackMap::new();
            for i in 0..next(30) {
                let text = format!("helpful note {i} {}", "detail ".repeat(next(40) as usize));
                let id = store
                    .record_with_confidence(
                        note_body(&scope, &text),
                        makingrest_memory::Confidence::new(0.7),
                    )
                    .unwrap();
                feedback.entry(id.0).or_default().helped();
                if next(3) == 0 {
                    store.set_pinned(id, true).unwrap();
                }
            }
            for i in 0..next(30) {
                stage(
                    &mut store,
                    &run,
                    &format!("staged {i} {}", "thing ".repeat(next(40) as usize)),
                );
            }
            let input = CarryInput {
                run_id: &run,
                game_id: None,
                target_hash: None,
                requirements: &[],
                scratch: &state.scratch,
                feedback: &feedback,
                in_card: &[],
                scope: &scope,
                platform: PlatformTag::current(),
                game_brief: None,
                profile: None,
            };
            for max in [0, 50, 300, 800, 5_000] {
                let carried = carry_block(&store, &input, max).unwrap();
                assert!(
                    carried.tokens() <= max.min(CARRY_TOKENS),
                    "trial {trial}: {} over {max}",
                    carried.tokens()
                );
            }
        }
    }

    /// A run with more of everything than the block holds.
    fn crowded_store(dir: &Path) -> (SqliteStore, String, String) {
        let store = SqliteStore::in_memory().unwrap();
        let hash = "ab".repeat(32);
        let game = store
            .re_upsert_target_linked(
                &makingrest_memory::ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 1,
                },
                Some("r1"),
            )
            .unwrap()
            .game_id
            .unwrap();
        for i in 0..60 {
            offset(&store, &hash, &format!("Known.f{i:02}"), "+0x10", None);
        }
        offset(&store, &hash, "Fresh.find", "+0x77", Some("r1"));
        for i in 0..20 {
            let file = dir.join(format!("{i}.json"));
            std::fs::write(&file, "{}").unwrap();
            store
                .re_record_spill(
                    &format!("rs_{i:012}"),
                    &file.display().to_string(),
                    &format!("re_decompile pseudocode fn{i}"),
                    Some(&hash),
                    50_000,
                )
                .unwrap();
        }
        (store, game, hash)
    }

    fn offset(store: &SqliteStore, hash: &str, key: &str, value: &str, run: Option<&str>) {
        // A run's own finding is less sure than what was known, which ranks it last in
        // the game brief.
        let status = if run.is_some() {
            makingrest_memory::ReStatus::Inferred
        } else {
            makingrest_memory::ReStatus::Confirmed
        };
        store
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key,
                value,
                status,
                evidence_id: Some("ev_1"),
                run_id: run,
            })
            .unwrap();
    }

    fn live_brief(store: &SqliteStore, game: &str, hash: &str) -> String {
        makingrest_memory::TargetMemory::new(store, None)
            .game_brief(game, Some(hash), None, None, 500)
            .unwrap()
            .text
    }

    #[test]
    fn every_part_of_a_full_carry_block_keeps_its_share() {
        let dir = tempfile::tempdir().unwrap();
        let (store, game, hash) = crowded_store(dir.path());
        let mut state = CaptureState::default();
        for i in 0..20 {
            let note = format!("scratch {i:02} {}", "word ".repeat(40));
            state.add_scratch(&note).unwrap();
        }
        assert!(estimate_tokens(&state.scratch.join("\n")) > SCRATCH_TOKENS - 80);
        let requirements: Vec<String> = (0..8)
            .map(|i| {
                open_requirement(
                    &format!("requirement {i} {}", "asks ".repeat(30)),
                    &format!("reason {i} {}", "because ".repeat(30)),
                )
            })
            .collect();
        let brief = live_brief(&store, &game, &hash);
        let scope = Scope::Project("p".into());
        let feedback = FeedbackMap::new();
        let input = CarryInput {
            run_id: "r1",
            game_id: Some(&game),
            target_hash: Some(&hash),
            requirements: &requirements,
            scratch: &state.scratch,
            feedback: &feedback,
            in_card: &[],
            scope: &scope,
            platform: PlatformTag::current(),
            game_brief: Some(&brief),
            profile: Some("Tool profile update: external mode"),
        };
        for max in [CARRY_TOKENS, 600] {
            let carried = carry_block(&store, &input, max).unwrap();
            let text = &carried.text;
            assert!(carried.tokens() <= max, "{} over {max}", carried.tokens());
            let at = |needle: &str| {
                text.find(needle)
                    .unwrap_or_else(|| panic!("{needle} is not in\n{text}"))
            };
            assert!(at("reason 0") < at("Game memory: demo"));
            assert!(at("Game memory: demo") < at("fresh.find = +0x77"));
            assert!(at("fresh.find = +0x77") < at("scratch 19"));
            assert!(at("scratch 19") < at("rs_000000000019"));
            assert!(at("rs_000000000019") < at("Tool profile update"));
            assert!(text.matches("offset known.f").count() >= 4, "{text}");
            // What is left out is said, not silently gone.
            assert!(text.contains("more are open"), "{text}");
            assert!(text.contains("more scratch notes did not fit"), "{text}");
            assert!(text.contains("memory_search finds them"), "{text}");
            // The brief and the findings do not both state a fact.
            for i in 0..60 {
                let fact = format!("known.f{i:02} =");
                assert!(text.matches(&fact).count() <= 1, "{fact} twice in\n{text}");
            }
        }
    }

    #[test]
    fn a_fact_refuted_or_replaced_since_the_last_reset_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (store, game, hash) = crowded_store(dir.path());
        offset(&store, &hash, "Aim.wrong", "+0xbad", Some("r1"));
        let scope = Scope::Project("p".into());
        let feedback = FeedbackMap::new();
        let carry = |store: &SqliteStore| {
            let brief = live_brief(store, &game, &hash);
            let input = CarryInput {
                run_id: "r1",
                game_id: Some(&game),
                target_hash: Some(&hash),
                requirements: &[],
                scratch: &[],
                feedback: &feedback,
                in_card: &[],
                scope: &scope,
                platform: PlatformTag::current(),
                game_brief: Some(&brief),
                profile: None,
            };
            carry_block(store, &input, CARRY_TOKENS).unwrap().text
        };
        assert!(carry(&store).contains("aim.wrong = +0xbad"));
        store
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Aim.wrong",
                value: "+0xbad",
                status: makingrest_memory::ReStatus::Refuted,
                evidence_id: Some("ev_2"),
                run_id: Some("r1"),
            })
            .unwrap();
        let text = carry(&store);
        assert!(!text.contains("+0xbad"), "{text}");
        assert!(
            text.contains("Refuted, so do not use a value seen earlier for: offset aim.wrong"),
            "{text}"
        );
        // A patch makes every fact of the old build stale.
        store.re_mark_target_facts_stale(&hash, "patched").unwrap();
        let text = carry(&store);
        assert!(!text.contains("known.f"), "{text}");
        assert!(!text.contains("fresh.find"), "{text}");
    }

    #[test]
    fn a_long_scratch_note_is_refused_and_dropped_ones_are_named() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut state = CaptureState::default();
        let mut ctx = Ctx {
            store: &mut store,
            run_id: "r1",
            project_id: Some("p1"),
            game_id: None,
            target_hash: None,
            step: 1,
            seq: 1,
            switches: MemoryCapture::default(),
        };
        let mut note = |state: &mut CaptureState, text: &str| {
            memory_note(state, &mut ctx, &json!({"kind": "scratch", "text": text})).unwrap()
        };
        for length in [ACTION_CHARS + 1, 5_000] {
            let (ok, reply, data) = note(&mut state, &"x".repeat(length));
            assert!(!ok);
            assert_eq!(data["reason"], "length");
            assert!(reply.contains(&format!("this one has {length}")), "{reply}");
            assert!(state.scratch.is_empty());
        }
        let text = |i: usize| format!("{i:02} {}", "y".repeat(ACTION_CHARS - 3));
        let mut kept = 0;
        let (reply, data) = loop {
            let (ok, reply, data) = note(&mut state, &text(kept));
            assert!(ok);
            kept += 1;
            if data["dropped"] != json!([]) {
                break (reply, data);
            }
            assert_eq!(state.scratch.len(), kept, "nothing is dropped unsaid");
        };
        assert_eq!(data["dropped"], json!([text(0)]));
        assert!(reply.contains(&text(0)), "{reply}");
        assert_eq!(state.scratch.last(), Some(&text(kept - 1)));
        assert!(estimate_tokens(&state.scratch.join("\n")) <= SCRATCH_TOKENS);
    }

    #[test]
    fn a_refused_note_lists_the_valid_values_and_echoes_the_bad_one() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut state = CaptureState::default();
        let mut ctx = Ctx {
            store: &mut store,
            run_id: "r1",
            project_id: Some("p1"),
            game_id: None,
            target_hash: None,
            step: 1,
            seq: 1,
            switches: MemoryCapture::default(),
        };
        for (args, reason, received) in [
            (
                json!({"kind": "rumor", "text": "x"}),
                "kind",
                "Received kind `rumor`",
            ),
            (
                json!({"kind": "fact", "topic": "offsets", "text": "x"}),
                "topic",
                "Received topic `offsets`",
            ),
        ] {
            let (ok, reply, data) = memory_note(&mut state, &mut ctx, &args).unwrap();
            assert!(!ok);
            assert_eq!(data["reason"], reason);
            assert!(reply.ends_with(received), "{reply}");
            assert!(
                reply.contains("lesson, fact, failure, preference, decision, or scratch"),
                "{reply}"
            );
            assert!(
                reply.contains("command, layout, convention, gotcha, decision, preference, process, target, engine, anti_cheat, recipe, menu, tooling"),
                "{reply}"
            );
        }
    }

    /// Tier 0 capture runs inline every step, so it has to stay cheap. The design spec
    /// budgets 2 ms per step. Timing uses the real monotonic clock on purpose: the
    /// memory clock is injected, but this measures the code, not the records. The best
    /// of several batches is taken, so other tests running at the same time do not
    /// make it flaky.
    #[test]
    fn tier_zero_capture_stays_under_two_milliseconds_a_step() {
        const BATCHES: u32 = 5;
        const STEPS: u32 = 40;
        const BUDGET_MICROS: u128 = 2_000;
        let mut store = SqliteStore::in_memory().unwrap();
        let mut state = CaptureState::default();
        let paragraph = "I will look at the build script next, then run the tests again and see whether the parser change holds. The error mentioned a missing field in the config struct, so the reader may need a default. ";
        let text = paragraph.repeat(10);
        let content = "fn main() {\n    println!(\"hello\");\n}\n".repeat(200);
        let recent = vec![
            "write_file src/main.rs (40 bytes)".to_string(),
            "shell cargo test".to_string(),
        ];
        let mut best = u128::MAX;
        for batch in 0..BATCHES {
            let started = std::time::Instant::now();
            for step in batch * STEPS + 1..=(batch + 1) * STEPS {
                let mut ctx = Ctx {
                    store: &mut store,
                    run_id: "timing",
                    project_id: Some("p1"),
                    game_id: None,
                    target_hash: None,
                    step,
                    seq: u64::from(step),
                    switches: MemoryCapture::default(),
                };
                state.on_model_text(&mut ctx, &text, None, &recent).unwrap();
                let before = format!("h{step}");
                let after = format!("h{}", step + 1);
                state
                    .on_action(
                        &mut ctx,
                        "read_file",
                        &json!({"path": "src/main.rs"}),
                        "read_file src/main.rs",
                        true,
                        &content,
                        (None, None),
                        None,
                    )
                    .unwrap();
                state
                    .on_action(
                        &mut ctx,
                        "write_file",
                        &json!({"path": "src/lib.rs", "content": "x"}),
                        "write_file src/lib.rs (1 bytes)",
                        true,
                        "wrote 1 bytes",
                        (Some(before.as_str()), Some(after.as_str())),
                        None,
                    )
                    .unwrap();
            }
            best = best.min(started.elapsed().as_micros() / u128::from(STEPS));
        }
        let per_step = best;
        println!("tier 0 capture: {per_step} microseconds a step");
        // Hosted CI runners are slower and shared; the spec budget holds elsewhere.
        let slack = if std::env::var_os("CI").is_some() {
            3
        } else {
            1
        };
        assert!(
            per_step < BUDGET_MICROS * slack,
            "{per_step} microseconds a step"
        );
    }

    /// The project scan has a time cap of its own. On this repository it has to finish
    /// within the cap, plus slack for a debug build, and find the cargo commands.
    #[test]
    fn scanning_this_repository_is_quick_and_finds_cargo() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let started = std::time::Instant::now();
        let report = scan_project(&root);
        let millis = started.elapsed().as_millis();
        println!(
            "scan: {millis} ms, {} files, {} facts, truncated {}",
            report.files_visited,
            report.facts.len(),
            report.truncated
        );
        assert!(millis < 1_000, "{millis} ms");
        assert!(
            report.facts.iter().any(|f| f.action.contains("cargo test")),
            "{:?}",
            report.facts
        );
    }

    #[test]
    fn a_profile_update_note_is_carried_across_a_reset() {
        let store = SqliteStore::in_memory().unwrap();
        let scope = Scope::Project("p".into());
        let feedback = FeedbackMap::new();
        let note = "Tool profile update: external mode, dotnet engine, unknown anti-cheat, target dotnet. Use re_inspect view=types|native.";
        let input = CarryInput {
            run_id: "r1",
            game_id: None,
            target_hash: None,
            requirements: &[],
            scratch: &[],
            feedback: &feedback,
            in_card: &[],
            scope: &scope,
            platform: PlatformTag::current(),
            game_brief: None,
            profile: Some(note),
        };
        let carried = carry_block(&store, &input, CARRY_TOKENS).unwrap();
        assert!(carried.text.contains("Tool profile:"), "{}", carried.text);
        assert!(
            carried.text.contains("Tool profile update"),
            "{}",
            carried.text
        );
        assert!(
            carried.text.contains("view=types|native"),
            "{}",
            carried.text
        );
        assert!(
            carry_block(
                &store,
                &CarryInput {
                    run_id: "r1",
                    game_id: None,
                    target_hash: None,
                    requirements: &[],
                    scratch: &[],
                    feedback: &feedback,
                    in_card: &[],
                    scope: &scope,
                    platform: PlatformTag::current(),
                    game_brief: None,
                    profile: Some("  "),
                },
                CARRY_TOKENS
            )
            .unwrap()
            .is_empty()
        );
    }
}
