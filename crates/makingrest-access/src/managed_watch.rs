//! Samples one managed object several times and reports what changed from one sample to the next.
//! Samples are only compared within one lifetime of the object and one generation of its scene, never
//! with what replaced either.

use crate::managed_snapshot::{
    MAX_MANAGED_CHANGES, ManagedChange, ManagedSnapshot, PathStep, bridge_failure, diff_managed,
    managed_snapshot,
};
use crate::roots::MemoryAccess;
use crate::unity::{Lifetime, LifetimeReader, Presence, SceneToken};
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
    /// There is no earlier sample to compare with, or the last one could not be used, or the scene
    /// is only known for one of the two.
    Baseline,
    Unchanged,
    Changed,
    /// No change was found, but some selected paths led to other places than before.
    NotCompared,
    /// The object is in another scene, or its scene was loaded, unloaded or replaced. This says
    /// nothing about the object, which can also be another one or gone: `identity`, `previous` and
    /// `absence` do.
    SceneChanged,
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
    /// What the last scene of an object that is gone is now, if that has changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneToken>,
    /// Why the scene is not known, if it was before. A change of it can then go unnoticed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_error: Option<Value>,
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
    /// How many samples have a `scene_error`.
    pub scene_unknown: usize,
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
        scene: None,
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
            scene_unknown: 0,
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
    /// The identity when the object was last there, with the last scene that is known of it.
    last: Option<Lifetime>,
    /// The last known state of that scene, which can change while the object is not there.
    scene: Option<SceneToken>,
    /// Set while it is not there.
    absence: Option<Absence>,
    /// The sample before, if it can be compared with, and the scene that it is certainly of.
    baseline: Option<(ManagedSnapshot, Option<SceneToken>)>,
    out: ManagedWatch,
}

impl Watcher<'_> {
    fn presence(&mut self) -> WbResult<Presence> {
        let presence = self.lifetimes.read(self.object);
        if let Presence::Unreadable(error) = &presence {
            check_bridge(error)?;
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
        let mut scene_error = self.lifetimes.scene_error().cloned();
        let (mut snapshot, mut error, after) = match before {
            Presence::Live(_) => {
                let taken = self.inspect()?;
                let after = self.presence()?;
                scene_error = self.lifetimes.scene_error().cloned().or(scene_error);
                match taken {
                    Ok(snapshot) => (Some(snapshot), None, after),
                    Err(error) => (None, Some(error), after),
                }
            }
            _ => (None, None, before.clone()),
        };
        let taken_at = snapshot.as_ref().map_or_else(now_ms, |s| s.taken_at);
        // A scene that is known only before or only after does not make it another object.
        let torn = match (&before, &after) {
            (Presence::Live(before), Presence::Live(after)) => relation(before, after).is_some(),
            _ => before != after,
        };
        if torn {
            // It may have values of two objects.
            snapshot = None;
            error.get_or_insert_with(|| {
                json!({
                    "code": "ManagedObjectChanged",
                    "message": "the identity or scene of the object changed during the inspection",
                })
            });
        }

        let (identity, absence) = match &after {
            Presence::Live(identity) => (Some(*identity), None),
            Presence::NativeNull => (None, Some(("native_null", None))),
            Presence::Unreadable(error) => (None, Some(("unreadable", Some(error.clone())))),
        };
        let seen = match &before {
            Presence::Live(before) => Some(*before),
            _ => None,
        };
        // The values are certainly of this scene.
        let certain = match (seen, identity) {
            (Some(before), Some(after)) if before.scene == after.scene => after.scene,
            _ => None,
        };
        // The object now, with all that is known of its scene.
        let now = identity.map(|mut now| {
            if let (None, Some(before)) = (now.scene, seen)
                && before.same_object(&now)
            {
                now.scene = before.scene;
            }
            now
        });
        let known = seen.and_then(|before| before.scene).or(self.scene);

        let mut event = self.relate(now.as_ref());
        if torn && matches!(event, None | Some(WatchEvent::Baseline)) {
            // At first there is only the start of the inspection to compare with. Later the object
            // can be another one just at that time.
            event = match (&seen, &identity, self.last) {
                (Some(before), Some(after), None) => relation(before, after),
                _ => self.relate(seen.as_ref()),
            };
        } else if torn
            && event == Some(WatchEvent::Absent)
            && self.last.is_none()
            && self.absence.is_none()
        {
            event = Some(WatchEvent::Disappeared);
        }
        // The scene can have changed first, and the object only after that.
        let between = seen.zip(identity);
        let between = between.and_then(|(before, after)| relation(&before, &after));
        let changed = Some(WatchEvent::SceneChanged);
        if torn && (between == changed || self.relate(seen.as_ref()) == changed) {
            event = changed;
        }
        // Unity destroys the objects of a scene that it unloads. The scene itself can still tell.
        let mut departed = None;
        if let (None, Some(known)) = (identity, known) {
            match self.lifetimes.scene_at(known.address) {
                Ok(scene) if scene != known => {
                    departed = Some(scene);
                    event = changed;
                }
                Ok(_) => {}
                Err(error) => {
                    check_bridge(&error)?;
                    scene_error = Some(error);
                }
            }
        }
        let scene_error = scene_error.filter(|_| known.is_some());
        self.out.scene_unknown += usize::from(scene_error.is_some());

        let previous = self.last.or(seen).filter(|last| Some(*last) != identity);
        self.absence = absence.map(|(reason, error)| Absence {
            frame: self.absence.as_ref().map_or(frame, |since| since.frame),
            reason,
            error,
        });
        if let Some(mut last) = now.or(seen) {
            if let (None, Some(before)) = (last.scene, self.last)
                && before.same_object(&last)
            {
                last.scene = self.scene;
            }
            self.scene = last.scene;
            self.last = Some(last);
        }
        self.scene = departed.or(self.scene);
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
            scene: departed,
            scene_error,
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
                    Some((baseline, scene)) if *scene == certain => {
                        self.compare(baseline, snapshot, &mut out)?
                    }
                    _ => out.event = WatchEvent::Baseline,
                }
            }
            let compared = matches!(
                out.event,
                WatchEvent::Unchanged | WatchEvent::Changed | WatchEvent::NotCompared
            );
            out.ty = (!compared).then(|| snapshot.ty.clone());
        }
        self.baseline = snapshot.map(|snapshot| (snapshot, certain));
        *self.out.events.entry(out.event).or_default() += 1;
        self.out.change_count += out.change_count;
        self.out.changes_returned += out.changes.len();
        self.out.changes_truncated += out.changes_truncated;
        self.out.frames.push(out);
        Ok(())
    }

    /// What `now` is after the last sample, or `None` if it is the same object as in that. An object
    /// that is not there is no `now`.
    fn relate(&self, now: Option<&Lifetime>) -> Option<WatchEvent> {
        let was_there = self.last.is_some() && self.absence.is_none();
        match (now, self.last) {
            (Some(_), None) => Some(WatchEvent::Baseline),
            (Some(now), Some(mut last)) => {
                last.scene = self.scene;
                relation(&last, now).or((!was_there).then_some(WatchEvent::Recovered))
            }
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

/// Passes on an error of the bridge itself.
fn check_bridge(error: &Value) -> WbResult<()> {
    match bridge_failure(error) {
        Some((code, message)) => Err(TypedFailure::new(
            code,
            format!("the bridge stopped working during the watch: {message}"),
            "check the bridge with `makingrest-wb backend probe`, then watch again",
        )),
        None => Ok(()),
    }
}

/// What makes `after` of `before`, or `None` if it is the same object and not known to be in another
/// scene. An instance ID is that of one object as long as the game runs, except 0, which is that of
/// none.
pub(crate) fn relation(before: &Lifetime, after: &Lifetime) -> Option<WatchEvent> {
    if let (Some(old), Some(new)) = (before.scene, after.scene)
        && old != new
    {
        return Some(WatchEvent::SceneChanged);
    }
    if before.same_object(after) {
        return None;
    }
    Some(match (before.native, after.native) {
        (Some(old), Some(new))
            if before.class == after.class
                && old.instance_id == new.instance_id
                && old.instance_id != 0 =>
        {
            WatchEvent::Moved
        }
        _ => WatchEvent::Replaced,
    })
}
