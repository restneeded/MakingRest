//! The managed references between synthetic objects, which can change while they are followed.

#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::{
    EdgeKind, ManagedRefs, MemoryAccess, ModuleInfo, NodeState, RefNode, Region, RootInfo,
    managed_refs,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use unity_memory::*;

const INT: u32 = 0x08 << 16;
const STRING: u32 = 0x0e << 16;
const PTR: u32 = 0x0f << 16;
const VALUE: u32 = 0x11 << 16;
const CLASS: u32 = 0x12 << 16;
const GENERIC: u32 = 0x15 << 16;
const INT_PTR: u32 = 0x18 << 16;
const SZARRAY: u32 = 0x1d << 16;
const VALUE_TYPE: u32 = 0x80 << 24;
/// Stands for a handle into the metadata. Nothing can be read there.
const HANDLE: u64 = 0x7000_0000_0000;

const CACHED_PTR: u64 = 0x10;
const A: u64 = 0x18;
const B: u64 = 0x20;
const C: u64 = 0x28;

type Change = Box<dyn FnOnce(&mut UnityMemory) + Send>;

/// Objects with native ones, whose class `Unit` has the references `a`, `b` and `c`.
struct Graph {
    memory: RefCell<UnityMemory>,
    /// Made once, after the next read at this address.
    during: RefCell<Option<(u64, Change)>>,
    /// Reads at this address fail with this code.
    fails: Cell<Option<(u64, &'static str)>>,
    /// How often an address was read.
    watched: Cell<(u64, usize)>,
    /// System.Object and System.ValueType.
    system: [u64; 2],
    engine: u64,
    unit: u64,
    tower: u64,
    /// The type of a reference.
    reference: u64,
}

impl MemoryAccess for Graph {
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

impl Graph {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        let base = memory.class("System", "Object", 0);
        let value = memory.class("System", "ValueType", base);
        let engine = memory.class("UnityEngine", "Object", base);
        memory.fields(engine, &[("m_CachedPtr", CACHED_PTR as i32, INT_PTR, 0)]);
        let [unit, tower] = ["Unit", "Tower"].map(|name| {
            let class = memory.class("Game", name, engine);
            let fields = [
                ("a", A as i32, CLASS, 5),
                ("b", B as i32, CLASS, 5),
                ("c", C as i32, CLASS, 5),
            ];
            memory.fields(class, &fields);
            class
        });
        let reference = memory.managed_type(CLASS, 5);
        Self {
            memory: RefCell::new(memory),
            during: RefCell::new(None),
            fails: Cell::new(None),
            watched: Cell::new((0, 0)),
            system: [base, value],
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

    /// A plain object with these fields.
    fn holder(&self, fields: &[(&str, i32, u32, u64)]) -> u64 {
        let mut memory = self.memory.borrow_mut();
        let class = memory.class("Game", "Holder", self.system[0]);
        memory.fields(class, fields);
        memory.instance(class)
    }

    fn array(&self, items: &[u64]) -> u64 {
        let mut memory = self.memory.borrow_mut();
        let class = memory.class("Game", "Unit[]", self.system[0]);
        memory.own_type(class, SZARRAY, self.reference);
        let array = memory.allocate(0x20 + items.len() * 8);
        memory.instance_at(array, class);
        memory.pointer(array + 0x18, items.len() as u64);
        memory.put(array + 0x20, &words(items));
        array
    }

    /// A holder of these arrays.
    fn arrays(&self, arrays: &[Vec<u64>]) -> u64 {
        let names: Vec<_> = (0..arrays.len())
            .map(|index| format!("array{index}"))
            .collect();
        let fields: Vec<_> = (0..)
            .zip(&names)
            .map(|(index, name)| (name.as_str(), 0x10 + index * 8, SZARRAY, self.reference))
            .collect();
        let holder = self.holder(&fields);
        for (index, items) in arrays.iter().enumerate() {
            let array = self.array(items);
            self.point(holder + 0x10 + index as u64 * 8, array);
        }
        holder
    }

    /// Changes the memory as soon as the inspection of `object` reads its first reference.
    fn tear(&self, object: u64, change: impl FnOnce(&mut UnityMemory) + Send + 'static) {
        *self.during.borrow_mut() = Some((object + A, Box::new(change)));
    }

    fn refs(&self, object: u64, depth: usize) -> ManagedRefs {
        self.try_refs(object, depth).unwrap()
    }

    fn try_refs(&self, object: u64, depth: usize) -> WbResult<ManagedRefs> {
        // A name is read with what is after it.
        self.memory.borrow_mut().allocate(0x200);
        let refs = managed_refs(self, object, depth)?;
        assert!(refs.nodes.len() <= 64 && refs.edges.len() <= 256);
        for (index, node) in refs.nodes.iter().enumerate() {
            let same = |other: &RefNode| other.object.address == node.object.address;
            assert_eq!(refs.nodes.iter().position(same), Some(index), "{refs:#?}");
            if node.state == NodeState::Expanded {
                assert!(node.lifetime.is_some(), "{node:#?}");
            }
        }
        Ok(refs)
    }
}

fn words(values: &[u64]) -> Vec<u8> {
    values.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn hex(address: u64) -> String {
    format!("0x{address:x}")
}

/// The source, label and target of every edge.
fn edges(refs: &ManagedRefs) -> Vec<(String, &str, String)> {
    let edges = refs.edges.iter();
    edges
        .map(|edge| {
            let (source, target) = (&edge.source.address, &edge.target.address);
            (source.clone(), edge.label.as_str(), target.clone())
        })
        .collect()
}

fn edge(source: u64, label: &str, target: u64) -> (String, &str, String) {
    (hex(source), label, hex(target))
}

#[track_caller]
fn node(refs: &ManagedRefs, address: u64) -> &RefNode {
    let mut nodes = refs.nodes.iter();
    nodes
        .find(|node| node.object.address == hex(address))
        .unwrap_or_else(|| panic!("no node {address:x}: {refs:#?}"))
}

#[track_caller]
fn assert_terminal(refs: &ManagedRefs, address: u64, code: &str) {
    let node = node(refs, address);
    assert_eq!(node.state, NodeState::Terminal, "{node:#?}");
    assert_eq!(node.error.as_ref().unwrap().code, code, "{node:#?}");
    assert_eq!(refs.terminal, 1);
    assert!(!refs.complete);
    let source = hex(address);
    assert!(refs.edges.iter().all(|edge| edge.source.address != source));
}

#[test]
fn a_chain_ends_at_the_depth() {
    let graph = Graph::new();
    let units: [u64; 6] = graph.units();
    for pair in units.windows(2) {
        graph.point(pair[0] + B, pair[1]);
    }
    for depth in 1..=4 {
        let refs = graph.refs(units[0], depth);
        let expected: Vec<_> = (0..depth)
            .map(|at| edge(units[at], "b", units[at + 1]))
            .collect();
        assert_eq!(edges(&refs), expected);
        assert_eq!(refs.nodes.len(), depth + 1);
        for (at, node) in refs.nodes.iter().enumerate() {
            assert_eq!(node.depth, at);
            let expanded = at < depth;
            assert_eq!(node.state == NodeState::Expanded, expanded);
            assert_eq!(node.state == NodeState::DepthLimit, !expanded);
            let id = node.lifetime.map(|life| life.native.unwrap().instance_id);
            assert_eq!(id, expanded.then_some(at as i32 + 1));
        }
        assert!(refs.complete && !refs.truncated, "{refs:#?}");
        assert_eq!((refs.class_only, refs.terminal), (0, 0));
    }

    let refs = serde_json::to_value(graph.refs(units[0], 1)).unwrap();
    let end = |address| {
        json!({
            "address": hex(address),
            "class": hex(graph.unit),
            "type": {"name": "Unit", "namespace": "Game"},
        })
    };
    let edge = &refs["edges"][0];
    assert_eq!(edge["source"], end(units[0]));
    assert_eq!(edge["target"], end(units[1]));
    assert_eq!(edge["kind"], "reference");
    assert!(edge["path"].is_array(), "{edge}");
}

#[test]
fn other_depths_are_refused() {
    let graph = Graph::new();
    let [unit] = graph.units();
    for depth in [0, 5, usize::MAX] {
        let error = graph.try_refs(unit, depth).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
    }
}

#[test]
fn a_shared_object_is_one_node_and_is_read_once() {
    let graph = Graph::new();
    let [root, left, right, shared, last] = graph.units();
    graph.point(root + A, left);
    graph.point(root + B, right);
    graph.point(left + A, shared);
    graph.point(right + A, shared);
    graph.point(right + C, shared);
    graph.point(shared + A, last);
    graph.watched.set((shared + A, 0));
    let refs = graph.refs(root, 3);
    assert_eq!(
        edges(&refs),
        [
            edge(root, "a", left),
            edge(root, "b", right),
            edge(left, "a", shared),
            edge(right, "a", shared),
            edge(right, "c", shared),
            edge(shared, "a", last),
        ]
    );
    assert_eq!(refs.nodes.len(), 5);
    assert_eq!(node(&refs, shared).depth, 2);
    assert_eq!(graph.watched.get().1, 1);
}

#[test]
fn cycles_end() {
    let graph = Graph::new();
    let [root, other] = graph.units();
    graph.point(root + A, root);
    graph.point(root + B, other);
    graph.point(other + A, root);
    let refs = graph.refs(root, 4);
    assert_eq!(
        edges(&refs),
        [
            edge(root, "a", root),
            edge(root, "b", other),
            edge(other, "a", root),
        ]
    );
    assert_eq!(refs.nodes.len(), 2);
    assert!(refs.complete, "{refs:#?}");
}

#[test]
fn nulls_strings_and_raw_pointers_are_no_edges() {
    let graph = Graph::new();
    let [unit] = graph.units();
    let holder = graph.holder(&[
        ("null", 0x10, CLASS, 5),
        ("raw", 0x18, INT_PTR, 0),
        ("pointer", 0x20, PTR, 0),
        ("text", 0x28, STRING, 0),
        ("count", 0x30, INT, 0),
        ("unit", 0x38, CLASS, 5),
    ]);
    let text = graph.memory.borrow_mut().allocate(0x20);
    graph
        .memory
        .borrow_mut()
        .put(text + 0x10, &[1, 0, 0, 0, 65]);
    for (offset, value) in [(0x18, unit), (0x20, unit), (0x28, text), (0x38, unit)] {
        graph.point(holder + offset, value);
    }
    let refs = graph.refs(holder, 1);
    assert_eq!(edges(&refs), [edge(holder, "unit", unit)]);
    assert!(refs.complete, "{refs:#?}");
    // Nothing tells two objects without native ones apart.
    assert_eq!(refs.class_only, 1);
}

#[test]
fn references_in_nested_structs_have_the_path_to_them() {
    let graph = Graph::new();
    let [unit, other] = graph.units();
    let holder = graph.holder(&[("outer", 0x18, VALUE, 0)]);
    {
        let mut memory = graph.memory.borrow_mut();
        let inner = memory.class("Game", "Inner", graph.system[1]);
        memory.fields(inner, &[("leader", 0x18, CLASS, 5)]);
        let inner_type = memory.own_type(inner, VALUE | VALUE_TYPE, HANDLE);
        let outer = memory.class("Game", "Outer", graph.system[1]);
        let fields = [("first", 0x10, CLASS, 5), ("inner", 0x18, VALUE, 0)];
        memory.fields(outer, &fields);
        memory.field_type(outer, 1, inner_type);
        let outer_type = memory.own_type(outer, VALUE | VALUE_TYPE, HANDLE);
        let class = memory.word(holder);
        memory.field_type(class, 0, outer_type);
        memory.pointer(holder + 0x18, unit);
        memory.pointer(holder + 0x28, other);
    }
    let refs = graph.refs(holder, 1);
    assert_eq!(
        edges(&refs),
        [
            edge(holder, "outer.first", unit),
            edge(holder, "outer.inner.leader", other),
        ]
    );
    // Each of the three fields is a step.
    assert!(refs.edges[1].path.len() >= 3, "{refs:#?}");
    assert!(refs.complete, "{refs:#?}");
}

#[test]
fn items_of_arrays_lists_and_dictionaries_are_references_of_the_holder() {
    let graph = Graph::new();
    let [a, b, c, key, value] = graph.units();
    let array = graph.array(&[a, 0, b]);
    let (list, dictionary, list_type, dictionary_type);
    {
        let mut memory = graph.memory.borrow_mut();
        let (class, generic) = memory.list_class(graph.system[0], graph.reference);
        // The third is past the size.
        let items = words(&[c, a, b]);
        (list, _) = memory.list(class, graph.reference, 2, 3, &items);
        list_type = generic;
        let types = [graph.reference; 2];
        let class = memory.dictionary_class(graph.system, types, 0x10, 0x18);
        let link = |hash: i32| [hash.to_le_bytes(), (-1i32).to_le_bytes()].concat();
        let entries = [
            link(7),
            words(&[key, value]),
            link(-1),
            words(&[a, a]),
            link(8),
            words(&[value, 0]),
        ]
        .concat();
        (dictionary, _) = memory.dictionary(&class, [3, 1, 1], 3, &entries);
        dictionary_type = class.generic;
    }
    let holder = graph.holder(&[
        ("array", 0x10, SZARRAY, graph.reference),
        ("list", 0x18, GENERIC, list_type),
        ("map", 0x20, GENERIC, dictionary_type),
    ]);
    for (offset, target) in [(0x10, array), (0x18, list), (0x20, dictionary)] {
        graph.point(holder + offset, target);
    }
    let refs = graph.refs(holder, 2);
    assert_eq!(
        edges(&refs),
        [
            edge(holder, "array", array),
            edge(holder, "array[0]", a),
            edge(holder, "array[2]", b),
            edge(holder, "list", list),
            edge(holder, "list[0]", c),
            edge(holder, "list[1]", a),
            edge(holder, "map", dictionary),
            edge(holder, "map[0].key", key),
            edge(holder, "map[0].value", value),
            edge(holder, "map[2].key", value),
        ]
    );
    for edge in &refs.edges {
        let collection = !edge.label.contains('[');
        assert_eq!(edge.kind == EdgeKind::Collection, collection);
        assert!(edge.target.class.is_some() && edge.target.ty.is_some());
    }
    for address in [array, list, dictionary] {
        assert_eq!(node(&refs, address).state, NodeState::Collection);
    }
    // The items are as far away as other references, so that they are expanded too.
    for address in [a, b, c, key, value] {
        let node = node(&refs, address);
        assert_eq!((node.depth, node.state), (1, NodeState::Expanded));
    }
    assert!(refs.complete, "{refs:#?}");
}

#[test]
fn nodes_are_limited() {
    let graph = Graph::new();
    let units: [u64; 120] = graph.units();
    let root = graph.arrays(&[units[..60].to_vec(), units[60..].to_vec()]);
    let refs = graph.refs(root, 2);
    assert_eq!(refs.nodes.len(), 64);
    // The root, two arrays, and 61 of the units.
    assert_eq!(refs.nodes_omitted, 120 - 61);
    assert_eq!((refs.edges.len(), refs.edges_omitted), (122, 0));
    let omitted = refs.edges.iter().filter(|edge| edge.target_omitted);
    assert_eq!(omitted.count(), 120 - 61);
    assert!(refs.truncated && !refs.complete);
}

#[test]
fn edges_are_limited() {
    let graph = Graph::new();
    let [unit, next] = graph.units();
    graph.point(unit + A, next);
    let root = graph.arrays(&vec![vec![unit; 60]; 5]);
    let refs = graph.refs(root, 2);
    assert_eq!((refs.edges.len(), refs.edges_omitted), (256, 305 - 256));
    assert_eq!(node(&refs, unit).state, NodeState::EdgeLimit);
    assert!(refs.truncated && !refs.complete);
}

#[test]
fn a_cut_array_is_a_gap() {
    let graph = Graph::new();
    let [unit] = graph.units();
    let root = graph.arrays(&[vec![unit; 65]]);
    let refs = graph.refs(root, 1);
    assert_eq!(refs.edges.len(), 65);
    let gap = &node(&refs, root).gaps[0];
    assert_eq!((gap.label.as_str(), &*gap.reason), ("array0", "truncated"));
    assert!(!refs.complete);
}

#[test]
fn a_dead_handle_ends_only_its_own_branch() {
    // Without a native object, without a class, and with a native one that cannot be read.
    for (offset, value, code) in [
        (CACHED_PTR, 0, "ManagedObjectNativeNull"),
        (0, 0, "ManagedObjectUnreadable"),
        (CACHED_PTR, HANDLE, "ManagedObjectUnreadable"),
    ] {
        let graph = Graph::new();
        let [root, dead, live, last] = graph.units();
        graph.point(root + A, dead);
        graph.point(root + B, live);
        graph.point(dead + A, last);
        graph.point(live + A, last);
        graph.point(dead + offset, value);
        let refs = graph.refs(root, 2);
        assert_eq!(
            edges(&refs),
            [
                edge(root, "a", dead),
                edge(root, "b", live),
                edge(live, "a", last),
            ]
        );
        assert_terminal(&refs, dead, code);
        assert_eq!(
            refs.edges[0].target.class_error.is_some(),
            offset == 0,
            "{refs:#?}"
        );
    }
}

#[test]
fn a_first_object_without_a_class_is_an_error() {
    let graph = Graph::new();
    let [root] = graph.units();
    graph.point(root, 0);
    let error = graph.try_refs(root, 2).unwrap_err();
    assert_eq!(error.code, "ManagedObjectUnreadable");
}

#[test]
fn an_object_that_changes_during_its_expansion_has_no_edges() {
    for code in [
        "ManagedObjectReplaced",
        "ManagedObjectMoved",
        "ManagedObjectDisappeared",
    ] {
        for class in [false, true] {
            let graph = Graph::new();
            let [root, torn, live, last] = graph.units();
            graph.point(root + A, torn);
            graph.point(root + B, live);
            graph.point(torn + A, last);
            graph.point(live + A, last);
            // `torn` has the id 2.
            let (same, another, tower) = (graph.native(2), graph.native(99), graph.tower);
            graph.tear(torn, move |memory| match (code, class) {
                ("ManagedObjectReplaced", true) => memory.pointer(torn, tower),
                ("ManagedObjectReplaced", _) => memory.pointer(torn + CACHED_PTR, another),
                ("ManagedObjectMoved", _) => memory.pointer(torn + CACHED_PTR, same),
                (_, true) => memory.pointer(torn, 0),
                _ => memory.pointer(torn + CACHED_PTR, 0),
            });
            let refs = graph.refs(root, 2);
            assert_terminal(&refs, torn, code);
            let node = node(&refs, torn);
            assert_eq!(node.lifetime.unwrap().native.unwrap().instance_id, 2);
            let now = node.error.as_ref().unwrap().now;
            assert_eq!(now.is_some(), code != "ManagedObjectDisappeared");
            assert_eq!(edges(&refs)[2], edge(live, "a", last));
        }
    }
}

#[test]
fn an_object_replaced_since_its_reference_was_read_is_terminal() {
    let graph = Graph::new();
    let [root, first, second] = graph.units();
    graph.point(root + A, first);
    graph.point(root + B, second);
    let tower = graph.tower;
    graph.tear(first, move |memory| memory.pointer(second, tower));
    let refs = graph.refs(root, 2);
    assert_terminal(&refs, second, "ManagedObjectReplaced");
    let now = node(&refs, second).error.as_ref().unwrap().now;
    assert_eq!(now.unwrap().class, tower);
    assert_eq!(node(&refs, first).state, NodeState::Expanded);
}

#[test]
fn an_object_whose_scene_changes_during_its_expansion_is_terminal() {
    const SCENE: u64 = 0x88;
    // It enters another scene, or is destroyed with its own.
    for destroyed in [false, true] {
        let graph = Graph::new();
        let [root, torn, last] = graph.units();
        graph.point(root + A, torn);
        graph.point(torn + A, last);
        let (transform, scenes);
        {
            let mut memory = graph.memory.borrow_mut();
            let component = memory.class("UnityEngine", "Component", graph.engine);
            let unit = graph.unit;
            memory.pointer(unit + 0x58, component);
            let native = memory.word(torn + CACHED_PTR);
            let owner = memory.allocate(0x60);
            let components = memory.allocate(0x20);
            transform = memory.allocate(0xb0);
            memory.pointer(components + 8, transform);
            memory.pointer(components + 0x18, native);
            memory.pointer(native + 0x20, owner);
            memory.pointer(owner + 0x20, components);
            memory.put(owner + 0x30, &2u32.to_le_bytes());
            memory.transforms(&[(transform, owner, -1)]);
            scenes = ["First", "Second"].map(|name| memory.unity_scene(-5, name, "", 1, 2));
            memory.pointer(transform + SCENE, scenes[0]);
        }
        graph.tear(torn, move |memory| {
            if destroyed {
                memory.pointer(torn + CACHED_PTR, 0);
                memory.put(scenes[0] + 0x9c, &0i32.to_le_bytes());
            } else {
                memory.pointer(transform + SCENE, scenes[1]);
            }
        });
        let refs = graph.refs(root, 2);
        assert_terminal(&refs, torn, "ManagedObjectSceneChanged");
        let scene = node(&refs, torn).lifetime.unwrap().scene.unwrap();
        assert_eq!(scene.address, scenes[0]);
        // The others are in no scene, which is no reason to leave them out.
        let root = node(&refs, root);
        assert_eq!(root.state, NodeState::Expanded);
        assert!(root.scene_error.is_some());
    }
}

#[test]
fn metadata_errors_leave_the_other_references() {
    // A field whose type cannot be read.
    let graph = Graph::new();
    let [root, other] = graph.units();
    graph.point(root + A, other);
    graph.point(root + B, other);
    graph.memory.borrow_mut().field_type(graph.unit, 0, HANDLE);
    let refs = graph.refs(root, 1);
    assert_eq!(edges(&refs), [edge(root, "b", other)]);
    assert!(!refs.complete);

    // A parent that is not there, so that it is not known whether there is a native object.
    let graph = Graph::new();
    let [root, other] = graph.units();
    graph.point(root + A, other);
    graph.point(graph.unit + 0x58, HANDLE);
    let refs = graph.refs(root, 2);
    assert_eq!(edges(&refs), [edge(root, "a", other)]);
    for node in &refs.nodes {
        assert_eq!(node.state, NodeState::Expanded);
        assert!(node.lifetime_error.is_some() && node.gap_count > 0);
        assert_eq!(node.lifetime.unwrap().native, None);
    }
    assert_eq!((refs.class_only, refs.terminal), (2, 0));
    assert!(!refs.complete);

    // An implausible reference.
    let graph = Graph::new();
    let [root, other] = graph.units();
    graph.point(root + A, 0x13);
    graph.point(root + B, other);
    let refs = graph.refs(root, 1);
    assert_eq!(edges(&refs), [edge(root, "b", other)]);
    let gap = serde_json::to_value(&node(&refs, root).gaps[0]).unwrap();
    assert_eq!(gap["label"], "a");
    assert_eq!(gap["reason"], "value_error");
    assert_ne!(gap["error"], Value::Null);
}

#[test]
fn a_bridge_that_stops_is_an_error_of_the_whole_graph() {
    let graph = Graph::new();
    let [root, other] = graph.units();
    graph.point(root + A, other);
    graph.fails.set(Some((other + A, "BridgeExited")));
    let error = graph.try_refs(root, 2).unwrap_err();
    assert_eq!(error.code, "BridgeExited");
}
