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
    /// Timed frames of the running program, which show that what it draws keeps to its
    /// live targets. One still picture cannot.
    VisualTracking,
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
            Proof::VisualTracking => "visual_tracking",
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
            Proof::VisualTracking => "timed visual tracking evidence",
            Proof::UserConfirmation => "the person's confirmation",
        }
    }

    /// Whether a reader has to be given the pictures to judge it.
    pub fn shown_in_pictures(self) -> bool {
        matches!(self, Proof::Screenshot | Proof::VisualTracking)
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
    derive_in(goal, Topic::of(goal))
}

/// Moves the requirements of a run stored before `VisualTracking` existed up to it, where
/// the words ask for a drawing that keeps to live targets. Only the proof changes. Returns
/// whether any did.
///
/// What needed a screenshot is read again by its own words. Release 2.0.6 gave the same
/// words `Command`, which a goal file can also ask for, so that is raised only on an item
/// that came from the words of `goal`.
pub(crate) fn upgrade_tracking(goal: &str, requirements: &mut [Requirement]) -> bool {
    let topic = Topic::of(goal);
    let derived = derive_in(goal, topic);
    let mut upgraded = false;
    for item in requirements {
        let tracks = match item.proof {
            Proof::Screenshot => derive_in(&item.text, topic)
                .iter()
                .any(|now| now.proof == Proof::VisualTracking),
            Proof::Command => derived
                .iter()
                .any(|now| now.proof == Proof::VisualTracking && now.text == item.text),
            _ => false,
        };
        if tracks {
            item.proof = Proof::VisualTracking;
            upgraded = true;
        }
    }
    upgraded
}

/// The requirements `goal` states, when "ESP" and "it" mean what `topic` says.
fn derive_in(goal: &str, topic: Topic) -> Vec<Requirement> {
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
                .filter(|part| states_condition(part, topic))
                .collect();
            if parts.len() < 2 || listed.is_empty() {
                push(
                    &mut found,
                    sentence,
                    kind_of(sentence),
                    proof_of(sentence, topic),
                );
                continue;
            }
            // The sentence as a whole is judged by what it opens with; its conditions
            // carry their own proof. What is wrong on screen is the point of a sentence
            // wherever it stands in it.
            let opening = proof_of(parts[0], topic);
            let proof = if opening != Proof::UserConfirmation
                && is_mainly_visual(sentence, &parts, &listed, topic)
            {
                // The sentence needs the most that any of its visual parts does.
                if parts
                    .iter()
                    .chain([&sentence])
                    .any(|part| needs_tracking(part, topic))
                {
                    Proof::VisualTracking
                } else {
                    Proof::Screenshot
                }
            } else {
                opening
            };
            push(&mut found, sentence, RequirementKind::Deliverable, proof);
            for part in listed {
                push(
                    &mut found,
                    part,
                    RequirementKind::Constraint,
                    proof_of(part, topic),
                );
            }
        }
    }
    if found.is_empty() && !goal.trim().is_empty() {
        push(
            &mut found,
            goal.trim(),
            RequirementKind::Deliverable,
            proof_of(goal, topic),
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
fn states_condition(part: &str, topic: Topic) -> bool {
    let words = Words::of(part);
    // A word or two alone, such as "logs", says too little to be judged.
    if part.split_whitespace().count() < 2 && !part.contains('-') {
        return false;
    }
    matches!(
        proof_of(part, topic),
        Proof::LiveTest | Proof::Log | Proof::Screenshot | Proof::VisualTracking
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

/// What a goal means by "ESP", read from all of it, so one sentence can lean on another.
#[derive(Debug, Clone, Copy, Default)]
struct Topic {
    /// The goal is about an ESP drawn on screen.
    overlay: bool,
    /// The goal uses the letters for something else, such as a microcontroller.
    other: bool,
}

impl Topic {
    fn of(goal: &str) -> Self {
        let other = Words::plain(goal).has_any(&[
            "esp32",
            "esp8266",
            "esp 32",
            "esp 8266",
            "esp idf",
            "espressif",
            "microcontroller",
            "arduino",
            "platformio",
            "efi system partition",
            "ipsec",
            "email service provider",
        ]);
        let overlay = goal
            .lines()
            .flat_map(sentences)
            .flat_map(conditions)
            .any(|part| names_esp(&Words::plain(part), other));
        Self { overlay, other }
    }
}

/// Whether `words` ask for something about an ESP overlay, which only shows on screen.
fn names_esp(words: &Words, other: bool) -> bool {
    if other || !words.has_any(&["esp"]) {
        return false;
    }
    // The x86 register, the boot partition, a chip, and a mail service.
    if words.has_any(&[
        "esp register",
        "register esp",
        "registers",
        "mov esp",
        "sub esp",
        "ebp",
        "eax",
        "stack pointer",
        "stack frame",
        "calling convention",
        "partition",
        "efi",
        "uefi",
        "bootloader",
        "firmware",
        "gpio",
        "mqtt",
        "wifi",
        "email",
        "emails",
        "newsletter",
    ]) {
        return false;
    }
    has_visual_fault(words) || !shows_off_screen(words)
}

/// Whether `words` ask for work around a drawing that a command or a log does show, or
/// that leaves it alone.
fn shows_off_screen(words: &Words) -> bool {
    words.starts_any(&["do not", "dont", "never", "not", "no", "without", "leave"])
        || words.has_any(&[
            "unit test",
            "unit tests",
            "readme",
            "docs",
            "documentation",
            "changelog",
            "rename",
            "compile error",
            "compile errors",
            "build error",
            "build errors",
            "logs",
            "log file",
        ])
}

/// What an overlay is drawn on.
const TARGETS: [&str; 8] = [
    "player", "players", "enemy", "enemies", "entity", "entities", "npc", "npcs",
];

/// Whether `words` ask for something drawn on live targets without calling it an ESP, such
/// as "draw boxes around players".
fn projects_onto_targets(words: &Words) -> bool {
    words.has_any(&TARGETS)
        && words.has_any(&[
            "box", "boxes", "tracer", "tracers", "chams", "nametag", "nametags", "name tags",
            "skeletons",
        ])
        && words.has_any(&[
            "draw", "draws", "drawing", "project", "projected", "around", "over", "above", "on",
            "onto", "attach", "attached", "stick", "stuck", "follow", "track",
        ])
        // Boxes of a form or a page, not of a scene.
        && !words.has_any(&[
            "page", "form", "dialog", "text box", "search box", "list", "website",
        ])
        && !shows_off_screen(words)
}

/// Whether `text` asks for a drawing that keeps to live targets, in what it says or as a
/// bare "ESP" in a list of features.
fn needs_tracking(text: &str, topic: Topic) -> bool {
    tracks_live_targets(&Words::plain(text), topic)
        || (!topic.other
            && text.split([',', ';']).skip(1).any(|item| {
                let item = item.trim().trim_end_matches('.').to_ascii_lowercase();
                item.strip_prefix("and ").unwrap_or(&item).trim() == "esp"
            }))
}

/// Whether what `words` ask for holds only when a drawing keeps to live targets as they
/// and the camera move. The rest of what is visual, such as a menu, a toggle, or a color,
/// shows in one picture.
fn tracks_live_targets(words: &Words, topic: Topic) -> bool {
    let complains = is_visual_complaint(words, topic);
    if projects_onto_targets(words) {
        return true;
    }
    if !complains && !names_esp(words, topic.other) {
        return false;
    }
    let keeps_to = words.has_any(&[
        "attach",
        "attaches",
        "attached",
        "attaching",
        "follow",
        "follows",
        "followed",
        "following",
        "stick",
        "sticks",
        "sticking",
        "track",
        "tracks",
        "tracked",
        "tracking",
    ]);
    if complains && (keeps_to || words.has_any(&TARGETS)) {
        return true;
    }
    let interface = words.has_any(&[
        "menu",
        "toggle",
        "checkbox",
        "slider",
        "button",
        "dropdown",
        "dialog",
        "text box",
        "keybind",
        "hotkey",
        "tab",
        "page",
        "settings",
        "icon",
        "font",
        "color",
        "colors",
        "colour",
        "colours",
        "mockup",
        "screenshot",
        "screenshots",
    ]);
    // A color that changes with what can be seen is about the targets again.
    !interface || words.has_any(&["visible", "visibility"])
}

/// Whether `words` say that something stopped keeping up: frozen, stuck, or not attaching,
/// following, sticking, tracking, or moving.
fn has_visual_fault(words: &Words) -> bool {
    const NOT: [&str; 21] = [
        "not", "isnt", "arent", "wasnt", "wont", "doesnt", "dont", "didnt", "cant", "cannot",
        "never", "aint", "stop", "stops", "stopped", "fail", "fails", "failing", "failed",
        "longer", "without",
    ];
    const KEEPS_UP: [&str; 21] = [
        "attach",
        "attaches",
        "attached",
        "attaching",
        "follow",
        "follows",
        "followed",
        "following",
        "stick",
        "sticks",
        "sticking",
        "stuck",
        "track",
        "tracks",
        "tracked",
        "tracking",
        "move",
        "moves",
        "moved",
        "moving",
        "stay",
    ];
    if words.has_any(&["frozen", "freeze", "freezes", "freezing", "stuck"]) {
        return true;
    }
    let all: Vec<&str> = words.0.split_whitespace().collect();
    // Up to two words may stand between, as in "not even properly sticking".
    all.iter().enumerate().any(|(at, word)| {
        NOT.contains(word)
            && all[at + 1..]
                .iter()
                .take(3)
                .any(|next| KEEPS_UP.contains(next))
    })
}

/// Whether `words` complain about something drawn on screen that does not keep up.
fn is_visual_complaint(words: &Words, topic: Topic) -> bool {
    if !has_visual_fault(words) {
        return false;
    }
    if names_esp(words, topic.other) {
        return true;
    }
    // Attaching to a process and a machine that hangs are not about the picture.
    if words.has_any(&[
        "esp",
        "process",
        "debugger",
        "debug",
        "container",
        "docker",
        "vagrant",
        "linux",
        "ssh",
        "server",
        "vm",
        "ci",
        "git",
        "repo",
        "lockfile",
        "build",
    ]) {
        return false;
    }
    let drawn = words.has_any(&[
        "box",
        "boxes",
        "overlay",
        "overlays",
        "tracer",
        "tracers",
        "skeleton",
        "skeletons",
        "chams",
        "nametag",
        "nametags",
        "name tags",
        "healthbar",
        "healthbars",
        "health bar",
        "health bars",
    ]);
    let on_players = words.has_any(&["attach", "attached", "attaching", "stick", "sticking"])
        && words.has_any(&["player", "players", "enemy", "enemies"]);
    // "It still is not sticking", after a sentence that named the ESP.
    let leans_back = topic.overlay
        && (words.has_any(&["it", "its", "they", "theyre", "them"])
            || words.starts_any(&["not", "still", "wont", "doesnt", "isnt", "arent"]));
    drawn || on_players || leans_back
}

fn is_visual(text: &str, topic: Topic) -> bool {
    let words = Words::plain(text);
    names_esp(&words, topic.other)
        || is_visual_complaint(&words, topic)
        || projects_onto_targets(&words)
}

/// Whether a sentence that joins several things is mainly about what an ESP shows, even
/// when it opens with something else.
fn is_mainly_visual(sentence: &str, parts: &[&str], listed: &[&str], topic: Topic) -> bool {
    is_visual(parts[0], topic)
        || is_visual_complaint(&Words::plain(sentence), topic)
        || parts.iter().any(|part| {
            let words = Words::plain(part);
            names_esp(&words, topic.other)
                // A bare "ESP" in a list has no item of its own to carry the proof.
                && (!listed.contains(part)
                    || words.has_any(&[
                        "issue", "issues", "problem", "problems", "trouble", "bug", "bugs",
                        "bugged", "broken", "wrong", "fix", "working", "work", "works",
                    ]))
        })
}

fn proof_of(text: &str, topic: Topic) -> Proof {
    let words = Words::of(text);
    let visual = is_visual(text, topic);
    let complains = is_visual_complaint(&Words::plain(text), topic);
    let asks = text.trim_end().ends_with('?')
        && !words.starts_any(&["can you", "could you", "would you", "will you", "please"])
        // "My ESP is not sticking, can you fix it?" is work too.
        && !(complains
            && words.has_any(&["can you", "could you", "would you", "will you", "please"]));
    if asks
        || words.starts_any(&[
            "explain", "describe", "what", "why", "how", "who", "which", "tell", "answer",
            "discuss", "say",
        ])
        // A greeting or "when I move" can open a complaint.
        || (!visual && words.starts_any(&["when", "hi", "hello"]))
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
    // Before the live test, which a command can show: source that reads right does not
    // show that a box is on a player.
    if visual {
        return if needs_tracking(text, topic) {
            Proof::VisualTracking
        } else {
            Proof::Screenshot
        };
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

    /// The same with apostrophes dropped, so "isn't", "isn’t", and "isnt" are one word.
    fn plain(text: &str) -> Self {
        Self::of(&text.replace(['\'', '’'], ""))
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
    fn an_esp_complaint_needs_visual_tracking() {
        for goal in [
            "im having esp issues not attaching to players",
            "ESP still is not sticking",
            "boxes frozen",
            "the boxes aren't following players",
            "the boxes aren’t moving",
            "ESP won't track enemies in game",
            "esp stopped following players on the live server",
            "tracers no longer stick to players",
            "not attaching to players",
            "hi my esp is stuck",
            "When I move the ESP boxes freeze",
            "my esp isnt sticking, can you fix it?",
            "Can you fix the ESP?",
        ] {
            let all = derive_requirements(goal);
            assert_eq!(all[0].text, goal.trim_end_matches('.'));
            assert_eq!(all[0].proof, Proof::VisualTracking, "{all:#?}");
        }
        // The complaint as it was made, after a clause about something else.
        let bare = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
        let all = derive_requirements(bare);
        assert_eq!(all[0].text, bare);
        assert!(
            all.iter().all(|r| r.proof == Proof::VisualTracking),
            "{all:#?}"
        );
        let all = derive_requirements("im having esp issues not attaching to players");
        assert_eq!(all.len(), 1, "{all:#?}");
        assert_eq!(all[0].kind, RequirementKind::Deliverable);
    }

    #[test]
    fn drawing_on_live_targets_needs_visual_tracking() {
        for goal in [
            "Create an ESP",
            "add player ESP boxes",
            "Build an ESP overlay in game",
            "Register the ESP draw callback",
            "Build a menu with radar, ESP",
            "Color the ESP boxes by visibility",
            "Draw boxes around players",
            "Make the tracers stick to enemies, clean /W4",
        ] {
            let all = derive_requirements(goal);
            assert_eq!(all[0].proof, Proof::VisualTracking, "{all:#?}");
        }
    }

    #[test]
    fn what_one_picture_shows_still_needs_only_a_screenshot() {
        for goal in [
            "The menu matches the mockup",
            "Take a screenshot of the settings page",
            "Add an ESP toggle to the menu",
            "Change the ESP color to red",
            "The dialog box is stuck",
        ] {
            let all = derive_requirements(goal);
            assert_eq!(all[0].proof, Proof::Screenshot, "{all:#?}");
        }
        for goal in [
            "Add a text box for the player name on the form",
            "Write unit tests for the boxes drawn around players",
            "Do not draw boxes around players",
        ] {
            let all = derive_requirements(goal);
            assert_eq!(all[0].proof, Proof::Command, "{all:#?}");
        }
    }

    #[test]
    fn proofs_are_stored_by_name() {
        for proof in [
            Proof::Command,
            Proof::LiveTest,
            Proof::Log,
            Proof::Screenshot,
            Proof::VisualTracking,
            Proof::UserConfirmation,
        ] {
            let stored = serde_json::to_value(proof).unwrap();
            assert_eq!(stored, proof.as_str());
            assert_eq!(serde_json::from_value::<Proof>(stored).unwrap(), proof);
        }
        assert!(Proof::Screenshot.shown_in_pictures());
        assert!(Proof::VisualTracking.shown_in_pictures());
        assert!(!Proof::LiveTest.shown_in_pictures());
        assert_eq!(
            Proof::VisualTracking.describe(),
            "timed visual tracking evidence"
        );
    }

    #[test]
    fn a_mixed_goal_about_the_esp_keeps_the_other_proofs() {
        let all = derive_requirements(
            "im using the loader and my esp is not attaching to players, clean /W4, sv_allowcslua 0",
        );
        let proofs: Vec<Proof> = all.iter().map(|r| r.proof).collect();
        assert_eq!(
            proofs,
            [
                Proof::VisualTracking,
                Proof::VisualTracking,
                Proof::Command,
                Proof::LiveTest,
            ],
            "{all:#?}"
        );
        let all = derive_requirements("im on the new build and having esp issues");
        assert_eq!(all[0].proof, Proof::VisualTracking, "{all:#?}");

        // A later sentence leans on the one that named it, and only when it does.
        let all =
            derive_requirements("Fix the ESP. It is still not sticking. The CI job is stuck.");
        let proofs: Vec<Proof> = all.iter().map(|r| r.proof).collect();
        assert_eq!(
            proofs,
            [Proof::VisualTracking, Proof::VisualTracking, Proof::Command],
            "{all:#?}"
        );

        // Where the ESP is one more thing, its own item carries the screenshot.
        let all = derive_requirements("Fix the login page and add an ESP toggle");
        let proofs: Vec<Proof> = all.iter().map(|r| r.proof).collect();
        assert_eq!(proofs, [Proof::Command, Proof::Screenshot], "{all:#?}");
    }

    #[test]
    fn other_uses_of_the_esp_words_are_unchanged() {
        for goal in [
            "Restore the esp register before the call returns",
            "Fix the mov esp, ebp epilogue",
            "Build the ESP-IDF project",
            "Port the driver to ESP32. Fix the ESP reset code.",
            "Mount the ESP partition at /boot",
            "Add the email ESP webhook",
            "Fix the espresso timer",
            "Fix the ESP build errors",
            "Write unit tests for the ESP config parser",
            "Refactor the loader and do not touch the ESP code",
            "Do not change the ESP code",
            "Attach the debugger to the game process",
            "The overlay is not attaching to the process",
            "Follow the style guide",
            "Track the player count",
            "Install with a frozen lockfile",
            "git is not tracking the new file",
            "The upload is stuck",
            "It does not follow redirects",
            "Move the boxes into a grid",
            "Uncheck the checkboxes",
        ] {
            let all = derive_requirements(goal);
            assert!(all.iter().all(|r| r.proof == Proof::Command), "{all:#?}");
        }
        assert_eq!(
            proof_for("Why is the ESP not sticking?", "ESP"),
            Proof::UserConfirmation
        );
        assert_eq!(
            proof_for("Write the ESP target count to the log file", "ESP"),
            Proof::Log
        );
        assert_eq!(proof_for("Test it in game", "game"), Proof::LiveTest);
        assert_eq!(proof_for("hi", "hi"), Proof::UserConfirmation);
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
