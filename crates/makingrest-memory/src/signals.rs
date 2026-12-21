//! Capture signals, from docs/memory-v2.md (capture). Pure functions over text, so they
//! test without a run: the self admission detector, revert detection, corrections and
//! approval from the person, and the command pattern matcher behind `command_found`.
//!
//! The self admission detector reads only the model's own words. Tool output, web pages,
//! and files never reach it.

use crate::Topic;
use regex::Regex;
use std::sync::LazyLock;

/// Score of a bare lexicon match. From docs/memory-v2.md.
pub const ADMISSION_BASE: f64 = 0.5;
/// Added when something corroborates the admission: a revert in the next 3 steps or a
/// failing result right before. From docs/memory-v2.md.
pub const ADMISSION_CORROBORATED: f64 = 0.3;
/// Added when the same message states the correction. From docs/memory-v2.md.
pub const ADMISSION_CORRECTED: f64 = 0.2;
/// Below this an admission is kept only if the same key shows up again.
pub const ADMISSION_KEEP_AT: f64 = 0.6;
/// How many steps after an admission a revert still corroborates it.
pub const CORROBORATION_STEPS: u32 = 3;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("signal patterns are valid")
}

/// First person admissions. About 30 phrasings, case insensitive.
static ADMISSIONS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"\bI (was|am|'m) (wrong|mistaken|incorrect)\b",
        r"\bI was not right\b",
        r"\bmy (mistake|error|bad|fault|oversight)\b",
        r"\bI (made|introduced|caused) (a|an|the) (mistake|error|bug|typo|regression)\b",
        r"\bI (misread|misunderstood|misjudged|mistook|overlooked|misnamed|misspelled|misconfigured)\b",
        r"\bI forgot (to|that|about)\b",
        r"\bI missed (that|the)\b",
        r"\bI (shouldn't|should not) have\b",
        r"\bI should have (checked|read|looked|run|tested|used)\b",
        r"\bI (incorrectly|wrongly|mistakenly|accidentally|carelessly)\b",
        r"\b(that|this) (was|is) (wrong|incorrect|a mistake|my mistake|an error on my part)\b",
        r"\bI assumed\b.*\b(but|however|actually)\b",
        r"\blet me (revert|undo|roll back|rollback|fix my)\b",
        r"\bscratch that\b",
        r"\bI (got|had) (it|that|this|the( \w+){1,3}) wrong\b",
        r"\bI (broke|messed up|clobbered)\b",
        r"\bthat was (an? )?(oversight|blunder|slip)\b",
        r"\bmy (previous|earlier|last|first) (change|edit|approach|fix|attempt|assumption|answer) (was|is) (wrong|incorrect|broken|mistaken)\b",
        r"\bI (used|edited|changed|wrote|picked|chose|ran|called|opened|read|set) the wrong\b",
        r"\bmy apologies\b",
        r"\bsorry,? (I|my|that was)\b",
        r"\bI didn't (realize|notice|check|read)\b",
        r"\bI did not (realize|notice|check|read)\b",
        r"\bthat (didn't|did not) work because I\b",
        r"\bI was too (quick|hasty)\b",
        r"\bI jumped to\b",
        r"\bI confused\b",
        r"\bI mixed up\b",
        r"\bthat's on me\b",
        r"\bI owe a correction\b",
    ]
    .iter()
    .map(|p| re(&format!("(?i){p}")))
    .collect()
});

/// Only an admission when the previous step failed: "actually, the file is ...".
static ACTUALLY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bactually,? (the|it|that)\b"));

/// Sentences that only imagine a mistake, or report someone else's words.
static HYPOTHETICAL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(if I|if this|if that|if my|in case I|in case this|what if|unless I|whether I|even if|might be wrong|may be wrong|could be wrong|might have|may have|could have|would have|in case)\b|\b(the user|the person|you|they|he|she|someone|the docs?|the comment|the issue|the error|the log|the message|it) (said|says|wrote|writes|mentioned|claims|claimed|reported)\b",
    )
});

/// Phrases that introduce the corrected version in the same message.
static CORRECTION_CUE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(the correct \w+ is|the right \w+ is|it should be|it should have been|should be|instead|the real cause is|the real cause|the actual \w+ is|is actually|it's actually|it is actually)\b",
    )
});

/// A self admission found in the model's text.
#[derive(Debug, Clone, PartialEq)]
pub struct Admission {
    /// The admission sentence, as written.
    pub wrong: String,
    /// What the model says is right, if it said.
    pub correction: Option<String>,
    /// The score before corroboration: base, plus the correction bonus.
    pub score: f64,
}

/// Removes fenced code blocks and quoted lines, which are not the model's own claims.
fn strip_blocks(text: &str) -> String {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced || trimmed.starts_with('>') {
            continue;
        }
        out.push(line);
    }
    out.join("\n")
}

/// Replaces inline code and quoted strings with a neutral word, so "wrong" inside
/// `assert_eq!(x, "wrong")` or a quote of someone else does not count.
fn mask_quotes(sentence: &str) -> String {
    let mut out = String::with_capacity(sentence.len());
    let mut closing: Option<char> = None;
    for c in sentence.chars() {
        match closing {
            Some(end) if c == end => {
                closing = None;
                out.push_str("QUOTED");
            }
            Some(_) => {}
            None => match c {
                '`' => closing = Some('`'),
                '"' => closing = Some('"'),
                '\u{201c}' => closing = Some('\u{201d}'),
                _ => out.push(c),
            },
        }
    }
    out
}

/// Splits prose into sentences on `.`, `!`, `?` followed by a space, and on line breaks.
/// Inline code is kept whole, so `cargo test -p x.y` is not split.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_code = false;
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '`' {
            in_code = !in_code;
        }
        if c == '\n' && !in_code {
            if !current.trim().is_empty() {
                out.push(current.trim().to_string());
            }
            current.clear();
            continue;
        }
        current.push(c);
        let ends = matches!(c, '.' | '!' | '?')
            && !in_code
            && chars.get(i + 1).is_none_or(|n| n.is_whitespace());
        if ends {
            out.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

fn trim_clause(text: &str) -> Option<String> {
    let clause = text
        .trim()
        .trim_start_matches([',', ';', ':', '-'])
        .trim()
        .trim_end_matches(['.', '!'])
        .trim();
    (clause.chars().filter(|c| c.is_alphanumeric()).count() >= 3).then(|| clause.to_string())
}

/// Finds the self admissions in one model message. `previous_failed` says whether the
/// step before had a failing result, which is the only case where "actually, the ..."
/// counts. The returned score has no corroboration yet; the caller adds it.
pub fn find_admissions(text: &str, previous_failed: bool) -> Vec<Admission> {
    let prose = strip_blocks(text);
    let all = sentences(&prose);
    let mut found = Vec::new();
    for (i, sentence) in all.iter().enumerate() {
        if sentence.trim_end().ends_with('?') {
            continue;
        }
        let masked = mask_quotes(sentence);
        if HYPOTHETICAL.is_match(&masked) {
            continue;
        }
        let hit = ADMISSIONS
            .iter()
            .filter_map(|r| r.find(&masked))
            .min_by_key(|m| m.start())
            .map(|m| m.end())
            .or_else(|| {
                previous_failed
                    .then(|| ACTUALLY.find(&masked).map(|m| m.start()))
                    .flatten()
            });
        let Some(end) = hit else {
            continue;
        };
        // The correction: what follows a cue in this sentence or the next one, else the
        // clause after the admission, else the next sentence.
        let from_cue = |text: &str| -> Option<String> {
            let masked = mask_quotes(text);
            let cue = CORRECTION_CUE.find(&masked)?;
            let cue_text = masked[cue.start()..cue.end()].to_lowercase();
            let at = text.to_lowercase().find(&cue_text)?;
            trim_clause(text.get(at..)?)
        };
        let next = all.get(i + 1).filter(|n| !n.trim_end().ends_with('?'));
        let cued = from_cue(sentence).or_else(|| next.and_then(|n| from_cue(n)));
        let corrected = cued.is_some();
        let correction = cued.or_else(|| {
            // Masking only changes text inside quotes, so when nothing before the match
            // was quoted the match ends at the same place in the original sentence.
            let same_prefix = masked
                .get(..end)
                .is_some_and(|m| sentence.get(..end) == Some(m));
            same_prefix
                .then(|| sentence.get(end..))
                .flatten()
                .and_then(|tail| tail.find([',', ';', ':']).map(|p| &tail[p + 1..]))
                .and_then(trim_clause)
                .or_else(|| next.and_then(|n| trim_clause(n)))
        });
        let score = ADMISSION_BASE + if corrected { ADMISSION_CORRECTED } else { 0.0 };
        found.push(Admission {
            wrong: sentence.clone(),
            correction,
            score,
        });
    }
    found
}

/// True for a shell command that undoes work with git.
pub fn is_git_revert(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut i = 0;
    if words.first() != Some(&"git") {
        return false;
    }
    i += 1;
    // Skip global options such as `-C path` or `-c key=value`.
    while let Some(w) = words.get(i) {
        if *w == "-C" || *w == "-c" {
            i += 2;
        } else if w.starts_with('-') {
            i += 1;
        } else {
            break;
        }
    }
    matches!(
        words.get(i).copied(),
        Some("checkout" | "restore" | "reset" | "revert")
    )
}

/// True when an `edit_file` puts back text that an earlier edit of the same file took
/// out: `earlier` holds the (old text, new text) pairs seen for that path in this run.
pub fn is_undoing_edit(earlier: &[(String, String)], old_text: &str, new_text: &str) -> bool {
    earlier
        .iter()
        .any(|(was_old, was_new)| was_old == new_text && was_new == old_text)
}

/// A correction from the person, found in a message they typed into the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correction {
    /// Explicit "remember", "always", or "from now on": a preference that holds
    /// everywhere. Otherwise a lesson for this project.
    pub global_preference: bool,
    /// The message, cut to its first sentences.
    pub text: String,
}

static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(^\s*no\b[,.!]?|\b(don't|do not|stop|never|wrong|not what I|I (told|said|asked) you)\b|\buse \S+ (not|instead of|rather than) \S+|\balways\b|\bfrom now on\b|\bremember (that|to)\b|\bplease (don't|do not|stop|use|keep)\b)",
    )
});
static GLOBAL_PREFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(remember (that|to)|always|from now on|every time|in (the )?future|never again)\b")
});

/// Finds a correction in a message from the person. Questions are not corrections.
pub fn detect_correction(message: &str) -> Option<Correction> {
    let text = message.trim();
    if text.is_empty() || text.ends_with('?') {
        return None;
    }
    let masked = mask_quotes(text);
    if !CORRECTION.is_match(&masked) {
        return None;
    }
    let short: String = sentences(text)
        .into_iter()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    Some(Correction {
        global_preference: GLOBAL_PREFERENCE.is_match(&masked),
        text: short,
    })
}

static APPROVAL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^\s*(perfect|great|excellent|nice|good job|well done|exactly|yes)\b|\b(that works|that worked|this works|works now|looks good|keep doing (that|this)|exactly right|spot on)\b",
    )
});

/// True when the person approves of what the run just did, such as "perfect" or "that
/// works". A message that also corrects something is not an approval.
pub fn is_approval(message: &str) -> bool {
    let text = message.trim();
    !text.ends_with('?') && APPROVAL.is_match(text) && detect_correction(text).is_none()
}

/// The slot and topic a successful workbench helper command fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CheatCommandSlot {
    pub slot: &'static str,
    pub topic: Topic,
}

/// The slot a successful `makingrest-wb` shell command fills, accepting the environment
/// variables and quoted helper paths the workbench guidance uses.
pub fn cheat_command_slot(command: &str) -> Option<CheatCommandSlot> {
    let mut rest = command.trim();
    if let Some(after) = rest.strip_prefix('&') {
        rest = after.trim_start();
    }
    let (program, after) = first_shell_token(rest);
    let program = program.trim_matches(['"', '\'']).to_ascii_lowercase();
    let is_helper = program == "$env:makingrest_wb"
        || program == "%makingrest_wb%"
        || program
            .rsplit(['\\', '/'])
            .next()
            .is_some_and(|name| name == "makingrest-wb" || name == "makingrest-wb.exe");
    if !is_helper {
        return None;
    }
    let (sub, _) = first_shell_token(after.trim_start());
    let sub = sub.trim_matches(['"', '\'']).to_ascii_lowercase();
    let (slot, topic) = match sub.as_str() {
        "build" => ("wb.build", Topic::Recipe),
        "launch" => ("wb.launch", Topic::Recipe),
        "verify" => ("wb.verify", Topic::Recipe),
        "menu" => ("wb.menu", Topic::Recipe),
        "ce" => ("wb.ce", Topic::Tooling),
        "mem" => ("wb.mem", Topic::Tooling),
        "static" => ("wb.static", Topic::Tooling),
        "dump" => ("wb.dump", Topic::Tooling),
        "goal" => ("wb.goal", Topic::Tooling),
        "db" => ("wb.db", Topic::Tooling),
        "session" => ("wb.session", Topic::Tooling),
        _ => return None,
    };
    Some(CheatCommandSlot { slot, topic })
}

/// Splits off the first shell token, respecting single and double quotes.
fn first_shell_token(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    let mut chars = text.char_indices();
    let Some((_, first)) = chars.next() else {
        return ("", "");
    };
    if first == '"' || first == '\'' {
        for (at, c) in chars {
            if c == first {
                return (&text[..=at], &text[at + c.len_utf8()..]);
            }
        }
        return (text, "");
    }
    for (at, c) in chars {
        if c.is_whitespace() {
            return (&text[..at], &text[at..]);
        }
    }
    (text, "")
}

/// The slot a successful shell command fills, such as `cmd.test` for `cargo test`.
pub fn command_slot(command: &str) -> Option<&'static str> {
    let c = command.trim();
    let words: Vec<&str> = c.split_whitespace().collect();
    let first = *words.first()?;
    let second = words.get(1).copied().unwrap_or("");
    let third = words.get(2).copied().unwrap_or("");
    let script = |name: &str| -> Option<&'static str> {
        match name {
            "build" | "compile" => Some("cmd.build"),
            "test" | "tests" | "check" => Some("cmd.test"),
            "lint" => Some("cmd.lint"),
            "fmt" | "format" | "prettier" => Some("cmd.fmt"),
            "dev" | "start" | "serve" | "run" => Some("cmd.run"),
            _ => None,
        }
    };
    match first {
        "cargo" => match second {
            "build" => Some("cmd.build"),
            "test" | "nextest" => Some("cmd.test"),
            "clippy" => Some("cmd.lint"),
            "fmt" => Some("cmd.fmt"),
            "run" => Some("cmd.run"),
            _ => None,
        },
        "npm" | "pnpm" | "yarn" | "bun" => match second {
            "test" | "t" => Some("cmd.test"),
            "start" => Some("cmd.run"),
            "run" => script(third),
            other => script(other),
        },
        "pytest" | "tox" | "jest" | "vitest" => Some("cmd.test"),
        "python" | "python3" | "py" if second == "-m" => match third {
            "pytest" | "unittest" => Some("cmd.test"),
            "black" => Some("cmd.fmt"),
            "ruff" | "flake8" | "pylint" | "mypy" => Some("cmd.lint"),
            _ => None,
        },
        "go" => match second {
            "build" => Some("cmd.build"),
            "test" => Some("cmd.test"),
            "vet" => Some("cmd.lint"),
            "fmt" => Some("cmd.fmt"),
            "run" => Some("cmd.run"),
            _ => None,
        },
        "make" | "just" => script(second),
        "dotnet" => match second {
            "build" => Some("cmd.build"),
            "test" => Some("cmd.test"),
            "format" => Some("cmd.fmt"),
            "run" => Some("cmd.run"),
            _ => None,
        },
        "gradle" | "./gradlew" | "gradlew" | "mvn" => match second {
            "build" | "assemble" | "package" | "compile" => Some("cmd.build"),
            "test" => Some("cmd.test"),
            _ => None,
        },
        "ruff" | "eslint" | "flake8" | "pylint" | "golangci-lint" | "clippy" => Some("cmd.lint"),
        "black" | "prettier" | "gofmt" | "rustfmt" => Some("cmd.fmt"),
        "tsc" => Some("cmd.build"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_admission_with_a_correction_after_a_comma() {
        let found = find_admissions("I was wrong, the config key is `max_steps`.", false);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].correction.as_deref(),
            Some("the config key is `max_steps`")
        );
        assert_eq!(found[0].score, ADMISSION_BASE);
    }

    #[test]
    fn a_correction_cue_adds_to_the_score() {
        let found = find_admissions(
            "My mistake. The correct flag is --workspace, not --all.",
            false,
        );
        assert_eq!(found.len(), 1);
        assert!((found[0].score - 0.7).abs() < 1e-9);
        assert_eq!(
            found[0].correction.as_deref(),
            Some("The correct flag is --workspace, not --all")
        );
        let found = find_admissions("I misread the log; it should be port 8080.", false);
        assert_eq!(
            found[0].correction.as_deref(),
            Some("it should be port 8080")
        );
    }

    #[test]
    fn code_quotes_questions_and_hypotheticals_are_skipped() {
        let text = "```\nassert_eq!(x, \"I was wrong\");\n```\n> I was wrong about the port\nThe user said \"my mistake\" earlier. What if I was wrong? If I made a mistake we will see it.";
        assert!(find_admissions(text, true).is_empty());
    }

    #[test]
    fn actually_counts_only_after_a_failure() {
        assert!(find_admissions("Actually, the file lives in src.", false).is_empty());
        assert_eq!(
            find_admissions("Actually, the file lives in src.", true).len(),
            1
        );
    }

    #[test]
    fn reverts_and_undone_edits_are_seen() {
        assert!(is_git_revert("git checkout -- src/lib.rs"));
        assert!(is_git_revert("git -C crates/x restore ."));
        assert!(is_git_revert("git reset --hard HEAD~1"));
        assert!(!is_git_revert("git status"));
        assert!(!is_git_revert("echo git checkout"));
        let earlier = vec![("a = 1".to_string(), "a = 2".to_string())];
        assert!(is_undoing_edit(&earlier, "a = 2", "a = 1"));
        assert!(!is_undoing_edit(&earlier, "a = 2", "a = 3"));
    }

    #[test]
    fn corrections_and_approvals_from_the_person() {
        let c = detect_correction("No, use pnpm instead of npm in this repo.").unwrap();
        assert!(!c.global_preference);
        let c = detect_correction("From now on, always write plain commit messages.").unwrap();
        assert!(c.global_preference);
        assert!(detect_correction("Can you also add a test?").is_none());
        assert!(detect_correction("Thanks, carry on.").is_none());
        assert!(is_approval("Perfect, that works."));
        assert!(!is_approval("That works but don't touch the README."));
        assert!(!is_approval("Is that working?"));
    }

    #[test]
    fn commands_fill_slots() {
        assert_eq!(command_slot("cargo test --workspace"), Some("cmd.test"));
        assert_eq!(command_slot("pnpm run lint"), Some("cmd.lint"));
        assert_eq!(command_slot("npm run build"), Some("cmd.build"));
        assert_eq!(command_slot("python -m pytest -q"), Some("cmd.test"));
        assert_eq!(command_slot("make fmt"), Some("cmd.fmt"));
        assert_eq!(command_slot("go vet ./..."), Some("cmd.lint"));
        assert_eq!(command_slot("ls -la"), None);
        assert_eq!(command_slot("cargo add serde"), None);
    }

    #[test]
    fn workbench_helper_commands_fill_recipe_and_tooling_slots() {
        let slot = |cmd: &str| cheat_command_slot(cmd).map(|s| (s.slot, s.topic));
        assert_eq!(
            slot("$env:MAKINGREST_WB build --mode external"),
            Some(("wb.build", Topic::Recipe))
        );
        assert_eq!(
            slot("& \"C:\\Tools\\makingrest-wb.exe\" launch --pid 42"),
            Some(("wb.launch", Topic::Recipe))
        );
        assert_eq!(
            slot("%MAKINGREST_WB% verify"),
            Some(("wb.verify", Topic::Recipe))
        );
        assert_eq!(
            slot("'C:/bin/makingrest-wb' menu --template default"),
            Some(("wb.menu", Topic::Recipe))
        );
        assert_eq!(
            slot("makingrest-wb db find --query hp"),
            Some(("wb.db", Topic::Tooling))
        );
        assert_eq!(
            slot("$env:MAKINGREST_WB session init"),
            Some(("wb.session", Topic::Tooling))
        );
        assert_eq!(slot("cargo test"), None);
        assert_eq!(slot("makingrest-wb unknown"), None);
    }
}
