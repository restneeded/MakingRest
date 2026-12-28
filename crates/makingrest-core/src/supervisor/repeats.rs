//! Telling whether a handoff repeats ones that already failed.

use super::bare_task;
use crate::delegate::Delegation;
use crate::parallel;

/// A handoff this close in words to one that failed is refused once, and for good after
/// its one retry failed too.
const REPEAT_JACCARD: f64 = 0.8;

/// The failed handoffs a new one repeats.
pub(super) struct RepeatedFailure<'a> {
    /// The latest of them.
    pub(super) last: &'a Delegation,
    pub(super) failures: usize,
    /// The planner was warned about one of them and a later one failed as well.
    pub(super) retried: bool,
}

/// Whether an executor run ended without doing its task. One the person stopped, or that
/// never started, says nothing about the task.
pub(super) fn handoff_failed(d: &Delegation) -> bool {
    d.outcome
        .as_deref()
        .is_some_and(|o| !matches!(o, "verified" | "finished" | "stopped" | "not_run"))
}

/// The failures a handoff of `task` owning `owns` repeats, or `None` when it may be handed
/// out: nothing like it failed, or it is the one retry allowed after the warning. `warned`
/// holds the numbers of the handoffs a near copy was already refused against.
pub(super) fn repeated_failure<'a>(
    delegations: &'a [Delegation],
    warned: &[u32],
    task: &str,
    owns: &[String],
) -> Option<RepeatedFailure<'a>> {
    let failed: Vec<&Delegation> = delegations.iter().filter(|d| handoff_failed(d)).collect();
    let near: Vec<&Delegation> = failed
        .iter()
        .copied()
        .filter(|d| same_handoff((&d.task, &d.owns), (task, owns)))
        .collect();
    let last = *near.last()?;
    // With what those repeated in turn, so a task reworded a little each time does not
    // drift away from its first failure.
    let group: Vec<&Delegation> = failed
        .iter()
        .copied()
        .filter(|d| {
            near.iter()
                .any(|n| same_handoff((&n.task, &n.owns), (&d.task, &d.owns)))
        })
        .collect();
    let first_warned = group
        .iter()
        .map(|d| d.number)
        .filter(|n| warned.contains(n))
        .min();
    let retried = first_warned.is_some_and(|w| group.iter().any(|d| d.number > w));
    if !retried && warned.contains(&last.number) {
        return None;
    }
    Some(RepeatedFailure {
        last: if retried { group.last()? } else { last },
        failures: group.len(),
        retried,
    })
}

/// Whether two handoffs, each a task and what it owns, are nearly the same one. The same
/// words for files that do not touch are different work, as side by side tasks often are.
pub(super) fn same_handoff((a, a_owns): (&str, &[String]), (b, b_owns): (&str, &[String])) -> bool {
    let keys = |owns: &[String]| -> Option<Vec<String>> {
        owns.iter().map(|p| parallel::claim_key(p)).collect()
    };
    let apart = !a_owns.is_empty()
        && !b_owns.is_empty()
        && keys(a_owns).zip(keys(b_owns)).is_some_and(|(a, b)| {
            !a.iter()
                .any(|a| b.iter().any(|b| parallel::claims_overlap(a, b)))
        });
    !apart && same_task(a, b)
}

/// Whether two tasks ask for nearly the same thing: close in words, and about the same
/// paths and numbers, which the word comparison leaves out. Which attempt a task says it
/// is does not count.
pub(super) fn same_task(a: &str, b: &str) -> bool {
    let (a, b) = (
        without_attempt_numbers(asked_task(a)),
        without_attempt_numbers(asked_task(b)),
    );
    makingrest_memory::token_jaccard(&a, &b) >= REPEAT_JACCARD
        && task_specifics(&a) == task_specifics(&b)
}

/// `bare_task`, also without what the runtime adds to a handoff that comes with no
/// briefing or owns no files.
fn asked_task(task: &str) -> &str {
    let task = bare_task(task);
    let cut = [
        "\n\nYou own no files.",
        "\n\nThis handoff only reports:",
        "\n\nRead these first, all in one reply",
        "\n\nKeep this plan marked as you work",
    ]
    .iter()
    .filter_map(|m| task.find(m))
    .min()
    .unwrap_or(task.len());
    &task[..cut]
}

/// `task` without the words that only say which attempt it is, such as "Attempt 3:",
/// "(retry 2 of 5)" or "third attempt". A number that counts something stays, as in
/// "retry 3 times".
fn without_attempt_numbers(task: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in task.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let start = out.len();
        let mut i = 0;
        while i < words.len() {
            let before = out[start..].last().map(|w| word_core(w));
            match attempt_label(&words[i..], before.as_deref()) {
                0 => {
                    out.push(words[i]);
                    i += 1;
                }
                n => {
                    // "Retry attempt 3" is one label.
                    if before.as_deref() == Some("retry") {
                        out.pop();
                    }
                    i += n;
                }
            }
        }
    }
    out.join(" ")
}

/// How many of `words`, from the first, are a label that says which attempt this is; 0
/// when they do not start with one. `before` is the word ahead of them on the line.
fn attempt_label(words: &[&str], before: Option<&str>) -> usize {
    let core = |i: usize| words.get(i).map(|w| word_core(w)).unwrap_or_default();
    // Whether the label can end after word `i`: at the end of the line, at punctuation, or
    // before a word that leads on to the work. Otherwise the number counts what follows.
    let ends = |i: usize| {
        words[i].ends_with(|c: char| !c.is_alphanumeric() && c != '%')
            || words
                .get(i + 1)
                .is_none_or(|w| !w.starts_with(|c: char| c.is_alphanumeric() || "`'\"".contains(c)))
            || matches!(
                core(i + 1).as_str(),
                "to" | "at" | "on" | "for" | "in" | "with" | "after" | "since" | "because"
            )
    };
    let first = core(0);
    if is_ordinal(&first) {
        let named = matches!(core(1).as_str(), "attempt" | "retry" | "try");
        return if named && ends(1) { 2 } else { 0 };
    }
    let digits = |t: &str| !t.is_empty() && t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit());
    let number = |t: &str| {
        const WORDS: [&str; 10] = [
            "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        ];
        digits(t)
            || WORDS.contains(&t)
            || t.split_once('/')
                .is_some_and(|(n, of)| digits(n) && digits(of))
    };
    let joined = ["attempt", "retry"].iter().any(|m| {
        first
            .strip_prefix(m)
            .is_some_and(|rest| digits(rest.trim_start_matches(['-', '_', '#'])))
    });
    let at = if joined {
        0
    } else {
        let attempt = first == "attempt";
        // "retry: 3" is more likely a setting than a label, and so is "max retry 3".
        if !(attempt || first == "retry")
            || words[0].ends_with(|c: char| !c.is_alphanumeric() && !(attempt && c == ':'))
            || matches!(before, Some("max" | "maximum" | "set"))
        {
            return 0;
        }
        let at = match core(1).as_str() {
            "" | "no" | "number" | "nr" => 2,
            _ => 1,
        };
        if !number(&core(at)) {
            return 0;
        }
        at
    };
    if core(at + 1) == "of" && digits(&core(at + 2)) {
        return at + 3;
    }
    if core(at + 1) == "out" && core(at + 2) == "of" && digits(&core(at + 3)) {
        return at + 4;
    }
    // "Attempt 3 create it" at the start, but not "Attempt 3 connections".
    let opens = first == "attempt" && before.is_none() && !core(at + 1).ends_with('s');
    if joined || opens || ends(at) {
        at + 1
    } else {
        0
    }
}

/// "first" to "tenth", or a number like "3rd".
fn is_ordinal(word: &str) -> bool {
    const WORDS: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    WORDS.contains(&word)
        || ["st", "nd", "rd", "th"].iter().any(|end| {
            word.strip_suffix(end)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// A word in lower case without the punctuation around it.
fn word_core(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// The paths and numbers a task names.
fn task_specifics(task: &str) -> std::collections::BTreeSet<String> {
    task.split_whitespace()
        .map(|t| word_core(t).replace('\\', "/"))
        .filter(|t| t.contains('/') || t.contains(|c: char| c.is_ascii_digit()))
        .collect()
}
