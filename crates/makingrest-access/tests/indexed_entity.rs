//! What is refused before anything is read.

use makingrest_access::{
    IndexedLayout, MemoryAccess, ModuleInfo, Region, RootInfo, resolve_indexed,
};
use makingrest_wbcore::WbResult;
use serde_json::{Value, json};

/// A root that only tells its kind and where its module is.
struct Unread {
    kind: &'static str,
    base: u64,
}

impl MemoryAccess for Unread {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: self.kind.into(),
            pid: Some(1234),
            writable: false,
            detail: None,
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        unreachable!("no regions are needed")
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: "game.exe".into(),
            path: "game.exe".into(),
            base: self.base,
            size: 0x1000,
        }])
    }

    fn read(&self, _: u64, _: usize) -> WbResult<Vec<u8>> {
        unreachable!("nothing is read")
    }

    fn write(&self, _: u64, _: &[u8]) -> WbResult<()> {
        unreachable!("nothing is written")
    }
}

fn layout(changes: &[(&str, Value)]) -> String {
    let mut layout = json!({
        "array_rva": "0x100",
        "module": "game.exe",
        "stride": 32,
        "max_entities": 4,
        "serial_offset": 8,
        "value_offset": "0x10",
        "value_len": 16,
    });
    for (field, value) in changes {
        layout[*field] = value.clone();
    }
    layout.to_string()
}

#[test]
fn a_wrong_layout_is_refused() {
    assert!(IndexedLayout::parse(&layout(&[])).is_ok());
    for (field, value) in [
        ("module", json!(" ")),
        ("stride", json!(0)),
        ("max_entities", json!(0)),
        ("max_entities", json!(1u64 << 32)),
        ("serial_offset", json!(29)),
        ("serial_offset", json!("0xffffffffffffffff")),
        ("value_offset", json!(17)),
        ("value_offset", json!("0xffffffffffffffff")),
        ("value_len", json!(0)),
        ("value_len", json!((1 << 20) + 1)),
        ("class", json!("Player")),
    ] {
        let error = IndexedLayout::parse(&layout(&[(field, value)])).unwrap_err();
        assert_eq!(error.code, "IndexedLayoutInvalid", "{field}");
    }
}

#[test]
fn an_impossible_entity_or_address_is_refused() {
    let root = |base| Unread {
        kind: "process",
        base,
    };
    let (low, high) = (root(0x1_0000), root(u64::MAX - 0x110));
    for (changes, root, index, serial) in [
        (vec![], &low, 4, 7),
        (vec![], &low, 0, 0),
        // The product, the sum with the RVA, and that with the module.
        (vec![("stride", json!(1u64 << 63))], &low, 2, 7),
        (vec![("array_rva", json!(u64::MAX - 40))], &low, 1, 7),
        (vec![], &high, 0, 7),
    ] {
        let layout = IndexedLayout::parse(&layout(&changes)).unwrap();
        let error = resolve_indexed(root, &layout, index, serial).unwrap_err();
        assert_eq!(error.code, "InvalidArgument", "{changes:?}");
    }
}

#[test]
fn a_minidump_is_unsupported() {
    let root = Unread {
        kind: "minidump",
        base: 0x1_0000,
    };
    let layout = IndexedLayout::parse(&layout(&[])).unwrap();
    let error = resolve_indexed(&root, &layout, 0, 7).unwrap_err();
    assert_eq!(error.code, "IndexedMinidumpUnsupported");
}
