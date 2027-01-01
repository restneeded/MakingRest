//! Watches of one synthetic managed object, which changes while the watch waits or reads.

#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{Lifetime, NativeIdentity};
use makingrest_access::{
    ManagedWatch, MemoryAccess, ModuleInfo, PathStep, Region, RootInfo, WatchEvent as Event,
    WatchPlan, watch_managed,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::time::Duration;
use unity_memory::*;

const INT: u32 = 0x08 << 16;
const INT_PTR: u32 = 0x18 << 16;
/// Not where Unity has it, so that only the metadata can tell.
const CACHED_PTR: u64 = 0x18;
const HEALTH: u64 = 0x20;
const ARMOR: u64 = 0x24;

type Change = Box<dyn FnOnce(&mut UnityMemory) + Send>;

/// Memory that can change during a read.
struct Live {
    memory: RefCell<UnityMemory>,
    /// Made once, after the next read at this address.
    during: RefCell<Option<(u64, Change)>>,
    /// The code of the error that all reads give, once set.
    fails: Cell<Option<&'static str>>,
}

impl MemoryAccess for Live {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: Some(42),
            writable: false,
            detail: None,
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Ok(vec![])
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        if let Some(code) = self.fails.get() {
            return Err(TypedFailure::new(code, "it is gone", "start it again"));
        }
        let bytes = address
            .checked_sub(BASE)
            .and_then(|at| {
                let memory = self.memory.borrow();
                let bytes = memory.0.get(at as usize..)?;
                Some(bytes[..len.min(bytes.len())].to_vec())
            })
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
        let due = self.during.borrow_mut().take_if(|(at, _)| *at == address);
        if let Some((_, change)) = due {
            change(&mut self.memory.borrow_mut());
        }
        Ok(bytes)
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// An object of a class that inherits `UnityEngine.Object`, with two natives it can have.
struct World {
    live: Live,
    object: u64,
    class: u64,
    /// Another class with the same parent.
    other: u64,
    natives: [u64; 2],
}

fn native(memory: &mut UnityMemory, id: i32) -> u64 {
    let native = memory.allocate(0x40);
    memory.put(native + 8, &id.to_le_bytes());
    native
}

impl World {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        let system = memory.class("System", "Object", 0);
        let engine = memory.class("UnityEngine", "Object", system);
        let fields = [
            ("m_InstanceID", 0x10, INT, 0),
            ("m_CachedPtr", CACHED_PTR as i32, INT_PTR, 0),
        ];
        memory.fields(engine, &fields);
        let [class, other] = ["Unit", "Tower"].map(|name| {
            let class = memory.class("Game", name, engine);
            let fields = [
                ("health", HEALTH as i32, INT, 0),
                ("armor", ARMOR as i32, INT, 0),
            ];
            memory.fields(class, &fields);
            class
        });
        let natives = [-70, 71].map(|id| native(&mut memory, id));
        let object = memory.instance(class);
        memory.pointer(object + CACHED_PTR, natives[0]);
        memory.put(object + HEALTH, &100i32.to_le_bytes());
        // A name is read with what is after it.
        memory.allocate(0x200);
        Self {
            live: live(memory),
            object,
            class,
            other,
            natives,
        }
    }

    fn set(&self, offset: u64, value: i32) {
        let mut memory = self.live.memory.borrow_mut();
        memory.put(self.object + offset, &value.to_le_bytes());
    }

    fn point(&self, offset: u64, value: u64) {
        let mut memory = self.live.memory.borrow_mut();
        memory.pointer(self.object + offset, value);
    }

    fn set_id(&self, native: usize, id: i32) {
        let mut memory = self.live.memory.borrow_mut();
        memory.put(self.natives[native] + 8, &id.to_le_bytes());
    }

    /// Makes the change as soon as the next inspection reads the fields.
    fn tear(&self, change: impl FnOnce(&mut UnityMemory) + Send + 'static) {
        *self.live.during.borrow_mut() = Some((self.object + HEALTH, Box::new(change)));
    }

    /// Watches, and calls `before` with the number of each frame after the first.
    fn watch(&self, frames: usize, before: impl FnMut(usize)) -> ManagedWatch {
        self.try_watch(frames, &[], before).unwrap()
    }

    fn try_watch(
        &self,
        frames: usize,
        select: &[Vec<PathStep>],
        before: impl FnMut(usize),
    ) -> WbResult<ManagedWatch> {
        watch(&self.live, self.object, frames, select, before)
    }

    fn identity(&self, native: usize, instance_id: i32) -> Lifetime {
        Lifetime {
            class: self.class,
            native: Some(NativeIdentity {
                address: self.natives[native],
                instance_id,
            }),
        }
    }
}

fn live(memory: UnityMemory) -> Live {
    Live {
        memory: RefCell::new(memory),
        during: RefCell::new(None),
        fails: Cell::new(None),
    }
}

fn watch(
    live: &Live,
    object: u64,
    frames: usize,
    select: &[Vec<PathStep>],
    mut before: impl FnMut(usize),
) -> WbResult<ManagedWatch> {
    let mut frame = 0;
    let plan = WatchPlan::new(frames, 0).unwrap();
    watch_managed(live, object, select, plan, |_| {
        frame += 1;
        before(frame);
    })
}

fn events(watch: &ManagedWatch) -> Vec<Event> {
    watch.frames.iter().map(|frame| frame.event).collect()
}

/// Nothing is compared in a frame, so that it has no changes.
#[track_caller]
fn no_diff(watch: &ManagedWatch, frame: usize) {
    let frame = &watch.frames[frame];
    assert_eq!((frame.change_count, frame.not_compared), (0, 0));
    assert!(frame.changes.is_empty(), "{frame:#?}");
    assert!(frame.only_before.is_empty() && frame.only_after.is_empty());
}

fn value_of(field: usize) -> Vec<PathStep> {
    vec![
        PathStep::Key("fields".into()),
        PathStep::Index(field),
        PathStep::Key("value".into()),
    ]
}

#[test]
fn frames_show_what_changed_since_the_one_before() {
    let world = World::new();
    let watch = world.watch(5, |frame| match frame {
        2 => world.set(HEALTH, 90),
        4 => {
            world.set(HEALTH, 80);
            world.set(ARMOR, 7);
        }
        _ => {}
    });
    use Event::*;
    assert_eq!(
        events(&watch),
        [Baseline, Unchanged, Changed, Unchanged, Changed]
    );
    let change = &watch.frames[2].changes[0];
    assert_eq!(watch.frames[2].change_count, 1);
    assert_eq!(change.before, Some(json!(100)));
    assert_eq!(change.after, Some(json!(90)));
    // Compared with the frame before, not with the first.
    assert_eq!(watch.frames[4].changes[0].before, Some(json!(90)));
    assert_eq!(watch.frames[4].change_count, 2);
    assert_eq!((watch.change_count, watch.changes_returned), (3, 3));
    assert_eq!(watch.changes_truncated, 0);
    let counts: Vec<_> = watch.events.into_iter().collect();
    assert_eq!(counts, [(Baseline, 1), (Unchanged, 2), (Changed, 2)]);
    assert_eq!(watch.terminated, None);
    assert!(!watch.class_only);

    let mut last = 0;
    for (index, frame) in watch.frames.iter().enumerate() {
        assert_eq!(frame.frame, index);
        assert!(last <= frame.started_at && frame.started_at <= frame.taken_at);
        last = frame.taken_at;
        assert!(frame.inspected && frame.complete == Some(true));
        assert_eq!(frame.identity, Some(world.identity(0, -70)));
        assert_eq!(frame.previous, None);
    }
    // An unchanged frame has no values.
    let unchanged = serde_json::to_value(&watch.frames[1]).unwrap();
    for key in ["changes", "type", "error", "absence", "only_before"] {
        assert!(unchanged.get(key).is_none(), "{key}: {unchanged}");
    }
}

#[test]
fn only_selected_values_are_compared() {
    let world = World::new();
    let change = |frame| match frame {
        1 => world.set(HEALTH, 90),
        _ => world.set(ARMOR, 7),
    };
    // The two fields of `UnityEngine.Object` come first.
    let select = [value_of(3), value_of(40)];
    let watch = world.try_watch(3, &select, change).unwrap();
    assert_eq!(
        events(&watch),
        [Event::Baseline, Event::Unchanged, Event::Changed]
    );
    assert_eq!(watch.change_count, 1);
    assert_eq!(watch.frames[2].changes[0].after, Some(json!(7)));
    assert_eq!(watch.missing, [value_of(40)]);
}

#[test]
fn frames_and_intervals_have_limits() {
    for (frames, interval) in [(0, 0), (65, 0), (usize::MAX, 0), (2, 60_001), (2, u64::MAX)] {
        let error = WatchPlan::new(frames, interval).unwrap_err();
        assert_eq!(error.code, "InvalidArgument", "{frames} {interval}");
    }
    let world = World::new();
    for (frames, interval) in [(1, 60_000), (2, 0), (64, 60_000)] {
        let mut waits = Vec::new();
        let plan = WatchPlan::new(frames, interval).unwrap();
        let watch = watch_managed(&world.live, world.object, &[], plan, |wait| {
            waits.push(wait)
        })
        .unwrap();
        assert_eq!(watch.frames.len(), frames);
        // Only between two frames.
        assert_eq!(waits, vec![Duration::from_millis(interval); frames - 1]);
        assert_eq!(watch.events[&Event::Baseline], 1);
    }
}

#[test]
fn another_object_of_the_class_is_a_replacement() {
    // The address of the native object is used again too, or not.
    for native in [0, 1] {
        let world = World::new();
        let watch = world.watch(4, |frame| match frame {
            1 => {
                world.point(CACHED_PTR, world.natives[native]);
                world.set_id(native, 99);
                world.set(HEALTH, 1);
            }
            3 => world.set(HEALTH, 2),
            _ => {}
        });
        use Event::*;
        assert_eq!(events(&watch), [Baseline, Replaced, Unchanged, Changed]);
        no_diff(&watch, 1);
        let frame = &watch.frames[1];
        assert_eq!(frame.previous, Some(world.identity(0, -70)));
        assert_eq!(frame.identity, Some(world.identity(native, 99)));
        assert!(frame.inspected && frame.ty.is_some());
        // The next values are compared with those of the new object.
        assert_eq!(watch.frames[3].changes[0].before, Some(json!(1)));
        assert_eq!(watch.change_count, 1);
    }
}

#[test]
fn another_class_is_a_replacement_even_with_the_same_native_object() {
    let world = World::new();
    let watch = world.watch(2, |_| world.point(0, world.other));
    assert_eq!(events(&watch), [Event::Baseline, Event::Replaced]);
    no_diff(&watch, 1);
    let frame = serde_json::to_value(&watch.frames[1]).unwrap();
    assert_eq!(frame["type"]["name"], "Tower");
    assert_eq!(frame["identity"]["class"], format!("0x{:x}", world.other));
    assert_eq!(frame["previous"]["class"], format!("0x{:x}", world.class));
}

#[test]
fn the_same_instance_id_elsewhere_has_moved_unless_it_is_zero() {
    for (id, event) in [(-70, Event::Moved), (0, Event::Replaced)] {
        let world = World::new();
        world.set_id(0, id);
        world.set_id(1, id);
        let watch = world.watch(2, |_| {
            world.point(CACHED_PTR, world.natives[1]);
            world.set(HEALTH, 1);
        });
        assert_eq!(events(&watch), [Event::Baseline, event]);
        no_diff(&watch, 1);
        assert_eq!(watch.frames[1].previous, Some(world.identity(0, id)));
        assert_eq!(watch.frames[1].identity, Some(world.identity(1, id)));
    }
}

#[test]
fn a_destroyed_object_disappears_and_may_come_back() {
    use Event::*;
    // What is gone: the native pointer, the class, or the memory of the native object.
    for (offset, gone, reason) in [
        (CACHED_PTR, 0, "native_null"),
        (0, 0, "unreadable"),
        (CACHED_PTR, 0x7000_0000_0000, "unreadable"),
    ] {
        for (back, event) in [(0, Recovered), (1, Replaced)] {
            let world = World::new();
            let watch = world.watch(6, |frame| match frame {
                2 => world.point(offset, gone),
                4 => {
                    world.point(0, world.class);
                    world.point(CACHED_PTR, world.natives[back]);
                    world.set(HEALTH, 1);
                }
                5 => world.set(HEALTH, 2),
                _ => {}
            });
            assert_eq!(
                events(&watch),
                [Baseline, Unchanged, Disappeared, Absent, event, Changed],
                "{reason}"
            );
            for frame in 2..5 {
                no_diff(&watch, frame);
            }
            for frame in &watch.frames[2..4] {
                let absence = frame.absence.as_ref().unwrap();
                assert_eq!((absence.frame, absence.reason), (2, reason));
                assert_eq!(absence.error.is_some(), reason == "unreadable");
                assert_eq!(frame.previous, Some(world.identity(0, -70)));
                assert_eq!((frame.identity, frame.inspected), (None, false));
            }
            // It was there at the end.
            assert_eq!(watch.terminated, None);
            assert_eq!(watch.frames[5].changes[0].before, Some(json!(1)));
        }
    }
}

#[test]
fn an_object_that_stays_away_terminates_the_watch_but_not_the_samples() {
    let world = World::new();
    let watch = world.watch(4, |frame| {
        if frame == 1 {
            world.point(CACHED_PTR, 0);
        }
    });
    use Event::*;
    assert_eq!(events(&watch), [Baseline, Disappeared, Absent, Absent]);
    let terminated = watch.terminated.unwrap();
    assert_eq!((terminated.frame, terminated.reason), (1, "native_null"));
}

#[test]
fn an_object_that_is_not_there_at_first() {
    // Without a native object it may still be made.
    let world = World::new();
    world.point(CACHED_PTR, 0);
    let watch = world.watch(3, |frame| {
        if frame == 2 {
            world.point(CACHED_PTR, world.natives[0]);
        }
    });
    assert_eq!(
        events(&watch),
        [Event::Absent, Event::Absent, Event::Baseline]
    );
    assert_eq!(watch.terminated, None);

    // An address without an object is a mistake.
    world.point(0, 0);
    let error = world.try_watch(3, &[], |_| panic!("waited")).unwrap_err();
    assert_eq!(error.code, "ManagedObjectUnreadable");
}

#[test]
fn values_read_while_the_object_changed_are_not_used() {
    use Event::*;
    let world = World::new();
    let [_, second] = world.natives;
    let object = world.object;
    let watch = world.watch(4, |frame| {
        if frame == 1 {
            world.tear(move |memory| {
                memory.pointer(object + CACHED_PTR, second);
                memory.put(object + HEALTH, &1i32.to_le_bytes());
            });
        }
    });
    // The frame after has nothing to compare with.
    assert_eq!(events(&watch), [Baseline, Replaced, Baseline, Unchanged]);
    no_diff(&watch, 1);
    no_diff(&watch, 2);
    assert!(!watch.frames[1].inspected);
    assert!(watch.frames[1].error.is_some());
    assert_eq!(watch.frames[1].identity, Some(world.identity(1, 71)));

    // In the first frame too.
    let world = World::new();
    world.tear(move |memory| memory.pointer(object + CACHED_PTR, 0));
    let watch = world.watch(1, |_| {});
    assert_eq!(events(&watch), [Disappeared]);
    assert_eq!(watch.frames[0].previous, Some(world.identity(0, -70)));
    assert_eq!(watch.terminated.unwrap().frame, 0);
}

#[test]
fn a_broken_bridge_is_an_error_and_no_disappearance() {
    let world = World::new();
    let error = world
        .try_watch(3, &[], |_| world.live.fails.set(Some("BridgeClosed")))
        .unwrap_err();
    assert!(error.code.starts_with("Bridge"), "{error:?}");
    assert!(error.message.starts_with("frame 1: "), "{error:?}");
}

#[test]
fn all_frames_share_the_limit_of_changes() {
    const COUNT: usize = 40;
    let mut memory = UnityMemory::new();
    let system = memory.class("System", "Object", 0);
    let class = memory.class("Game", "Table", system);
    let names: Vec<_> = (0..COUNT).map(|index| format!("value{index}")).collect();
    let fields: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), 0x10 + index as i32 * 4, INT, 0))
        .collect();
    memory.fields(class, &fields);
    let object = memory.allocate(0x10 + COUNT * 4);
    memory.instance_at(object, class);
    memory.allocate(0x200);
    let live = live(memory);
    let watch = watch(&live, object, 10, &[], |frame| {
        let values = (frame as i32).to_le_bytes().repeat(COUNT);
        live.memory.borrow_mut().put(object + 0x10, &values);
    })
    .unwrap();

    let listed: Vec<_> = watch.frames.iter().map(|f| f.changes.len()).collect();
    assert_eq!(listed, [0, 40, 40, 40, 40, 40, 40, 16, 0, 0]);
    for frame in &watch.frames[1..] {
        assert_eq!(frame.event, Event::Changed);
        assert_eq!(frame.change_count, COUNT);
        assert_eq!(frame.changes_truncated, COUNT - frame.changes.len());
    }
    assert_eq!(watch.change_count, 9 * COUNT);
    assert_eq!(watch.changes_returned, 256);
    assert_eq!(watch.changes_truncated, 9 * COUNT - 256);
    // Only the class tells this object from another.
    assert!(watch.class_only);
    assert_eq!(watch.frames[0].identity.unwrap().native, None);
}
