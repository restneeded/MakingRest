//! What is known about the current build of every module of every game. The app and the CLI
//! both count and list from here, so their numbers agree.

use crate::{MemoryError, TargetFact, TargetMemory};

/// Most facts to confirm a review lists at once.
pub const REVIEW_FACTS: usize = 40;

/// The facts that hold now, over all games. A build that several games share is here once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CurrentFacts {
    /// Current builds, one for each module and architecture of a game.
    pub targets: usize,
    /// Their facts by the rules of the game brief: none that is refuted, stale, or outranked.
    /// Of facts that conflict, the one the brief shows is here.
    pub facts: Vec<TargetFact>,
    /// How many facts are stale or about a build that is current in no game. Refuted and
    /// outranked ones do not count here either.
    pub stale: usize,
}

/// The facts nobody confirmed yet: the first `REVIEW_FACTS` of them, and how many there are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactsToConfirm {
    pub shown: Vec<TargetFact>,
    pub total: usize,
}

impl CurrentFacts {
    pub fn confirmed(&self) -> usize {
        self.facts
            .iter()
            .filter(|fact| fact.status == "confirmed")
            .count()
    }

    /// The offsets, signatures, and other structured facts that are only observed or
    /// inferred, by kind and key.
    pub fn to_confirm(&self) -> FactsToConfirm {
        let mut facts: Vec<&TargetFact> = self
            .facts
            .iter()
            .filter(|fact| fact.status != "confirmed" && fact.is_structured())
            .collect();
        facts.sort_by_key(|fact| (&fact.kind, &fact.key, &fact.source_id));
        FactsToConfirm {
            total: facts.len(),
            shown: facts.into_iter().take(REVIEW_FACTS).cloned().collect(),
        }
    }
}

impl FactsToConfirm {
    /// Says that the list was cut and how many facts it leaves out, when it was.
    pub fn cutoff_label(&self) -> Option<String> {
        let shown = self.shown.len();
        (shown < self.total).then(|| {
            format!(
                "Review list limited: {shown} of {} shown, {} remaining.",
                self.total,
                self.total - shown
            )
        })
    }
}

impl TargetMemory<'_> {
    /// Reads the current facts of all games.
    pub fn current_facts(&self) -> Result<CurrentFacts, MemoryError> {
        let mut current = CurrentFacts::default();
        for hash in self.store().all_game_target_hashes()? {
            let held = self.store().game_targets_for_hash(&hash)?;
            let is_current = held.is_some_and(|(_, is_current)| is_current);
            current.targets += usize::from(is_current);
            for fact in self.facts_for_target(&hash)? {
                if fact.outranked || fact.status == "refuted" {
                    continue;
                }
                if fact.stale || !is_current {
                    current.stale += 1;
                } else {
                    current.facts.push(fact);
                }
            }
        }
        Ok(current)
    }
}
