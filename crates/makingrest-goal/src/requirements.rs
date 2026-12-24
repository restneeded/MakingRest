//! The requirement ledger: what a goal asks for, split into items that each name how they
//! are proven.
//!
//! The items are read from the goal's own words when the run is set up, without a model,
//! so they are the same every time and cannot be talked down later. The split keeps every
//! sentence of the goal. A sentence that lists several conditions keeps its own item and
//! adds one for each condition, so "with clean /W4, sv_allowcslua 0, and map-change
//! persistence" cannot pass on the build alone.

use serde::{Deserialize, Serialize};

/// Most items derived from one goal. What is past it is joined into the last item, so
/// nothing the person wrote is dropped.
const MAX_DERIVED: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementKind {
    /// Something the run has to produce.
    Deliverable,
    /// Something that has to hold while it does.
    Constraint,
}

/// What it takes to show a requirement is met.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// A command that ran and succeeded, such as a build or a test.
    Command,
    /// The real thing was exercised while it ran.
    LiveTest,
    /// Log or console output that shows it.
    Log,
    /// A picture of the screen, or a visual check.
    Screenshot,
    /// Only the person can say.
    UserConfirmation,
}

impl Proof {
    pub fn as_str(self) -> &'static str {
        match self {
            Proof::Command => "command",
            Proof::LiveTest => "live_test",
            Proof::Log => "log",
            Proof::Screenshot => "screenshot",
            Proof::UserConfirmation => "user_confirmation",
        }
    }

    /// The proof in words, for the model and the person.
    pub fn describe(self) -> &'static str {
        match self {
            Proof::Command => "a command that succeeds",
            Proof::LiveTest => "a live test",
            Proof::Log => "log output",
            Proof::Screenshot => "a screenshot",
            Proof::UserConfirmation => "the person's confirmation",
        }
    }
}

/// One item of the ledger. Ids start at 1 and follow the order in the goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    pub id: u32,
    pub text: String,
    pub kind: RequirementKind,
    pub proof: Proof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementStatus {
    /// Not proven.
    Open,
    /// The finish audit matched it to fresh evidence.
    Met,
    /// The person accepted it without proof.
    Accepted,
}

impl RequirementStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RequirementStatus::Open => "open",
            RequirementStatus::Met => "met",
            RequirementStatus::Accepted => "accepted",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "open" => RequirementStatus::Open,
            "met" => RequirementStatus::Met,
            "accepted" => RequirementStatus::Accepted,
            _ => return None,
        })
    }
}

/// A requirement and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerItem {
    pub requirement: Requirement,
    pub status: RequirementStatus,
    /// What proved it, or why it is open.
    pub note: Option<String>,
    /// Event log sequence number of the evidence.
    pub evidence_event: Option<u64>,
}

/// The requirements the words of `goal` state. Never empty for a goal with any text.
pub fn derive_requirements(goal: &str) -> Vec<Requirement> {
    let mut found: Vec<(String, RequirementKind, Proof)> = Vec::new();
    for line in goal.lines() {
        let line = strip_bullet(line.trim());
        if line.starts_with("```") || is_heading(line) {
            continue;
        }
        for sentence in sentences(line) {
            let parts: Vec<&str> = conditions(sentence);
            let listed: Vec<&str> = parts
                .iter()
                .copied()
                .filter(|part| states_condition(part))
                .collect();
            if parts.len() < 2 || listed.is_empty() {
                push(&mut found, sentence, kind_of(sentence), proof_of(sentence));
                continue;
            }
            // The sentence as a whole is judged by what it opens with; its conditions
            // carry their own proof.
            push(
                &mut found,
                sentence,
                RequirementKind::Deliverable,
                proof_of(parts[0]),
            );
            for part in listed {
                push(
                    &mut found,
                    part,
                    RequirementKind::Constraint,
                    proof_of(part),
                );
            }
        }
    }
    if found.is_empty() && !goal.trim().is_empty() {
        push(
            &mut found,
            goal.trim(),
            RequirementKind::Deliverable,
            proof_of(goal),
        );
    }
    if found.len() > MAX_DERIVED {
        let rest: Vec<String> = found
            .drain(MAX_DERIVED - 1..)
            .map(|(text, _, _)| text)
            .collect();
        // Several unlike things in one item: only a person can say they are all there.
        found.push((
            rest.join("; "),
            RequirementKind::Deliverable,
            Proof::UserConfirmation,
        ));
    }
    found
        .into_iter()
        .enumerate()
        .map(|(index, (text, kind, proof))| Requirement {
            id: index as u32 + 1,
            text,
            kind,
            proof,
        })
        .collect()
}

fn push(
    found: &mut Vec<(String, RequirementKind, Proof)>,
    text: &str,
    kind: RequirementKind,
    proof: Proof,
) {
    let text = text
        .trim()
        .trim_end_matches(['.', ',', ';'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().any(char::is_alphanumeric) && !found.iter().any(|(t, _, _)| *t == text) {
        found.push((text, kind, proof));
    }
}

fn strip_bullet(line: &str) -> &str {
    let bare = line.trim_start_matches(['-', '*', '+', '#', '>', '•', ' ']);
    let bare = ["[ ] ", "[x] ", "[X] "]
        .iter()
        .find_map(|mark| bare.strip_prefix(mark))
        .unwrap_or(bare);
    let digits = bare.chars().take_while(char::is_ascii_digit).count();
    if (1..=2).contains(&digits)
        && let Some(rest) = bare[digits..].strip_prefix(['.', ')'])
        && rest.starts_with(' ')
    {
        return rest.trim_start();
    }
    bare
}

/// A short line that only introduces what follows, such as `Requirements:`.
fn is_heading(line: &str) -> bool {
    line.ends_with(':') && line.split_whitespace().count() <= 6
}

/// Splits at `.`, `!`, `?`, and `;` where a new sentence starts, so `done.txt`, `v1.2`, and
/// `e.g. this` stay whole.
fn sentences(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (at, c) in line.char_indices() {
        let end = at + c.len_utf8();
        let rest = &line[end..];
        let next = rest.trim_start().chars().next();
        let splits = match c {
            '.' | '!' | '?' => {
                rest.starts_with(char::is_whitespace) && next.is_some_and(|n| !n.is_lowercase())
            }
            ';' => rest.starts_with(char::is_whitespace),
            _ => false,
        };
        if splits {
            out.push(line[start..end].trim());
            start = end;
        }
    }
    out.push(line[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

/// The parts of a sentence that joins several things.
fn conditions(sentence: &str) -> Vec<&str> {
    // The word is kept when it carries the condition: "without warnings".
    const JOINS: [(&str, bool); 6] = [
        (", ", false),
        (" with ", false),
        (" and ", false),
        (" but ", false),
        (" while ", false),
        (" without ", true),
    ];
    let mut parts = Vec::new();
    let mut rest = sentence;
    loop {
        let cut = JOINS
            .iter()
            .filter_map(|(join, keep)| rest.find(join).map(|at| (at, *join, *keep)))
            .min_by_key(|(at, _, _)| *at);
        let Some((at, join, keep)) = cut else {
            break;
        };
        parts.push(&rest[..at]);
        rest = &rest[at + if keep { 1 } else { join.len() }..];
    }
    parts.push(rest);
    parts
        .into_iter()
        .map(|part| {
            let part = part.trim();
            ["and ", "with ", "but "]
                .iter()
                .find_map(|word| part.strip_prefix(word))
                .unwrap_or(part)
        })
        .filter(|part| !part.is_empty())
        .collect()
}

/// Whether a part of a sentence is a condition of its own rather than one more thing in
/// a list.
fn states_condition(part: &str) -> bool {
    let words = Words::of(part);
    // A word or two alone, such as "logs", says too little to be judged.
    if part.split_whitespace().count() < 2 && !part.contains('-') {
        return false;
    }
    matches!(
        proof_of(part),
        Proof::LiveTest | Proof::Log | Proof::Screenshot
    ) || words.has_any(&["/w3", "/w4", "/wx", "/wall", "warning", "warnings"])
        || words.starts_any(&["without", "no", "never", "do not", "don't", "must not"])
}

fn kind_of(text: &str) -> RequirementKind {
    let words = Words::of(text);
    if words.has_any(&[
        "must",
        "without",
        "never",
        "do not",
        "don't",
        "should not",
        "cannot",
        "only",
        "no",
        "keep",
        "avoid",
        "at most",
        "at least",
        "/w4",
    ]) || words.has_cvar()
    {
        RequirementKind::Constraint
    } else {
        RequirementKind::Deliverable
    }
}

fn proof_of(text: &str) -> Proof {
    let words = Words::of(text);
    let asks = text.trim_end().ends_with('?')
        && !words.starts_any(&["can you", "could you", "would you", "will you", "please"]);
    if asks
        || words.starts_any(&[
            "explain", "describe", "what", "why", "how", "who", "when", "which", "tell", "answer",
            "discuss", "say", "hi", "hello",
        ])
        || words.has_any(&[
            "ask me",
            "i confirm",
            "i approve",
            "my approval",
            "feels",
            "looks good",
        ])
    {
        return Proof::UserConfirmation;
    }
    if words.has_cvar()
        || words.has_any(&[
            "real server",
            "live server",
            "online server",
            "dedicated server",
            "real game",
            "live game",
            "in game",
            "ingame",
            "live test",
            "live tested",
            "at runtime",
            "map change",
            "map changes",
            "level change",
            "persist",
            "persists",
            "persistence",
            "survive",
            "survives",
            "reconnect",
            "reconnects",
            "end to end",
        ])
    {
        return Proof::LiveTest;
    }
    if words.has_any(&[
        "screenshot",
        "screenshots",
        "looks like",
        "mockup",
        "visually",
    ]) {
        return Proof::Screenshot;
    }
    if words.has_any(&[
        "logs",
        "log file",
        "log output",
        "in the log",
        "crash log",
        "console output",
        "console error",
        "console errors",
    ]) {
        return Proof::Log;
    }
    Proof::Command
}

/// Text ready for matching whole words: lower case, with hyphens and punctuation as
/// spaces, so "map-change" and "map change" are the same.
struct Words(String);

impl Words {
    fn of(text: &str) -> Self {
        let mut out = String::from(" ");
        for c in text.to_lowercase().chars() {
            if c.is_alphanumeric() || matches!(c, '_' | '/' | '\'') {
                out.push(c);
            } else if !out.ends_with(' ') {
                out.push(' ');
            }
        }
        if !out.ends_with(' ') {
            out.push(' ');
        }
        Self(out)
    }

    fn has_any(&self, phrases: &[&str]) -> bool {
        phrases.iter().any(|p| self.0.contains(&format!(" {p} ")))
    }

    fn starts_any(&self, phrases: &[&str]) -> bool {
        phrases
            .iter()
            .any(|p| self.0.starts_with(&format!(" {p} ")))
    }

    /// A game console variable, such as `sv_allowcslua`.
    fn has_cvar(&self) -> bool {
        self.0
            .split(' ')
            .any(|w| ["sv_", "cl_", "mp_"].iter().any(|p| w.starts_with(p)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof_for(goal: &str, needle: &str) -> Proof {
        let all = derive_requirements(goal);
        all.iter()
            .rev()
            .find(|r| r.text.contains(needle))
            .unwrap_or_else(|| panic!("no requirement with `{needle}` in {all:#?}"))
            .proof
    }

    #[test]
    fn a_goal_that_lists_conditions_gets_one_requirement_for_each() {
        let goal = "Build the overlay DLL with clean /W4, sv_allowcslua 0, map-change persistence, and real-server feature verification.";
        let all = derive_requirements(goal);
        let texts: Vec<&str> = all.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                goal.trim_end_matches('.'),
                "clean /W4",
                "sv_allowcslua 0",
                "map-change persistence",
                "real-server feature verification",
            ]
        );
        assert_eq!(all[0].kind, RequirementKind::Deliverable);
        assert_eq!(all[0].proof, Proof::Command);
        assert!(
            all[1..]
                .iter()
                .all(|r| r.kind == RequirementKind::Constraint)
        );
        assert_eq!(all[1].proof, Proof::Command);
        assert!(all[2..].iter().all(|r| r.proof == Proof::LiveTest));
        assert_eq!(
            all.iter().map(|r| r.id).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn lines_bullets_and_sentences_are_kept_apart_and_headings_are_not_items() {
        let goal = "Fix the pager in v1.2 so done.txt is written. Do not change the public API.\n\nRequirements:\n- [ ] The menu matches the mockup\n2) No errors in the log file\n";
        let all = derive_requirements(goal);
        let texts: Vec<&str> = all.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Fix the pager in v1.2 so done.txt is written",
                "Do not change the public API",
                "The menu matches the mockup",
                "No errors in the log file",
            ]
        );
        assert_eq!(all[1].kind, RequirementKind::Constraint);
        assert_eq!(all[2].proof, Proof::Screenshot);
        assert_eq!(all[3].proof, Proof::Log);
    }

    #[test]
    fn a_plain_list_of_things_stays_one_requirement() {
        for goal in ["Create a.txt, b.txt, and c.txt", "create done.txt", "look"] {
            let all = derive_requirements(goal);
            assert_eq!(all.len(), 1, "{all:#?}");
            assert_eq!(all[0].text, goal);
            assert_eq!(all[0].proof, Proof::Command);
        }
        assert!(derive_requirements("  \n ").is_empty());
    }

    #[test]
    fn only_the_person_can_confirm_an_answer() {
        assert_eq!(
            proof_for("Why does the build fail?", "Why"),
            Proof::UserConfirmation
        );
        assert_eq!(
            proof_for("explain the binary", "binary"),
            Proof::UserConfirmation
        );
        // A request put as a question is still work.
        assert_eq!(proof_for("Can you fix the build?", "build"), Proof::Command);
        // Words are matched whole.
        assert_eq!(
            proof_for("Add a login catalog page", "login"),
            Proof::Command
        );
    }

    #[test]
    fn a_very_long_goal_drops_nothing() {
        let goal: String = (0..50)
            .map(|i| format!("- Add part number {i}\n"))
            .collect();
        let all = derive_requirements(&goal);
        assert_eq!(all.len(), MAX_DERIVED);
        assert!(all.last().unwrap().text.contains("part number 49"));
        assert_eq!(all.last().unwrap().proof, Proof::UserConfirmation);
    }
}
