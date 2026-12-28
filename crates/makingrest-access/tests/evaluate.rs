//! Fixed-size visual roles read from made-up memory.

use makingrest_access::evaluate::evaluate_entity_role;
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo, evaluate_role};
use makingrest_bindb::visual::{Location, ReadyRole};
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
