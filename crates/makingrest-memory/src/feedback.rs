//! Whether memory's advice helped, measured rather than assumed.
//!
//! A briefing is shown, the action runs, and the outcome comes back. That is a natural
//! experiment, and this module records it: for every record that was shown, what it said,
//! what the action then did, and whether the run got closer to the goal. Over a run, and
//! over runs, that turns "memory has 40 records" into "the 6 records that have actually
//! moved a check from failing to passing", and it is what lets a run prefer advice with a
//! track record over advice that has only ever been shown.
//!
//! The score is deliberately simple and computed from outcomes only:
//!
//! * a record that was shown and whose advice the action followed, and the action then
//!   worked, counts as a help;
//! * a record that was shown and the action then failed, counts against it;
//! * a record that was shown and the action did something else counts as neither.
//!
//! It is stored with the record, so it survives a restart, and it is separate from
//! confidence: confidence says "this note is true", the score says "showing this note
//! has helped".

use crate::{MemoryRecord, RecordId};
use serde::{Deserialize, Serialize};
use std::fmt;

/// What a record's advice did for the runs that were shown it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feedback {
    /// Times the record was shown before an action.
    pub shown: u32,
    /// Times it was shown, the advice was followed, and the action then worked.
    pub helped: u32,
    /// Times it was shown and the action then failed anyway.
    pub misled: u32,
}

impl Feedback {
    /// Records that the advice was shown and the action it was about worked.
    pub fn helped(&mut self) {
        self.shown += 1;
        self.helped += 1;
    }

    /// Records that the advice was shown and the action it was about failed.
    pub fn misled(&mut self) {
        self.shown += 1;
        self.misled += 1;
    }

    /// Records that the advice was shown and the result said nothing either way.
    pub fn neutral(&mut self) {
        self.shown += 1;
    }

    /// How often showing this record has helped, from 0.0 to 1.0, or None when it has
    /// not been shown enough to say.
    pub fn rate(&self) -> Option<f64> {
        let judged = self.helped + self.misled;
        (judged >= 2).then(|| f64::from(self.helped) / f64::from(judged))
    }

    /// A weight for ranking: records that have helped rank above records that have not
    /// been tried, which rank above records that have misled.
    pub fn weight(&self) -> f64 {
        match self.rate() {
            Some(rate) => 0.25 + 0.75 * rate,
            None => 0.5,
        }
    }
}

impl fmt::Display for Feedback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.shown == 0 {
            return f.write_str("never shown");
        }
        write!(
            f,
            "shown {}, helped {}, misled {}",
            self.shown, self.helped, self.misled
        )
    }
}

/// Feedback for the records in a briefing, by record id.
pub type FeedbackMap = std::collections::BTreeMap<u64, Feedback>;

/// Folds the feedback from one action into a map. `followed` says whether the action was
/// one the briefing's advice pointed at, which is what makes "helped" mean something: a
/// record that was shown while the model did something else has not been tested.
pub fn apply(map: &mut FeedbackMap, records: &[RecordId], followed: bool, succeeded: bool) {
    for id in records {
        let entry = map.entry(id.0).or_default();
        match (followed, succeeded) {
            (true, true) => entry.helped(),
            (true, false) => entry.misled(),
            _ => entry.neutral(),
        }
    }
}

/// The part of a record's text that names the action it is about, when there is one. Used
/// to decide whether an action followed a record's advice.
pub fn advice_matches(record: &MemoryRecord, description: &str) -> bool {
    let needle = description.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let haystack = format!(
        "{} {} {}",
        record.body.context.to_lowercase(),
        record.body.note.to_lowercase(),
        record
            .body
            .attempted_fix
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
    );
    // A record whose context or attempted fix names this exact action is advice about it.
    haystack.contains(&needle) || needle.contains(&record.body.context.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_that_has_helped_twice_outranks_one_that_has_not_been_tried() {
        let mut good = Feedback::default();
        good.helped();
        good.helped();
        assert_eq!(good.rate(), Some(1.0));
        assert!(good.weight() > Feedback::default().weight());
        let mut bad = Feedback::default();
        bad.misled();
        bad.misled();
        assert_eq!(bad.rate(), Some(0.0));
        assert!(bad.weight() < Feedback::default().weight());
        // One judgement is not enough to call it either way.
        let mut once = Feedback::default();
        once.helped();
        assert_eq!(once.rate(), None);
        assert_eq!(once.weight(), 0.5);
    }

    #[test]
    fn feedback_only_counts_when_the_advice_was_followed() {
        let mut map = FeedbackMap::new();
        let ids = [RecordId(1), RecordId(2)];
        apply(&mut map, &ids, false, true);
        assert_eq!(map[&1].shown, 1);
        assert_eq!(map[&1].helped, 0);
        assert_eq!(map[&1].misled, 0);
        apply(&mut map, &ids[..1], true, true);
        apply(&mut map, &ids[..1], true, false);
        assert_eq!(map[&1].helped, 1);
        assert_eq!(map[&1].misled, 1);
        assert_eq!(map[&1].shown, 3);
        assert_eq!(
            map[&2].shown, 1,
            "the second record was not in the last two"
        );
    }

    #[test]
    fn feedback_round_trips_through_json() {
        let mut f = Feedback::default();
        f.helped();
        f.misled();
        f.neutral();
        let text = serde_json::to_string(&f).unwrap();
        assert_eq!(serde_json::from_str::<Feedback>(&text).unwrap(), f);
        assert!(f.to_string().contains("helped 1"));
        assert_eq!(Feedback::default().to_string(), "never shown");
    }
}
