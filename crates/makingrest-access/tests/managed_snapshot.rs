//! Snapshots and diffs of one synthetic managed object.

#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::managed_snapshot::{
    MAX_MANAGED_CHANGES, ManagedChangeKind as Kind, Outcome, Unchanged,
};
use makingrest_access::snapshot::LaunchMatch;
use makingrest_access::{
    ManagedChange, ManagedDiff, ManagedSnapshot, MemoryAccess, ModuleInfo, PathStep, Region,
    RootInfo, Snapshot, diff_managed, managed_snapshot, snapshot,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::Cell;
use unity_memory::*;

const BOOL: u32 = 0x02 << 16;
const INT: u32 = 0x08 << 16;
const FLOAT: u32 = 0x0c << 16;
const STRING: u32 = 0x0e << 16;
const VALUE: u32 = 0x11 << 16;
const CLASS: u32 = 0x12 << 16;
const GENERIC: u32 = 0x15 << 16;
const SZARRAY: u32 = 0x1d << 16;
/// Stands for a handle into the metadata. Nothing can be read there.
const HANDLE: u64 = 0x7000_0000_0000;

impl MemoryAccess for UnityMemory {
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
        let bytes = address
            .checked_sub(BASE)
            .and_then(|at| self.0.get(at as usize..))
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
        Ok(bytes[..len.min(bytes.len())].to_vec())
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// Stops working after so many reads, like a process that ends.
struct Ends(UnityMemory, Cell<usize>, &'static str);

impl MemoryAccess for Ends {
    fn info(&self) -> RootInfo {
        self.0.info()
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        self.0.regions()
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        self.0.modules()
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let Some(left) = self.1.get().checked_sub(1) else {
            return Err(TypedFailure::new(self.2, "it is gone", "start it again"));
        };
        self.1.set(left);
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

/// An object with fields of every kind. Its class and the parent both declare `health`.
struct World {
    memory: UnityMemory,
    object: u64,
    other: u64,
    texts: [u64; 2],
    slots: u64,
    list: (u64, u64),
    map: (u64, u64),
}

/// The offsets of the fields, which are in this order in the report.
const BASE_HEALTH: u64 = 0x10;
const ARMOR: u64 = 0x14;
const HEALTH: u64 = 0x18;
const ALIVE: u64 = 0x1c;
const SPEED: u64 = 0x20;
const TITLE: u64 = 0x28;
const OWNER: u64 = 0x30;
const MODE: u64 = 0x38;
const SPOT: u64 = 0x40;
const FIELDS: usize = 12;

fn ints(values: impl IntoIterator<Item = i32>) -> Vec<u8> {
    values.into_iter().flat_map(i32::to_le_bytes).collect()
}

impl World {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        let system = memory.class("System", "Object", 0);
        let value = memory.class("System", "ValueType", system);
        let enumeration = memory.class("System", "Enum", value);
        let base = memory.class("Game", "BaseUnit", system);
        let class = memory.class("Game", "Unit", base);
        memory.fields(base, &[("health", 0x10, INT, 0), ("armor", 0x14, INT, 0)]);

        let int = memory.managed_type(INT, 3);
        let (list_class, list_generic) = memory.list_class(system, int);
        let list = memory.list(list_class, int, 3, 4, &ints([1, 2, 3, 4]));
        let map_class = memory.dictionary_class([system, value], [int, int], 12, 16);
        // Slot 1 is free, and slot 3 was never used.
        let entries = ints([5, -1, 7, 70, -1, -1, 8, 80, 6, -1, 9, 90, 0, 0, 0, 0]);
        let map = memory.dictionary(&map_class, [3, 1, 1], 4, &entries);

        let fields: &[(&str, i32, u32, u64)] = &[
            ("health", HEALTH as i32, INT, 0),
            ("alive", ALIVE as i32, BOOL, 0),
            ("speed", SPEED as i32, FLOAT, 0),
            ("title", TITLE as i32, STRING, 0),
            ("owner", OWNER as i32, CLASS, 0),
            ("mode", MODE as i32, VALUE, 0),
            ("spot", SPOT as i32, VALUE, 0),
            ("slots", 0x50, SZARRAY, int),
            ("list", 0x58, GENERIC, list_generic),
            ("map", 0x60, GENERIC, map_class.generic),
        ];
        memory.fields(class, fields);
        let mode = memory.class("Game", "Mode", enumeration);
        memory.fields(mode, &[("value__", 0x10, INT, 0)]);
        let mode = memory.own_type(mode, VALUE, HANDLE);
        memory.field_type(class, 5, mode);
        let inner = memory.class("Game", "Inner", value);
        memory.fields(inner, &[("z", 0x10, INT, 0)]);
        let inner = memory.own_type(inner, VALUE, HANDLE + 1);
        let spot = memory.class("Game", "Spot", value);
        memory.fields(spot, &[("x", 0x10, INT, 0), ("inner", 0x14, VALUE, 0)]);
        memory.field_type(spot, 1, inner);
        let spot = memory.own_type(spot, VALUE, HANDLE + 2);
        memory.field_type(class, 6, spot);

        let array_class = memory.class("", "Int32[]", system);
        memory.own_type(array_class, SZARRAY, int);
        let slots = memory.allocate(0x20 + 64 * 4);
        memory.instance_at(slots, array_class);
        memory.pointer(slots + 0x18, 3);
        memory.put(slots + 0x20, &ints([10, 20, 30]));

        let texts = ["one", "two"].map(|text| {
            let at = memory.allocate(0x20);
            memory.put(at + 0x10, &3i32.to_le_bytes());
            for (index, unit) in text.encode_utf16().enumerate() {
                memory.put(at + 0x14 + index as u64 * 2, &unit.to_le_bytes());
            }
            at
        });
        let [object, other] = [0, 1].map(|_| memory.instance(class));
        for (offset, pointer) in [
            (TITLE, texts[0]),
            (OWNER, object),
            (0x50, slots),
            (0x58, list.0),
            (0x60, map.0),
        ] {
            memory.pointer(object + offset, pointer);
        }
        memory.put(object + BASE_HEALTH, &ints([100, 5, 50, 1]));
        memory.put(object + SPEED, &1.5f32.to_le_bytes());
        memory.put(object + MODE, &[2]);
        memory.put(object + SPOT, &ints([3, 4]));
        // A name is read with what is after it.
        memory.allocate(0x200);
        Self {
            memory,
            object,
            other,
            texts,
            slots,
            list,
            map,
        }
    }

    #[track_caller]
    fn take(&self, select: &[Vec<PathStep>]) -> ManagedSnapshot {
        managed_snapshot(&self.memory, "tag", self.object, select).unwrap()
    }

    /// The difference that a change of the memory makes.
    #[track_caller]
    fn change(&mut self, change: impl FnOnce(&mut Self)) -> ManagedDiff {
        let before = self.take(&[]);
        change(self);
        diff_managed(&before, &self.take(&[])).unwrap()
    }

    fn set(&mut self, offset: u64, bytes: &[u8]) {
        self.memory.put(self.object + offset, bytes);
    }
}

/// A path of keys and positions, such as `fields.3.value`.
fn path(text: &str) -> Vec<PathStep> {
    text.split('.')
        .map(|part| match part.parse() {
            Ok(index) => PathStep::Index(index),
            Err(_) => PathStep::Key(part.into()),
        })
        .collect()
}

/// The path of a change, with names instead of addresses.
fn place(change: &ManagedChange) -> String {
    let steps: Vec<String> = change
        .path
        .iter()
        .map(|step| match step {
            PathStep::Key(key) => key.clone(),
            PathStep::Index(index) => format!("#{index}"),
            PathStep::Field { name, .. } => name.clone().unwrap_or("?".into()),
            PathStep::Item { item } => format!("[{item}]"),
            PathStep::Class { class } => class.clone(),
        })
        .collect();
    steps.join(".")
}

fn places(diff: &ManagedDiff) -> Vec<(Kind, String)> {
    diff.changes
        .iter()
        .map(|change| (change.kind, place(change)))
        .collect()
}

/// The only change, which has to be of this kind and at this place.
#[track_caller]
fn only(diff: &ManagedDiff, kind: Kind, at: &str) -> ManagedChange {
    assert_eq!(places(diff), [(kind, at.to_string())], "{diff:#?}");
    assert_eq!((diff.change_count, diff.changes_truncated), (1, 0));
    diff.changes[0].clone()
}

#[track_caller]
fn refused(before: &ManagedSnapshot, after: &ManagedSnapshot, code: &str) {
    assert_eq!(diff_managed(before, after).unwrap_err().code, code);
    assert_eq!(diff_managed(after, before).unwrap_err().code, code);
}

/// The whole report in a snapshot.
fn report(snapshot: &mut ManagedSnapshot) -> &mut Value {
    match &mut snapshot.selected[0].result {
        Outcome::Value(value) => value,
        other => panic!("{other:?}"),
    }
}

fn fields(snapshot: &mut ManagedSnapshot) -> &mut Vec<Value> {
    report(snapshot)["fields"].as_array_mut().unwrap()
}

#[test]
fn the_same_object_has_no_changes() {
    let mut world = World::new();
    let diff = world.change(|_| {});
    assert!(diff.changes.is_empty(), "{diff:#?}");
    assert_eq!((diff.change_count, diff.not_compared), (0, 0));
    assert_eq!(diff.launch, LaunchMatch::Unverified);
    let Unchanged {
        fields,
        items,
        errors,
        ..
    } = diff.unchanged;
    // The struct has two fields, and the one in it has one.
    assert_eq!((fields, items, errors), (FIELDS + 3, 3 + 3 + 2, 0));

    let snapshot = world.take(&[]);
    assert!(snapshot.complete);
    assert_eq!(snapshot.object, format!("0x{:x}", world.object));
    assert_eq!(snapshot.ty, json!({"name": "Unit", "namespace": "Game"}));
    assert_eq!(snapshot.pid, 42);
}

#[test]
fn single_values_change_in_place() {
    type Change = fn(&mut World);
    let cases: [(Change, &str, Value, Value); 5] = [
        (
            |w| w.set(HEALTH, &[49]),
            "fields.health.value",
            json!(50),
            json!(49),
        ),
        (
            |w| w.set(ARMOR, &ints([-6])),
            "fields.armor.value",
            json!(5),
            json!(-6),
        ),
        (
            |w| w.set(ALIVE, &[0]),
            "fields.alive.value",
            json!(true),
            json!(false),
        ),
        (
            |w| w.set(SPEED, &2.5f32.to_le_bytes()),
            "fields.speed.value",
            json!(1.5),
            json!(2.5),
        ),
        (
            |w| w.set(SPOT + 4, &[9]),
            "fields.spot.value.fields.inner.value.fields.z.value",
            json!(4),
            json!(9),
        ),
    ];
    for (change, at, before, after) in cases {
        let diff = World::new().change(change);
        let found = only(&diff, Kind::Changed, at);
        assert_eq!((found.before, found.after), (Some(before), Some(after)));
        assert!(diff.unchanged.fields >= FIELDS - 1, "{diff:#?}");
    }

    let diff = World::new().change(|w| w.set(MODE, &[3]));
    let found = only(&diff, Kind::Changed, "fields.mode.value");
    assert_eq!(found.before.unwrap()["value"], 2);
    assert_eq!(found.after.unwrap()["value"], 3);
}

#[test]
fn strings_compare_by_text_and_references_by_address() {
    let set = |offset, pointer: fn(&World) -> u64| {
        World::new().change(|world| {
            let pointer = pointer(world);
            world.set(offset, &pointer.to_le_bytes());
        })
    };
    let found = only(
        &set(TITLE, |w| w.texts[1]),
        Kind::Changed,
        "fields.title.value",
    );
    assert_eq!(found.before.unwrap()["text"], "one");
    assert_eq!(found.after.unwrap()["text"], "two");

    let found = only(&set(TITLE, |_| 0), Kind::Changed, "fields.title.value");
    assert_eq!(found.after, Some(Value::Null));

    let found = only(
        &set(OWNER, |w| w.other),
        Kind::Changed,
        "fields.owner.value",
    );
    let (before, after) = (found.before.unwrap(), found.after.unwrap());
    assert_ne!(before["address"], after["address"]);
    assert_eq!(before["managed_class"], after["managed_class"]);

    // A new string with the same text is the same value.
    let diff = World::new().change(|world| {
        let [one, two] = world.texts;
        let text = world.memory.read(one + 0x10, 0x10).unwrap();
        world.memory.put(two + 0x10, &text);
        world.set(TITLE, &two.to_le_bytes());
    });
    assert_eq!(diff.change_count, 0, "{diff:#?}");
}

#[test]
fn a_value_that_becomes_unreadable_is_not_a_changed_value() {
    let mut world = World::new();
    let good = world.take(&[]);
    world.set(TITLE, &0x13u64.to_le_bytes());
    let bad = world.take(&[]);

    let lost = only(
        &diff_managed(&good, &bad).unwrap(),
        Kind::BecameUnreadable,
        "fields.title.value",
    );
    assert_eq!(lost.before.unwrap()["text"], "one");
    assert!(lost.after.is_none());
    assert_eq!(lost.after_error.unwrap()["stage"], "managed_string");

    let back = only(
        &diff_managed(&bad, &good).unwrap(),
        Kind::BecameReadable,
        "fields.title.value",
    );
    assert!(back.before.is_none() && back.before_error.is_some());

    let same = diff_managed(&bad, &bad).unwrap();
    assert_eq!((same.change_count, same.unchanged.errors), (0, 1));

    world.set(TITLE, &0x15u64.to_le_bytes());
    let other = diff_managed(&bad, &world.take(&[])).unwrap();
    only(&other, Kind::ErrorChanged, "fields.title.value");
}

#[test]
fn a_state_that_changes_is_its_own_kind_of_change() {
    let world = World::new();
    let before = world.take(&[]);
    let mut after = before.clone();
    let field = fields(&mut after)[3].as_object_mut().unwrap();
    field.remove("value");
    field.insert("value_state".into(), json!("budget_exhausted"));
    let found = only(
        &diff_managed(&before, &after).unwrap(),
        Kind::StateChanged,
        "fields.alive.value",
    );
    assert_eq!(found.before, Some(json!(true)));
    assert_eq!(found.after_state, Some(json!("budget_exhausted")));
    let same = diff_managed(&after, &after).unwrap();
    assert_eq!((same.change_count, same.unchanged.not_read), (0, 1));
}

#[test]
fn fields_are_matched_by_identity_in_any_order() {
    let mut world = World::new();
    let before = world.take(&[]);
    world.set(BASE_HEALTH, &[99]);
    let mut after = world.take(&[]);
    let list = fields(&mut after);
    list.reverse();
    for (index, field) in list.iter_mut().enumerate() {
        field["index"] = json!(index);
    }

    let diff = diff_managed(&before, &after).unwrap();
    let found = only(&diff, Kind::Changed, "fields.health.value");
    assert_eq!(
        (found.before, found.after),
        (Some(json!(100)), Some(json!(99)))
    );
    let PathStep::Field {
        declaring_class, ..
    } = &found.path[1]
    else {
        panic!("{:?}", found.path);
    };
    let mut before = before;
    let first = &fields(&mut before)[0]["declaring_class"];
    assert_eq!(first["name"], "BaseUnit");
    assert_eq!(first["class"], *declaring_class);
}

#[test]
fn fields_of_one_snapshot_are_added_or_removed() {
    let world = World::new();
    let whole = world.take(&[]);
    let mut less = whole.clone();
    fields(&mut less).remove(2);
    let removed = only(
        &diff_managed(&whole, &less).unwrap(),
        Kind::Removed,
        "fields.health",
    );
    assert_eq!(removed.before.unwrap()["value"], 50);
    assert!(removed.after.is_none());
    let added = only(
        &diff_managed(&less, &whole).unwrap(),
        Kind::Added,
        "fields.health",
    );
    assert_eq!(added.after.unwrap()["value"], 50);

    // Another metadata address is another field, even if the name is the same.
    let mut renewed = whole.clone();
    fields(&mut renewed)[2]["field"] = json!("0x12345678");
    let diff = diff_managed(&whole, &renewed).unwrap();
    let health = || "fields.health".to_string();
    assert_eq!(
        places(&diff),
        [(Kind::Removed, health()), (Kind::Added, health())]
    );

    // A list of fields that was cut off does not say that the field is gone.
    report(&mut less)["fields_truncated"] = json!(true);
    let diff = diff_managed(&whole, &less).unwrap();
    assert_eq!(diff.not_compared, 1, "{diff:#?}");
    assert!(
        places(&diff).iter().all(|(kind, _)| *kind != Kind::Removed),
        "{diff:#?}"
    );
}

#[test]
fn arrays_and_lists_change_by_index() {
    let diff = World::new().change(|w| w.memory.put(w.slots + 0x24, &[21]));
    let found = only(&diff, Kind::Changed, "fields.slots.value.items.[1].value");
    assert_eq!(
        (found.before, found.after),
        (Some(json!(20)), Some(json!(21)))
    );
    assert_eq!(diff.unchanged.items, 2 + 3 + 2);

    // The list takes its fourth element from the room that it had.
    let diff = World::new().change(|w| w.memory.put(w.list.0 + 0x18, &[4]));
    let items: Vec<_> = places(&diff)
        .into_iter()
        .filter(|(_, at)| at.contains(".items."))
        .collect();
    assert_eq!(
        items,
        [(Kind::Added, "fields.list.value.items.[3]".to_string())]
    );
    let diff = World::new().change(|w| w.memory.put(w.list.0 + 0x18, &[2]));
    assert!(
        places(&diff).contains(&(Kind::Removed, "fields.list.value.items.[2]".into())),
        "{diff:#?}"
    );
    assert_eq!(diff.not_compared, 0);
}

#[test]
fn items_past_the_limit_are_not_compared() {
    let mut world = World::new();
    world.memory.pointer(world.slots + 0x18, 64);
    let whole = world.take(&[]);
    let mut cut = whole.clone();
    let slots = &mut fields(&mut cut)[9]["value"];
    slots["items"].as_array_mut().unwrap().truncate(60);
    slots["truncated"] = json!(true);
    let diff = diff_managed(&whole, &cut).unwrap();
    assert_eq!(diff.not_compared, 4, "{diff:#?}");
    assert!(
        places(&diff).iter().all(|(kind, _)| *kind != Kind::Removed),
        "{diff:#?}"
    );
}

#[test]
fn dictionaries_change_by_slot() {
    let entry = |world: &World, slot: u64| world.map.1 + 0x20 + slot * 16;
    let diff = World::new().change(|w| w.memory.put(entry(w, 2) + 12, &[91]));
    let found = only(&diff, Kind::Changed, "fields.map.value.items.[2].value");
    assert_eq!(
        (found.before, found.after),
        (Some(json!(90)), Some(json!(91)))
    );

    // Slot 0 gets another key, which is not a new slot.
    let diff = World::new().change(|w| w.memory.put(entry(w, 0) + 8, &[6]));
    only(&diff, Kind::Changed, "fields.map.value.items.[0].key");

    // The free slot is used again.
    let diff = World::new().change(|w| {
        w.memory.put(entry(w, 1), &ints([4, -1, 8, 80]));
        w.memory.put(w.map.0 + 0x24, &ints([-1, 0]));
    });
    let added = (Kind::Added, "fields.map.value.items.[1]".to_string());
    assert!(places(&diff).contains(&added), "{diff:#?}");
    assert_eq!(diff.unchanged.items, 3 + 3 + 2);
}

#[test]
fn only_selected_parts_are_kept_and_compared() {
    let mut world = World::new();
    let select = [path("type.name"), path("fields.2.value"), path("fields.99")];
    let before = world.take(&select);
    assert_eq!(before.selected.len(), 3);
    assert_eq!(before.selected[1].result, Outcome::Value(json!(50)));
    assert!(matches!(before.selected[1].path[1], PathStep::Field { .. }));
    assert_eq!(before.missing().collect::<Vec<_>>(), [&select[2][..]]);

    world.set(ALIVE, &[0]);
    let diff = diff_managed(&before, &world.take(&select)).unwrap();
    assert_eq!(diff.change_count, 0, "{diff:#?}");
    world.set(HEALTH, &[1]);
    let diff = diff_managed(&before, &world.take(&select)).unwrap();
    only(&diff, Kind::Changed, "fields.health.value");

    // Paths of only one of them are listed.
    let more = world.take(&[path("fields.2.value"), path("fields.3.value")]);
    let diff = diff_managed(&before, &more).unwrap();
    only(&diff, Kind::Changed, "fields.health.value");
    assert_eq!((diff.only_before.len(), diff.only_after.len()), (2, 1));
    refused(
        &before,
        &world.take(&[path("fields.3.value")]),
        "SnapshotSelectionMismatch",
    );
}

#[test]
fn a_selected_value_can_become_unreadable_or_go_away() {
    let mut world = World::new();
    let select = [path("fields.5.value"), path("fields.10.value.items.2")];
    let before = world.take(&select);
    world.set(TITLE, &0x13u64.to_le_bytes());
    world.memory.put(world.list.0 + 0x18, &[2]);
    let diff = diff_managed(&before, &world.take(&select)).unwrap();
    assert_eq!(
        places(&diff),
        [
            (Kind::BecameUnreadable, "fields.title.value".to_string()),
            (Kind::Removed, "fields.list.value.items.[2]".to_string()),
        ]
    );
}

#[test]
fn at_most_256_changes_are_listed() {
    let world = World::new();
    let mut before = world.take(&[]);
    let value = |index: i32, offset: i32| json!({"index": index, "value": index + offset});
    let items = |offset| -> Value { (0..300).map(|index| value(index, offset)).collect() };
    fields(&mut before)[9]["value"]["items"] = items(0);
    let mut after = before.clone();
    fields(&mut after)[9]["value"]["items"] = items(1);
    let diff = diff_managed(&before, &after).unwrap();
    assert_eq!(MAX_MANAGED_CHANGES, 256);
    assert_eq!(diff.changes.len(), 256);
    assert_eq!((diff.change_count, diff.changes_truncated), (300, 44));
    assert!(place(&diff.changes[255]).contains("[255]"));
}

#[test]
fn another_address_is_a_replacement_that_is_not_compared() {
    let world = World::new();
    let before = world.take(&[]);
    let after = managed_snapshot(&world.memory, "other", world.other, &[]).unwrap();
    let diff = diff_managed(&before, &after).unwrap();
    let replaced = diff.replaced.unwrap();
    assert_eq!(replaced.before.object, format!("0x{:x}", world.object));
    assert_eq!(replaced.after.object, format!("0x{:x}", world.other));
    assert_eq!(diff.change_count, 0);
    assert_eq!(diff.unchanged, Unchanged::default());
}

#[test]
fn snapshots_of_other_classes_targets_and_launches_are_refused() {
    let mut world = World::new();
    let mut before = world.take(&[]);
    before.process_start_time = Some(1);
    before.provider = Some("process".into());
    before.binary_id = Some("abc".into());
    let same = diff_managed(&before, &before).unwrap();
    assert_eq!(same.launch, LaunchMatch::Verified);

    let with = |change: fn(&mut ManagedSnapshot)| {
        let mut after = before.clone();
        change(&mut after);
        after
    };
    for (after, code) in [
        (with(|s| s.pid = 43), "SnapshotTargetMismatch"),
        (
            with(|s| s.binary_id = Some("def".into())),
            "SnapshotTargetMismatch",
        ),
        (
            with(|s| s.process_start_time = Some(2)),
            "SnapshotLaunchMismatch",
        ),
        (
            with(|s| s.provider = Some("dma".into())),
            "SnapshotProviderMismatch",
        ),
    ] {
        refused(&before, &after, code);
    }

    let class = world.memory.class("Game", "Unit", 0);
    world.memory.instance_at(world.object, class);
    world.memory.allocate(0x200);
    let plain = World::new().take(&[]);
    refused(&plain, &world.take(&[]), "SnapshotClassMismatch");
}

#[test]
fn files_of_other_kinds_and_schemas_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.json");
    let world = World::new();
    let managed = world.take(&[path("fields.2.value"), path("fields.10.value.items.1")]);
    managed.save(&file).unwrap();
    assert_eq!(ManagedSnapshot::load(&file).unwrap(), managed);
    let error = Snapshot::load(&file).unwrap_err();
    assert_eq!(error.code, "SnapshotKindMismatch");
    assert!(error.fix.contains("unity-diff"), "{error:?}");

    let mut text = serde_json::to_value(&managed).unwrap();
    text["schema"] = json!(99);
    std::fs::write(&file, text.to_string()).unwrap();
    let error = ManagedSnapshot::load(&file).unwrap_err();
    assert_eq!(error.code, "SnapshotSchemaMismatch");

    let raw = snapshot(&world.memory, "raw", None, None, 1024, 1024).unwrap();
    raw.save(&file).unwrap();
    let error = ManagedSnapshot::load(&file).unwrap_err();
    assert_eq!(error.code, "SnapshotKindMismatch");
    assert!(error.fix.contains("mem diff"), "{error:?}");

    for text in ["{", "{}", r#"{"kind":"unity_managed","schema":1}"#] {
        std::fs::write(&file, text).unwrap();
        let error = ManagedSnapshot::load(&file).unwrap_err();
        assert_eq!(error.code, "SnapshotInvalid", "{text}");
    }
    let error = ManagedSnapshot::load(&dir.path().join("none.json")).unwrap_err();
    assert_eq!(error.code, "SnapshotReadFailed");
}

#[test]
fn a_target_that_ends_during_the_inspection_gives_no_snapshot() {
    let object = World::new().object;
    let ends = Ends(World::new().memory, Cell::new(usize::MAX), "ReadFailed");
    managed_snapshot(&ends, "a", object, &[]).unwrap();
    let reads = usize::MAX - ends.1.get();
    assert!(reads > 20);
    for code in ["ReadFailed", "BridgeTimeout"] {
        for count in 0..reads {
            let ends = Ends(World::new().memory, Cell::new(count), code);
            let error = managed_snapshot(&ends, "a", object, &[]).unwrap_err();
            let expected = ["ManagedObjectUnreadable", "ManagedObjectChanged", code];
            assert!(
                expected.contains(&error.code.as_str()),
                "{count}: {error:?}"
            );
        }
    }
}

#[test]
fn a_failed_save_keeps_the_snapshot_that_was_there() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.json");
    let mut world = World::new();
    let first = world.take(&[]);
    first.save(&file).unwrap();
    world.set(HEALTH, &[1]);

    // What is written first cannot be, as its place is taken.
    let taken = file.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::create_dir(&taken).unwrap();
    let error = world.take(&[]).save(&file).unwrap_err();
    assert_eq!(error.code, "SnapshotWriteFailed");
    assert_eq!(ManagedSnapshot::load(&file).unwrap(), first);

    std::fs::remove_dir(&taken).unwrap();
    let second = world.take(&[]);
    second.save(&file).unwrap();
    assert_eq!(ManagedSnapshot::load(&file).unwrap(), second);
}
