//! Samples one managed object several times and reports what changed from one sample to the next.
//! Samples are only compared within one lifetime of the object, never with what replaced it.

use crate::managed_snapshot::{
    MAX_MANAGED_CHANGES, ManagedChange, ManagedSnapshot, PathStep, bridge_failure, diff_managed,
    managed_snapshot,
};
use crate::roots::MemoryAccess;
use crate::unity::{Lifetime, LifetimeReader, Presence};
use makingrest_wbcore::{TypedFailure, WbResult, now_ms};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// The most samples of one watch.
pub const MAX_WATCH_FRAMES: usize = 64;
/// The longest wait between two samples.
pub const MAX_WATCH_INTERVAL_MS: u64 = 60_000;

/// How many samples to take, and how long to wait between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchPlan {
    frames: usize,
    interval: Duration,
}

impl WatchPlan {
    pub fn new(frames: usize, interval_ms: u64) -> WbResult<Self> {
        if !(1..=MAX_WATCH_FRAMES).contains(&frames) {
            return Err(TypedFailure::invalid_argument(
                format!("{frames} frames are not between 1 and {MAX_WATCH_FRAMES}"),
                format!("pass --frames 1 to {MAX_WATCH_FRAMES}"),
            ));
        }
        if interval_ms > MAX_WATCH_INTERVAL_MS {
            return Err(TypedFailure::invalid_argument(
                format!("an interval of {interval_ms} ms is more than {MAX_WATCH_INTERVAL_MS}"),
                format!("pass --interval-ms 0 to {MAX_WATCH_INTERVAL_MS}"),
            ));
        }
        Ok(Self {
            frames,
            interval: Duration::from_millis(interval_ms),
        })
    }
}

/// What a sample shows. Only `Unchanged`, `Changed` and `NotCompared` compared it with the one
/// before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchEvent {
    /// There is no earlier sample to compare with, or the last one could not be used.
    Baseline,
    Unchanged,
    Changed,
    /// No change was found, but some selected paths led to other places than before.
    NotCompared,
    /// Another object is at the address.
    Replaced,
    /// The same instance ID has another native object.
    Moved,
    /// The object was there before and is not now.
    Disappeared,
    /// The object is still not there.
    Absent,
    /// The object is there again with the same identity.
    Recovered,
    /// The object is there, but changed or could not be read while it was inspected.
    Unstable,
}

/// Why an object is not there.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Absence {
    /// The first sample without it.
    pub frame: usize,
    /// `native_null` or `unreadable`.
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WatchFrame {
    pub frame: usize,
    /// When the sample was begun, and when its values had been read.
    pub started_at: u64,
    pub taken_at: u64,
    pub event: WatchEvent,
    /// Whether the values were read while the identity stayed the same.
    pub inspected: bool,
    /// Whether all classes and lists of fields were read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<Lifetime>,
    /// The last identity before this sample, if that is not the one now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<Lifetime>,
    /// The name and namespace of the class, if the values are not compared.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub ty: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absence: Option<Absence>,
    /// Why the inspection of an object that is there failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    pub change_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ManagedChange>,
    /// How many changes are not in `changes`.
    pub changes_truncated: usize,
    /// As in [`crate::ManagedDiff`], as are the next two.
    pub not_compared: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only_before: Vec<Vec<PathStep>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only_after: Vec<Vec<PathStep>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManagedWatch {
    pub object: String,
    /// In the order they were taken.
    pub frames: Vec<WatchFrame>,
    /// How many samples had each event. Those that none had are not there.
    pub events: BTreeMap<WatchEvent, usize>,
    /// How many changes there are in all samples.
    pub change_count: usize,
    /// How many of them are listed, which are the first [`MAX_MANAGED_CHANGES`].
    pub changes_returned: usize,
    pub changes_truncated: usize,
    /// Set if the object was gone in the last sample. Sampling goes on after it disappears.
    pub terminated: Option<Absence>,
    /// Whether an identity was only the class, so that a replacement by an object of the same class
    /// would look like changes.
    pub class_only: bool,
    /// The selected paths that the first inspected sample did not have.
    pub missing: Vec<Vec<PathStep>>,
}

/// Samples the object at `object` as `plan` says, with the parts at `select` or all of it. `sleep`
/// is called between two samples with the interval.
///
/// An object that cannot be read at first is an error, as is a bridge that stops working. Later the
/// object is reported as gone, and the samples go on.
pub fn watch_managed(
    root: &dyn MemoryAccess,
    object: u64,
    select: &[Vec<PathStep>],
    plan: WatchPlan,
    mut sleep: impl FnMut(Duration),
) -> WbResult<ManagedWatch> {
    let mut watcher = Watcher {
        root,
        object,
        select,
        lifetimes: LifetimeReader::new(root),
        last: None,
        absence: None,
        baseline: None,
        out: ManagedWatch {
            object: format!("0x{object:x}"),
            frames: Vec::with_capacity(plan.frames),
            events: BTreeMap::new(),
            change_count: 0,
            changes_returned: 0,
            changes_truncated: 0,
            terminated: None,
            class_only: false,
            missing: Vec::new(),
        },
    };
    for frame in 0..plan.frames {
        if frame > 0 {
            sleep(plan.interval);
        }
        watcher.sample(frame).map_err(|mut error| {
            error.message = format!("frame {frame}: {}", error.message);
            error
        })?;
    }
    watcher.out.terminated = watcher.absence;
    Ok(watcher.out)
}

struct Watcher<'a> {
    root: &'a dyn MemoryAccess,
    object: u64,
    select: &'a [Vec<PathStep>],
    lifetimes: LifetimeReader<'a>,
    /// The identity when the object was last there.
    last: Option<Lifetime>,
    /// Set while it is not there.
    absence: Option<Absence>,
    /// The sample before, if it can be compared with.
    baseline: Option<ManagedSnapshot>,
    out: ManagedWatch,
}

impl Watcher<'_> {
    fn presence(&mut self) -> WbResult<Presence> {
        let presence = self.lifetimes.read(self.object);
        if let Presence::Unreadable(error) = &presence
            && let Some((code, message)) = bridge_failure(error)
        {
            return Err(TypedFailure::new(
                code,
                format!("the bridge stopped working during the watch: {message}"),
                "check the bridge with `makingrest-wb backend probe`, then watch again",
            ));
        }
        Ok(presence)
    }

    /// Inspects the object, which has to be there. An object that goes away is the inner error.
    fn inspect(&self) -> WbResult<Result<ManagedSnapshot, Value>> {
        match managed_snapshot(self.root, "watch", self.object, self.select) {
            Ok(mut snapshot) => {
                // All samples are from one open target. Modules that it loads meanwhile do not
                // make them different ones.
                snapshot.modules.clear();
                Ok(Ok(snapshot))
            }
            Err(error)
                if ["ManagedObjectUnreadable", "ManagedObjectChanged"]
                    .contains(&error.code.as_str()) =>
            {
                Ok(Err(json!({"code": error.code, "message": error.message})))
            }
            Err(error) => Err(error),
        }
    }

    fn sample(&mut self, frame: usize) -> WbResult<()> {
        let started_at = now_ms();
        let before = self.presence()?;
        if let (0, Presence::Unreadable(error)) = (frame, &before) {
            return Err(TypedFailure::new(
                "ManagedObjectUnreadable",
                format!(
                    "the object at 0x{:x} could not be identified: {error}",
                    self.object
                ),
                "check with `makingrest-wb mem unity-managed` that the address is that of a live managed object",
            ));
        }
        let (mut snapshot, mut error, after) = match before {
            Presence::Live(_) => {
                let taken = self.inspect()?;
                let after = self.presence()?;
                match taken {
                    Ok(snapshot) => (Some(snapshot), None, after),
                    Err(error) => (None, Some(error), after),
                }
            }
            _ => (None, None, before.clone()),
        };
        let taken_at = snapshot.as_ref().map_or_else(now_ms, |s| s.taken_at);
        let torn = before != after;
        if torn {
            // It may have values of two objects.
            snapshot = None;
            error.get_or_insert_with(|| {
                json!({
                    "code": "ManagedObjectChanged",
                    "message": "the identity of the object changed during the inspection",
                })
            });
        }

        let mut event = self.relate(&after);
        if torn && matches!(event, None | Some(WatchEvent::Baseline)) {
            // At first there is only the start of the inspection to compare with. Later the object
            // can be another one just at that time.
            event = match (&before, &after, self.last) {
                (Presence::Live(before), Presence::Live(after), None) => {
                    Some(relation(before, after))
                }
                _ => self.relate(&before),
            };
        } else if torn
            && event == Some(WatchEvent::Absent)
            && self.last.is_none()
            && self.absence.is_none()
        {
            event = Some(WatchEvent::Disappeared);
        }

        let (identity, absence) = match after {
            Presence::Live(identity) => (Some(identity), None),
            Presence::NativeNull => (None, Some(("native_null", None))),
            Presence::Unreadable(error) => (None, Some(("unreadable", Some(error)))),
        };
        let seen = match before {
            Presence::Live(before) => Some(before),
            _ => None,
        };
        let previous = self.last.or(seen).filter(|last| Some(*last) != identity);
        self.absence = absence.map(|(reason, error)| Absence {
            frame: self.absence.as_ref().map_or(frame, |since| since.frame),
            reason,
            error,
        });
        self.last = identity.or(seen).or(self.last);
        self.out.class_only |= [identity, seen]
            .iter()
            .flatten()
            .any(|identity| identity.native.is_none());

        let baseline = self.baseline.take();
        let mut out = WatchFrame {
            frame,
            started_at,
            taken_at,
            event: event.unwrap_or(WatchEvent::Unstable),
            inspected: snapshot.is_some(),
            complete: snapshot.as_ref().map(|snapshot| snapshot.complete),
            identity,
            previous,
            ty: None,
            absence: self.absence.clone(),
            error: error.filter(|_| identity.is_some()),
            change_count: 0,
            changes: Vec::new(),
            changes_truncated: 0,
            not_compared: 0,
            only_before: Vec::new(),
            only_after: Vec::new(),
        };
        if let Some(snapshot) = &snapshot {
            if !self.out.frames.iter().any(|frame| frame.inspected) {
                self.out.missing = snapshot.missing().map(<[_]>::to_vec).collect();
            }
            if event.is_none() {
                match &baseline {
                    Some(baseline) => self.compare(baseline, snapshot, &mut out)?,
                    None => out.event = WatchEvent::Baseline,
                }
            }
            let compared = matches!(
                out.event,
                WatchEvent::Unchanged | WatchEvent::Changed | WatchEvent::NotCompared
            );
            out.ty = (!compared).then(|| snapshot.ty.clone());
        }
        self.baseline = snapshot;
        *self.out.events.entry(out.event).or_default() += 1;
        self.out.change_count += out.change_count;
        self.out.changes_returned += out.changes.len();
        self.out.changes_truncated += out.changes_truncated;
        self.out.frames.push(out);
        Ok(())
    }

    /// What `now` is after the last sample, or `None` if it is the same object as in that.
    fn relate(&self, now: &Presence) -> Option<WatchEvent> {
        let was_there = self.last.is_some() && self.absence.is_none();
        match (now, self.last) {
            (Presence::Live(_), None) => Some(WatchEvent::Baseline),
            (Presence::Live(now), Some(last)) if *now == last => {
                (!was_there).then_some(WatchEvent::Recovered)
            }
            (Presence::Live(now), Some(last)) => Some(relation(&last, now)),
            _ if was_there => Some(WatchEvent::Disappeared),
            _ => Some(WatchEvent::Absent),
        }
    }

    /// Adds the changes between two samples of one object, as far as the limit allows.
    fn compare(
        &self,
        before: &ManagedSnapshot,
        after: &ManagedSnapshot,
        out: &mut WatchFrame,
    ) -> WbResult<()> {
        let paths = |snapshot: &ManagedSnapshot| -> Vec<_> {
            let parts = snapshot.selected.iter();
            parts.map(|part| part.path.clone()).collect()
        };
        let diff = match diff_managed(before, after) {
            Ok(diff) => diff,
            // Every path leads to another place, such as to another slot of a dictionary.
            Err(error) if error.code == "SnapshotSelectionMismatch" => {
                out.event = WatchEvent::NotCompared;
                out.only_before = paths(before);
                out.only_after = paths(after);
                return Ok(());
            }
            // The class is at the same address, but has another name.
            Err(error) if error.code == "SnapshotClassMismatch" => {
                out.event = WatchEvent::Replaced;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        out.event = if diff.change_count > 0 {
            WatchEvent::Changed
        } else if diff.only_before.is_empty() && diff.only_after.is_empty() {
            WatchEvent::Unchanged
        } else {
            WatchEvent::NotCompared
        };
        out.change_count = diff.change_count;
        out.changes = diff.changes;
        out.changes
            .truncate(MAX_MANAGED_CHANGES - self.out.changes_returned);
        out.changes_truncated = out.change_count - out.changes.len();
        out.not_compared = diff.not_compared;
        out.only_before = diff.only_before;
        out.only_after = diff.only_after;
        Ok(())
    }
}

/// What makes `after` of `before`, which is another identity. An instance ID is that of one object
/// as long as the game runs, except 0, which is that of none.
fn relation(before: &Lifetime, after: &Lifetime) -> WatchEvent {
    match (before.native, after.native) {
        (Some(old), Some(new))
            if before.class == after.class
                && old.instance_id == new.instance_id
                && old.instance_id != 0 =>
        {
            WatchEvent::Moved
        }
        _ => WatchEvent::Replaced,
    }
}
