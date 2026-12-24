//! What is known about the current build of every module of every game, for the counts of
//! `makingrest memory stats`. A fact's status says how well it is known. None waits for a
//! person: the brief and the search use a fact from the moment it is recorded.

use crate::{MemoryError, TargetFact, TargetMemory};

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

impl CurrentFacts {
    pub fn confirmed(&self) -> usize {
        self.facts
            .iter()
            .filter(|fact| fact.status == "confirmed")
            .count()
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
