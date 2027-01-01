//! Fixed-size visual roles read from made-up memory.

use makingrest_access::classify::{SceneFailure, classify_scene};
use makingrest_access::evaluate::{
    EvaluatedRole, Visibility, evaluate_entity_list, evaluate_entity_role, evaluate_scene,
    project_world,
};
use makingrest_access::scene::ProjectionStatus::{
    BehindCamera, InvalidPosition, OffScreen, OnScreen, ReadFailed,
};
use makingrest_access::scene::{self, Matrix4, Vector3};
use makingrest_access::{
    FrameStamp, MemoryAccess, ModuleInfo, Region, RootInfo, SceneEvaluationCache, SceneFrame,
    evaluate_role, evaluate_scene_at, evaluate_scene_at_cached,
};
use makingrest_bindb::visual::{Feature, InvalidRole, Location, ReadyRole, VisualStatus};
use makingrest_wbcore::{AddressRef, FactStatus, PointerPath, TypedFailure, WbResult};
use std::sync::Mutex;

const BASE: u64 = 0x1000;
const MODULE: &str = "GameAssembly.dll";

/// One module of memory that records every read. A read past its end is short.
struct FakeRoot {
    data: Vec<u8>,
    max_read: usize,
    reads: Mutex<Vec<(u64, usize)>>,
}

impl FakeRoot {
    /// Every byte is its own offset, except where `pointers` puts a pointer.
    fn new(pointers: &[(u64, u64)]) -> Self {
        let mut data: Vec<u8> = (0..=255).collect();
        for (rva, pointer) in pointers {
            let at = *rva as usize;
            data[at..at + 8].copy_from_slice(&pointer.to_le_bytes());
        }
        Self {
            data,
            max_read: usize::MAX,
            reads: Mutex::default(),
        }
    }

    fn limited(self, max_read: usize) -> Self {
        Self { max_read, ..self }
    }

    fn reads(&self) -> Vec<(u64, usize)> {
        self.reads.lock().unwrap().clone()
    }

    fn at(&self, rva: usize, len: usize) -> &[u8] {
        &self.data[rva..rva + len]
    }
}

impl MemoryAccess for FakeRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: None,
            writable: false,
            detail: None,
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Ok(vec![])
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: MODULE.into(),
            base: BASE,
            size: self.data.len() as u64,
            path: MODULE.into(),
        }])
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        self.reads.lock().unwrap().push((addr, len));
        let bytes = addr
            .checked_sub(BASE)
            .and_then(|at| self.data.get(at as usize..))
            .ok_or_else(|| TypedFailure::read_failed(addr, len, "out of range"))?;
        Ok(bytes[..len.min(bytes.len())].to_vec())
    }

    fn write(&self, addr: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(addr, "read only"))
    }

    fn max_read(&self) -> usize {
        self.max_read
    }
}

fn ready(location: Location, ty: Option<&str>) -> ReadyRole {
    ReadyRole {
        role: "view_matrix",
        at: location.to_string(),
        location,
        ty: ty.map(Into::into),
        min: None,
        max: None,
        max_age_ms: None,
        sparse: false,
        source: None,
        status: FactStatus::Confirmed,
        carried_from: None,
    }
}

fn global(rva: u64, ty: &str) -> ReadyRole {
    let address = AddressRef::module_rva(MODULE, rva);
    ready(Location::Address { address }, Some(ty))
}

fn path(rva: u64, offsets: &[u64], ty: &str) -> ReadyRole {
    let path = PointerPath::new(AddressRef::module_rva(MODULE, rva), offsets.to_vec());
    ready(Location::PointerPath { path }, Some(ty))
}

#[test]
fn a_global_is_read_with_the_size_of_its_type() {
    for (ty, len) in [
        ("bool", 1),
        ("u8", 1),
        ("i8", 1),
        ("u16", 2),
        ("i16", 2),
        ("u32", 4),
        ("i32", 4),
        ("f32", 4),
        ("u64", 8),
        ("i64", 8),
        ("f64", 8),
        ("ptr", 8),
        ("f32[2]", 8),
        ("f32[3]", 12),
        ("f32[16]", 64),
        ("f64[2]", 16),
        ("f64[3]", 24),
        ("f64[16]", 128),
    ] {
        let root = FakeRoot::new(&[]);
        let found = evaluate_role(&root, &global(0x20, ty)).unwrap();
        assert_eq!(found.role, "view_matrix");
        assert_eq!(found.address, 0x1020, "{ty}");
        assert_eq!(found.ty, ty);
        assert_eq!(found.bytes, root.at(0x20, len), "{ty}");
        assert_eq!(root.reads(), [(0x1020, len)], "{ty}");
    }
}

#[test]
fn an_absolute_address_is_read_as_it_is() {
    let root = FakeRoot::new(&[]);
    let address = AddressRef::absolute(0x1010);
    let role = ready(Location::Address { address }, Some("f32[3]"));
    let found = evaluate_role(&root, &role).unwrap();
    assert_eq!(found.address, 0x1010);
    assert_eq!(found.bytes, root.at(0x10, 12));
}

#[test]
fn a_static_path_is_followed_to_its_value() {
    // The class pointer, the static fields at 0xb8 of it, and the field at 0x10 of those.
    let root = FakeRoot::new(&[(0x8, 0x1010), (0xC8, 0x1040)]);
    let found = evaluate_role(&root, &path(0x8, &[0xB8, 0x10], "f32[16]")).unwrap();
    assert_eq!(found.address, 0x1050);
    assert_eq!(found.bytes, root.at(0x50, 64));
    assert_eq!(root.reads(), [(0x1008, 8), (0x10C8, 8), (0x1050, 64)]);

    // Without offsets the base is the place of the value.
    let found = evaluate_role(&root, &path(0x8, &[], "ptr")).unwrap();
    assert_eq!(found.address, 0x1008);
    assert_eq!(found.bytes, 0x1010u64.to_le_bytes());
}

#[test]
fn a_null_pointer_stops_a_path_but_is_a_value_at_its_end() {
    let root = FakeRoot::new(&[(0x8, 0)]);
    let err = evaluate_role(&root, &path(0x8, &[0x10], "ptr")).unwrap_err();
    assert_eq!(err.code, "PointerUnreadable");
    assert_eq!(root.reads(), [(0x1008, 8)]);

    let root = FakeRoot::new(&[(0x8, 0x1010), (0xC8, 0)]);
    let err = evaluate_role(&root, &path(0x8, &[0xB8, 0x10], "ptr")).unwrap_err();
    assert_eq!(err.code, "PointerUnreadable");
    assert_eq!(root.reads(), [(0x1008, 8), (0x10C8, 8)]);

    let found = evaluate_role(&root, &path(0x8, &[0xB8], "ptr")).unwrap();
    assert_eq!(found.address, 0x10C8);
    assert_eq!(found.bytes, [0; 8]);
}

#[test]
fn a_type_without_a_fixed_size_is_refused_before_a_read() {
    let root = FakeRoot::new(&[(0x8, 0x1010)]);
    for ty in [
        "cstr", "wstr", "bytes", "inline", "f32[4]", "f32[]", "u8[16]", "ptr[2]", "",
    ] {
        for role in [global(0x20, ty), path(0x8, &[0x10], ty)] {
            let err = evaluate_role(&root, &role).unwrap_err();
            assert_eq!(err.code, "Unsupported", "{ty}");
        }
    }
    let mut untyped = global(0x20, "ptr");
    untyped.ty = None;
    let err = evaluate_role(&root, &untyped).unwrap_err();
    assert_eq!(err.code, "Unsupported");
    assert_eq!(root.reads(), []);
}

#[test]
fn a_location_that_is_not_one_address_is_refused_before_a_read() {
    let root = FakeRoot::new(&[]);
    let code = AddressRef::module_rva(MODULE, 0x20);
    for location in [
        Location::Offset { offset: 0x20 },
        Location::AddressOperand {
            operand: code.clone(),
            next: code.clone(),
        },
        Location::OffsetOperand {
            operand: code,
            size: 4,
        },
        Location::Stride { stride: 8 },
        Location::Links {
            links: vec![(0, 1)],
            joint_names: Vec::new(),
        },
        Location::Bone { bone: 8 },
        Location::Absent,
    ] {
        let err = evaluate_role(&root, &ready(location.clone(), Some("ptr"))).unwrap_err();
        assert_eq!(err.code, "Unsupported", "{location}");
    }
    assert_eq!(root.reads(), []);
}

#[test]
fn a_read_over_the_limit_of_the_root_is_refused_before_a_read() {
    let root = FakeRoot::new(&[(0x8, 0x1010)]).limited(63);
    for role in [global(0x20, "f32[16]"), path(0x8, &[0x10], "f32[16]")] {
        let err = evaluate_role(&root, &role).unwrap_err();
        assert_eq!(err.code, "InvalidArgument");
    }
    assert_eq!(root.reads(), []);
    let root = root.limited(64);
    assert!(evaluate_role(&root, &global(0x20, "f32[16]")).is_ok());

    // The value fits, but the pointers on the way to it do not.
    let root = FakeRoot::new(&[(0x8, 0x1010)]).limited(4);
    let err = evaluate_role(&root, &path(0x8, &[0x10], "f32")).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
    assert_eq!(root.reads(), []);
    assert!(evaluate_role(&root, &path(0x8, &[], "f32")).is_ok());
}

#[test]
fn a_short_or_failed_read_gives_no_bytes() {
    let root = FakeRoot::new(&[(0x8, 0x10F8)]);
    for role in [global(0xF8, "f32[3]"), path(0x8, &[0], "f32[3]")] {
        let err = evaluate_role(&root, &role).unwrap_err();
        assert_eq!(err.code, "PartialRead");
        assert_eq!(err.message, "wanted 12 bytes at 0x10f8, got 8");
    }
    let err = evaluate_role(&root, &global(0x9000, "f32")).unwrap_err();
    assert_eq!(err.code, "ReadFailed");
}

#[test]
fn a_module_that_is_not_loaded_is_named() {
    let address = AddressRef::module_rva("other.dll", 0x20);
    let role = ready(Location::Address { address }, Some("ptr"));
    let err = evaluate_role(&FakeRoot::new(&[]), &role).unwrap_err();
    assert_eq!(err.code, "ModuleNotFound");
}

fn field(offset: u64, ty: &str) -> ReadyRole {
    ready(Location::Offset { offset }, Some(ty))
}

#[test]
fn an_entity_role_is_read_at_its_offset_from_each_base() {
    for (base, offset, ty, len) in [
        (0x1010, 0x20, "f32[3]", 12),
        (0x1080, 0x20, "f32[3]", 12),
        (0x1010, 0x8, "f32", 4),
        (0x1080, 0x8, "f32", 4),
        (0x1080, 0, "f32", 4),
    ] {
        let root = FakeRoot::new(&[]);
        let found = evaluate_entity_role(&root, base, &field(offset, ty)).unwrap();
        let address = base + offset;
        assert_eq!(found.role, "view_matrix");
        assert_eq!(found.address, address);
        assert_eq!(found.ty, ty);
        assert_eq!(found.bytes, root.at((address - BASE) as usize, len));
        assert_eq!(root.reads(), [(address, len)]);
    }
}

#[test]
fn an_entity_role_that_cannot_be_read_is_refused_before_a_read() {
    let address = AddressRef::module_rva(MODULE, 0x20);
    let mut untyped = field(0x20, "ptr");
    untyped.ty = None;
    let mut cases = vec![
        (0, field(0x20, "f32"), "InvalidArgument"),
        (u64::MAX, field(1, "f32"), "InvalidArgument"),
        (BASE, field(u64::MAX, "f32"), "InvalidArgument"),
        // One byte over the limit of the root.
        (BASE, field(0x20, "f32[16]"), "InvalidArgument"),
        (BASE, untyped, "Unsupported"),
    ];
    for ty in [
        "cstr", "wstr", "bytes", "inline", "f32[4]", "f32[]", "u8[16]", "ptr[2]", "",
    ] {
        cases.push((BASE, field(0x20, ty), "Unsupported"));
    }
    for location in [
        Location::Address {
            address: address.clone(),
        },
        Location::PointerPath {
            path: PointerPath::new(address.clone(), vec![0x10]),
        },
        Location::AddressOperand {
            operand: address.clone(),
            next: address.clone(),
        },
        Location::OffsetOperand {
            operand: address,
            size: 4,
        },
        Location::Stride { stride: 8 },
        Location::Links {
            links: vec![(0, 1)],
            joint_names: Vec::new(),
        },
        Location::Bone { bone: 8 },
        Location::Absent,
    ] {
        cases.push((BASE, ready(location, Some("ptr")), "Unsupported"));
    }
    let root = FakeRoot::new(&[]).limited(63);
    for (base, role, code) in cases {
        let err = evaluate_entity_role(&root, base, &role).unwrap_err();
        assert_eq!(err.code, code, "0x{base:x} {role}");
    }
    assert_eq!(root.reads(), []);
    let root = root.limited(64);
    assert!(evaluate_entity_role(&root, BASE, &field(0x20, "f32[16]")).is_ok());
}

#[test]
fn a_short_read_of_an_entity_role_gives_no_bytes() {
    let root = FakeRoot::new(&[]);
    let err = evaluate_entity_role(&root, 0x10F0, &field(0x8, "f32[3]")).unwrap_err();
    assert_eq!(err.code, "PartialRead");
    assert_eq!(err.message, "wanted 12 bytes at 0x10f8, got 8");
}

fn components(offsets: &[u64], ty: &str) -> ReadyRole {
    let offsets = offsets.to_vec();
    ready(Location::ComponentPath { offsets }, Some(ty))
}

#[test]
fn a_component_path_is_followed_from_the_entity_to_its_field() {
    // The entity at 0x1010 points to 0x1040 at +0x8, and that to 0x1080 at +0x10.
    let pointers = [(0x18, 0x1040), (0x50, 0x1080)];
    for (offsets, address, hops) in [
        (vec![0x20], 0x1030, vec![]),
        (vec![0x8, 0x20], 0x1060, vec![(0x1018, 8)]),
        (
            vec![0x8, 0x10, 0x20],
            0x10A0,
            vec![(0x1018, 8), (0x1050, 8)],
        ),
    ] {
        for (ty, len) in [("f32", 4), ("f32[3]", 12)] {
            let root = FakeRoot::new(&pointers);
            let role = components(&offsets, ty);
            let found = evaluate_entity_role(&root, 0x1010, &role).unwrap();
            assert_eq!(found.role, "view_matrix");
            assert_eq!(found.address, address, "{role}");
            assert_eq!(found.ty, ty);
            assert_eq!(found.bytes, root.at((address - BASE) as usize, len));
            let mut reads = hops.clone();
            reads.push((address, len));
            assert_eq!(root.reads(), reads, "{role}");
        }
    }
}

#[test]
fn a_component_path_that_cannot_be_read_is_refused_before_a_read() {
    let root = FakeRoot::new(&[(0x18, 0x1040)]).limited(63);
    for (base, role, code) in [
        (0, components(&[0x8, 0x20], "f32"), "InvalidArgument"),
        (0x1010, components(&[], "f32"), "InvalidArgument"),
        (u64::MAX, components(&[1, 0x20], "f32"), "InvalidArgument"),
        (0x1010, components(&[u64::MAX], "f32"), "InvalidArgument"),
        (0x1010, components(&[0x8, 0], "f32[16]"), "InvalidArgument"),
        (0x1010, components(&[0x8, 0x20], "cstr"), "Unsupported"),
        (0x1010, components(&[0x8, 0x20], "f32[4]"), "Unsupported"),
    ] {
        let err = evaluate_entity_role(&root, base, &role).unwrap_err();
        assert_eq!(err.code, code, "0x{base:x} {role}");
    }
    assert_eq!(root.reads(), []);

    // The value fits, but the pointer on the way to it does not.
    let root = root.limited(4);
    let err = evaluate_entity_role(&root, 0x1010, &components(&[0x8, 0x20], "f32")).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
    assert_eq!(root.reads(), []);
    assert!(evaluate_entity_role(&root, 0x1010, &components(&[0x20], "f32")).is_ok());
}

#[test]
fn a_component_path_stops_at_a_pointer_that_cannot_be_followed() {
    let first = (0x1018, 8);

    // A null pointer, first or later.
    let root = FakeRoot::new(&[(0x18, 0)]);
    let err = evaluate_entity_role(&root, 0x1010, &components(&[0x8, 0x20], "f32")).unwrap_err();
    assert_eq!(err.code, "PointerUnreadable");
    assert_eq!(root.reads(), [first]);
    let root = FakeRoot::new(&[(0x18, 0x1040), (0x50, 0)]);
    let role = components(&[0x8, 0x10, 0x20], "f32");
    let err = evaluate_entity_role(&root, 0x1010, &role).unwrap_err();
    assert_eq!(err.code, "PointerUnreadable");
    assert_eq!(root.reads(), [first, (0x1050, 8)]);

    // At the end of a path null is a value.
    let found = evaluate_entity_role(&root, 0x1010, &components(&[0x8, 0x10], "ptr")).unwrap();
    assert_eq!(found.bytes, [0; 8]);

    // An offset that overflows from a pointer.
    let root = FakeRoot::new(&[(0x18, u64::MAX)]);
    let err = evaluate_entity_role(&root, 0x1010, &components(&[0x8, 1], "f32")).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
    assert_eq!(root.reads(), [first]);
}

#[test]
fn a_short_read_on_a_component_path_gives_no_bytes() {
    // The pointer itself is cut off.
    let root = FakeRoot::new(&[]);
    let err = evaluate_entity_role(&root, 0x10F0, &components(&[0xC, 0], "f32")).unwrap_err();
    assert_eq!(err.code, "PartialRead");
    assert_eq!(err.message, "wanted 8 bytes at 0x10fc, got 4");
    assert_eq!(root.reads(), [(0x10FC, 8)]);

    // The field is.
    let root = FakeRoot::new(&[(0x18, 0x10F0)]);
    let role = components(&[0x8, 0x8], "f32[3]");
    let err = evaluate_entity_role(&root, 0x1010, &role).unwrap_err();
    assert_eq!(err.code, "PartialRead");
    assert_eq!(err.message, "wanted 12 bytes at 0x10f8, got 8");
    assert_eq!(root.reads(), [(0x1018, 8), (0x10F8, 12)]);
}

/// The address of the list in `list_root`.
const LIST: u64 = BASE + 0x100;

/// Memory that ends with a list of `entries`, which the pointer at 0x8 points to.
fn list_root(entries: &[u64], stride: usize) -> FakeRoot {
    let mut root = FakeRoot::new(&[(0x8, LIST)]);
    for entry in entries {
        let start = root.data.len();
        root.data.extend(entry.to_le_bytes());
        // Anything read between two entries is not null.
        root.data.resize(start + stride, 0xFF);
    }
    root
}

fn list(role: ReadyRole) -> ReadyRole {
    ReadyRole {
        role: "entity_list",
        ..role
    }
}

fn stride(stride: u64) -> ReadyRole {
    ReadyRole {
        role: "list_stride",
        ..ready(Location::Stride { stride }, None)
    }
}

#[test]
fn an_entity_list_is_read_up_to_its_null() {
    for step in [8, 24] {
        // The entry after the null is not part of the list.
        let entries = [0xA0, 0xB0, 0xC0, 0, 0xD0];
        let at = |index: u64| (LIST + index * step, 8);
        let items = [at(0), at(1), at(2), at(3)];
        for (role, first) in [
            (global(0x100, "inline"), None),
            (global(0x8, "ptr"), Some((0x1008, 8))),
            (path(0x8, &[0], "inline"), Some((0x1008, 8))),
            (path(0x8, &[], "ptr"), Some((0x1008, 8))),
        ] {
            let root = list_root(&entries, step as usize);
            let found = evaluate_entity_list(&root, &list(role), &stride(step), 10).unwrap();
            assert_eq!(found, [0xA0, 0xB0, 0xC0]);
            let reads: Vec<_> = first.into_iter().chain(items).collect();
            assert_eq!(root.reads(), reads);
        }
    }
}

#[test]
fn a_null_or_empty_entity_list_has_no_entities() {
    let root = FakeRoot::new(&[(0x8, 0)]);
    let found = evaluate_entity_list(&root, &list(global(0x8, "ptr")), &stride(8), 10).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    assert_eq!(root.reads(), [(0x1008, 8)]);

    let address = AddressRef::absolute(0);
    let null = list(ready(Location::Address { address }, Some("inline")));
    let root = FakeRoot::new(&[]);
    let found = evaluate_entity_list(&root, &null, &stride(8), 10).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    assert_eq!(root.reads(), []);

    let root = list_root(&[0], 8);
    let found = evaluate_entity_list(&root, &list(global(0x8, "ptr")), &stride(8), 10).unwrap();
    assert_eq!(found, Vec::<u64>::new());
}

#[test]
fn an_entity_is_listed_once_but_every_entry_counts() {
    let root = list_root(&[0xB0, 0xA0, 0xB0, 0xC0, 0xA0, 0], 8);
    let role = list(global(0x100, "inline"));
    let found = evaluate_entity_list(&root, &role, &stride(8), 5).unwrap();
    assert_eq!(found, [0xB0, 0xA0, 0xC0]);
    let err = evaluate_entity_list(&root, &role, &stride(8), 4).unwrap_err();
    assert_eq!(err.code, "EntityListTooLong");
}

#[test]
fn an_entity_list_that_cannot_be_read_is_refused_before_a_read() {
    let good = || list(global(0x8, "ptr"));
    let mut untyped = good();
    untyped.ty = None;
    let mut cases = vec![
        (global(0x8, "ptr"), stride(8), 10, "InvalidArgument"),
        (stride(8), good(), 10, "InvalidArgument"),
        (good(), good(), 10, "InvalidArgument"),
        (
            good(),
            ready(Location::Stride { stride: 8 }, None),
            10,
            "InvalidArgument",
        ),
        (good(), stride(0), 10, "InvalidArgument"),
        (good(), stride(8), 0, "InvalidArgument"),
        (good(), stride(8), 3001, "InvalidArgument"),
        (untyped, stride(8), 10, "Unsupported"),
    ];
    for ty in ["u64", "bytes", "ptr[2]", ""] {
        cases.push((list(global(0x8, ty)), stride(8), 10, "Unsupported"));
    }
    for location in [
        Location::Offset { offset: 8 },
        Location::ComponentPath { offsets: vec![8] },
        Location::Stride { stride: 8 },
        Location::Bone { bone: 8 },
        Location::Absent,
    ] {
        for ty in ["ptr", "inline"] {
            let role = list(ready(location.clone(), Some(ty)));
            cases.push((role, stride(8), 10, "Unsupported"));
        }
    }
    for location in [Location::Offset { offset: 8 }, Location::Absent] {
        let role = ReadyRole {
            role: "list_stride",
            ..ready(location, None)
        };
        cases.push((good(), role, 10, "Unsupported"));
    }
    let root = list_root(&[0xA0, 0], 8);
    for (entities, stride, maximum, code) in cases {
        let err = evaluate_entity_list(&root, &entities, &stride, maximum).unwrap_err();
        assert_eq!(err.code, code, "{entities}, {stride}, {maximum}");
    }

    // An entry is larger than the root allows.
    let root = root.limited(7);
    for role in [good(), list(global(0x100, "inline"))] {
        let err = evaluate_entity_list(&root, &role, &stride(8), 10).unwrap_err();
        assert_eq!(err.code, "InvalidArgument");
    }
    assert_eq!(root.reads(), []);
    let root = root.limited(8);
    assert!(evaluate_entity_list(&root, &good(), &stride(8), 10).is_ok());
}

#[test]
fn a_stride_that_overflows_stops_an_entity_list() {
    let root = list_root(&[0xA0, 0xB0, 0xC0], 8);
    let role = list(global(0x100, "inline"));
    let err = evaluate_entity_list(&root, &role, &stride(u64::MAX), 10).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
    assert_eq!(root.reads(), [(LIST, 8)]);
}

#[test]
fn a_short_or_failed_read_gives_no_entities() {
    // The pointer to the list is cut off.
    let root = FakeRoot::new(&[]);
    let err = evaluate_entity_list(&root, &list(global(0xFC, "ptr")), &stride(8), 10).unwrap_err();
    assert_eq!(err.code, "PartialRead");
    assert_eq!(err.message, "wanted 8 bytes at 0x10fc, got 4");

    // The second entry is.
    let mut root = list_root(&[0xA0, 0xB0], 8);
    root.data.truncate(0x10C);
    let role = list(global(0x8, "ptr"));
    let err = evaluate_entity_list(&root, &role, &stride(8), 10).unwrap_err();
    assert_eq!(err.code, "PartialRead");
    assert_eq!(err.message, "wanted 8 bytes at 0x1108, got 4");

    // The entry that would end a full list is.
    let err = evaluate_entity_list(&root, &role, &stride(8), 1).unwrap_err();
    assert_eq!(err.code, "PartialRead");

    // The list is not in memory.
    let root = FakeRoot::new(&[(0x8, 0x9000)]);
    let err = evaluate_entity_list(&root, &role, &stride(8), 10).unwrap_err();
    assert_eq!(err.code, "ReadFailed");
}

#[test]
fn an_entity_list_is_never_cut_short() {
    let role = list(global(0x8, "ptr"));
    let entities: Vec<u64> = (1..=3000).map(|entity| entity * 0x10).collect();
    let mut entries = entities.clone();
    entries.push(0);
    let root = list_root(&entries, 8);
    let found = evaluate_entity_list(&root, &role, &stride(8), 3000).unwrap();
    assert_eq!(found, entities);
    assert_eq!(root.reads().len(), 1 + 3001);

    entries[3000] = 0xBBBB0;
    entries.push(0);
    let root = list_root(&entries, 8);
    let err = evaluate_entity_list(&root, &role, &stride(8), 3000).unwrap_err();
    assert_eq!(err.code, "EntityListTooLong");
    assert_eq!(root.reads().len(), 1 + 3001);
}

fn sparse(role: ReadyRole) -> ReadyRole {
    ReadyRole {
        sparse: true,
        ..list(role)
    }
}

#[test]
fn a_sparse_entity_list_is_read_past_its_nulls() {
    for step in [8, 24] {
        // An entity after a null is found, once, and the entry after the maximum is not read.
        let entries = [0, 0xA0, 0, 0, 0xB0, 0xA0, 0xC0, 0, 0xD0];
        let items = (0..8).map(|index| (LIST + index * step, 8));
        for (role, first) in [
            (global(0x100, "inline"), None),
            (global(0x8, "ptr"), Some((0x1008, 8))),
        ] {
            let root = list_root(&entries, step as usize);
            let found = evaluate_entity_list(&root, &sparse(role), &stride(step), 8).unwrap();
            assert_eq!(found, [0xA0, 0xB0, 0xC0]);
            let reads: Vec<_> = first.into_iter().chain(items.clone()).collect();
            assert_eq!(root.reads(), reads);
        }
        // Without the setting its first null still ends the list.
        let root = list_root(&entries, step as usize);
        let role = list(global(0x100, "inline"));
        let found = evaluate_entity_list(&root, &role, &stride(step), 8).unwrap();
        assert_eq!(found, Vec::<u64>::new());
        assert_eq!(root.reads(), [(LIST, 8)]);
    }
}

#[test]
fn a_sparse_entity_list_without_entities_is_read_to_the_maximum() {
    let root = list_root(&[0; 6], 8);
    let role = sparse(global(0x100, "inline"));
    let found = evaluate_entity_list(&root, &role, &stride(8), 5).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    assert_eq!(root.reads().len(), 5);

    // There is no list.
    let root = FakeRoot::new(&[(0x8, 0)]);
    let role = sparse(global(0x8, "ptr"));
    let found = evaluate_entity_list(&root, &role, &stride(8), 5).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    assert_eq!(root.reads(), [(0x1008, 8)]);
}

#[test]
fn a_sparse_entity_list_has_the_same_bounds_and_errors() {
    let role = sparse(global(0x100, "inline"));
    let mut entries = vec![0; 3001];
    entries[2999] = 0xA0;
    entries[3000] = 0xB0;
    let root = list_root(&entries, 8);
    let found = evaluate_entity_list(&root, &role, &stride(8), 3000).unwrap();
    assert_eq!(found, [0xA0]);
    assert_eq!(root.reads().len(), 3000);
    for maximum in [0, 3001] {
        let err = evaluate_entity_list(&root, &role, &stride(8), maximum).unwrap_err();
        assert_eq!(err.code, "InvalidArgument");
    }
    assert_eq!(root.reads().len(), 3000);

    let root = list_root(&[0, 0xA0], 8);
    let err = evaluate_entity_list(&root, &role, &stride(u64::MAX), 10).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
    assert_eq!(root.reads(), [(LIST, 8)]);

    // Memory ends before the maximum, here inside the second entry.
    let mut root = list_root(&[0xA0, 0], 8);
    root.data.truncate(0x10C);
    let err = evaluate_entity_list(&root, &role, &stride(8), 10).unwrap_err();
    assert_eq!(err.code, "PartialRead");
    // The entry after the maximum is not needed.
    let found = evaluate_entity_list(&root, &role, &stride(8), 1).unwrap();
    assert_eq!(found, [0xA0]);
}

/// The global in `paged_root` with the pointer to the entity system, the system, and what its
/// pointer to the pages points to.
const GLOBAL_AT: (u64, usize) = (BASE + 0x20, 8);
const SYSTEM: u64 = BASE + 0x40;
const PAGES: u64 = BASE + 0x100;
const PAGES_AT: (u64, usize) = (SYSTEM + 0x10, 8);

/// Where page `number` is in `paged_root`.
fn page_at(number: u64) -> u64 {
    BASE + 0x1000 + number * 0x10000
}

/// The read of the pointer to page `number`.
fn slot(number: u64) -> (u64, usize) {
    (PAGES + 0x78 + number * 8, 8)
}

/// The read of the entity at `index`.
fn entry(index: u64) -> (u64, usize) {
    (page_at(index / 512) + index % 512 * 0x78, 8)
}

fn put_pointer(root: &mut FakeRoot, address: u64, value: u64) {
    let at = (address - BASE) as usize;
    root.data[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// Six pages with `entities` at their indexes. A page without any is null, and everything that
/// is not part of the layout is not null.
fn paged_root(entities: &[(u64, u64)]) -> FakeRoot {
    let mut root = FakeRoot::new(&[(0x8, GLOBAL_AT.0), (0x20, SYSTEM)]);
    root.data.resize((page_at(6) - BASE) as usize, 0xFF);
    put_pointer(&mut root, PAGES_AT.0, PAGES);
    for number in 0..6 {
        let used = entities.iter().any(|(index, _)| index / 512 == number);
        put_pointer(
            &mut root,
            slot(number).0,
            if used { page_at(number) } else { 0 },
        );
        for index in number * 512..(number + 1) * 512 {
            put_pointer(&mut root, entry(index).0, 0);
        }
    }
    for (index, entity) in entities {
        put_pointer(&mut root, entry(*index).0, *entity);
    }
    root
}

fn paged() -> ReadyRole {
    list(global(0x20, "source2_paged"))
}

#[test]
fn an_il2cpp_int_dictionary_skips_its_empty_slots() {
    let dictionary = BASE + 0x2000;
    let entries = BASE + 0x3000;
    let mut root = FakeRoot::new(&[(0x20, dictionary)]);
    root.data.resize(0x4000, 0);
    put_pointer(&mut root, dictionary + 0x18, entries);
    root.data[(dictionary + 0x20 - BASE) as usize..][..4].copy_from_slice(&4u32.to_le_bytes());
    for (index, entity) in [(0, 0xA0), (1, 0), (2, 0xB0), (3, 0xA0)] {
        put_pointer(&mut root, entries + 0x20 + index * 0x18 + 0x10, entity);
    }
    let found = evaluate_entity_list(
        &root,
        &list(global(0x20, "il2cpp_dictionary_i32")),
        &stride(8),
        4,
    )
    .unwrap();
    assert_eq!(found, [0xA0, 0xB0]);
}

#[test]
fn an_il2cpp_int_dictionary_includes_its_last_slot() {
    let dictionary = BASE + 0x2000;
    let entries = BASE + 0x3000;
    for count in [1u32, 3] {
        let mut root = FakeRoot::new(&[(0x20, dictionary)]);
        root.data.resize(0x4000, 0);
        put_pointer(&mut root, dictionary + 0x18, entries);
        root.data[(dictionary + 0x20 - BASE) as usize..][..4].copy_from_slice(&count.to_le_bytes());
        let last = entries + 0x20 + u64::from(count - 1) * 0x18;
        put_pointer(&mut root, last + 0x10, 0xA0);
        let found = evaluate_entity_list(
            &root,
            &list(global(0x20, "il2cpp_dictionary_i32")),
            &stride(8),
            4,
        )
        .unwrap();
        assert_eq!(found, [0xA0], "{count} slots");
    }
}

#[test]
fn a_paged_entity_list_is_read_through_its_pages() {
    // Both sides of a page boundary, gaps, a null page, and an entity that is there twice.
    let entities = [
        (1, 0xA0),
        (3, 0xB0),
        (511, 0xC0),
        (512, 0xD0),
        (513, 0xA0),
        (1536, 0xE0),
        (1538, 0xF0),
    ];
    // The stride is not used, and neither is the setting for gaps.
    for (role, step, first) in [
        (paged(), 8, None),
        (paged(), u64::MAX, None),
        (sparse(global(0x20, "source2_paged")), 8, None),
        (list(path(0x8, &[0], "source2_paged")), 8, Some((0x1008, 8))),
    ] {
        let root = paged_root(&entities);
        let found = evaluate_entity_list(&root, &role, &stride(step), 1538).unwrap();
        assert_eq!(found, [0xA0, 0xB0, 0xC0, 0xD0, 0xE0]);
        let reads: Vec<_> = first
            .into_iter()
            .chain([GLOBAL_AT, PAGES_AT, slot(0)])
            .chain((0..512).map(entry))
            .chain([slot(1)])
            .chain((512..1024).map(entry))
            .chain([slot(2), slot(3), entry(1536), entry(1537)])
            .collect();
        assert_eq!(root.reads(), reads, "{role}");
    }
}

#[test]
fn a_paged_entity_list_is_bounded_by_the_maximum() {
    let entities = [
        (0, 0xA0),
        (511, 0xB0),
        (512, 0xC0),
        (2999, 0xD0),
        (3000, 0xE0),
    ];
    let root = paged_root(&entities);
    for (maximum, wanted) in [
        (1, &[0xA0][..]),
        (511, &[0xA0]),
        (512, &[0xA0, 0xB0]),
        (513, &[0xA0, 0xB0, 0xC0]),
        (2999, &[0xA0, 0xB0, 0xC0]),
        (3000, &[0xA0, 0xB0, 0xC0, 0xD0]),
    ] {
        let found = evaluate_entity_list(&root, &paged(), &stride(8), maximum).unwrap();
        assert_eq!(found, wanted, "{maximum}");
    }
    // A full page does not need the one after it.
    let root = paged_root(&entities);
    evaluate_entity_list(&root, &paged(), &stride(8), 512).unwrap();
    assert!(!root.reads().contains(&slot(1)));

    let root = paged_root(&entities).limited(7);
    for (step, maximum) in [(8, 0), (8, 3001), (0, 10), (8, 10)] {
        let err = evaluate_entity_list(&root, &paged(), &stride(step), maximum).unwrap_err();
        assert_eq!(err.code, "InvalidArgument", "{step} {maximum}");
    }
    assert_eq!(root.reads(), []);
}

#[test]
fn a_paged_entity_list_without_pages_has_no_entities() {
    // There is no entity system yet.
    let mut root = paged_root(&[(0, 0xA0)]);
    put_pointer(&mut root, GLOBAL_AT.0, 0);
    let found = evaluate_entity_list(&root, &paged(), &stride(8), 10).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    assert_eq!(root.reads(), [GLOBAL_AT]);

    // Every page is null.
    let root = paged_root(&[]);
    let found = evaluate_entity_list(&root, &paged(), &stride(8), 3000).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    let reads: Vec<_> = [GLOBAL_AT, PAGES_AT]
        .into_iter()
        .chain((0..6).map(slot))
        .collect();
    assert_eq!(root.reads(), reads);

    let mut root = paged_root(&[(0, 0xA0)]);
    put_pointer(&mut root, PAGES_AT.0, 0);
    let found = evaluate_entity_list(&root, &paged(), &stride(8), 10).unwrap();
    assert_eq!(found, Vec::<u64>::new());
    assert_eq!(root.reads(), [GLOBAL_AT, PAGES_AT]);
}

#[test]
fn a_paged_entity_list_that_overflows_or_cannot_be_read_is_an_error() {
    let evaluate = |root: &FakeRoot| {
        evaluate_entity_list(root, &paged(), &stride(8), 1024)
            .unwrap_err()
            .code
    };
    // The pointer to the pages, and the table of the pages.
    let mut root = paged_root(&[]);
    put_pointer(&mut root, GLOBAL_AT.0, u64::MAX - 0xF);
    assert_eq!(evaluate(&root), "InvalidArgument");
    assert_eq!(root.reads(), [GLOBAL_AT]);
    let mut root = paged_root(&[]);
    put_pointer(&mut root, PAGES_AT.0, u64::MAX - 0x77);
    assert_eq!(evaluate(&root), "InvalidArgument");
    assert_eq!(root.reads(), [GLOBAL_AT, PAGES_AT]);

    // A later page is not in memory, so what was found before it is not returned.
    let mut root = paged_root(&[(0, 0xA0), (512, 0xB0)]);
    put_pointer(&mut root, slot(1).0, 0x9000_0000);
    assert_eq!(evaluate(&root), "ReadFailed");
    // Memory ends inside an entry.
    let mut root = paged_root(&[(0, 0xA0)]);
    root.data.truncate((entry(1).0 - BASE) as usize + 4);
    assert_eq!(evaluate(&root), "PartialRead");
}

/// A role with `values` as the bytes of an array of `float`, which is f32 or f64.
fn floats(role: &'static str, float: &str, values: &[f64]) -> EvaluatedRole {
    let bytes = values
        .iter()
        .flat_map(|value| match float {
            "f32" => (*value as f32).to_le_bytes().to_vec(),
            _ => value.to_le_bytes().to_vec(),
        })
        .collect();
    EvaluatedRole {
        role,
        address: BASE,
        ty: format!("{float}[{}]", values.len()),
        bytes,
    }
}

const IDENTITY: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];
/// Divides by the depth. It is its own transpose, so the order of the matrix does not matter.
const PERSPECTIVE: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0,
];

#[test]
fn a_position_is_projected_from_the_bytes_of_its_roles() {
    for (matrix, position, x, y) in [
        (IDENTITY, [0.0, 0.0, 0.5], 400.0, 200.0),
        (IDENTITY, [0.5, 0.5, 0.5], 600.0, 100.0),
        (PERSPECTIVE, [1.0, 1.0, 2.0], 600.0, 100.0),
        (PERSPECTIVE, [1.0, 1.0, 4.0], 500.0, 150.0),
    ] {
        for matrix_float in ["f32", "f64"] {
            for float in ["f32", "f64"] {
                for name in ["world_position", "head_position"] {
                    let matrix = floats("view_matrix", matrix_float, &matrix);
                    let position = floats(name, float, &position);
                    let point = project_world(&matrix, &position, 800, 400)
                        .unwrap()
                        .unwrap();
                    assert_eq!((point.x, point.y), (x, y), "{matrix_float} {float} {name}");
                }
            }
        }
    }
}

#[test]
fn the_values_of_a_role_keep_their_order() {
    let mut values = IDENTITY;
    for (index, value) in values.iter_mut().enumerate() {
        *value += index as f64 / 64.0;
    }
    let [x, y, z] = [0.125, 0.25, 0.5];
    let wanted = scene::project(&Matrix4(values), Vector3 { x, y, z }, 800, 400);
    assert!(wanted.is_some());
    for float in ["f32", "f64"] {
        let matrix = floats("view_matrix", float, &values);
        let position = floats("world_position", float, &[x, y, z]);
        let found = project_world(&matrix, &position, 800, 400).unwrap();
        assert_eq!(found, wanted, "{float}");
    }
}

#[test]
fn a_projection_of_the_wrong_role_or_type_is_refused() {
    let matrix = || floats("view_matrix", "f32", &IDENTITY);
    let position = || floats("world_position", "f32", &[0.0; 3]);
    let typed = |role: EvaluatedRole, ty: &str| EvaluatedRole {
        ty: ty.into(),
        ..role
    };
    let mut cases = vec![
        (position(), matrix(), "InvalidArgument"),
        (matrix(), matrix(), "InvalidArgument"),
        (
            floats("entity_list", "f32", &IDENTITY),
            position(),
            "InvalidArgument",
        ),
        (
            matrix(),
            floats("entity_list", "f32", &[0.0; 3]),
            "InvalidArgument",
        ),
    ];
    for ty in ["f32", "f32[3]", "f64[3]", "u8[64]", "bytes", "none", ""] {
        cases.push((typed(matrix(), ty), position(), "Unsupported"));
    }
    for ty in ["f32", "f32[2]", "f32[16]", "f64[2]", "u8[12]", "none", ""] {
        cases.push((matrix(), typed(position(), ty), "Unsupported"));
    }
    for (matrix, position, code) in cases {
        let err = project_world(&matrix, &position, 800, 400).unwrap_err();
        assert_eq!(err.code, code, "{matrix:?} {position:?}");
    }
}

#[test]
fn a_projection_of_too_few_or_too_many_bytes_is_refused() {
    for float in ["f32", "f64"] {
        let matrix = floats("view_matrix", float, &IDENTITY);
        let position = floats("head_position", float, &[0.0, 0.0, 0.5]);
        assert!(project_world(&matrix, &position, 800, 400).is_ok());
        let resized = |role: &EvaluatedRole, len: usize| {
            let mut role = role.clone();
            role.bytes.resize(len, 0);
            role
        };
        for change in [-1, 1] {
            for (matrix, position) in [
                (
                    resized(&matrix, matrix.bytes.len().saturating_add_signed(change)),
                    position.clone(),
                ),
                (
                    matrix.clone(),
                    resized(
                        &position,
                        position.bytes.len().saturating_add_signed(change),
                    ),
                ),
            ] {
                let err = project_world(&matrix, &position, 800, 400).unwrap_err();
                assert_eq!(err.code, "InvalidArgument", "{matrix:?} {position:?}");
            }
        }
        for (matrix, position) in [
            (resized(&matrix, 0), position.clone()),
            (matrix.clone(), resized(&position, 0)),
        ] {
            let err = project_world(&matrix, &position, 800, 400).unwrap_err();
            assert_eq!(err.code, "InvalidArgument");
        }
    }
}

#[test]
fn a_projection_of_nan_has_no_point() {
    for float in ["f32", "f64"] {
        let matrix = floats("view_matrix", float, &IDENTITY);
        for axis in 0..3 {
            let mut values = [0.0, 0.0, 0.5];
            values[axis] = f64::NAN;
            let position = floats("world_position", float, &values);
            let found = project_world(&matrix, &position, 800, 400).unwrap();
            assert_eq!(found, None, "{float} {axis}");
        }
        let matrix = floats("view_matrix", float, &[f64::NAN; 16]);
        let position = floats("world_position", float, &[0.0, 0.0, 0.5]);
        let found = project_world(&matrix, &position, 800, 400).unwrap();
        assert_eq!(found, None, "{float}");
    }
}

/// The address of the camera in `scene_root`.
const CAMERA: u64 = BASE + 0x100;
/// The address of its list.
const SCENE_LIST: u64 = BASE + 0x180;
/// A position on the screen, at (600, 100) of 800 by 400.
const SHOWN: [f64; 3] = [1.0, 1.0, 2.0];
/// Another one, at (500, 150).
const FARTHER: [f64; 3] = [1.0, 1.0, 4.0];
const OFF: [f64; 3] = [3.0, 0.0, 2.0];
const BEHIND: [f64; 3] = [0.0, 0.0, -2.0];
const INVALID: [f64; 3] = [f64::NAN, 0.0, 2.0];

/// The address of an entity in `scene_root`. Its component is 0x40 after it.
fn entity(index: u64) -> u64 {
    BASE + 0x200 + index * 0x80
}

fn put(root: &mut FakeRoot, address: u64, bytes: &[u8]) {
    let at = (address - BASE) as usize;
    root.data[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Memory with a perspective camera and a list of up to 4 entities. Each has a pointer at 0x8
/// to a component, which has the world position at 0x10 and the head position at 0x20.
fn scene_root(entities: &[([f64; 3], [f64; 3])]) -> FakeRoot {
    let mut root = FakeRoot::new(&[(0x8, SCENE_LIST)]);
    root.data.resize(0x400, 0);
    let camera = floats("view_matrix", "f32", &PERSPECTIVE);
    put(&mut root, CAMERA, &camera.bytes);
    for (index, (world, head)) in (0..).zip(entities) {
        let entity = entity(index);
        put(&mut root, SCENE_LIST + index * 8, &entity.to_le_bytes());
        put(&mut root, entity + 0x8, &(entity + 0x40).to_le_bytes());
        for (offset, position) in [(0x50, world), (0x60, head)] {
            let position = floats("world_position", "f32", position);
            put(&mut root, entity + offset, &position.bytes);
        }
    }
    root
}

fn named(role: &'static str, ready: ReadyRole) -> ReadyRole {
    ReadyRole { role, ..ready }
}

/// The recipe of `scene_root`.
fn visual() -> VisualStatus {
    VisualStatus {
        status: "READY",
        feature: Feature::Overlay,
        visibility: "VISIBILITY_MISSING",
        features: vec![],
        missing: vec![],
        invalid: vec![],
        roles: vec![
            global(CAMERA - BASE, "f32[16]"),
            list(global(0x8, "ptr")),
            stride(8),
            named("world_position", components(&[0x8, 0x10], "f32[3]")),
            named("head_position", components(&[0x8, 0x20], "f32[3]")),
        ],
    }
}

/// The recipe with `role` in place of the one with the same name.
fn visual_with(role: ReadyRole) -> VisualStatus {
    let mut visual = visual();
    for old in &mut visual.roles {
        if old.role == role.role {
            *old = role.clone();
        }
    }
    visual
}

fn pixels(point: Option<scene::ScreenPoint>) -> Option<(f32, f32)> {
    point.map(|point| (point.x, point.y))
}

#[test]
fn a_scene_does_not_draw_the_local_player() {
    let mut root = scene_root(&[(SHOWN, FARTHER), (FARTHER, SHOWN)]);
    put_pointer(&mut root, BASE + 0x30, entity(0));
    let mut visual = visual();
    visual
        .roles
        .push(named("local_player", global(0x30, "ptr")));
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    assert_eq!(frame.errors, []);
    assert_eq!(frame.entities.len(), 1);
    assert_eq!(frame.entities[0].entity, entity(1));
}

#[test]
fn a_scene_has_the_camera_and_every_entity() {
    let root = scene_root(&[(SHOWN, FARTHER), (FARTHER, SHOWN)]);
    let frame = evaluate_scene(&root, &visual(), 800, 400, 10).unwrap();
    assert_eq!(frame.camera.role, "view_matrix");
    assert_eq!(frame.camera.address, CAMERA);
    assert_eq!(frame.camera.bytes, root.at(0x100, 64));
    assert_eq!(frame.errors, []);
    assert_eq!(frame.entities.len(), 2);
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    for (index, world_screen, head_screen) in [(0, near, far), (1, far, near)] {
        let found = &frame.entities[index];
        let base = entity(index as u64);
        assert_eq!(found.entity, base);
        assert_eq!(found.world.role, "world_position");
        assert_eq!(found.world.address, base + 0x50);
        let at = (base - BASE) as usize;
        assert_eq!(found.world.bytes, root.at(at + 0x50, 12));
        assert_eq!(pixels(found.world_screen), world_screen);
        let head = found.head.as_ref().unwrap();
        assert_eq!(head.role, "head_position");
        assert_eq!(head.address, base + 0x60);
        assert_eq!(head.bytes, root.at(at + 0x60, 12));
        assert_eq!(pixels(found.head_screen), head_screen);
    }

    // The camera and the list are read once, whatever the number of entities.
    let mut reads = vec![(CAMERA, 64), (0x1008, 8)];
    reads.extend((0..3).map(|index| (SCENE_LIST + index * 8, 8)));
    // All world pointers and then all world positions are fetched as two batches. Heads keep
    // their ordinary per-entity reads.
    reads.extend([entity(0), entity(1)].map(|base| (base + 0x8, 8)));
    reads.extend([entity(0), entity(1)].map(|base| (base + 0x50, 12)));
    for base in [entity(0), entity(1)] {
        reads.extend([(base + 0x8, 8), (base + 0x60, 12)]);
    }
    assert_eq!(root.reads(), reads);
}

#[test]
fn a_stream_cache_reads_only_live_positions_after_its_first_frame() {
    let root = scene_root(&[(SHOWN, FARTHER), (FARTHER, SHOWN)]);
    let mut cache = SceneEvaluationCache::default();
    let stamp = || FrameStamp {
        sequence: 0,
        timestamp_ms: 0,
    };
    for _ in 0..2 {
        evaluate_scene_at_cached(&root, &visual(), 800, 400, 10, stamp(), &mut cache).unwrap();
    }
    let reads = root.reads();
    let second = &reads[13..];
    let mut expected = vec![(CAMERA, 64), (0x1008, 8)];
    expected.extend((0..3).map(|index| (SCENE_LIST + index * 8, 8)));
    expected.extend([entity(0), entity(1)].map(|base| (base + 0x50, 12)));
    for base in [entity(0), entity(1)] {
        expected.extend([(base + 0x8, 8), (base + 0x60, 12)]);
    }
    assert_eq!(second, expected);
}

#[test]
fn a_unity_camera_combines_its_native_view_and_projection() {
    let managed = BASE + 0x4000;
    let native = BASE + 0x5000;
    let mut root = scene_root(&[(SHOWN, SHOWN)]);
    root.data.resize(0x6000, 0);
    put_pointer(&mut root, CAMERA, managed);
    put_pointer(&mut root, managed + 0x10, native);
    let matrix = floats("view_matrix", "f32", &PERSPECTIVE).bytes;
    let view = floats("view_matrix", "f32", &IDENTITY).bytes;
    put(&mut root, native + 0x70, &view);
    put(&mut root, native + 0xb0, &matrix);
    let visual = visual_with(path(CAMERA - BASE, &[0], "unity_camera"));
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    let mut transposed = Vec::new();
    for row in 0..4 {
        for column in 0..4 {
            let index = column * 4 + row;
            transposed.extend_from_slice(&matrix[index * 4..index * 4 + 4]);
        }
    }
    assert_eq!(frame.camera.bytes, transposed);
    assert_eq!(pixels(frame.entities[0].world_screen), Some((600.0, 100.0)));
}

#[test]
fn a_scene_is_serialized_with_its_points_and_errors() {
    let mut root = scene_root(&[(SHOWN, [0.0, 0.0, -1.0]), (SHOWN, SHOWN)]);
    put(&mut root, SCENE_LIST + 8, &0x9000u64.to_le_bytes());
    let frame = evaluate_scene(&root, &visual(), 800, 400, 10).unwrap();
    let value = serde_json::to_value(&frame).unwrap();
    assert_eq!(value["camera"]["role"], "view_matrix");
    assert_eq!(value["camera"]["address"], CAMERA);
    let found = &value["entities"][0];
    assert_eq!(found["entity"], entity(0));
    assert_eq!(found["world"]["ty"], "f32[3]");
    assert_eq!(
        found["world_screen"],
        serde_json::json!({"x": 600.0, "y": 100.0})
    );
    assert_eq!(found["head"]["role"], "head_position");
    assert!(found["head_screen"].is_null(), "{value}");
    assert_eq!(found["world_status"], "on_screen");
    assert_eq!(found["head_status"], "behind_camera");
    assert_eq!(found["visibility"], "visible");
    assert_eq!(found["visibility_bound"], false);
    assert_eq!(found["bone_visibility_bound"], false);
    assert_eq!(value["sequence"], 0);
    assert!(value["timestamp_ms"].as_u64().unwrap() > 0);
    assert_eq!(value["errors"][0]["entity"], 0x9000);
    assert_eq!(value["errors"][0]["role"], "world_position");
    assert_eq!(value["errors"][0]["status"], "read_failed");
    assert_eq!(value["errors"][0]["error"]["code"], "ReadFailed");
}

#[test]
fn a_scene_without_entities_is_only_the_camera() {
    let frame = evaluate_scene(&scene_root(&[]), &visual(), 800, 400, 10).unwrap();
    assert_eq!(frame.camera.address, CAMERA);
    assert_eq!(frame.entities, []);
    assert_eq!(frame.errors, []);
}

#[test]
fn a_scene_of_a_sparse_list_has_the_entities_after_a_gap() {
    let mut root = scene_root(&[(SHOWN, SHOWN); 4]);
    for index in [0, 2] {
        put(&mut root, SCENE_LIST + index * 8, &[0; 8]);
    }
    let visual = visual_with(sparse(global(0x8, "ptr")));
    let frame = evaluate_scene(&root, &visual, 800, 400, 4).unwrap();
    assert_eq!(frame.errors, []);
    let found: Vec<_> = frame.entities.iter().map(|found| found.entity).collect();
    assert_eq!(found, [entity(1), entity(3)]);
}

#[test]
fn a_stale_entity_is_one_error_and_the_others_are_kept() {
    let mut root = scene_root(&[(SHOWN, SHOWN); 4]);
    // The first is not in memory, the second has no component, and the component of the third
    // ends before the head.
    put(&mut root, SCENE_LIST, &0x9000u64.to_le_bytes());
    put(&mut root, entity(1) + 0x8, &[0; 8]);
    let end = BASE + root.data.len() as u64;
    let cut = end - 0x20;
    put(&mut root, entity(2) + 0x8, &cut.to_le_bytes());
    let frame = evaluate_scene(&root, &visual(), 800, 400, 4).unwrap();
    let errors: Vec<_> = frame
        .errors
        .iter()
        .map(|failed| (failed.entity, failed.error.code.as_str()))
        .collect();
    assert_eq!(
        errors,
        [
            (0x9000, "ReadFailed"),
            (entity(1), "PointerUnreadable"),
            (entity(2), "PartialRead"),
        ]
    );
    assert_eq!(frame.entities.len(), 1);
    assert_eq!(frame.entities[0].entity, entity(3));
    assert_eq!(pixels(frame.entities[0].world_screen), Some((600.0, 100.0)));
}

#[test]
fn a_position_that_is_not_on_the_screen_keeps_its_bytes() {
    let (off, behind) = (OFF, BEHIND);
    let root = scene_root(&[(SHOWN, off), (behind, SHOWN), (off, behind)]);
    let frame = evaluate_scene(&root, &visual(), 800, 400, 10).unwrap();
    assert_eq!(frame.errors, []);
    let statuses: Vec<_> = frame
        .entities
        .iter()
        .map(|found| (found.world_status, found.head_status.unwrap()))
        .collect();
    assert_eq!(
        statuses,
        [
            (OnScreen, OffScreen),
            (BehindCamera, OnScreen),
            (OffScreen, BehindCamera),
        ]
    );
    let shown: Vec<_> = frame
        .entities
        .iter()
        .map(|found| (found.world_screen.is_some(), found.head_screen.is_some()))
        .collect();
    assert_eq!(shown, [(true, false), (false, true), (false, false)]);
    let last = &frame.entities[2];
    assert_eq!(last.world.bytes, floats("", "f32", &off).bytes);
    let head = last.head.as_ref().unwrap();
    assert_eq!(head.bytes, floats("", "f32", &behind).bytes);
}

#[test]
fn a_scene_without_all_of_its_roles_is_refused_before_a_read() {
    let root = scene_root(&[(SHOWN, SHOWN)]);
    let mut cases = Vec::new();
    for name in [
        "view_matrix",
        "entity_list",
        "list_stride",
        "world_position",
    ] {
        let mut without = visual();
        without.roles.retain(|role| role.role != name);
        cases.push((without, name));
        cases.push((
            visual_with(named(name, ready(Location::Absent, None))),
            name,
        ));
    }
    let mut missing = visual();
    missing.status = "INCOMPLETE";
    missing.missing.push("health");
    cases.push((missing, "INCOMPLETE for overlay"));
    let mut invalid = visual();
    invalid.status = "INCOMPLETE";
    invalid.invalid.push(InvalidRole {
        role: "health",
        reason: "the role is stale".into(),
    });
    cases.push((invalid, "INCOMPLETE for overlay"));
    for (visual, wanted) in cases {
        let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
        assert_eq!(err.code, "InvalidArgument", "{wanted}");
        assert!(err.message.ends_with(wanted), "{}", err.message);
    }
    assert_eq!(root.reads(), []);
}

#[test]
fn a_camera_that_cannot_be_read_stops_a_scene() {
    let root = scene_root(&[(SHOWN, SHOWN)]);
    let err = evaluate_scene(&root, &visual_with(global(0x9000, "f32[16]")), 800, 400, 10);
    assert_eq!(err.unwrap_err().code, "ReadFailed");
    assert_eq!(root.reads(), [(0xA000, 64)]);

    // A camera of the wrong type is refused also when there is nothing to project.
    let root = scene_root(&[]);
    let err = evaluate_scene(&root, &visual_with(global(0x100, "f32[3]")), 800, 400, 10);
    assert_eq!(err.unwrap_err().code, "Unsupported");
}

#[test]
fn a_list_that_cannot_be_read_stops_a_scene() {
    let mut root = scene_root(&[(SHOWN, SHOWN)]);
    put(&mut root, 0x1008, &0x9000u64.to_le_bytes());
    let err = evaluate_scene(&root, &visual(), 800, 400, 10).unwrap_err();
    assert_eq!(err.code, "ReadFailed");
    assert_eq!(root.reads(), [(CAMERA, 64), (0x1008, 8), (0x9000, 8)]);

    let root = scene_root(&[(SHOWN, SHOWN)]);
    let err = evaluate_scene(&root, &visual_with(stride(0)), 800, 400, 10).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
}

#[test]
fn a_position_role_that_no_entity_can_have_stops_a_scene() {
    let root = scene_root(&[(SHOWN, SHOWN); 2]);
    for name in ["world_position", "head_position"] {
        for role in [
            global(0x20, "f32[3]"),
            components(&[0x8, 0x10], "cstr"),
            components(&[0x8, 0x10], "f32[2]"),
        ] {
            let visual = visual_with(named(name, role));
            let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
            assert_eq!(err.code, "Unsupported", "{name}");
        }
    }
}

#[test]
fn a_scene_has_no_more_entities_than_its_maximum() {
    let root = scene_root(&[(SHOWN, SHOWN); 2]);
    for (maximum, code) in [
        (0, "InvalidArgument"),
        (1, "EntityListTooLong"),
        (3001, "InvalidArgument"),
    ] {
        let err = evaluate_scene(&root, &visual(), 800, 400, maximum).unwrap_err();
        assert_eq!(err.code, code, "{maximum}");
    }
    for maximum in [2, 3000] {
        let frame = evaluate_scene(&root, &visual(), 800, 400, maximum).unwrap();
        assert_eq!(frame.entities.len(), 2);
    }
}

#[test]
fn a_scene_can_do_without_head_positions() {
    let mut without = visual();
    without.roles.retain(|role| role.role != "head_position");
    let absent = visual_with(named("head_position", ready(Location::Absent, None)));
    for visual in [without, absent] {
        let root = scene_root(&[(SHOWN, SHOWN)]);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.errors, []);
        let found = &frame.entities[0];
        assert_eq!(pixels(found.world_screen), Some((600.0, 100.0)));
        assert_eq!(found.head, None);
        assert_eq!(found.head_screen, None);
        assert_eq!(found.head_status, None);
        assert_eq!(root.reads().last(), Some(&(entity(0) + 0x50, 12)));
    }
}

/// The scenes of `roots` as the frames of one check.
fn frames(roots: &[FakeRoot]) -> Vec<SceneFrame> {
    frames_of(&visual(), roots)
}

fn frames_of(visual: &VisualStatus, roots: &[FakeRoot]) -> Vec<SceneFrame> {
    (0..)
        .zip(roots)
        .map(|(sequence, root)| {
            let stamp = FrameStamp {
                sequence,
                timestamp_ms: 1000 + sequence * 16,
            };
            evaluate_scene_at(root, visual, 800, 400, 10, stamp).unwrap()
        })
        .collect()
}

/// Two entities, of which those in `stale` have no component. The first is at `world`.
fn partial(world: [f64; 3], stale: &[u64]) -> FakeRoot {
    let mut root = scene_root(&[(world, SHOWN), (SHOWN, SHOWN)]);
    for index in stale {
        put(&mut root, entity(*index) + 0x8, &[0; 8]);
    }
    root
}

fn with_camera(values: &[f64; 16], world: [f64; 3]) -> FakeRoot {
    let mut root = scene_root(&[(world, SHOWN)]);
    let camera = floats("view_matrix", "f32", values);
    put(&mut root, CAMERA, &camera.bytes);
    root
}

#[test]
fn a_frame_has_the_stamp_of_its_caller() {
    let found = frames(&[partial(SHOWN, &[1]), partial(SHOWN, &[1])]);
    let stamps: Vec<_> = found
        .iter()
        .map(|frame| (frame.sequence, frame.timestamp_ms))
        .collect();
    assert_eq!(stamps, [(0, 1000), (1, 1016)]);
    // The stamp is not part of the scene.
    assert_ne!(found[0], found[1]);
    assert!(found[0].same_scene(&found[1]));
    assert_eq!(found[0].errors[0].status, ReadFailed);
}

#[test]
fn a_position_that_is_not_finite_is_invalid() {
    let found = frames(&[scene_root(&[(INVALID, SHOWN)])]);
    let entity = &found[0].entities[0];
    assert_eq!(entity.world_status, InvalidPosition);
    assert_eq!(entity.world_screen, None);
    assert_eq!(entity.world.bytes, floats("", "f32", &INVALID).bytes);
    assert_eq!(entity.head_status, Some(OnScreen));
}

#[test]
fn frames_are_classified_by_their_values() {
    let shown = |world| scene_root(&[(world, SHOWN)]);
    let hidden = |world| scene_root(&[(world, BEHIND)]);
    let mut broken = PERSPECTIVE;
    broken[5] = f64::NAN;
    // No position gets a `w` other than 0.
    let mut flat = PERSPECTIVE;
    flat[12..].fill(0.0);
    let cases = [
        ("advancing", vec![shown(SHOWN), shown(FARTHER)], "NoFailure"),
        (
            "empty",
            vec![scene_root(&[]), scene_root(&[])],
            "EmptyTargets",
        ),
        (
            "filled later",
            vec![scene_root(&[]), shown(SHOWN)],
            "NoFailure",
        ),
        (
            "zero camera",
            vec![
                with_camera(&[0.0; 16], SHOWN),
                with_camera(&[0.0; 16], SHOWN),
            ],
            "WrongCamera",
        ),
        (
            "one bad camera",
            vec![shown(SHOWN), with_camera(&broken, FARTHER)],
            "WrongCamera",
        ),
        (
            "flat camera",
            vec![with_camera(&flat, SHOWN), with_camera(&flat, FARTHER)],
            "WrongCamera",
        ),
        ("stale", vec![shown(SHOWN), shown(SHOWN)], "StaleTransform"),
        (
            "stale with an error",
            vec![partial(SHOWN, &[1]), partial(SHOWN, &[1])],
            "StaleTransform",
        ),
        (
            "stops later",
            vec![shown(SHOWN), shown(FARTHER), shown(FARTHER)],
            "NoFailure",
        ),
        (
            "pooled",
            vec![partial(SHOWN, &[1]), partial(FARTHER, &[1])],
            "PooledEntity",
        ),
        (
            "only pooled",
            vec![partial(SHOWN, &[0, 1]), partial(SHOWN, &[0, 1])],
            "PooledEntity",
        ),
        (
            "tearing",
            vec![partial(SHOWN, &[0]), partial(SHOWN, &[1])],
            "Tearing",
        ),
        (
            "read once",
            vec![partial(SHOWN, &[1]), partial(SHOWN, &[])],
            "Tearing",
        ),
        (
            "hidden",
            vec![hidden(OFF), hidden(BEHIND), hidden(INVALID)],
            "NoProjectedTargets",
        ),
    ];
    for (name, roots, wanted) in cases {
        assert_eq!(classify_scene(&frames(&roots)).code(), wanted, "{name}");
    }
}

#[test]
fn an_entity_that_fails_in_different_ways_is_tearing() {
    let mut other = partial(FARTHER, &[]);
    put(&mut other, entity(1) + 0x8, &0x9000u64.to_le_bytes());
    let found = frames(&[partial(SHOWN, &[1]), other]);
    assert_ne!(found[0].errors[0].error.code, found[1].errors[0].error.code);
    assert_eq!(classify_scene(&found), SceneFailure::Tearing);
}

#[test]
fn one_frame_shows_no_failure_that_takes_time() {
    for (root, wanted) in [
        (partial(SHOWN, &[]), SceneFailure::NoFailure),
        (partial(SHOWN, &[1]), SceneFailure::NoFailure),
        (scene_root(&[]), SceneFailure::EmptyTargets),
        (with_camera(&[0.0; 16], SHOWN), SceneFailure::WrongCamera),
        (
            scene_root(&[(OFF, BEHIND)]),
            SceneFailure::NoProjectedTargets,
        ),
    ] {
        assert_eq!(classify_scene(&frames(&[root])), wanted);
    }
    assert_eq!(classify_scene(&[]), SceneFailure::EmptyTargets);
}

/// The recipe of `scene_root` with a visibility.
fn visual_seen(role: ReadyRole) -> VisualStatus {
    let mut visual = visual();
    visual.roles.push(named("visibility", role));
    visual
}

/// The flag is in the entity itself, after the pointer to its component.
fn flag(ty: &str) -> ReadyRole {
    components(&[0x10], ty)
}

/// The flag is behind a pointer of its own, so that it can fail while the positions do not.
fn far_flag() -> ReadyRole {
    components(&[0x18, 0x30], "u32")
}

/// Entities at `worlds`, with the value of the flag of `far_flag`, or no way to it.
fn flagged(entities: &[([f64; 3], Option<u32>)]) -> FakeRoot {
    let positions: Vec<_> = entities.iter().map(|(world, _)| (*world, SHOWN)).collect();
    let mut root = scene_root(&positions);
    for (index, (_, flag)) in (0..).zip(entities) {
        if let Some(flag) = flag {
            let base = entity(index);
            put(&mut root, base + 0x18, &(base + 0x40).to_le_bytes());
            put(&mut root, base + 0x70, &flag.to_le_bytes());
        }
    }
    root
}

fn seen(frame: &SceneFrame) -> Vec<Visibility> {
    let found = frame.entities.iter();
    found.map(|found| found.visibility).collect()
}

/// Whether the visibility of each entity, and that of its bones, is from the recipe.
fn bound(frame: &SceneFrame) -> Vec<(bool, bool)> {
    let found = frame.entities.iter();
    found
        .map(|found| (found.visibility_bound, found.bone_visibility_bound))
        .collect()
}

#[test]
fn a_flag_of_any_width_is_visible_unless_it_is_zero() {
    for (ty, len) in [
        ("bool", 1),
        ("u8", 1),
        ("i8", 1),
        ("u16", 2),
        ("i16", 2),
        ("u32", 4),
        ("i32", 4),
        ("u64", 8),
        ("i64", 8),
    ] {
        let visual = visual_seen(flag(ty));
        let mut last = vec![0; len];
        last[len - 1] = 0x80;
        let mut one = vec![0; len];
        one[0] = 1;
        for (bytes, wanted) in [
            (one, Visibility::Visible),
            (last, Visibility::Visible),
            (vec![0xFF; len], Visibility::Visible),
            (vec![0; len], Visibility::Occluded),
        ] {
            let mut root = scene_root(&[(SHOWN, SHOWN)]);
            // The byte after the flag is not a part of it.
            put(&mut root, entity(0) + 0x10 + len as u64, &[0xFF]);
            put(&mut root, entity(0) + 0x10, &bytes);
            let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
            assert_eq!(seen(&frame), [wanted], "{ty} {bytes:?}");
            assert_eq!(bound(&frame), [(true, false)], "{ty} {bytes:?}");
            assert_eq!(frame.errors, []);
            assert_eq!(root.reads().last(), Some(&(entity(0) + 0x10, len)));
        }
    }
}

#[test]
fn a_recipe_without_visibility_shows_every_entity() {
    for visual in [visual(), visual_seen(ready(Location::Absent, None))] {
        let root = scene_root(&[(SHOWN, SHOWN); 2]);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(seen(&frame), [Visibility::Visible; 2]);
        assert_eq!(bound(&frame), [(false, false); 2]);
        assert_eq!(frame.errors, []);
    }
}

#[test]
fn a_visibility_that_is_not_a_flag_stops_a_scene_before_a_read() {
    // The recipe is wrong whether or not there is an entity right now.
    for root in [scene_root(&[(SHOWN, SHOWN)]), scene_root(&[])] {
        let mut roles: Vec<_> = ["f32", "f64", "ptr", "inline", "f32[3]", "cstr"]
            .map(flag)
            .into();
        roles.push(ready(Location::Offset { offset: 0x10 }, None));
        for role in roles {
            let visual = visual_seen(role);
            let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
            assert_eq!(err.code, "Unsupported", "{}", err.message);
            assert!(err.message.contains("visibility"), "{}", err.message);
        }
        assert_eq!(root.reads(), []);
    }
    // So is one that is not in an entity.
    let root = scene_root(&[(SHOWN, SHOWN)]);
    let visual = visual_seen(global(0x20, "u32"));
    let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
    assert_eq!(err.code, "Unsupported");
}

#[test]
fn an_unreadable_flag_is_unknown_and_changes_no_position() {
    let entities = [
        (SHOWN, Some(1)),
        (FARTHER, Some(0)),
        (SHOWN, None),
        (OFF, Some(7)),
    ];
    let mut root = flagged(&entities);
    let plain = evaluate_scene(&root, &visual(), 800, 400, 10).unwrap();
    let visual = visual_seen(far_flag());
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    use Visibility::{Occluded, Unknown, Visible};
    assert_eq!(seen(&frame), [Visible, Occluded, Unknown, Visible]);
    assert_eq!(bound(&frame), [(true, false); 4]);
    let mut same = frame.entities.clone();
    for found in &mut same {
        found.visibility = Visible;
        found.visibility_bound = false;
    }
    assert_eq!(same, plain.entities);
    let errors = |frame: &SceneFrame| -> Vec<_> {
        let errors = frame.errors.iter();
        errors
            .map(|e| (e.entity, e.role, e.status, e.error.code.clone()))
            .collect()
    };
    let null = "PointerUnreadable".to_string();
    assert_eq!(
        errors(&frame),
        [(entity(2), "visibility", ReadFailed, null.clone())]
    );

    // A flag that is no longer in memory, and an entity that has no position either.
    put(&mut root, entity(2) + 0x18, &0x9000u64.to_le_bytes());
    put(&mut root, entity(3) + 0x8, &[0; 8]);
    put(&mut root, entity(3) + 0x18, &[0; 8]);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    assert_eq!(seen(&frame), [Visible, Occluded, Unknown]);
    assert_eq!(
        errors(&frame),
        [
            (entity(2), "visibility", ReadFailed, "ReadFailed".into()),
            (entity(3), "world_position", ReadFailed, null),
        ]
    );
}

#[test]
fn frames_are_classified_by_their_visibility() {
    let visual = visual_seen(far_flag());
    let one = |world, flag| flagged(&[(world, flag)]);
    let two = |world, flag| flagged(&[(world, Some(1)), (SHOWN, flag)]);
    let mut no_position = one(SHOWN, None);
    put(&mut no_position, entity(0) + 0x8, &[0; 8]);
    let cases = [
        (
            "visible",
            vec![one(SHOWN, Some(1)), one(FARTHER, Some(1))],
            "NoFailure",
        ),
        (
            "occluded",
            vec![one(SHOWN, Some(0)), one(FARTHER, Some(0))],
            "NoFailure",
        ),
        (
            "only the flag changes",
            vec![one(SHOWN, Some(1)), one(SHOWN, Some(0))],
            "NoFailure",
        ),
        (
            "nothing changes",
            vec![one(SHOWN, Some(0)), one(SHOWN, Some(0))],
            "StaleTransform",
        ),
        (
            "never known",
            vec![two(SHOWN, None), two(FARTHER, None)],
            "PooledEntity",
        ),
        (
            "known once",
            vec![two(SHOWN, None), two(FARTHER, None), two(SHOWN, Some(0))],
            "Tearing",
        ),
        // Both have the same code, but only one of them has a position.
        (
            "unknown, then gone",
            vec![one(SHOWN, None), no_position],
            "Tearing",
        ),
    ];
    for (name, roots, wanted) in cases {
        let found = frames_of(&visual, &roots);
        assert_eq!(classify_scene(&found).code(), wanted, "{name}");
    }
}

/// The recipe of `generations`, whose visibility is stale after 100 ms.
fn visual_aged() -> VisualStatus {
    let mut visual = visual_seen(flag("u32"));
    let mut role = named("visibility_generation", components(&[0x18, 0x34], "u32"));
    role.max_age_ms = Some(100);
    visual.roles.push(role);
    visual
}

/// A frame at `timestamp_ms` of entities at `world` that can be seen, each with its generation,
/// or no way to it.
fn aged(
    sequence: u64,
    timestamp_ms: u64,
    world: [f64; 3],
    generations: &[Option<u32>],
) -> SceneFrame {
    let mut root = scene_root(&vec![(world, SHOWN); generations.len()]);
    for (index, generation) in (0..).zip(generations) {
        let base = entity(index);
        put(&mut root, base + 0x10, &1u32.to_le_bytes());
        put(&mut root, base + 0x18, &[0; 8]);
        if let Some(generation) = generation {
            put(&mut root, base + 0x18, &(base + 0x40).to_le_bytes());
            put(&mut root, base + 0x74, &generation.to_le_bytes());
        }
    }
    let stamp = FrameStamp {
        sequence,
        timestamp_ms,
    };
    evaluate_scene_at(&root, &visual_aged(), 800, 400, 10, stamp).unwrap()
}

/// When a frame was read, and the generation of each of its entities.
type Step<'a> = (u64, &'a [Option<u32>]);

/// Frames of entities that move all the time.
fn aging(steps: &[Step]) -> Vec<SceneFrame> {
    (0u64..)
        .zip(steps)
        .map(|(at, &(ms, generations))| {
            let world = if at % 2 == 0 { SHOWN } else { FARTHER };
            aged(at, 1000 + ms, world, generations)
        })
        .collect()
}

#[test]
fn an_entity_keeps_its_raw_visibility_generation() {
    let frame = aged(0, 1000, SHOWN, &[Some(0x0102), None]);
    let found = frame.entities[0].visibility_generation.as_ref().unwrap();
    assert_eq!(found.raw.role, "visibility_generation");
    assert_eq!(found.raw.address, entity(0) + 0x74);
    assert_eq!(found.raw.bytes, [2, 1, 0, 0]);
    assert_eq!(found.max_age_ms, 100);
    let value = serde_json::to_value(&frame).unwrap();
    let generation = &value["entities"][0]["visibility_generation"];
    assert_eq!(generation["max_age_ms"], 100);
    assert_eq!(generation["raw"]["bytes"], serde_json::json!([2, 1, 0, 0]));

    // One that cannot be read is an error, and the entity stays.
    assert_eq!(frame.entities[1].visibility_generation, None);
    let role = "visibility_generation";
    let wanted = [(entity(1), role, None, "PointerUnreadable")];
    assert_eq!(bone_errors(&frame), wanted);

    let mut visual = visual_aged();
    visual.roles.last_mut().unwrap().max_age_ms = None;
    let root = scene_root(&[(SHOWN, SHOWN)]);
    let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
    assert_eq!(err.code, "InvalidArgument");
    assert_eq!(root.reads(), []);
}

#[test]
fn a_visibility_generation_is_stale_at_its_maximum_age() {
    const A: &[Option<u32>] = &[Some(1)];
    const B: &[Option<u32>] = &[Some(2)];
    const LOST: &[Option<u32>] = &[None];
    let cases: [(&str, &[Step], &str); 14] = [
        ("fresh", &[(0, A), (99, A)], "NoFailure"),
        ("exact", &[(0, A), (100, A)], "StaleVisibility"),
        ("stale", &[(0, A), (500, A)], "StaleVisibility"),
        ("adds up", &[(0, A), (60, A), (120, A)], "StaleVisibility"),
        ("changes", &[(0, A), (500, B)], "NoFailure"),
        ("changes in time", &[(0, A), (99, B), (198, B)], "NoFailure"),
        (
            "stale after a change",
            &[(0, A), (99, B), (199, B)],
            "StaleVisibility",
        ),
        ("changes back", &[(0, A), (60, B), (120, A)], "NoFailure"),
        (
            "stale before a change",
            &[(0, A), (100, A), (101, B)],
            "StaleVisibility",
        ),
        // A frame without the entity or its generation is not a change.
        (
            "gone between",
            &[(0, A), (50, &[]), (100, A)],
            "StaleVisibility",
        ),
        ("gone for less", &[(0, A), (50, &[]), (99, A)], "NoFailure"),
        (
            "lost between",
            &[(0, A), (50, LOST), (100, A)],
            "StaleVisibility",
        ),
        ("lost for less", &[(0, A), (50, LOST), (99, A)], "Tearing"),
        (
            "one of two",
            &[(0, &[Some(1), Some(1)]), (100, &[Some(2), Some(1)])],
            "StaleVisibility",
        ),
    ];
    for (name, steps, wanted) in cases {
        assert_eq!(classify_scene(&aging(steps)).code(), wanted, "{name}");
    }
}

#[test]
fn one_frame_has_no_stale_visibility() {
    let frame = aged(0, u64::MAX, SHOWN, &[Some(0), Some(1)]);
    assert_eq!(classify_scene(&[frame]), SceneFailure::NoFailure);
}

#[test]
fn a_still_scene_is_a_stale_transform_while_its_generation_changes() {
    let still =
        |generation, ms: u64| aged(u64::from(ms > 0), 1000 + ms, SHOWN, &[Some(generation)]);
    let frames = [still(1, 0), still(2, 100)];
    assert!(frames[0].same_scene(&frames[1]));
    assert_eq!(classify_scene(&frames), SceneFailure::StaleTransform);
    let frames = [still(1, 0), still(1, 99)];
    assert_eq!(classify_scene(&frames), SceneFailure::StaleTransform);
    let frames = [still(1, 0), still(1, 100)];
    assert_eq!(classify_scene(&frames), SceneFailure::StaleVisibility);
}

/// The first bone of an entity in `boned`.
fn skeleton(index: u64) -> u64 {
    BASE + 0x400 + index * 0x100
}

/// `scene_root` with room for bones after it. Each entity has a pointer at 0x20 to its `bones`,
/// and so does its component at 0x30.
fn boned(world: [f64; 3], entities: &[&[[f64; 3]]]) -> FakeRoot {
    let mut root = scene_root(&vec![(world, SHOWN); entities.len()]);
    root.data.resize(0x800, 0);
    for (index, bones) in (0..).zip(entities) {
        for offset in [0x20, 0x70] {
            let at = entity(index) + offset;
            put(&mut root, at, &skeleton(index).to_le_bytes());
        }
        let bones = floats("", "f32", &bones.concat());
        put(&mut root, skeleton(index), &bones.bytes);
    }
    root
}

/// The recipe of `boned`, with the bones of `links` and `hitbox`.
fn visual_bones(root: ReadyRole, links: &[(u32, u32)], hitbox: Option<u32>) -> VisualStatus {
    let mut visual = visual();
    visual.roles.push(named("skeleton_root", root));
    let links = links.to_vec();
    let links = ready(
        Location::Links {
            links,
            joint_names: Vec::new(),
        },
        None,
    );
    visual.roles.push(named("bone_links", links));
    if let Some(bone) = hitbox {
        let hitbox = ready(Location::Bone { bone }, None);
        visual.roles.push(named("hitbox_bone", hitbox));
    }
    visual
}

fn bone_errors(frame: &SceneFrame) -> Vec<(u64, &str, Option<u32>, &str)> {
    let errors = frame.errors.iter();
    errors
        .map(|e| (e.entity, e.role, e.bone, e.error.code.as_str()))
        .collect()
}

#[test]
fn a_scene_has_each_bone_of_the_links_and_the_hitbox_once() {
    let bones = [SHOWN, OFF, BEHIND, FARTHER, INVALID, SHOWN];
    let root = boned(SHOWN, &[&bones]);
    let links = [(0, 2), (2, 1), (1, 0), (4, 4)];
    let visual = visual_bones(components(&[0x20], "ptr"), &links, Some(3));
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    assert_eq!(frame.errors, []);
    let found = &frame.entities[0];
    assert_eq!(found.bone_links, links);
    let wanted = [
        (0, OnScreen, Some((600.0, 100.0))),
        (2, BehindCamera, None),
        (1, OffScreen, None),
        (4, InvalidPosition, None),
        (3, OnScreen, Some((500.0, 150.0))),
    ];
    assert_eq!(found.bones.len(), wanted.len());
    let mut reads = vec![(entity(0) + 0x20, 8)];
    for (bone, (index, status, point)) in found.bones.iter().zip(wanted) {
        assert_eq!((bone.index, bone.status), (index, status));
        assert_eq!(pixels(bone.screen), point, "{index}");
        let address = skeleton(0) + u64::from(index) * 12;
        let raw = bone.raw.as_ref().unwrap();
        assert_eq!((raw.role, raw.ty.as_str()), ("skeleton_root", "f32[3]"));
        assert_eq!(raw.address, address);
        assert_eq!(raw.bytes, floats("", "f32", &bones[index as usize]).bytes);
        reads.push((address, 12));
    }
    // The root is read once, and the bone that nothing names is not read.
    assert!(root.reads().ends_with(&reads), "{:?}", root.reads());

    // A hitbox that is in the links too is not another bone.
    let visual = visual_bones(components(&[0x20], "ptr"), &[(0, 1)], Some(1));
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    assert_eq!(frame.entities[0].bones.len(), 2);
    let value = serde_json::to_value(&frame.entities[0]).unwrap();
    assert_eq!(value["bone_links"], serde_json::json!([[0, 1]]));
    assert_eq!(value["bones"][0]["raw"]["address"], skeleton(0));
    assert_eq!(value["bones"][1]["status"], "off_screen");
}

#[test]
fn a_skeleton_is_behind_a_pointer_or_in_place_in_an_entity_or_a_component() {
    let root = boned(SHOWN, &[&[SHOWN, FARTHER], &[FARTHER, SHOWN]]);
    for (role, inline) in [
        (ready(Location::Offset { offset: 0x20 }, Some("ptr")), false),
        (components(&[0x8, 0x30], "ptr"), false),
        // The positions of the component are the bones.
        (
            ready(Location::Offset { offset: 0x50 }, Some("inline")),
            true,
        ),
        (components(&[0x8, 0x10], "inline"), true),
        // The pointer to the array is the last component.
        (components(&[0x20, 0], "inline"), false),
        (components(&[0x8, 0x30, 0], "inline"), false),
    ] {
        let at = role.at.clone();
        let visual = visual_bones(role, &[(0, 1)], None);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.errors, [], "{at}");
        for (index, found) in (0..).zip(&frame.entities) {
            let first = if inline {
                entity(index) + 0x50
            } else {
                skeleton(index)
            };
            let addresses: Vec<_> = found
                .bones
                .iter()
                .map(|bone| bone.raw.as_ref().unwrap().address)
                .collect();
            assert_eq!(addresses, [first, first + 12], "{at}");
        }
    }
}

#[test]
fn source2_world_bones_use_their_32_byte_record_stride() {
    let mut root = boned(SHOWN, &[&[SHOWN, SHOWN], &[SHOWN, SHOWN]]);
    for index in 0..2 {
        put(
            &mut root,
            skeleton(index) + 32,
            &floats("", "f32", &FARTHER).bytes,
        );
    }
    for role in [
        components(&[0x20], "source2_bones"),
        components(&[0x8, 0x30], "source2_bones"),
    ] {
        let visual = visual_bones(role, &[(0, 1)], None);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.errors, []);
        for (index, found) in (0..).zip(&frame.entities) {
            let addresses: Vec<_> = found
                .bones
                .iter()
                .map(|bone| bone.raw.as_ref().unwrap().address)
                .collect();
            assert_eq!(addresses, [skeleton(index), skeleton(index) + 32]);
            assert_eq!(found.bones[1].status, OnScreen);
        }
    }
}

#[test]
fn an_entity_without_a_skeleton_has_no_bones() {
    let mut root = boned(SHOWN, &[&[SHOWN; 2], &[SHOWN; 2]]);
    put(&mut root, entity(0) + 0x20, &[0; 8]);
    let visual = visual_bones(components(&[0x20], "ptr"), &[(0, 1)], None);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    assert_eq!(frame.errors, []);
    let counts: Vec<_> = frame.entities.iter().map(|e| e.bones.len()).collect();
    assert_eq!(counts, [0, 2]);

    // Nothing is read for a recipe without one.
    let absent = visual_bones(ready(Location::Absent, None), &[], None);
    let mut read = Vec::new();
    for visual in [absent, self::visual()] {
        let root = boned(SHOWN, &[&[SHOWN; 2]]);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.errors, []);
        assert_eq!(frame.entities[0].bones, []);
        assert_eq!(frame.entities[0].bone_links, []);
        read.push(root.reads());
    }
    assert_eq!(read[0], read[1]);
}

#[test]
fn a_bone_that_cannot_be_read_is_one_error_and_the_others_are_kept() {
    let mut root = boned(SHOWN, &[&[SHOWN; 3][..]; 4]);
    let end = BASE + root.data.len() as u64;
    // The second bone of the first entity is cut, and its third is past the memory. The array of
    // the second entity is not in memory.
    let cut = floats("", "f32", &FARTHER).bytes;
    put(&mut root, end - 20, &cut);
    put(&mut root, entity(0) + 0x70, &(end - 20).to_le_bytes());
    put(&mut root, entity(1) + 0x70, &0x9000u64.to_le_bytes());
    let visual = visual_bones(components(&[0x8, 0x30], "ptr"), &[(0, 1), (1, 3)], None);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    let role = "skeleton_root";
    assert_eq!(
        bone_errors(&frame),
        [
            (entity(0), role, Some(1), "PartialRead"),
            (entity(0), role, Some(3), "ReadFailed"),
            (entity(1), role, Some(0), "ReadFailed"),
            (entity(1), role, Some(1), "ReadFailed"),
            (entity(1), role, Some(3), "ReadFailed"),
        ]
    );
    assert_eq!(frame.entities.len(), 4);
    let statuses = |index: usize| -> Vec<_> {
        let bones = frame.entities[index].bones.iter();
        bones.map(|bone| bone.status).collect()
    };
    assert_eq!(statuses(0), [OnScreen, ReadFailed, ReadFailed]);
    assert_eq!(statuses(1), [ReadFailed; 3]);
    assert_eq!(statuses(2)[..2], [OnScreen; 2]);
    let failed = &frame.entities[0].bones[1];
    assert_eq!((failed.raw.as_ref(), failed.screen), (None, None));
    assert_eq!(pixels(frame.entities[0].world_screen), Some((600.0, 100.0)));

    // Without a way to the array there is one error for all of its bones.
    let visual = visual_bones(components(&[0x18, 0x30], "ptr"), &[(0, 1)], None);
    put(&mut root, entity(0) + 0x18, &entity(0).to_le_bytes());
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    let null = |index| (entity(index), role, None, "PointerUnreadable");
    assert_eq!(bone_errors(&frame), [null(1), null(2), null(3)]);
    assert!(frame.entities.iter().all(|found| found.bones.is_empty()));
    let value = serde_json::to_value(&frame.errors[0]).unwrap();
    assert_eq!(value.get("bone"), None);
}

#[test]
fn a_scene_has_at_most_128_bones_of_an_entity() {
    let root = boned(SHOWN, &[&[SHOWN]]);
    let role = || components(&[0x20], "ptr");
    let chain = |count: u32| -> Vec<_> { (1..count).map(|bone| (bone - 1, bone)).collect() };
    for (visual, count) in [
        (visual_bones(role(), &chain(128), None), 128),
        (visual_bones(role(), &chain(128), Some(127)), 128),
        (visual_bones(role(), &chain(127), Some(4095)), 128),
    ] {
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.entities[0].bones.len(), count);
    }
    let root = boned(SHOWN, &[&[SHOWN]]);
    for visual in [
        visual_bones(role(), &chain(129), None),
        visual_bones(role(), &chain(128), Some(128)),
    ] {
        let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
        assert_eq!(err.code, "InvalidArgument");
        assert!(err.message.contains("129 bones"), "{}", err.message);
    }
    assert_eq!(root.reads(), []);
}

#[test]
fn a_bone_past_the_end_of_the_address_space_is_an_error() {
    let mut root = boned(SHOWN, &[&[SHOWN]]);
    put(&mut root, entity(0) + 0x20, &(u64::MAX - 11).to_le_bytes());
    let visual = visual_bones(components(&[0x20], "ptr"), &[(0, 1)], Some(4095));
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    let codes: Vec<_> = bone_errors(&frame)
        .into_iter()
        .map(|(_, _, bone, code)| (bone, code))
        .collect();
    assert_eq!(
        codes,
        [
            (Some(0), "ReadFailed"),
            (Some(1), "InvalidArgument"),
            (Some(4095), "InvalidArgument"),
        ]
    );
}

#[test]
fn a_skeleton_that_is_not_an_array_of_an_entity_stops_a_scene() {
    let root = boned(SHOWN, &[&[SHOWN]]);
    for ty in ["u64", "f32[3]", "cstr"] {
        let visual = visual_bones(components(&[0x20], ty), &[(0, 1)], None);
        let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
        assert_eq!(err.code, "Unsupported", "{ty}");
        assert!(err.message.contains("skeleton_root"), "{}", err.message);
    }
    assert_eq!(root.reads(), []);
    let visual = visual_bones(global(0x20, "ptr"), &[(0, 1)], None);
    let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
    assert_eq!(err.code, "Unsupported");
}

#[test]
fn frames_are_classified_with_their_bones() {
    let visual = visual_bones(components(&[0x20], "ptr"), &[(0, 1)], None);
    let whole = |bone| boned(SHOWN, &[&[SHOWN, bone]]);
    // The array ends after its first bone.
    let torn = |world| {
        let mut root = boned(world, &[&[SHOWN]]);
        let end = BASE + root.data.len() as u64;
        put(&mut root, entity(0) + 0x20, &(end - 12).to_le_bytes());
        root
    };
    let gone = |world| {
        let mut root = torn(world);
        put(&mut root, entity(0) + 0x8, &[0; 8]);
        root
    };
    for (name, roots, wanted) in [
        (
            "nothing changes",
            vec![whole(SHOWN), whole(SHOWN)],
            "StaleTransform",
        ),
        (
            "nothing changes and a bone fails",
            vec![torn(SHOWN), torn(SHOWN)],
            "StaleTransform",
        ),
        (
            "only a bone moves",
            vec![whole(SHOWN), whole(FARTHER)],
            "NoFailure",
        ),
        (
            "a bone always fails",
            vec![torn(SHOWN), torn(FARTHER), torn(SHOWN)],
            "PooledEntity",
        ),
        (
            "a bone fails in all frames but the last",
            vec![torn(SHOWN), torn(FARTHER), whole(SHOWN)],
            "Tearing",
        ),
        (
            "a bone fails once",
            vec![whole(SHOWN), torn(SHOWN), whole(FARTHER)],
            "Tearing",
        ),
        (
            "a bone fails, then the entity",
            vec![torn(SHOWN), gone(SHOWN)],
            "Tearing",
        ),
        (
            "the entity is never read",
            vec![gone(SHOWN), gone(FARTHER)],
            "PooledEntity",
        ),
    ] {
        let found = frames_of(&visual, &roots);
        assert_eq!(classify_scene(&found).code(), wanted, "{name}");
    }
}

#[test]
fn an_entity_whose_failed_bones_change_is_tearing() {
    let visual = visual_bones(components(&[0x20], "ptr"), &[(0, 2)], None);
    let at = |world, array: u64| {
        let mut root = boned(world, &[&[SHOWN]]);
        put(&mut root, entity(0) + 0x20, &array.to_le_bytes());
        root
    };
    // The first bone is before the memory, the last one is after it, or both are.
    let end = BASE + boned(SHOWN, &[&[SHOWN]]).data.len() as u64;
    let (first, last, both) = (BASE - 24, end - 12, 0x9000);
    let failed = |bone| (entity(0), "skeleton_root", Some(bone), "ReadFailed");
    for (arrays, errors, wanted) in [
        ([first, first], [vec![0], vec![0]], "PooledEntity"),
        ([both, both], [vec![0, 2], vec![0, 2]], "PooledEntity"),
        ([first, last], [vec![0], vec![2]], "Tearing"),
        ([last, both], [vec![2], vec![0, 2]], "Tearing"),
    ] {
        let found = frames_of(&visual, &[at(SHOWN, arrays[0]), at(FARTHER, arrays[1])]);
        for (frame, bones) in found.iter().zip(&errors) {
            let wanted: Vec<_> = bones.iter().map(|bone| failed(*bone)).collect();
            assert_eq!(bone_errors(frame), wanted);
        }
        assert_eq!(classify_scene(&found).code(), wanted, "{errors:?}");
    }
}

#[test]
fn one_entity_with_failed_bones_is_found_among_healthy_ones() {
    let visual = visual_bones(components(&[0x20], "ptr"), &[(0, 1)], None);
    // The bones of the first entity move, and those of the second do not or cannot be read.
    let frame = |bone, failed: bool| {
        let mut root = boned(SHOWN, &[&[SHOWN, bone], &[SHOWN; 2]]);
        if failed {
            put(&mut root, entity(1) + 0x20, &0x9000u64.to_le_bytes());
        }
        root
    };
    for (failed, wanted) in [
        ([false, false, false], "NoFailure"),
        ([true, true, true], "PooledEntity"),
        ([true, false, true], "Tearing"),
        ([false, true, false], "Tearing"),
    ] {
        let roots: Vec<_> = failed
            .into_iter()
            .zip([SHOWN, FARTHER, SHOWN])
            .map(|(failed, bone)| frame(bone, failed))
            .collect();
        let found = frames_of(&visual, &roots);
        assert_eq!(classify_scene(&found).code(), wanted, "{failed:?}");
    }
}

#[test]
fn a_known_visibility_does_not_hide_failed_bones() {
    let mut visual = visual_bones(components(&[0x20], "ptr"), &[(0, 1)], None);
    visual.roles.push(named("visibility", flag("u8")));
    let frame = |world, seen: u8, failed: bool| {
        let mut root = boned(world, &[&[SHOWN; 2]]);
        put(&mut root, entity(0) + 0x10, &[seen]);
        if failed {
            put(&mut root, entity(0) + 0x20, &0x9000u64.to_le_bytes());
        }
        root
    };
    for flags in [[1, 1], [0, 0], [1, 0]] {
        for (failed, wanted) in [
            ([false, false], "NoFailure"),
            ([true, true], "PooledEntity"),
            ([true, false], "Tearing"),
        ] {
            let found = frames_of(
                &visual,
                &[
                    frame(SHOWN, flags[0], failed[0]),
                    frame(FARTHER, flags[1], failed[1]),
                ],
            );
            assert_eq!(
                classify_scene(&found).code(),
                wanted,
                "{flags:?} {failed:?}"
            );
        }
    }
}

/// The recipe of `boned` with the bones of `links` and `role` as their visibility.
fn visual_bones_seen(role: ReadyRole, links: &[(u32, u32)]) -> VisualStatus {
    let mut visual = visual_bones(components(&[0x20], "ptr"), links, None);
    visual.roles.push(named("bone_visibility", role));
    visual
}

fn bones_seen(frame: &SceneFrame, index: usize) -> Vec<(u32, Visibility)> {
    let bones = frame.entities[index].bones.iter();
    bones.map(|bone| (bone.index, bone.visibility)).collect()
}

/// The frame with every bone visible by default, to compare the rest of it.
fn all_bones_seen(frame: &SceneFrame) -> Vec<makingrest_access::evaluate::SceneEntity> {
    let mut entities = frame.entities.clone();
    for bone in entities.iter_mut().flat_map(|found| &mut found.bones) {
        bone.visibility = Visibility::Visible;
    }
    for found in &mut entities {
        found.bone_visibility_bound = false;
    }
    entities
}

#[test]
fn a_bone_mask_has_a_bit_for_each_bone_up_to_its_width() {
    use Visibility::{Occluded, Unknown, Visible};
    let links = [(0, 31), (32, 63), (64, 100)];
    let indexes = [0, 31, 32, 63, 64, 100];
    for (ty, width) in [("u32", 32), ("i32", 32), ("u64", 64), ("i64", 64)] {
        let visual = visual_bones_seen(flag(ty), &links);
        for mask in [
            0,
            u64::MAX,
            1,
            1 << 31,
            1 << 32,
            1 << 63,
            !(1 << 31),
            !(1 << 63),
        ] {
            let mut root = boned(SHOWN, &[&[SHOWN]]);
            root.data.resize(0x1000, 0);
            // What is after a mask of 4 bytes is not a part of it.
            put(&mut root, entity(0) + 0x10, &mask.to_le_bytes());
            let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
            let wanted = indexes.map(|bone| {
                let state = match bone {
                    _ if bone >= width => Unknown,
                    _ if mask & (1 << bone) != 0 => Visible,
                    _ => Occluded,
                };
                (bone, state)
            });
            assert_eq!(bones_seen(&frame, 0), wanted, "{ty} 0x{mask:x}");
            assert_eq!(bound(&frame), [(false, true)], "{ty} 0x{mask:x}");
            // A bone without a bit is not a failed read.
            assert_eq!(frame.errors, []);
            let size = width as usize / 8;
            let reads = root.reads();
            let masks = reads.iter().filter(|r| **r == (entity(0) + 0x10, size));
            assert_eq!(masks.count(), 1, "{ty}");
        }
    }
}

#[test]
fn a_bone_array_has_a_byte_for_each_bone() {
    use Visibility::{Occluded, Visible};
    let links = [(0, 31), (32, 63), (64, 100)];
    let bytes = [(0, 1), (31, 0), (32, 0x80), (63, 0), (64, 0xFF), (100, 0)];
    let array = BASE + 0xC00;
    for (role, pointed) in [
        (components(&[0x18], "ptr"), true),
        (ready(Location::Offset { offset: 0x18 }, Some("ptr")), true),
        (components(&[0x8, 0x38], "ptr"), true),
        // The pointer to the array is the last component.
        (components(&[0x18, 0], "inline"), true),
        (
            ready(Location::Offset { offset: 0xA00 }, Some("inline")),
            false,
        ),
        (components(&[0xA00], "inline"), false),
        (components(&[0x8, 0x9C0], "inline"), false),
    ] {
        let at = role.at.clone();
        let mut root = boned(SHOWN, &[&[SHOWN]]);
        root.data.resize(0x1000, 0);
        if pointed {
            put(&mut root, entity(0) + 0x18, &array.to_le_bytes());
            put(&mut root, entity(0) + 0x78, &array.to_le_bytes());
        }
        for (bone, byte) in bytes {
            put(&mut root, array + bone, &[byte]);
        }
        let visual = visual_bones_seen(role, &links);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.errors, [], "{at}");
        assert_eq!(bound(&frame), [(false, true)], "{at}");
        assert_eq!(
            bones_seen(&frame, 0),
            [
                (0, Visible),
                (31, Occluded),
                (32, Visible),
                (63, Occluded),
                (64, Visible),
                (100, Occluded),
            ],
            "{at}"
        );
        for (bone, _) in bytes {
            assert!(root.reads().contains(&(array + bone, 1)), "{at} {bone}");
        }
    }
}

#[test]
fn a_recipe_without_bone_visibility_shows_every_bone() {
    let links = [(0, 1), (1, 64)];
    let missing = visual_bones(components(&[0x20], "ptr"), &links, None);
    let absent = visual_bones_seen(ready(Location::Absent, None), &links);
    let mut read = Vec::new();
    for visual in [missing, absent] {
        let mut root = boned(SHOWN, &[&[SHOWN; 2]]);
        // Also a bone that cannot be read, and in an entity that is occluded.
        put(&mut root, entity(0) + 0x20, &0x9000u64.to_le_bytes());
        let mut visual = visual;
        visual.roles.push(named("visibility", flag("u8")));
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(seen(&frame), [Visibility::Occluded]);
        assert_eq!(bound(&frame), [(true, false)]);
        let wanted = [0, 1, 64].map(|bone| (bone, Visibility::Visible));
        assert_eq!(bones_seen(&frame, 0), wanted);
        assert!(frame.errors.iter().all(|e| e.role == "skeleton_root"));
        read.push(root.reads());
    }
    assert_eq!(read[0], read[1]);
}

#[test]
fn the_visibility_of_bones_is_read_only_for_an_entity_with_bones() {
    let mut root = boned(SHOWN, &[&[SHOWN; 2][..]; 3]);
    // The first entity has no skeleton, and that of the second is not found.
    put(&mut root, entity(0) + 0x70, &[0; 8]);
    put(&mut root, entity(1) + 0x18, &[0; 8]);
    for (skeleton, index) in [
        (components(&[0x8, 0x30], "ptr"), 0),
        (components(&[0x18, 0x30], "ptr"), 1),
    ] {
        let mut visual = visual_bones(skeleton, &[(0, 1)], None);
        visual.roles.push(named("bone_visibility", flag("u32")));
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        assert_eq!(frame.entities[index].bones, []);
        assert!(!root.reads().contains(&(entity(index as u64) + 0x10, 4)));
        root.reads.lock().unwrap().clear();
    }
}

#[test]
fn an_unreadable_bone_visibility_is_unknown_and_changes_no_bone() {
    use Visibility::{Occluded, Unknown, Visible};
    let role = "bone_visibility";
    let links = [(0, 1), (1, 40)];
    let plain = visual_bones(components(&[0x20], "ptr"), &links, None);
    let mut root = boned(SHOWN, &[&[SHOWN, FARTHER][..]; 4]);
    root.data.resize(0x1000, 0);
    let end = BASE + root.data.len() as u64;
    // The array of the first entity ends after its second byte. The second has none, that of the
    // third is not in memory, and that of the last is whole.
    put(&mut root, end - 2, &[1, 0]);
    put(&mut root, entity(0) + 0x18, &(end - 2).to_le_bytes());
    put(&mut root, entity(2) + 0x18, &0x9000u64.to_le_bytes());
    put(&mut root, entity(3) + 0x18, &BASE.to_le_bytes());
    let without = evaluate_scene(&root, &plain, 800, 400, 10).unwrap();
    assert_eq!(without.errors, []);

    let visual = visual_bones_seen(components(&[0x18], "ptr"), &links);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    let states = |index| {
        bones_seen(&frame, index)
            .into_iter()
            .map(|(_, state)| state)
    };
    assert!(states(0).eq([Visible, Occluded, Unknown]));
    assert!(states(1).eq([Unknown; 3]));
    assert!(states(2).eq([Unknown; 3]));
    // Every byte of the first memory is its own offset.
    assert!(states(3).eq([Occluded, Visible, Visible]));
    let short = bone_errors(&frame)[0];
    assert_eq!((short.0, short.1, short.2), (entity(0), role, Some(40)));
    assert_eq!(
        bone_errors(&frame)[1..],
        [
            (entity(1), role, None, "PointerUnreadable"),
            (entity(2), role, Some(0), "ReadFailed"),
            (entity(2), role, Some(1), "ReadFailed"),
            (entity(2), role, Some(40), "ReadFailed"),
        ]
    );
    assert_eq!(all_bones_seen(&frame), without.entities);
    let value = serde_json::to_value(&frame).unwrap();
    assert_eq!(value["entities"][0]["visibility_bound"], false);
    assert_eq!(value["entities"][0]["bone_visibility_bound"], true);
    let bones = &value["entities"][0]["bones"];
    assert_eq!(bones[0]["visibility"], "visible");
    assert_eq!(bones[1]["visibility"], "occluded");
    assert_eq!(bones[2]["visibility"], "unknown");
    assert_eq!(value["errors"][0]["role"], role);
    assert_eq!(value["errors"][0]["status"], "read_failed");

    // A mask, or an array in place, behind a component that is null is one error of all bones.
    for ty in ["u32", "u64", "inline", "ptr"] {
        let visual = visual_bones_seen(components(&[0x18, 0x10], ty), &links);
        let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
        let errors: Vec<_> = bone_errors(&frame)
            .into_iter()
            .filter(|error| error.0 == entity(1))
            .collect();
        assert_eq!(errors, [(entity(1), role, None, "PointerUnreadable")]);
        assert_eq!(all_bones_seen(&frame), without.entities);
    }
}

#[test]
fn a_bone_and_its_visibility_fail_on_their_own() {
    let mut root = boned(SHOWN, &[&[SHOWN]]);
    put(&mut root, entity(0) + 0x20, &0x9000u64.to_le_bytes());
    put(&mut root, entity(0) + 0x10, &[0b10, 0, 0, 0]);
    let visual = visual_bones_seen(flag("u32"), &[(0, 1)]);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    // The bones have no position, but the mask still says what it does.
    let wanted = [(0, Visibility::Occluded), (1, Visibility::Visible)];
    assert_eq!(bones_seen(&frame, 0), wanted);
    let failed = |bone, role| (entity(0), role, Some(bone), "ReadFailed");
    let bones = [failed(0, "skeleton_root"), failed(1, "skeleton_root")];
    assert_eq!(bone_errors(&frame), bones);

    let visual = visual_bones_seen(components(&[0x20], "ptr"), &[(0, 1)]);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    assert_eq!(
        bone_errors(&frame),
        [
            failed(0, "skeleton_root"),
            failed(0, "bone_visibility"),
            failed(1, "skeleton_root"),
            failed(1, "bone_visibility"),
        ]
    );
}

#[test]
fn a_bone_visibility_past_the_end_of_the_address_space_is_an_error() {
    let mut root = boned(SHOWN, &[&[SHOWN]]);
    put(&mut root, entity(0) + 0x18, &u64::MAX.to_le_bytes());
    let visual = visual_bones_seen(components(&[0x18], "ptr"), &[(0, 1)]);
    let frame = evaluate_scene(&root, &visual, 800, 400, 10).unwrap();
    let failed = |bone, code| (entity(0), "bone_visibility", Some(bone), code);
    assert_eq!(
        bone_errors(&frame),
        [failed(0, "ReadFailed"), failed(1, "InvalidArgument")]
    );
}

#[test]
fn a_bone_visibility_of_the_wrong_type_stops_a_scene_before_a_read() {
    // The recipe is wrong whether or not there is an entity right now.
    for root in [boned(SHOWN, &[&[SHOWN]]), boned(SHOWN, &[])] {
        let mut roles: Vec<_> = [
            "bool", "u8", "i8", "u16", "i16", "f32", "f64", "f32[3]", "cstr", "bytes",
        ]
        .map(flag)
        .into();
        roles.push(ready(Location::Offset { offset: 0x10 }, None));
        for role in roles {
            let visual = visual_bones_seen(role, &[(0, 1)]);
            let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
            assert_eq!(err.code, "Unsupported", "{}", err.message);
            assert!(err.message.contains("bone_visibility"), "{}", err.message);
        }
        assert_eq!(root.reads(), []);
    }
    // So is one that is not in an entity.
    let root = boned(SHOWN, &[&[SHOWN]]);
    for ty in ["u32", "ptr", "inline"] {
        let visual = visual_bones_seen(global(0x20, ty), &[(0, 1)]);
        let err = evaluate_scene(&root, &visual, 800, 400, 10).unwrap_err();
        assert_eq!(err.code, "Unsupported", "{ty}");
    }
}

#[test]
fn frames_are_classified_with_the_visibility_of_their_bones() {
    let links = [(0, 1)];
    let array = visual_bones_seen(components(&[0x18], "ptr"), &links);
    let mask = visual_bones_seen(components(&[0x18, 0], "u32"), &links);
    let wide = visual_bones_seen(components(&[0x18, 0], "u32"), &[(0, 40)]);
    // The flags are at the end of memory, if there are any.
    let at = |world, flags: Option<[u8; 4]>| {
        let mut root = boned(world, &[&[SHOWN; 2]]);
        let end = BASE + root.data.len() as u64;
        if let Some(flags) = flags {
            put(&mut root, end - 4, &flags);
            put(&mut root, entity(0) + 0x18, &(end - 4).to_le_bytes());
        }
        root
    };
    let (on, off) = (Some([1; 4]), Some([0; 4]));
    for (name, steps, wanted) in [
        ("seen", [(SHOWN, on), (FARTHER, on)], "NoFailure"),
        ("occluded", [(SHOWN, off), (FARTHER, off)], "NoFailure"),
        (
            "only the flags change",
            [(SHOWN, on), (SHOWN, off)],
            "NoFailure",
        ),
        (
            "nothing changes",
            [(SHOWN, on), (SHOWN, on)],
            "StaleTransform",
        ),
        (
            "nothing changes and the flags fail",
            [(SHOWN, None), (SHOWN, None)],
            "StaleTransform",
        ),
        (
            "never known",
            [(SHOWN, None), (FARTHER, None)],
            "PooledEntity",
        ),
        ("known later", [(SHOWN, None), (FARTHER, on)], "Tearing"),
        ("known once", [(SHOWN, off), (FARTHER, None)], "Tearing"),
    ] {
        for visual in [&array, &mask] {
            let roots = steps.map(|(world, flags)| at(world, flags));
            let found = frames_of(visual, &roots);
            assert_eq!(classify_scene(&found).code(), wanted, "{name}");
        }
    }
    // A bone without a bit is unknown in every frame, but nothing is wrong with the entity.
    let found = frames_of(&wide, &[at(SHOWN, on), at(FARTHER, on)]);
    assert_eq!(bones_seen(&found[0], 0)[1], (40, Visibility::Unknown));
    assert_eq!(classify_scene(&found), SceneFailure::NoFailure);

    // An array that is short for the second bone, for both, or not at all.
    let short = |world, bytes: u64| {
        let mut root = at(world, None);
        let end = BASE + root.data.len() as u64;
        put(&mut root, entity(0) + 0x18, &(end - bytes).to_le_bytes());
        root
    };
    for (bytes, wanted) in [
        ([1, 1], "PooledEntity"),
        ([0, 0], "PooledEntity"),
        ([1, 2], "Tearing"),
        ([1, 0], "Tearing"),
    ] {
        let roots = [short(SHOWN, bytes[0]), short(FARTHER, bytes[1])];
        let found = frames_of(&array, &roots);
        assert_eq!(classify_scene(&found).code(), wanted, "{bytes:?}");
    }
}
