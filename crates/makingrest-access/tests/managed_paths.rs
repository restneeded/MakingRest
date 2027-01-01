//! The paths from the static fields of synthetic classes to an object, which can change meanwhile.

#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::{
    EdgeKind, ManagedPaths, MemoryAccess, ModuleInfo, Region, RootInfo, managed_paths,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::json;
use std::cell::{Cell, RefCell};
use unity_memory::*;

const VALUE: u32 = 0x11 << 16;
const CLASS: u32 = 0x12 << 16;
const GENERIC: u32 = 0x15 << 16;
const INT_PTR: u32 = 0x18 << 16;
const OBJECT_TYPE: u32 = 0x1c << 16;
const SZARRAY: u32 = 0x1d << 16;
const STATIC: u32 = 0x10;
/// Nothing can be read there.
const NOWHERE: u64 = 0x7000_0000_0000;

const CACHED_PTR: u64 = 0x10;
const A: u64 = 0x18;
const B: u64 = 0x20;
/// Where a native Transform has its scene.
const SCENE: u64 = 0x88;

type Change = Box<dyn FnOnce(&mut UnityMemory) + Send>;
type Field<'a> = (&'a str, i32, u32, u64);

/// Loaded classes, of which `Unit` and `Tower` have native objects and the references `a` and `b`.
struct World {
    memory: RefCell<UnityMemory>,
    metadata: Metadata,
    /// Made once, after the next read at this address.
    during: RefCell<Option<(u64, Change)>>,
    /// Reads at this address fail with this code.
    fails: Cell<Option<(u64, &'static str)>>,
    /// How often an address was read.
    watched: Cell<(u64, usize)>,
    /// System.Object and System.ValueType.
    system: [u64; 2],
    /// System.Array.
    array: u64,
    engine: u64,
    unit: u64,
    tower: u64,
    /// The type of a reference.
    reference: u64,
}

impl MemoryAccess for World {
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
        let module = self.memory.borrow().game_assembly();
        let module = module.map(|(base, size)| ModuleInfo {
            name: "GameAssembly.dll".into(),
            base,
            size,
            path: "C:\\game\\GameAssembly.dll".into(),
        });
        Ok(module.into_iter().collect())
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        if let Some((at, code)) = self.fails.get()
            && at == address
        {
            return Err(TypedFailure::new(code, "it is gone", "start it again"));
        }
        let (watched, count) = self.watched.get();
        if watched == address {
            self.watched.set((watched, count + 1));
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

impl World {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        let metadata = memory.metadata(1000);
        let base = memory.class("System", "Object", 0);
        let value = memory.class("System", "ValueType", base);
        let array = memory.class("System", "Array", base);
        let engine = memory.class("UnityEngine", "Object", base);
        memory.fields(engine, &[("m_CachedPtr", CACHED_PTR as i32, INT_PTR, 0)]);
        let [unit, tower] = ["Unit", "Tower"].map(|name| {
            let class = memory.class("Game", name, engine);
            memory.fields(
                class,
                &[("a", A as i32, CLASS, 5), ("b", B as i32, CLASS, 5)],
            );
            class
        });
        memory.load(&metadata, 0, base, OBJECT_TYPE);
        for (slot, class) in (1..).zip([value, array, engine, unit, tower]) {
            memory.load(&metadata, slot, class, CLASS);
        }
        let reference = memory.managed_type(CLASS, 5);
        Self {
            memory: RefCell::new(memory),
            metadata,
            during: RefCell::new(None),
            fails: Cell::new(None),
            watched: Cell::new((0, 0)),
            system: [base, value],
            array,
            engine,
            unit,
            tower,
            reference,
        }
    }

    fn native(&self, id: i32) -> u64 {
        let mut memory = self.memory.borrow_mut();
        let native = memory.allocate(0x40);
        memory.put(native + 8, &id.to_le_bytes());
        native
    }

    fn units<const N: usize>(&self) -> [u64; N] {
        std::array::from_fn(|index| {
            let native = self.native(index as i32 + 1);
            let object = self.memory.borrow_mut().instance(self.unit);
            self.point(object + CACHED_PTR, native);
            object
        })
    }

    fn point(&self, address: u64, value: u64) {
        self.memory.borrow_mut().pointer(address, value);
    }

    /// Loads a class with these static fields, and returns it and its storage.
    fn statics(&self, slot: u64, name: &str, fields: &[Field]) -> (u64, u64) {
        let mut memory = self.memory.borrow_mut();
        let class = memory.class("Game", name, self.system[0]);
        memory.load(&self.metadata, slot, class, CLASS);
        let fields: Vec<_> = fields
            .iter()
            .map(|&(name, offset, bits, data)| (name, offset, bits | STATIC, data))
            .collect();
        memory.fields(class, &fields);
        let storage = memory.statics(class, 0x100);
        (class, storage)
    }

    /// A class with one static reference to each of these objects: `s0`, `s1` and so on.
    fn holds(&self, slot: u64, name: &str, objects: &[u64]) -> (u64, u64) {
        let names: Vec<_> = (0..objects.len()).map(|at| format!("s{at}")).collect();
        let fields: Vec<_> = (0..)
            .zip(&names)
            .map(|(at, name)| (name.as_str(), at * 8, CLASS, 5))
            .collect();
        let (class, storage) = self.statics(slot, name, &fields);
        self.memory.borrow_mut().put(storage, &words(objects));
        (class, storage)
    }

    /// A class with a static array of each of these: `all0`, `all1` and so on.
    fn arrays(&self, slot: u64, arrays: &[Vec<u64>]) {
        let names: Vec<_> = (0..arrays.len()).map(|at| format!("all{at}")).collect();
        let fields: Vec<_> = (0..)
            .zip(&names)
            .map(|(at, name)| (name.as_str(), at * 8, SZARRAY, self.reference))
            .collect();
        let (_, storage) = self.statics(slot, "Arrays", &fields);
        for (at, items) in (0..).zip(arrays) {
            let array = self.array(items);
            self.point(storage + at * 8, array);
        }
    }

    fn array(&self, items: &[u64]) -> u64 {
        let mut memory = self.memory.borrow_mut();
        let class = memory.class("Game", "Unit[]", self.array);
        memory.own_type(class, SZARRAY, self.reference);
        let array = memory.allocate(0x20 + items.len() * 8);
        memory.instance_at(array, class);
        memory.pointer(array + 0x18, items.len() as u64);
        memory.put(array + 0x20, &words(items));
        array
    }

    /// Loads a struct, and returns the handle that fields of it have.
    fn value_type(&self, slot: u64, name: &str, fields: &[Field]) -> u64 {
        let mut memory = self.memory.borrow_mut();
        let class = memory.class("Game", name, self.system[1]);
        memory.fields(class, fields);
        memory.load(&self.metadata, slot, class, VALUE)
    }

    /// Puts an object in the first of two new scenes. Returns its native Transform and the scenes.
    fn scenes(&self, object: u64) -> (u64, [u64; 2]) {
        let mut memory = self.memory.borrow_mut();
        let component = memory.class("UnityEngine", "Component", self.engine);
        memory.load(&self.metadata, 9, component, CLASS);
        let unit = self.unit;
        memory.pointer(unit + 0x58, component);
        let native = memory.word(object + CACHED_PTR);
        let owner = memory.allocate(0x60);
        let components = memory.allocate(0x20);
        let transform = memory.allocate(0xb0);
        memory.pointer(components + 8, transform);
        memory.pointer(components + 0x18, native);
        memory.pointer(native + 0x20, owner);
        memory.pointer(owner + 0x20, components);
        memory.put(owner + 0x30, &2u32.to_le_bytes());
        memory.transforms(&[(transform, owner, -1)]);
        let scenes = ["First", "Second"].map(|name| memory.unity_scene(-5, name, "", 1, 2));
        memory.pointer(transform + SCENE, scenes[0]);
        (transform, scenes)
    }

    /// Changes the memory after the next read at `address`.
    fn tear(&self, address: u64, change: impl FnOnce(&mut UnityMemory) + Send + 'static) {
        *self.during.borrow_mut() = Some((address, Box::new(change)));
    }

    #[track_caller]
    fn paths(&self, target: u64, depth: usize) -> ManagedPaths {
        self.try_paths(target, depth).unwrap()
    }

    fn try_paths(&self, target: u64, depth: usize) -> WbResult<ManagedPaths> {
        // A name is read with what is after it.
        self.memory.borrow_mut().allocate(0x200);
        let found = managed_paths(self, target, depth)?;
        assert!(self.during.borrow().is_none(), "nothing read there");
        assert!(found.paths.len() <= 64 && found.visited <= 256 && found.edges <= 512);
        assert_eq!(found.provenance, "managed_static");
        for path in &found.paths {
            assert_eq!(path.provenance, "managed_static");
            assert!((1..=depth).contains(&path.hops.len()), "{path:#?}");
            assert!(path.hops[0].source.is_none());
            assert_eq!(path.hops.last().unwrap().target.address, hex(target));
            for pair in path.hops.windows(2) {
                let source = pair[1].source.as_ref().unwrap();
                assert_eq!(source.address, pair[0].target.address);
            }
        }
        Ok(found)
    }
}

fn words(values: &[u64]) -> Vec<u8> {
    values.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn hex(address: u64) -> String {
    format!("0x{address:x}")
}

fn labels(found: &ManagedPaths) -> Vec<&str> {
    found.paths.iter().map(|path| path.label.as_str()).collect()
}

#[track_caller]
fn assert_terminal(found: &ManagedPaths, address: u64, code: &str) {
    assert_eq!(found.terminal, 1, "{found:#?}");
    assert_eq!(found.terminals[0].object.address, hex(address));
    assert_eq!(found.terminals[0].error.code, code, "{found:#?}");
    assert!(found.target.error.is_none() && !found.complete);
}

#[track_caller]
fn assert_dropped(found: &ManagedPaths, code: &str, paths: usize) {
    let error = found.target.error.as_ref();
    assert_eq!(error.unwrap().code, code, "{found:#?}");
    assert!(found.paths.is_empty() && !found.complete, "{found:#?}");
    assert_eq!(found.paths_discarded, paths, "{found:#?}");
}

#[test]
fn a_static_field_is_the_root_of_a_path() {
    let world = World::new();
    let [target, other] = world.units();
    let (class, _) = world.holds(20, "Roots", &[other, 0, target]);
    let found = world.paths(target, 1);
    assert_eq!(labels(&found), ["Game.Roots.s2"]);
    assert!(found.complete && !found.truncated, "{found:#?}");
    assert_eq!((found.classes.loaded, found.classes.with_statics), (7, 1));
    assert_eq!((found.visited, found.edges, found.depth_limited), (0, 2, 1));
    let native = found.target.lifetime.unwrap().native.unwrap();
    assert_eq!(native.instance_id, 1);

    let path = &serde_json::to_value(&found).unwrap()["paths"][0];
    let end = |address, name| {
        json!({
            "address": hex(address),
            "class": hex(if name == "Unit" { world.unit } else { class }),
            "type": {"name": name, "namespace": "Game"},
        })
    };
    assert_eq!(path["provenance"], "managed_static");
    assert_eq!(path["root"], end(class, "Roots"));
    let hop = &path["hops"][0];
    assert_eq!(hop["target"], end(target, "Unit"));
    assert_eq!(
        (&hop["label"], &hop["kind"]),
        (&json!("s2"), &json!("reference"))
    );
    assert!(hop.get("source").is_none() && hop["path"].is_array());
}

#[test]
fn other_depths_are_refused() {
    let world = World::new();
    let [target] = world.units();
    for depth in [0, 5, usize::MAX] {
        let error = world.try_paths(target, depth).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
    }
}

#[test]
fn nested_structs_in_static_fields_have_the_path_through_them() {
    let world = World::new();
    let [target, other] = world.units();
    let inner = world.value_type(31, "Inner", &[("leader", 0x18, CLASS, 5)]);
    let fields = [("first", 0x10, CLASS, 5), ("inner", 0x18, VALUE, inner)];
    let outer = world.value_type(32, "Outer", &fields);
    let (_, storage) = world.statics(20, "Roots", &[("state", 8, VALUE, outer)]);
    world.point(storage + 8, other);
    world.point(storage + 0x18, target);
    let found = world.paths(target, 1);
    assert_eq!(
        labels(&found),
        ["Game.Roots.state.inner.leader"],
        "{found:#?}"
    );
    assert!(found.paths[0].hops[0].path.len() >= 3);
    assert!(found.complete, "{found:#?}");
}

#[test]
fn static_arrays_lists_and_dictionaries_lead_to_their_items() {
    let world = World::new();
    let [target, other] = world.units();
    let array = world.array(&[other, 0, target]);
    let (list, dictionary, list_type, dictionary_type);
    {
        let mut memory = world.memory.borrow_mut();
        let (class, generic) = memory.list_class(world.system[0], world.reference);
        // The third is past the size.
        let items = words(&[other, target, target]);
        (list, _) = memory.list(class, world.reference, 2, 3, &items);
        list_type = generic;
        let types = [world.reference; 2];
        let class = memory.dictionary_class(world.system, types, 0x10, 0x18);
        let link = |hash: i32| [hash.to_le_bytes(), (-1i32).to_le_bytes()].concat();
        let entries = [
            link(7),
            words(&[target, other]),
            link(-1),
            words(&[target, target]),
            link(8),
            words(&[other, target]),
        ]
        .concat();
        (dictionary, _) = memory.dictionary(&class, [3, 1, 1], 3, &entries);
        dictionary_type = class.generic;
    }
    let fields = [
        ("array", 0, SZARRAY, world.reference),
        ("list", 8, GENERIC, list_type),
        ("map", 0x10, GENERIC, dictionary_type),
    ];
    let (_, storage) = world.statics(20, "Roots", &fields);
    let collections = words(&[array, list, dictionary]);
    world.memory.borrow_mut().put(storage, &collections);
    let found = world.paths(target, 2);
    assert_eq!(
        labels(&found),
        [
            "Game.Roots.array[2]",
            "Game.Roots.list[1]",
            "Game.Roots.map[0].key",
            "Game.Roots.map[2].value",
        ]
    );
    assert!(found.complete, "{found:#?}");

    // A collection can be the target itself.
    let found = world.paths(array, 1);
    assert_eq!(labels(&found), ["Game.Roots.array"]);
    assert_eq!(found.paths[0].hops[0].kind, EdgeKind::Collection);

    // Only one class of a list is in the table, which is not enough to find that.
    let error = world.try_paths(list, 1).unwrap_err();
    assert_eq!(error.code, "ManagedClassesUnavailable");
}

#[test]
fn a_path_has_up_to_four_references() {
    let world = World::new();
    let units: [u64; 5] = world.units();
    world.holds(20, "Roots", &[units[0]]);
    for pair in units.windows(2) {
        world.point(pair[0] + B, pair[1]);
    }
    let all = ["Game.Roots.s0", " -> b", " -> b", " -> b"];
    for length in 1..=4 {
        for depth in 1..=4 {
            let found = world.paths(units[length - 1], depth);
            let expected = (length <= depth).then(|| all[..length].concat());
            assert_eq!(labels(&found), Vec::from_iter(expected.as_deref()));
            assert!(found.complete, "{found:#?}");
            assert_eq!(found.depth_limited, usize::from(length > depth));
        }
    }
    assert!(world.paths(units[4], 4).paths.is_empty());
}

#[test]
fn roots_are_in_the_order_of_the_metadata_after_the_image_of_the_target() {
    let world = World::new();
    let [target, middle] = world.units();
    world.point(middle + A, target);
    world.holds(700, "Last", &[target]);
    world.holds(20, "First", &[middle, target]);
    let (own, _) = world.holds(900, "Own", &[target]);
    let image = world.memory.borrow().word(world.unit);
    world.point(own, image);
    let found = world.paths(target, 2);
    // Shorter paths are first.
    let expected = [
        "Game.Own.s0",
        "Game.First.s1",
        "Game.Last.s0",
        "Game.First.s0 -> a",
    ];
    assert_eq!(labels(&found), expected);
    assert!(found.complete, "{found:#?}");
    let again = world.paths(target, 2);
    assert_eq!(
        serde_json::to_value(found).unwrap(),
        serde_json::to_value(again).unwrap()
    );
}

#[test]
fn a_target_inside_of_a_holder_has_the_label_of_its_field() {
    let world = World::new();
    let [target] = world.units();
    let slot = world.value_type(31, "Slot", &[("unit", 0x10, CLASS, 5)]);
    let array = world.array(&[0, target]);
    let holder = {
        let mut memory = world.memory.borrow_mut();
        let class = memory.class("Game", "Holder", world.system[0]);
        memory.load(&world.metadata, 30, class, CLASS);
        let fields = [
            ("slot", 0x10, VALUE, slot),
            ("units", 0x18, SZARRAY, world.reference),
            // Of the class, and so not on the way through the object.
            ("shared", 0, CLASS | STATIC, 5),
        ];
        memory.fields(class, &fields);
        let storage = memory.statics(class, 0x10);
        memory.pointer(storage, target);
        memory.instance(class)
    };
    world.point(holder + 0x10, target);
    world.point(holder + 0x18, array);
    world.holds(20, "Roots", &[holder]);
    let found = world.paths(target, 2);
    let expected = [
        "Game.Holder.shared",
        "Game.Roots.s0 -> slot.unit",
        "Game.Roots.s0 -> units[1]",
    ];
    assert_eq!(labels(&found), expected);
    assert!(found.complete, "{found:#?}");
    assert_eq!(found.class_only, 1);
}

#[test]
fn shared_objects_are_read_once_and_cycles_end() {
    let world = World::new();
    let [left, right, shared, target] = world.units();
    world.holds(20, "Roots", &[left, right]);
    for (object, a, b) in [
        (left, shared, left),
        (right, shared, left),
        (shared, target, right),
        (target, shared, target),
    ] {
        world.point(object + A, a);
        world.point(object + B, b);
    }
    world.watched.set((shared + A, 0));
    let found = world.paths(target, 4);
    let expected = [
        "Game.Roots.s0 -> a -> a",
        "Game.Roots.s1 -> a -> a",
        "Game.Roots.s1 -> b -> a -> a",
    ];
    assert_eq!(labels(&found), expected);
    assert_eq!(world.watched.get().1, 1);
    assert_eq!(found.visited, 3);
    assert!(found.complete, "{found:#?}");
}

#[test]
fn paths_are_limited() {
    let world = World::new();
    let [target] = world.units();
    world.arrays(20, &[vec![target; 40], vec![target; 40]]);
    let found = world.paths(target, 1);
    assert_eq!(found.paths.len(), 64);
    assert_eq!(found.paths[63].label, "Game.Arrays.all1[23]");
    assert!(found.paths_truncated && found.truncated && !found.complete);
}

#[test]
fn inspected_objects_are_limited() {
    let world = World::new();
    let units: [u64; 300] = world.units();
    let [target] = world.units();
    world.point(units[255] + A, target);
    world.point(units[256] + A, target);
    let arrays: Vec<_> = units.chunks(50).map(<[u64]>::to_vec).collect();
    world.arrays(20, &arrays);
    let found = world.paths(target, 2);
    assert_eq!((found.visited, found.nodes_omitted), (256, 44));
    assert_eq!(labels(&found), ["Game.Arrays.all5[5] -> a"]);
    assert!(found.truncated && !found.complete);
}

#[test]
fn references_are_limited() {
    let world = World::new();
    let [target, other] = world.units();
    world.arrays(20, &vec![vec![other; 60]; 9]);
    world.holds(21, "Late", &[target]);
    let found = world.paths(target, 2);
    assert_eq!((found.edges, found.edges_omitted), (512, 9 * 61 - 512));
    assert_eq!((found.classes.inspected, found.classes.omitted), (1, 1));
    assert_eq!((found.visited, found.nodes_omitted), (0, 1));
    assert!(found.paths.is_empty() && found.truncated && !found.complete);
}

#[test]
fn inspected_classes_are_limited() {
    let world = World::new();
    let [target] = world.units();
    for slot in 20..540 {
        let objects = if slot == 530 || slot == 540 - 1 {
            [target]
        } else {
            [0]
        };
        world.holds(slot, "Many", &objects);
    }
    let found = world.paths(target, 1);
    // Those from 20 to 531 are inspected.
    assert_eq!((found.classes.inspected, found.classes.omitted), (512, 8));
    assert_eq!(found.paths.len(), 1);
    assert!(found.truncated && !found.complete);
}

#[test]
fn a_dead_object_in_a_static_field_ends_only_its_own_branch() {
    for (offset, value, code) in [
        (CACHED_PTR, 0, "ManagedObjectNativeNull"),
        (0, 0, "ManagedObjectUnreadable"),
        (CACHED_PTR, NOWHERE, "ManagedObjectUnreadable"),
    ] {
        // The dead one is in a static field, or in an object that one has.
        for length in [1, 2] {
            let world = World::new();
            let [dead, live, target] = world.units();
            world.point(dead + A, target);
            world.point(live + A, target);
            world.point(dead + offset, value);
            if length == 1 {
                world.holds(20, "Roots", &[dead, live]);
            } else {
                world.point(live + B, dead);
                world.holds(20, "Roots", &[live]);
            }
            let found = world.paths(target, 3);
            let expected = ["Game.Roots.s1 -> a", "Game.Roots.s0 -> a"][length - 1];
            assert_eq!(labels(&found), [expected]);
            assert_terminal(&found, dead, code);
            assert_eq!(found.terminals[0].depth, length);
        }
    }
}

#[test]
fn a_dead_target_has_no_paths() {
    let world = World::new();
    let [target] = world.units();
    world.holds(20, "Roots", &[target]);
    world.point(target + CACHED_PTR, 0);
    let found = world.paths(target, 2);
    assert_dropped(&found, "ManagedObjectNativeNull", 0);
    assert!(found.target.lifetime.is_none());
    world.point(target, 0);
    let error = world.try_paths(target, 2).unwrap_err();
    assert_eq!(error.code, "ManagedObjectUnreadable");
}

#[test]
fn a_target_that_changes_drops_all_paths() {
    for code in [
        "ManagedObjectReplaced",
        "ManagedObjectMoved",
        "ManagedObjectDisappeared",
    ] {
        for class in [false, true] {
            // While its static field is read, and while an object that leads to it is.
            for late in [false, true] {
                let world = World::new();
                let [target, middle] = world.units();
                world.point(middle + A, target);
                let (_, storage) = world.holds(20, "Roots", &[target, middle]);
                // `target` has the id 1.
                let (same, another, tower) = (world.native(1), world.native(99), world.tower);
                let at = if late { middle + A } else { storage };
                world.tear(at, move |memory| match (code, class) {
                    ("ManagedObjectReplaced", true) => memory.pointer(target, tower),
                    ("ManagedObjectReplaced", _) => memory.pointer(target + CACHED_PTR, another),
                    ("ManagedObjectMoved", _) => memory.pointer(target + CACHED_PTR, same),
                    (_, true) => memory.pointer(target, 0),
                    _ => memory.pointer(target + CACHED_PTR, 0),
                });
                let found = world.paths(target, 2);
                let error = found.target.error.as_ref();
                assert_eq!(error.map(|error| error.code), Some(code), "{found:#?}");
                assert!(found.paths.is_empty() && !found.complete);
                let before = found.target.lifetime.unwrap();
                assert_eq!(before.native.unwrap().instance_id, 1);
                if late {
                    assert!(found.paths_discarded > 0, "{found:#?}");
                }
            }
        }
    }
}

#[test]
fn a_target_whose_scene_changes_drops_all_paths() {
    for destroyed in [false, true] {
        let world = World::new();
        let [target, middle] = world.units();
        world.point(middle + A, target);
        world.holds(20, "Roots", &[target, middle]);
        let (transform, scenes) = world.scenes(target);
        assert_eq!(world.paths(target, 2).paths.len(), 2);
        world.tear(middle + A, move |memory| {
            if destroyed {
                memory.pointer(target + CACHED_PTR, 0);
                memory.put(scenes[0] + 0x9c, &0i32.to_le_bytes());
            } else {
                memory.pointer(transform + SCENE, scenes[1]);
            }
        });
        let found = world.paths(target, 2);
        assert_dropped(&found, "ManagedObjectSceneChanged", 2);
        let scene = found.target.lifetime.unwrap().scene.unwrap();
        assert_eq!(scene.address, scenes[0]);
    }
}

#[test]
fn a_target_that_changes_after_its_last_reference_drops_all_paths() {
    let world = World::new();
    let [target, other] = world.units();
    world.holds(20, "Roots", &[target, other]);
    let tower = world.tower;
    world.tear(other + B, move |memory| memory.pointer(target, tower));
    let found = world.paths(target, 2);
    assert_dropped(&found, "ManagedObjectReplaced", 1);
}

#[test]
fn a_referrer_that_changes_ends_only_its_own_branch() {
    for code in [
        "ManagedObjectReplaced",
        "ManagedObjectMoved",
        "ManagedObjectDisappeared",
        "ManagedObjectSceneChanged",
    ] {
        let world = World::new();
        let [torn, live, target] = world.units();
        world.point(torn + A, target);
        world.point(live + A, target);
        world.holds(20, "Roots", &[torn, live]);
        let (transform, scenes) = world.scenes(torn);
        // `torn` has the id 1.
        let (same, another) = (world.native(1), world.native(99));
        {
            // The moved one is the same component of the same GameObject.
            let mut memory = world.memory.borrow_mut();
            let native = memory.word(torn + CACHED_PTR);
            let owner = memory.word(native + 0x20);
            memory.pointer(same + 0x20, owner);
        }
        world.tear(torn + A, move |memory| match code {
            "ManagedObjectReplaced" => memory.pointer(torn + CACHED_PTR, another),
            "ManagedObjectMoved" => memory.pointer(torn + CACHED_PTR, same),
            "ManagedObjectDisappeared" => memory.pointer(torn, 0),
            _ => memory.pointer(transform + SCENE, scenes[1]),
        });
        let found = world.paths(target, 2);
        assert_eq!(labels(&found), ["Game.Roots.s1 -> a"]);
        assert_terminal(&found, torn, code);
    }
}

#[test]
fn what_cannot_be_read_is_a_gap_and_the_other_roots_stay() {
    // The storage, a static field's type, all fields of a class, and a class of the table.
    for case in 0..4 {
        let world = World::new();
        let [target] = world.units();
        let (bad, _) = world.holds(20, "Bad", &[target]);
        world.holds(21, "Good", &[target]);
        match case {
            0 => world.point(bad + 0xb8, NOWHERE),
            1 => world.memory.borrow_mut().field_type(bad, 0, NOWHERE),
            2 => world.point(bad + 0x80, NOWHERE),
            _ => world.point(bad + 0x78, 0),
        }
        let found = world.paths(target, 2);
        assert_eq!(labels(&found), ["Game.Good.s0"], "{case}");
        assert!(found.gap_count > 0 && !found.complete, "{found:#?}");
        assert!(!found.truncated && found.target.error.is_none());
        let source = found.gaps[0].source.as_ref();
        let expected = (case < 3).then(|| hex(bad));
        assert_eq!(source.map(|source| source.address.clone()), expected);
    }
}

#[test]
fn a_runtime_without_a_table_of_classes_is_an_error() {
    let world = World::new();
    let [target] = world.units();
    world.holds(20, "Roots", &[target]);
    world.point(world.metadata.pointers, 0);
    let error = world.try_paths(target, 2).unwrap_err();
    assert_eq!(error.code, "ManagedClassesUnavailable");
}

#[test]
fn a_bridge_that_stops_is_an_error_of_the_whole_search() {
    // At the table, a static field, an object, and the target.
    for case in 0..4 {
        let world = World::new();
        let [target, middle] = world.units();
        let (_, storage) = world.holds(20, "Roots", &[middle]);
        world.point(middle + A, target);
        let at = [world.metadata.header, storage, middle + A, target][case];
        world.fails.set(Some((at, "BridgeExited")));
        let error = world.try_paths(target, 2).unwrap_err();
        assert_eq!(error.code, "BridgeExited", "{case}");
    }
}
