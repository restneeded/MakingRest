#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::inspect_managed_object;
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use unity_memory::*;

impl MemoryAccess for UnityMemory {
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

const INT: u32 = 0x08 << 16;
const CLASS: u32 = 0x12 << 16;
const STATIC: u32 = 0x10;
const LITERAL: u32 = 0x50;

fn hex(address: u64) -> String {
    format!("0x{address:x}")
}

fn names(report: &Value) -> Vec<&str> {
    let fields = report["fields"].as_array().unwrap();
    fields
        .iter()
        .map(|field| field["name"].as_str().unwrap_or("?"))
        .collect()
}

/// An object of a class with these fields, and the class.
fn object(fields: &[(&str, i32, u32, u64)]) -> (UnityMemory, u64, u64) {
    let mut memory = UnityMemory::new();
    let class = memory.class("Game", "Unit", 0);
    memory.fields(class, fields);
    let object = memory.instance(class);
    (memory, object, class)
}

#[test]
fn inherited_fields_come_base_first_with_their_declaring_class() {
    let mut memory = UnityMemory::new();
    let system = memory.class("System", "Object", 0);
    let engine = memory.class("UnityEngine", "Object", system);
    let base = memory.class("", "BaseUnit", engine);
    let derived = memory.class("Game", "\u{e000}\u{200b}a", base);
    let long = "o".repeat(200);
    memory.fields(engine, &[("m_CachedPtr", 0x10, 0x18 << 16, 0)]);
    memory.fields(base, &[("health", 0x20, INT, 7), (&long, 0x18, CLASS, 9)]);
    memory.fields(derived, &[("health", 0x28, INT, 7), ("ࠀࠁ", 0x2c, INT, 7)]);
    let object = memory.instance(derived);
    let report = inspect_managed_object(&memory, object);

    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["object"], hex(object));
    assert_eq!(report["class"], hex(derived));
    assert_eq!(
        report["type"],
        json!({"name": "\u{e000}\u{200b}a", "namespace": "Game"})
    );
    assert_eq!(
        names(&report),
        ["m_CachedPtr", "health", &long, "health", "ࠀࠁ"]
    );
    assert_eq!(report["field_count"], 5);
    assert_eq!(report["field_errors"], 0);
    let fields = &report["fields"];
    assert_eq!(
        fields[0]["declaring_class"],
        json!({"name": "Object", "namespace": "UnityEngine", "class": hex(engine)})
    );
    // The global namespace is left out.
    assert_eq!(
        fields[1]["declaring_class"],
        json!({"name": "BaseUnit", "class": hex(base)})
    );
    assert_eq!(fields[3]["declaring_class"]["class"], hex(derived));
    assert_eq!(fields[1]["offset"], 0x20);
    assert_eq!(fields[3]["offset"], 0x28);
    assert_eq!(fields[4]["index"], 1);
    let classes = report["classes"].as_array().unwrap();
    let counts: Vec<_> = classes
        .iter()
        .map(|class| (class["class"].clone(), class["declared"].clone()))
        .collect();
    assert_eq!(
        counts,
        [(system, 0), (engine, 1), (base, 2), (derived, 2)]
            .map(|(class, count)| (json!(hex(class)), json!(count)))
    );
}

#[test]
fn offsets_and_attributes_settle_where_a_field_is() {
    let (memory, object, _) = object(&[
        ("instance", 0x10, INT, 0),
        ("shared", 0, INT | STATIC, 0),
        ("shared_far", 0x40, INT | STATIC, 0),
        ("per_thread", -1, INT | STATIC, 0),
        ("constant", 0, INT | LITERAL, 0),
        ("header", 8, INT, 0),
        ("odd", -2, INT | STATIC, 0),
    ]);
    let report = inspect_managed_object(&memory, object);
    let found: Vec<_> = report["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["placement"].as_str())
        .collect();
    assert_eq!(
        found,
        [
            Some("instance"),
            Some("static"),
            Some("static"),
            Some("thread_static"),
            Some("literal"),
            None,
            None
        ]
    );
    assert_eq!(report["fields"][3]["offset"], -1);
    assert_eq!(report["fields"][3]["raw_offset"], "0xffffffff");
    assert_eq!(report["fields"][6]["raw_offset"], "0xfffffffe");
    assert!(report["fields"][0].get("raw_offset").is_none());
}

#[test]
fn types_keep_their_raw_bits_and_only_claim_what_those_settle() {
    const OLD_BYREF: u32 = 0x40 << 24;
    const NEW_BYREF: u32 = 0x20 << 24;
    const VALUE: u32 = 0x80 << 24;
    let (memory, object, _) = object(&[
        ("old_int", 0x10, INT, 3),
        ("new_int", 0x10, INT | VALUE, 3),
        ("old_ref", 0x10, INT | OLD_BYREF, 3),
        ("new_ref", 0x10, INT | VALUE | NEW_BYREF, 3),
        ("class", 0x10, CLASS, 0x1234),
        ("unclear_ref", 0x10, CLASS | OLD_BYREF, 0x1234),
        ("parameter", 0x10, 0x13 << 16, 1),
        ("unknown", 0x10, 0x77 << 16, 1),
    ]);
    let report = inspect_managed_object(&memory, object);
    let flags: Vec<_> = report["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| {
            let ty = &field["type"];
            (ty["byref"].as_bool(), ty["value_type"].as_bool())
        })
        .collect();
    let (yes, no) = (Some(true), Some(false));
    assert_eq!(
        flags,
        [
            (no, yes),
            (no, yes),
            (yes, yes),
            (yes, yes),
            (no, no),
            (None, no),
            (no, None),
            (no, None)
        ]
    );
    assert_eq!(
        report["fields"][4]["type"],
        json!({
            "code": "0x12", "kind": "class", "data": "0x1234", "bits": "0x00120000",
            "byref": false, "value_type": false,
        })
    );
    let unknown = &report["fields"][7]["type"];
    assert_eq!(unknown["code"], "0x77");
    assert!(unknown.get("kind").is_none(), "{unknown}");
}

#[test]
fn generic_instances_and_arrays_show_what_their_data_points_to() {
    const GENERIC: u32 = 0x15 << 16;
    let mut memory = UnityMemory::new();
    let list = memory.class("System.Collections.Generic", "List`1", 0);
    let [made, unmade, wrong] = [0, 1, 2].map(|_| memory.allocate(0x20));
    memory.pointer(made + 0x18, list);
    memory.pointer(wrong + 0x18, list);
    memory.pointer(list + 0x60, made);
    let element = memory.managed_type(INT, 3);
    let class = memory.class("", "Unit", 0);
    memory.fields(
        class,
        &[
            ("made", 0x10, GENERIC, made),
            ("unmade", 0x18, GENERIC, unmade),
            ("wrong", 0x20, GENERIC, wrong),
            ("array", 0x28, 0x1d << 16, element),
            ("lost", 0x30, 0x1d << 16, 0),
        ],
    );
    let object = memory.instance(class);
    let report = inspect_managed_object(&memory, object);
    let ty = |index: usize| &report["fields"][index]["type"];
    assert_eq!(
        ty(0)["class"],
        json!({
            "name": "List`1", "namespace": "System.Collections.Generic", "class": hex(list),
        })
    );
    assert!(ty(1).get("class").is_none() && ty(1).get("class_error").is_none());
    assert_eq!(ty(2)["class_error"]["stage"], "managed_field_generic_class");
    assert_eq!(ty(3)["element"]["kind"], "i4");
    assert_eq!(ty(3)["element"]["address"], hex(element));
    assert_eq!(
        ty(4)["element_error"]["stage"],
        "managed_field_element_type"
    );
    assert_eq!(report["ok"], true);
    assert_eq!(report["field_errors"], 2);
}

#[test]
fn a_bad_name_or_type_is_an_error_of_its_field_only() {
    let (mut memory, object, class) = object(&[
        ("null_name", 0x10, INT, 0),
        ("", 0x14, INT, 0),
        ("bad\u{1}", 0x18, INT, 0),
        ("null_type", 0x1c, INT, 0),
        ("far_type", 0x20, INT, 0),
        ("good", 0x24, INT, 0),
    ]);
    let array = memory.field_array(class);
    memory.pointer(array, 0);
    memory.pointer(array + 3 * 0x28 + 8, 0);
    memory.pointer(array + 4 * 0x28 + 8, 0x7000_0000_0000);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(
        names(&report),
        ["?", "?", "?", "null_type", "far_type", "good"]
    );
    assert_eq!(report["field_errors"], 5);
    let fields = &report["fields"];
    for index in 0..3 {
        let error = &fields[index]["name_error"];
        assert_eq!(error["stage"], "managed_field_name", "{error}");
        assert_eq!(fields[index]["type"]["kind"], "i4");
    }
    let codes = [3, 4].map(|index| fields[index]["type_error"]["error"]["code"].clone());
    assert_eq!(codes, ["InvalidManagedClass", "ReadFailed"]);
    assert!(fields[3].get("placement").is_none());
    assert_eq!(fields[3]["offset"], 0x1c);
}

#[test]
fn a_wrong_declaring_class_or_array_keeps_the_fields_before_it() {
    let mut memory = UnityMemory::new();
    let base = memory.class("", "Base", 0);
    let derived = memory.class("", "Derived", base);
    memory.fields(
        base,
        &[
            ("a", 0x10, INT, 0),
            ("b", 0x14, INT, 0),
            ("c", 0x18, INT, 0),
        ],
    );
    memory.fields(derived, &[("d", 0x1c, INT, 0)]);
    let object = memory.instance(derived);
    let array = memory.field_array(base);
    memory.pointer(array + 0x28 + 0x10, derived);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["ok"], false);
    assert_eq!(names(&report), ["a", "d"]);
    let error = &report["classes"][0]["fields_error"];
    assert_eq!(error["stage"], "managed_field_class");
    assert_eq!(error["index"], 1);
    assert_eq!(report["classes"][0]["returned"], 1);
    assert!(report["classes"][1].get("fields_error").is_none());

    for (pointer, code) in [
        (0, "InvalidManagedClass"),
        (array + 4, "InvalidManagedClass"),
        (0x7000_0000_0000, "ReadFailed"),
    ] {
        memory.pointer(base + 0x80, pointer);
        let report = inspect_managed_object(&memory, object);
        assert_eq!(names(&report), ["d"]);
        let error = &report["classes"][0]["fields_error"];
        assert_eq!(error["stage"], "managed_fields");
        assert_eq!(error["error"]["code"], code, "{error}");
    }

    // An array that the end of its memory cuts off keeps its whole fields.
    let end = memory.allocate(0x40);
    let whole = memory.0[(array - BASE) as usize..][..0x28].to_vec();
    memory.put(end, &whole);
    memory.pointer(base + 0x80, end);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["classes"][0]["returned"], 1, "{report}");
    assert_eq!(report["ok"], false);
}

#[test]
fn an_object_without_a_class_has_no_fields() {
    let (mut memory, object, class) = object(&[("a", 0x10, INT, 0)]);
    for (address, value, stage) in [
        (class + 0x10, 0, "managed_type_name"),
        (object, 0, "managed_class"),
        (object, class + 4, "managed_class"),
    ] {
        memory.pointer(address, value);
        let report = inspect_managed_object(&memory, object);
        assert_eq!(report["ok"], false);
        assert_eq!(report["type_error"]["stage"], stage, "{report}");
        assert_eq!(report["fields"], json!([]));
        assert!(report.get("type").is_none());
    }
    let report = inspect_managed_object(&memory, UNREADABLE);
    assert_eq!(report["type_error"]["error"]["code"], "ReadFailed");
}

#[test]
fn at_most_eight_parents_are_followed() {
    for parents in [8, 9] {
        let mut memory = UnityMemory::new();
        let mut class = 0;
        for index in (0..=parents).rev() {
            class = memory.class("", &format!("C{index}"), class);
            memory.fields(class, &[(&format!("f{index}"), 0x10, INT, 0)]);
        }
        let object = memory.instance(class);
        let report = inspect_managed_object(&memory, object);
        assert_eq!(report["ok"], true);
        assert_eq!(
            names(&report),
            ["f8", "f7", "f6", "f5", "f4", "f3", "f2", "f1", "f0"]
        );
        let truncated = report.get("parents_truncated");
        assert_eq!(truncated.is_some(), parents == 9, "{report}");
    }
}

#[test]
fn a_broken_parent_keeps_the_classes_below_it() {
    let (mut memory, object, class) = object(&[("a", 0x10, INT, 0)]);
    let nameless = memory.allocate(0x140);
    for (parent, stage) in [
        (class, "managed_parent"),
        (class + 4, "managed_parent"),
        (nameless, "managed_type_name"),
    ] {
        memory.pointer(class + 0x58, parent);
        let report = inspect_managed_object(&memory, object);
        assert_eq!(report["ok"], false);
        assert_eq!(report["parents_error"]["stage"], stage, "{report}");
        assert_eq!(names(&report), ["a"]);
    }
}

#[test]
fn at_most_512_fields_are_returned() {
    let mut memory = UnityMemory::new();
    let base = memory.class("", "Base", 0);
    let derived = memory.class("", "Derived", base);
    memory.fields(base, &[("b", 0x10, INT, 0); 500]);
    memory.fields(derived, &[("d", 0x10, INT, 0); 12]);
    let object = memory.instance(derived);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["field_count"], 512);
    assert!(report.get("fields_truncated").is_none());

    memory.fields(derived, &[("d", 0x10, INT, 0); 13]);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["ok"], true);
    assert_eq!(report["field_count"], 512);
    assert_eq!(report["fields_truncated"], true);
    assert_eq!(report["classes"][1]["declared"], 13);
    assert_eq!(report["classes"][1]["returned"], 12);

    // No class has this many, so the count is wrong and nothing of the array is believed.
    memory.fields(base, &[("b", 0x10, INT, 0); 513]);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["ok"], false);
    assert_eq!(report["field_count"], 13);
    let error = &report["classes"][0]["fields_error"];
    assert_eq!(error["stage"], "managed_field_count", "{error}");
}
