//! A probe that plays a script, for tests and for trying the reducer without a target.

use super::{NativeHit, NativeProbe, NativeWatchPlan, ProbePoll};
use makingrest_wbcore::{TypedFailure, WbResult};
use std::collections::VecDeque;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntheticStep {
    Hit(Box<NativeHit>),
    /// So many hits are lost before they can be handed over.
    Lose(u64),
    Exit(u32),
    Fail(TypedFailure),
}

/// Plays its steps one per poll, and is idle after the last.
#[derive(Debug, Default)]
pub struct SyntheticProbe {
    steps: VecDeque<SyntheticStep>,
    refusal: Option<TypedFailure>,
    detach_failure: Option<TypedFailure>,
    lost_on_detach: u64,
    attached: bool,
    detaches: usize,
    dropped: u64,
}

impl SyntheticProbe {
    pub fn new(steps: impl IntoIterator<Item = SyntheticStep>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            ..Self::default()
        }
    }

    /// A probe that cannot attach.
    pub fn refusing(failure: TypedFailure) -> Self {
        Self {
            refusal: Some(failure),
            ..Self::default()
        }
    }

    /// Detaching reports this failure.
    pub fn failing_detach(mut self, failure: TypedFailure) -> Self {
        self.detach_failure = Some(failure);
        self
    }

    /// So many hits still come in while detaching.
    pub fn losing_on_detach(mut self, hits: u64) -> Self {
        self.lost_on_detach = hits;
        self
    }

    pub fn is_attached(&self) -> bool {
        self.attached
    }

    /// How often it was taken out of the target.
    pub fn detaches(&self) -> usize {
        self.detaches
    }
}

impl NativeProbe for SyntheticProbe {
    fn kind(&self) -> &'static str {
        "synthetic"
    }

    fn attach(&mut self, _plan: &NativeWatchPlan) -> WbResult<()> {
        if let Some(failure) = &self.refusal {
            return Err(failure.clone());
        }
        self.attached = true;
        Ok(())
    }

    fn poll(&mut self, wait: Duration) -> WbResult<ProbePoll> {
        match self.steps.pop_front() {
            Some(SyntheticStep::Hit(hit)) => Ok(ProbePoll::Hit(hit)),
            Some(SyntheticStep::Lose(hits)) => {
                self.dropped += hits;
                Ok(ProbePoll::Idle)
            }
            Some(SyntheticStep::Exit(code)) => Ok(ProbePoll::Exited(code)),
            Some(SyntheticStep::Fail(failure)) => Err(failure),
            None => {
                std::thread::sleep(wait);
                Ok(ProbePoll::Idle)
            }
        }
    }

    fn detach(&mut self) -> WbResult<()> {
        if !std::mem::take(&mut self.attached) {
            return Ok(());
        }
        self.detaches += 1;
        self.dropped += self.lost_on_detach;
        self.detach_failure.clone().map_or(Ok(()), Err)
    }

    fn dropped(&self) -> u64 {
        self.dropped
    }
}
