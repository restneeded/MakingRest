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
        let module = self.game_assembly().map(|(base, size)| ModuleInfo {
            name: "GameAssembly.dll".into(),
            base,
            size,
            path: "C:\\game\\GameAssembly.dll".into(),
        });
        Ok(module.into_iter().collect())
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

const VALUE_TYPE: u32 = 0x80 << 24;
const STRING: u32 = 0x0e << 16;
const OBJECT_TYPE: u32 = 0x1c << 16;
const SZARRAY: u32 = 0x1d << 16;
const GENERIC: u32 = 0x15 << 16;

/// The report on an object with one field of this type at 0x18, which holds these bytes.
fn one_value(code: u32, bytes: &[u8]) -> Value {
    let (mut memory, object, _) = object(&[("a", 0x18, code, 0)]);
    memory.put(object + 0x18, bytes);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["values"]["decoded"], 1, "{report}");
    report["fields"][0]["value"].clone()
}

/// An `Il2CppString` with this length and these code units.
fn string(memory: &mut UnityMemory, length: i32, units: &[u16]) -> u64 {
    let string = memory.allocate(0x14 + units.len() * 2);
    memory.put(string + 0x10, &length.to_le_bytes());
    let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    memory.put(string + 0x14, &bytes);
    string
}

/// The one field of an object that refers to a string with this length and these code units.
fn string_field(length: i32, units: &[u16]) -> Value {
    let (mut memory, object, _) = object(&[("a", 0x18, STRING, 0)]);
    let string = string(&mut memory, length, units);
    memory.pointer(object + 0x18, string);
    inspect_managed_object(&memory, object)["fields"][0].clone()
}

#[test]
fn primitives_decode_at_their_boundaries() {
    macro_rules! check {
        ($($code:literal: $ty:ty),*) => {$(
            for value in [<$ty>::MIN, 0 as $ty, 1 as $ty, <$ty>::MAX] {
                // The newer type layout has a bit for value types, the older one does not.
                for flags in [0, VALUE_TYPE] {
                    let found = one_value($code << 16 | flags, &value.to_le_bytes());
                    assert_eq!(found, json!(value), "{:#x}", $code);
                }
            }
        )*};
    }
    check!(
        0x04: i8, 0x05: u8, 0x06: i16, 0x07: u16, 0x08: i32, 0x09: u32, 0x0a: i64, 0x0b: u64,
        0x18: i64, 0x19: u64
    );
    for value in [f32::MIN, -0.5, 0.0, f32::MIN_POSITIVE, f32::MAX] {
        let found = one_value(0x0c << 16, &value.to_le_bytes());
        assert_eq!(found, json!(f64::from(value)));
    }
    for value in [f64::MIN, -0.5, 0.0, f64::MIN_POSITIVE, f64::MAX] {
        assert_eq!(one_value(0x0d << 16, &value.to_le_bytes()), json!(value));
    }
    // JSON has no such numbers, and null would look like a null reference.
    assert_eq!(one_value(0x0c << 16, &f32::NAN.to_le_bytes()), "NaN");
    let infinite = f64::NEG_INFINITY.to_le_bytes();
    assert_eq!(one_value(0x0d << 16, &infinite), "-inf");
}

#[test]
fn a_field_is_read_at_its_own_width() {
    let (mut memory, object, _) = object(&[
        ("byte", 0x18, 0x05 << 16, 0),
        ("short", 0x1a, 0x07 << 16, 0),
        ("int", 0x1c, INT, 0),
    ]);
    memory.put(object + 0x18, &[1, 0xff, 2, 0, 3, 0, 0, 0, 0xff]);
    let report = inspect_managed_object(&memory, object);
    let values = [0, 1, 2].map(|index| report["fields"][index]["value"].clone());
    assert_eq!(values, [1, 2, 3]);
}

#[test]
fn booleans_and_characters_decode() {
    for (byte, value) in [(0, false), (1, true), (2, true)] {
        assert_eq!(one_value(0x02 << 16, &[byte]), value);
    }
    for (unit, text) in [
        (0u16, "\0"),
        (0x41, "A"),
        (0x20ac, "€"),
        (0xffff, "\u{ffff}"),
    ] {
        assert_eq!(
            one_value(0x03 << 16, &unit.to_le_bytes()),
            json!({"code_unit": unit, "text": text})
        );
    }
    for unit in [0xd800u16, 0xdfff] {
        assert_eq!(
            one_value(0x03 << 16, &unit.to_le_bytes()),
            json!({"code_unit": unit})
        );
    }
}

#[test]
fn strings_keep_valid_unicode_and_null_is_explicit() {
    let null = one_value(STRING, &[0; 8]);
    assert_eq!(null, Value::Null);

    for text in ["", "Unit", "Ünï €", "a\0b\n", "😀𝄞", "\u{fffd}"] {
        let units: Vec<u16> = text.encode_utf16().collect();
        let field = string_field(units.len() as i32, &units);
        let value = &field["value"];
        assert_eq!(value["text"], text, "{field}");
        assert_eq!(value["length"], units.len());
        assert_eq!(value["returned"], units.len());
        assert_eq!(value["truncated"], false);
        assert!(value.get("unpaired_surrogates").is_none(), "{field}");
    }
    let field = string_field(5, &[0xd83d, 0x41, 0xde00, 0xd83d, 0xde00]);
    assert_eq!(field["value"]["text"], "\u{fffd}A\u{fffd}😀");
    assert_eq!(field["value"]["unpaired_surrogates"], 2);
}

#[test]
fn strings_are_cut_at_1024_code_units() {
    for (length, returned) in [(1023, 1023), (1024, 1024), (1025, 1024), (3000, 1024)] {
        let value = string_field(length, &vec![0x61; length as usize])["value"].clone();
        assert_eq!(value["length"], length);
        assert_eq!(value["returned"], returned);
        assert_eq!(value["truncated"], length > 1024);
        assert_eq!(value["text"].as_str().unwrap().len(), returned);
    }
    // The cut does not split a pair, but a surrogate that ends the string stays unpaired.
    let mut units = vec![0x61; 1023];
    units.extend([0xd83d, 0xde00]);
    let value = string_field(1025, &units)["value"].clone();
    assert_eq!(value["returned"], 1023);
    assert_eq!(value["truncated"], true);
    assert!(value.get("unpaired_surrogates").is_none());
    let value = string_field(1024, &units[..1024])["value"].clone();
    assert_eq!(value["returned"], 1024);
    assert_eq!(value["unpaired_surrogates"], 1);
}

#[test]
fn a_string_with_an_impossible_length_or_address_is_an_error() {
    const LONGEST: i32 = (i32::MAX - 0x16) / 2;
    for length in [-1, i32::MIN, LONGEST + 1, i32::MAX] {
        let field = string_field(length, &[0x61; 8]);
        let error = &field["value_error"];
        assert_eq!(error["stage"], "managed_string_length", "{field}");
        assert_eq!(error["error"]["code"], "InvalidManagedString");
        assert!(field.get("value").is_none());
    }
    let value = string_field(LONGEST, &[0x61; 1024])["value"].clone();
    assert_eq!(value["length"], LONGEST);
    assert_eq!(value["truncated"], true);

    let (mut memory, object, _) = object(&[("a", 0x18, STRING, 0)]);
    for (pointer, stage, code) in [
        (8, "managed_string", "InvalidManagedString"),
        (object + 4, "managed_string", "InvalidManagedString"),
        (0x7000_0000_0000, "managed_string_length", "ReadFailed"),
    ] {
        memory.pointer(object + 0x18, pointer);
        let report = inspect_managed_object(&memory, object);
        let error = &report["fields"][0]["value_error"];
        assert_eq!(error["stage"], stage, "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
    }
}

/// Fails every read that crosses a page, as a provider that does not return a part may.
struct Paged(UnityMemory);

impl MemoryAccess for Paged {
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
        if address / 0x1000 != (address + len as u64 - 1) / 0x1000 {
            return Err(TypedFailure::read_failed(address, len, "crosses a page"));
        }
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

#[test]
fn strings_are_read_page_by_page() {
    let (mut memory, object, _) = object(&[("a", 0x18, STRING, 0)]);
    let start = memory.allocate(0x2000).next_multiple_of(0x1000) + 0x1000 - 0x20;
    memory.put(start + 0x10, &10i32.to_le_bytes());
    for index in 0..10 {
        memory.put(start + 0x14 + index * 2, &[0x61 + index as u8, 0]);
    }
    memory.pointer(object + 0x18, start);
    let mut memory = Paged(memory);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(
        report["fields"][0]["value"]["text"], "abcdefghij",
        "{report}"
    );

    // Without its second page, the string is not passed off as a shorter one.
    memory.0.0.truncate((start + 0x20 - BASE) as usize);
    let report = inspect_managed_object(&memory, object);
    let field = &report["fields"][0];
    assert_eq!(field["value_error"]["stage"], "managed_string_chars");
    assert_eq!(field["value_error"]["length"], 10);
    assert!(field.get("value").is_none(), "{field}");
}

#[test]
fn references_name_their_concrete_class_only() {
    let mut memory = UnityMemory::new();
    let obfuscated = memory.class("Game", "\u{e000}\u{200b}a", 0);
    let target = memory.instance(obfuscated);
    let element = memory.managed_type(INT, 3);
    let class = memory.class("", "Unit", 0);
    memory.fields(
        class,
        &[
            ("class", 0x10, CLASS, 0),
            ("object", 0x18, OBJECT_TYPE, 0),
            ("base", 0x20, CLASS, 0),
            ("null", 0x28, CLASS, 0),
            ("pointer", 0x30, 0x0f << 16, element),
            ("function", 0x38, 0x1b << 16, 0),
            ("null_pointer", 0x40, 0x0f << 16, element),
        ],
    );
    let object = memory.instance(class);
    for offset in [0x10, 0x18, 0x20] {
        memory.pointer(object + offset, target);
    }
    memory.pointer(object + 0x30, 0x1235);
    memory.pointer(object + 0x38, target);
    let report = inspect_managed_object(&memory, object);
    let value = |index: usize| &report["fields"][index]["value"];
    for index in 0..3 {
        assert_eq!(
            value(index),
            &json!({
                "address": hex(target),
                "managed_class": hex(obfuscated),
                "managed_type": {"name": "\u{e000}\u{200b}a", "namespace": "Game"},
            })
        );
    }
    assert_eq!(report["fields"][3].get("value"), Some(&Value::Null));
    assert_eq!(value(4), &json!({"address": "0x1235"}));
    assert_eq!(value(5), &json!({"address": hex(target)}));
    assert_eq!(report["fields"][6].get("value"), Some(&Value::Null));
    assert_eq!(
        report["values"],
        json!({"decoded": 7, "metadata_only": 0, "errors": 0})
    );
}

#[test]
fn a_bad_reference_is_an_error_of_its_field_only() {
    let mut memory = UnityMemory::new();
    let class = memory.class("", "Unit", 0);
    let nameless = memory.allocate(0x140);
    let [classless, unnamed] = [0, nameless].map(|class| memory.instance(class));
    memory.fields(
        class,
        &[
            ("odd", 0x10, CLASS, 0),
            ("far", 0x18, CLASS, 0),
            ("classless", 0x20, CLASS, 0),
            ("unnamed", 0x28, CLASS, 0),
            ("good", 0x30, INT, 0),
        ],
    );
    let object = memory.instance(class);
    for (offset, pointer) in [
        (0x10, class + 1),
        (0x18, 0x7000_0000_0000),
        (0x20, classless),
        (0x28, unnamed),
        (0x30, 9),
    ] {
        memory.pointer(object + offset, pointer);
    }
    let report = inspect_managed_object(&memory, object);
    let fields = &report["fields"];
    let error = &fields[0]["value_error"];
    assert_eq!(error["stage"], "managed_reference");
    assert_eq!(error["address"], hex(class + 1));
    assert_eq!(error["error"]["code"], "InvalidManagedReference");
    // The pointer itself was read, so it is kept.
    for (index, pointer, stage) in [
        (1, 0x7000_0000_0000, "managed_class"),
        (2, classless, "managed_class"),
        (3, unnamed, "managed_type_name"),
    ] {
        let value = &fields[index]["value"];
        assert_eq!(value["address"], hex(pointer));
        assert_eq!(value["managed_type_error"]["stage"], stage, "{value}");
        assert!(value.get("managed_type").is_none());
    }
    assert_eq!(fields[3]["value"]["managed_class"], hex(nameless));
    assert_eq!(fields[4]["value"], 9);
    assert_eq!(report["ok"], true);
    assert_eq!(report["field_errors"], 0);
    assert_eq!(
        report["values"],
        json!({"decoded": 1, "metadata_only": 0, "errors": 4})
    );
}

#[test]
fn a_generic_instance_is_read_only_if_its_class_is_a_reference_type() {
    let mut memory = UnityMemory::new();
    let root = memory.class("System", "Object", 0);
    let value_type = memory.class("System", "ValueType", root);
    let queue = memory.class("System.Collections.Generic", "Queue`1", root);
    let nullable = memory.class("System", "Nullable`1", value_type);
    let interface = memory.class("System.Collections.Generic", "IList`1", 0);
    let mut generic = |class: u64| {
        let generic = memory.allocate(0x20);
        memory.pointer(generic + 0x18, class);
        if class != 0 {
            memory.pointer(class + 0x60, generic);
        }
        generic
    };
    let [queue_of, nullable_of, interface_of, unmade] =
        [queue, nullable, interface, 0].map(&mut generic);
    let class = memory.class("", "Unit", root);
    memory.fields(
        class,
        &[
            ("queue", 0x10, GENERIC, queue_of),
            ("none", 0x18, GENERIC, queue_of),
            ("old_nullable", 0x20, GENERIC, nullable_of),
            ("new_nullable", 0x20, GENERIC | VALUE_TYPE, nullable_of),
            ("interface", 0x10, GENERIC, interface_of),
            ("unmade", 0x10, GENERIC, unmade),
            ("invalid", 0x10, GENERIC, 0),
        ],
    );
    let object = memory.instance(class);
    let target = memory.instance(queue);
    memory.pointer(object + 0x10, target);
    let report = inspect_managed_object(&memory, object);
    let fields = report["fields"].as_array().unwrap();
    assert_eq!(fields[0]["value"]["address"], hex(target), "{report}");
    assert_eq!(fields[0]["value"]["managed_type"]["name"], "Queue`1");
    assert_eq!(fields[1].get("value"), Some(&Value::Null));
    for field in &fields[2..4] {
        let identity = &field["type"]["class"];
        let empty = json!({"struct_type": identity, "fields": []});
        assert_eq!(field["value"], empty, "{field}");
    }
    let states: Vec<_> = fields[4..]
        .iter()
        .map(|field| field["value_state"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        [
            "generic_kind_unknown",
            "generic_class_unresolved",
            "generic_class_unresolved"
        ]
    );
}

#[test]
fn other_fields_say_why_they_have_no_value() {
    let (mut memory, object, class) = object(&[
        ("shared", 0x10, INT | STATIC, 0),
        ("per_thread", -1, INT | STATIC, 0),
        ("constant", 0, INT | LITERAL, 0),
        ("struct_or_enum", 0x10, 0x11 << 16, 0),
        ("matrix", 0x10, 0x14 << 16, 0),
        ("by_ref", 0x10, INT | 0x40 << 24, 0),
        ("maybe_by_ref", 0x10, CLASS | 0x40 << 24, 0),
        ("parameter", 0x10, 0x13 << 16, 0),
        ("unknown", 0x10, 0x77 << 16, 0),
        ("header", 8, INT, 0),
        ("untyped", 0x10, INT, 0),
    ]);
    let array = memory.field_array(class);
    memory.pointer(array + 10 * 0x28 + 8, 0);
    memory.pointer(object + 0x10, 7);
    let report = inspect_managed_object(&memory, object);
    let fields = report["fields"].as_array().unwrap();
    let states: Vec<_> = fields
        .iter()
        .map(|field| field["value_state"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(
        states,
        [
            "static_unavailable",
            "thread_static",
            "literal",
            "value_type_unresolved",
            "array",
            "byref",
            "byref_unknown",
            "unsupported_type",
            "unsupported_type",
            "placement_unknown",
            "type_unknown"
        ]
    );
    for field in fields {
        assert!(field.get("value").is_none(), "{field}");
        assert!(field.get("value_error").is_none(), "{field}");
    }
    assert_eq!(
        report["values"],
        json!({"decoded": 0, "metadata_only": 11, "errors": 0})
    );
}

#[test]
fn an_unreadable_value_leaves_the_rest_of_the_report_alone() {
    let fields = [
        ("good", 0x10, INT, 0),
        ("far", 0x7fff_0000, INT, 0),
        ("far_reference", 0x7fff_0000, CLASS, 0),
        ("also_good", 0x14, INT, 0),
    ];
    let (mut memory, object, _) = object(&fields);
    memory.put(object + 0x10, &[1, 0, 0, 0, 2, 0, 0, 0]);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["ok"], true);
    assert_eq!(report["field_errors"], 0);
    assert_eq!(names(&report), fields.map(|(name, ..)| name));
    let found = &report["fields"];
    for index in [1, 2] {
        let error = &found[index]["value_error"];
        assert_eq!(error["stage"], "managed_field_value");
        assert_eq!(error["address"], hex(object + 0x7fff_0000));
        assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
        assert_eq!(found[index]["placement"], "instance");
        assert!(found[index].get("value").is_none());
    }
    assert_eq!(found[0]["value"], 1);
    assert_eq!(found[3]["value"], 2);
    assert_eq!(
        report["values"],
        json!({"decoded": 2, "metadata_only": 0, "errors": 2})
    );
}

const VALUE: u32 = 0x11 << 16;
/// Stands for a handle into the metadata. Nothing can be read there.
const HANDLE: u64 = 0x7000_0000_0000;

/// An object with a field of a value type at 0x18, whose type is the one its class embeds.
struct Inline {
    memory: UnityMemory,
    object: u64,
    owner: u64,
    /// System.Object, System.ValueType and System.Enum.
    system: [u64; 3],
    class: u64,
}

impl Inline {
    /// The parent is an index into `system`.
    fn new(name: &str, parent: usize) -> Self {
        let mut memory = UnityMemory::new();
        let base = memory.class("System", "Object", 0);
        let value = memory.class("System", "ValueType", base);
        let system = [base, value, memory.class("System", "Enum", value)];
        let class = memory.class("Game", name, system[parent]);
        let ty = memory.own_type(class, VALUE | VALUE_TYPE, HANDLE);
        let owner = memory.class("Game", "Unit", base);
        memory.fields(owner, &[("a", 0x18, VALUE, 0), ("next", 0x28, INT, 0)]);
        memory.field_type(owner, 0, ty);
        let object = memory.instance(owner);
        memory.put(object + 0x28, &[77]);
        Self {
            memory,
            object,
            owner,
            system,
            class,
        }
    }

    /// An enum with these bits for the type of its value, and two members.
    fn of_enum(name: &str, bits: u32) -> Self {
        let mut out = Self::new(name, 2);
        let member = VALUE | LITERAL;
        out.memory.fields(
            out.class,
            &[
                ("value__", 0x10, bits, 0),
                ("None", 0, member, HANDLE),
                ("Some", 0, member, HANDLE),
            ],
        );
        out
    }

    /// A struct with these fields, which is at 0x30 of the object.
    fn of_struct(fields: &[(&str, i32, u32, u64)]) -> Self {
        let mut out = Self::new("\u{e000}\u{200b}s", 1);
        out.memory.fields(out.class, fields);
        let array = out.memory.field_array(out.owner);
        out.memory.put(array + 0x18, &0x30i32.to_le_bytes());
        out
    }

    /// Another class of a value type, and the type it embeds.
    fn value_class(
        &mut self,
        name: &str,
        parent: u64,
        fields: &[(&str, i32, u32, u64)],
    ) -> (u64, u64) {
        let class = self.memory.class("Game", name, parent);
        self.memory.fields(class, fields);
        (class, self.memory.own_type(class, VALUE, HANDLE))
    }

    /// Where the member with this offset is, if it is directly in the struct of `of_struct`.
    fn member(&self, offset: u64) -> u64 {
        self.object + 0x30 + offset - 0x10
    }

    /// The field of the value type. The one after it is read whatever comes of this one.
    fn field(&self) -> Value {
        let report = inspect_managed_object(&self.memory, self.object);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["field_errors"], 0, "{report}");
        assert_eq!(report["fields"][1]["value"], 77, "{report}");
        let field = report["fields"][0].clone();
        let has = |key: &str| usize::from(field.get(key).is_some());
        assert_eq!(
            report["values"],
            json!({
                "decoded": 1 + has("value"),
                "metadata_only": has("value_state"),
                "errors": has("value_error"),
            })
        );
        field
    }

    fn assert_unresolved(&self) {
        let field = self.field();
        assert_eq!(field["value_state"], "value_type_unresolved", "{field}");
        assert!(field.get("struct_type").is_none(), "{field}");
    }

    fn assert_error(&self, stage: &str, code: &str) -> Value {
        let error = self.field()["value_error"].clone();
        assert_eq!(error["stage"], stage, "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
        error
    }
}

#[test]
fn enums_of_every_integer_type_decode() {
    macro_rules! check {
        ($($code:literal: $ty:ty),*) => {$(
            for value in [<$ty>::MIN, 0 as $ty, 1 as $ty, <$ty>::MAX] {
                for flags in [0, VALUE_TYPE] {
                    let mut inline = Inline::of_enum("\u{e000}\u{200b}a", $code << 16 | flags);
                    // What follows the value is not a part of it.
                    inline.memory.put(inline.object + 0x18, &[0xa5; 16]);
                    inline.memory.put(inline.object + 0x18, &value.to_le_bytes());
                    let field = inline.field();
                    assert_eq!(
                        field["value"],
                        json!({
                            "enum_type": {
                                "name": "\u{e000}\u{200b}a",
                                "namespace": "Game",
                                "class": hex(inline.class),
                            },
                            "value": value,
                        }),
                        "{field}"
                    );
                    assert_eq!(field["type"]["data"], hex(HANDLE));
                }
            }
        )*};
    }
    check!(
        0x04: i8, 0x05: u8, 0x06: i16, 0x07: u16, 0x08: i32, 0x09: u32, 0x0a: i64, 0x0b: u64,
        0x18: i64, 0x19: u64
    );
}

#[test]
fn an_inherited_field_of_an_enum_decodes() {
    let mut inline = Inline::of_enum("Mode", INT);
    let derived = inline.memory.class("Game", "Boss", inline.owner);
    inline.memory.instance_at(inline.object, derived);
    inline.memory.put(inline.object + 0x18, &[3]);
    let field = inline.field();
    assert_eq!(field["value"]["value"], 3, "{field}");
    assert_eq!(field["declaring_class"]["name"], "Unit");
}

#[test]
fn a_struct_without_fields_has_its_identity() {
    let inline = Inline::new("Spot", 1);
    let field = inline.field();
    assert!(field.get("value_state").is_none(), "{field}");
    assert_eq!(
        field["value"],
        json!({
            "struct_type": {"name": "Spot", "namespace": "Game", "class": hex(inline.class)},
            "fields": [],
        })
    );
}

#[test]
fn a_class_is_only_accepted_for_the_type_it_embeds() {
    // Each of these is enough to refuse the class.
    for (offset, value) in [
        (0x78, 0),
        (0x78, BASE),
        (0x30, HANDLE + 8),
        (0x38, u64::from(INT)),
    ] {
        let mut inline = Inline::of_enum("Mode", INT);
        inline.memory.pointer(inline.class + offset, value);
        inline.assert_unresolved();
    }
    // An equal type elsewhere, and the by-reference one, do not lead to the class.
    let mut inline = Inline::of_enum("Mode", INT);
    let copy = inline.memory.managed_type(VALUE, HANDLE);
    inline.memory.field_type(inline.owner, 0, copy);
    inline.assert_unresolved();
    let by_ref = inline.class + 0x30;
    inline.memory.field_type(inline.owner, 0, by_ref);
    assert_eq!(inline.field()["value_state"], "byref");
}

/// Fails the test if the metadata is read.
struct NoMetadata(UnityMemory, std::ops::Range<u64>);

impl MemoryAccess for NoMetadata {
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
        let end = address + len as u64;
        assert!(
            end <= self.1.start || address >= self.1.end,
            "0x{address:x}"
        );
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

#[test]
fn the_data_of_a_value_type_is_not_followed() {
    // Even if it is the address of a valid class, which is at the end of the memory.
    let mut inline = Inline::of_enum("Mode", INT);
    inline.memory.allocate(0x100);
    let decoy = inline.memory.class("Game", "Decoy", inline.system[2]);
    inline.memory.own_type(decoy, VALUE, decoy);
    let end = BASE + inline.memory.0.len() as u64;
    for data in [3, decoy] {
        let mut memory = UnityMemory(inline.memory.0.clone());
        let ty = memory.managed_type(VALUE, data);
        memory.field_type(inline.owner, 0, ty);
        // The type is not embedded, but what is before it is looked at.
        let memory = NoMetadata(memory, decoy..end - 0x20);
        let report = inspect_managed_object(&memory, inline.object);
        let field = &report["fields"][0];
        assert_eq!(field["value_state"], "value_type_unresolved", "{field}");
        assert_eq!(field["type"]["data"], hex(data));
    }
}

#[test]
fn a_value_type_with_bad_parents_or_identity_is_an_error() {
    const INVALID: &str = "InvalidManagedClass";
    let mut inline = Inline::of_enum("Mode", INT);
    let class = inline.class;
    for (parent, code) in [
        (class, INVALID),
        (class + 4, INVALID),
        (HANDLE, "ReadFailed"),
    ] {
        inline.memory.pointer(class + 0x58, parent);
        let stage = if parent == HANDLE {
            "managed_type_name"
        } else {
            "managed_parent"
        };
        inline.assert_error(stage, code);
    }
    // A longer cycle, a class that is no value type, and one that does not reach System.Object.
    let [base, value, parent] = inline.system;
    inline.memory.pointer(class + 0x58, parent);
    inline.memory.pointer(value + 0x58, parent);
    inline.assert_error("managed_parent", INVALID);
    inline.memory.pointer(class + 0x58, base);
    inline.assert_error("managed_value_class", INVALID);
    inline.memory.pointer(class + 0x58, 0);
    inline.assert_unresolved();

    let mut inline = Inline::of_enum("Mode", INT);
    inline.memory.pointer(inline.class + 0x10, 0);
    inline.assert_error("managed_type_name", INVALID);
}

#[test]
fn an_enum_needs_one_integer_value_field() {
    const STAGE: &str = "managed_enum_value_field";
    let value = ("value__", 0x10, INT, 0);
    let cases: [&[(&str, i32, u32, u64)]; 11] = [
        &[],
        &[("None", 0, VALUE | LITERAL, 0)],
        &[("value_", 0x10, INT, 0)],
        &[("value__", 0x10, INT | STATIC, 0)],
        &[value, value],
        &[("value__", 0x14, INT, 0)],
        &[("value__", 0x10, 0x0c << 16, 0)],
        &[("value__", 0x10, STRING, 0)],
        &[("value__", 0x10, VALUE, 0)],
        &[("value__", 0x10, 0x02 << 16, 0)],
        &[("value__", 0x10, INT | 0x40 << 24, 0)],
    ];
    for fields in cases {
        let mut inline = Inline::new("Mode", 2);
        inline.memory.fields(inline.class, fields);
        let error = inline.assert_error(STAGE, "InvalidManagedClass");
        assert_eq!(error["enum_type"]["name"], "Mode", "{error}");
    }
}

#[test]
fn a_malformed_enum_is_an_error_of_its_field_only() {
    const STAGE: &str = "managed_enum_fields";
    const INVALID: &str = "InvalidManagedClass";
    for (pointer, code) in [(0, INVALID), (BASE + 4, INVALID), (HANDLE, "ReadFailed")] {
        // The array, then the declaring class, type and name of its first field.
        let mut inline = Inline::of_enum("Mode", INT);
        inline.memory.pointer(inline.class + 0x80, pointer);
        inline.assert_error(STAGE, code);

        let mut inline = Inline::of_enum("Mode", INT);
        let array = inline.memory.field_array(inline.class);
        inline.memory.pointer(array + 0x10, pointer);
        inline.assert_error(STAGE, INVALID);

        let mut inline = Inline::of_enum("Mode", INT);
        inline.memory.pointer(array + 8, pointer);
        inline.assert_error(STAGE, code);
    }
    let mut inline = Inline::of_enum("Mode", INT);
    let array = inline.memory.field_array(inline.class);
    inline.memory.pointer(array, HANDLE);
    inline.assert_error(STAGE, "ReadFailed");

    // The value itself cannot be read.
    let mut inline = Inline::of_enum("Mode", INT);
    let array = inline.memory.field_array(inline.owner);
    inline
        .memory
        .put(array + 0x18, &0x7fff_0000i32.to_le_bytes());
    let error = inline.assert_error("managed_field_value", "ReadFailed");
    assert_eq!(error["address"], hex(inline.object + 0x7fff_0000));
}

#[test]
fn enums_may_have_more_members_than_a_class_has_fields() {
    for (members, decodes) in [(4095, true), (4096, false)] {
        let mut inline = Inline::new("Mode", 2);
        // The value does not have to come first.
        let mut fields = vec![("M", 0, VALUE | LITERAL, 0); members];
        fields.push(("value__", 0x10, INT, 0));
        inline.memory.fields(inline.class, &fields);
        if decodes {
            assert_eq!(inline.field()["value"]["value"], 0);
        } else {
            inline.assert_error("managed_enum_fields", "InvalidManagedClass");
        }
    }
}

#[test]
fn a_generic_value_type_is_resolved_through_its_cached_class() {
    let mut inline = Inline::of_enum("Mode", 0x05 << 16);
    let generic = inline.memory.allocate(0x20);
    inline.memory.pointer(inline.class + 0x60, generic);
    inline.memory.put(inline.object + 0x18, &[200, 1]);
    for flags in [0, VALUE_TYPE] {
        inline.memory.pointer(generic + 0x18, inline.class);
        let ty = inline.memory.managed_type(GENERIC | flags, generic);
        inline.memory.field_type(inline.owner, 0, ty);
        let field = inline.field();
        assert_eq!(field["value"]["value"], 200, "{field}");
        assert_eq!(field["value"]["enum_type"], field["type"]["class"]);

        inline.memory.pointer(generic + 0x18, 0);
        let state = if flags == 0 {
            "generic_class_unresolved"
        } else {
            "value_type_unresolved"
        };
        assert_eq!(inline.field()["value_state"], state);
    }
    // A class of another instance is refused, which is also an error of the type.
    inline.memory.pointer(generic + 0x18, inline.owner);
    let report = inspect_managed_object(&inline.memory, inline.object);
    let field = &report["fields"][0];
    assert_eq!(field["value_state"], "value_type_unresolved", "{field}");
    assert_eq!(report["field_errors"], 1);
}

#[test]
fn members_of_an_enum_object_stay_metadata() {
    let mut inline = Inline::of_enum("Mode", INT);
    inline.memory.instance_at(inline.object, inline.class);
    inline.memory.put(inline.object + 0x10, &[5]);
    let report = inspect_managed_object(&inline.memory, inline.object);
    assert_eq!(report["fields"][0]["value"], 5, "{report}");
    for index in [1, 2] {
        assert_eq!(report["fields"][index]["value_state"], "literal");
    }
}

#[test]
fn members_of_a_struct_decode_at_rebased_offsets() {
    let mut inline = Inline::of_struct(&[
        ("\u{e000}\u{200b}x", 0x10, INT, 0),
        ("y", 0x14, 0x0c << 16, 0),
        ("on", 0x18, 0x02 << 16, 0),
        ("mode", 0x1a, VALUE, 0),
        ("text", 0x20, STRING, 0),
        ("owner", 0x28, CLASS, 0),
        ("none", 0x30, CLASS, 0),
    ]);
    let [_, _, system_enum] = inline.system;
    let (mode, ty) = inline.value_class(
        "Mode",
        system_enum,
        &[
            ("value__", 0x10, 0x07 << 16, 0),
            ("None", 0, VALUE | LITERAL, 0),
        ],
    );
    inline.memory.field_type(inline.class, 3, ty);
    let text = string(&mut inline.memory, 2, &[0x48, 0xe9]);
    inline
        .memory
        .put(inline.member(0x10), &(-7i32).to_le_bytes());
    inline
        .memory
        .put(inline.member(0x14), &1.5f32.to_le_bytes());
    inline
        .memory
        .put(inline.member(0x18), &[1, 0xff, 0x34, 0x12]);
    inline.memory.pointer(inline.member(0x20), text);
    inline.memory.pointer(inline.member(0x28), inline.object);

    let field = inline.field();
    let value = &field["value"];
    let identity = json!({
        "name": "\u{e000}\u{200b}s", "namespace": "Game", "class": hex(inline.class),
    });
    assert_eq!(value["struct_type"], identity, "{field}");
    assert_eq!(value.as_object().unwrap().len(), 2, "{field}");
    assert_eq!(
        names(value),
        [
            "\u{e000}\u{200b}x",
            "y",
            "on",
            "mode",
            "text",
            "owner",
            "none"
        ]
    );
    let member = |index: usize| &value["fields"][index]["value"];
    assert_eq!(member(0), -7, "{field}");
    assert_eq!(member(1), 1.5);
    assert_eq!(member(2), true);
    assert_eq!(member(3)["value"], 0x1234);
    assert_eq!(member(3)["enum_type"]["class"], hex(mode));
    assert_eq!(member(4)["text"], "H\u{e9}");
    assert_eq!(member(5)["address"], hex(inline.object));
    assert_eq!(member(5)["managed_type"]["name"], "Unit");
    assert_eq!(value["fields"][6].get("value"), Some(&Value::Null));
    // The metadata is that of any other field, with the offset as it is there.
    let first = &value["fields"][0];
    assert_eq!(first["offset"], 0x10);
    assert_eq!(first["placement"], "instance");
    assert_eq!(first["index"], 0);
    assert_eq!(first["type"]["kind"], "i4");
    assert_eq!(first["declaring_class"], identity);
}

#[test]
fn nested_and_inherited_members_of_a_struct_decode() {
    let mut inline = Inline::of_struct(&[
        ("before", 0x18, INT, 0),
        ("inner", 0x20, VALUE, 0),
        ("after", 0x30, INT, 0),
    ]);
    let value_type = inline.system[1];
    let (base, _) = inline.value_class("Base", value_type, &[("inherited", 0x10, INT, 0)]);
    inline.memory.pointer(inline.class + 0x58, base);
    let (_, ty) = inline.value_class(
        "Inner",
        value_type,
        &[("a", 0x10, INT, 0), ("b", 0x18, INT, 0)],
    );
    inline.memory.field_type(inline.class, 1, ty);
    // The inner struct is at 0x20, where its own members count from 0x10 again.
    for (offset, byte) in [(0x10, 1), (0x18, 2), (0x20, 3), (0x28, 4), (0x30, 5)] {
        inline.memory.put(inline.member(offset), &[byte]);
    }
    let field = inline.field();
    let value = &field["value"];
    assert_eq!(names(value), ["inherited", "before", "inner", "after"]);
    let fields = &value["fields"];
    assert_eq!(fields[0]["declaring_class"]["name"], "Base");
    assert_eq!(fields[0]["value"], 1, "{field}");
    assert_eq!(fields[1]["value"], 2);
    let inner = &fields[2]["value"];
    assert_eq!(inner["struct_type"]["name"], "Inner");
    assert_eq!(names(inner), ["a", "b"]);
    assert_eq!(inner["fields"][0]["value"], 3);
    assert_eq!(inner["fields"][1]["value"], 4);
    assert_eq!(fields[3]["value"], 5);
}

#[test]
fn members_of_a_generic_struct_decode() {
    let mut inline =
        Inline::of_struct(&[("hasValue", 0x10, 0x02 << 16, 0), ("value", 0x14, INT, 0)]);
    let generic = inline.memory.allocate(0x20);
    inline.memory.pointer(generic + 0x18, inline.class);
    inline.memory.pointer(inline.class + 0x60, generic);
    let ty = inline.memory.managed_type(GENERIC | VALUE_TYPE, generic);
    inline.memory.field_type(inline.owner, 0, ty);
    inline.memory.put(inline.member(0x10), &[1, 0, 0, 0, 9]);
    let field = inline.field();
    let fields = &field["value"]["fields"];
    assert_eq!(fields[0]["value"], true, "{field}");
    assert_eq!(fields[1]["value"], 9, "{field}");
}

#[test]
fn a_struct_inside_itself_is_an_error_of_that_member_only() {
    const STAGE: &str = "managed_struct_cycle";
    let fields = [("inner", 0x10, VALUE, 0), ("good", 0x18, INT, 0)];
    let mut inline = Inline::of_struct(&fields);
    let own = inline.class + 0x20;
    inline.memory.field_type(inline.class, 0, own);
    inline.memory.put(inline.member(0x18), &[6]);
    let field = inline.field();
    let members = &field["value"]["fields"];
    let error = &members[0]["value_error"];
    assert_eq!(error["stage"], STAGE, "{field}");
    assert_eq!(error["struct_type"]["class"], hex(inline.class));
    assert_eq!(members[1]["value"], 6);

    // Two structs that are inside each other.
    let (other, ty) = inline.value_class("Other", inline.system[1], &fields);
    inline.memory.field_type(inline.class, 0, ty);
    inline.memory.field_type(other, 0, own);
    let field = inline.field();
    let members = &field["value"]["fields"];
    let inner = &members[0]["value"];
    assert_eq!(inner["struct_type"]["name"], "Other", "{field}");
    let error = &inner["fields"][0]["value_error"];
    assert_eq!(error["stage"], STAGE, "{field}");
    assert_eq!(error["struct_type"]["class"], hex(inline.class));
    assert_eq!(inner["fields"][1]["value"], 6);
    assert_eq!(members[1]["value"], 6);
}

#[test]
fn a_struct_is_not_inside_itself_if_its_class_only_repeats() {
    let mut inline = Inline::of_struct(&[("a", 0x10, VALUE, 0), ("b", 0x14, VALUE, 0)]);
    let (_, ty) = inline.value_class("Inner", inline.system[1], &[("x", 0x10, INT, 0)]);
    for index in [0, 1] {
        inline.memory.field_type(inline.class, index, ty);
    }
    inline.memory.put(inline.member(0x10), &[1, 0, 0, 0, 2]);
    let field = inline.field();
    // What is known of the class is shared, and the values are not.
    for (index, x) in [(0, 1), (1, 2)] {
        let inner = &field["value"]["fields"][index]["value"];
        assert_eq!(inner["fields"][0]["value"], x, "{field}");
    }
}

#[test]
fn structs_are_read_four_deep() {
    let fields = [("inner", 0x10, VALUE, 0), ("good", 0x18, INT, 0)];
    let mut inline = Inline::of_struct(&fields);
    let mut outer = inline.class;
    for depth in 2..=5 {
        let (class, ty) = inline.value_class(&format!("S{depth}"), inline.system[1], &fields);
        inline.memory.field_type(outer, 0, ty);
        outer = class;
    }
    inline.memory.put(inline.member(0x18), &[8]);
    let field = inline.field();
    let mut at = &field;
    for _ in 1..=4 {
        let members = &at["value"]["fields"];
        assert_eq!(members[1]["value"], 8, "{field}");
        at = &members[0];
    }
    assert_eq!(at["value_state"], "struct_depth_limit", "{field}");
    assert_eq!(at["struct_type"]["name"], "S5");
    assert!(at.get("value").is_none());
}

#[test]
fn at_most_512_members_are_below_one_field() {
    let mut members = vec![("m", 0x10, INT, 0); 302];
    members[0] = ("first", 0x10, VALUE, 0);
    members[1] = ("second", 0x10, VALUE, 0);
    let mut inline = Inline::of_struct(&members);
    let value_type = inline.system[1];
    let (_, ty) = inline.value_class("Inner", value_type, &[("i", 0x10, INT, 0); 200]);
    for index in [0, 1] {
        inline.memory.field_type(inline.class, index, ty);
    }
    // Each field of the object has its own limit.
    let array = inline.memory.field_array(inline.owner);
    let own = inline.class + 0x20;
    inline.memory.field_type(inline.owner, 1, own);
    inline
        .memory
        .put(array + 0x28 + 0x18, &0x30i32.to_le_bytes());
    let report = inspect_managed_object(&inline.memory, inline.object);
    assert_eq!(report["ok"], true);
    assert!(report.get("fields_truncated").is_none());
    for field in report["fields"].as_array().unwrap() {
        let value = &field["value"];
        // The nested structs do not hide the members after them.
        assert_eq!(names(value).len(), 302);
        assert!(value.get("fields_truncated").is_none());
        let [first, second] = [0, 1].map(|index| &value["fields"][index]["value"]);
        assert_eq!(names(first).len(), 200);
        assert!(first.get("fields_truncated").is_none());
        assert_eq!(names(second).len(), 10);
        assert_eq!(second["fields_truncated"], true);
        assert_eq!(second["struct_type"]["name"], "Inner");
    }
}

#[test]
fn members_of_a_struct_that_are_not_in_it_are_not_read_from_it() {
    let inline = Inline::of_struct(&[
        // Their values would be read from the object if they were instance fields.
        ("shared", 0x10, INT | STATIC, 0),
        ("per_thread", -1, INT | STATIC, 0),
        ("constant", 0, INT | LITERAL, 0),
        ("header", 8, INT, 0),
        ("unresolved", 0x10, VALUE, 5),
        ("good", 0x10, INT, 0),
    ]);
    let field = inline.field();
    let fields = field["value"]["fields"].as_array().unwrap();
    let states: Vec<_> = fields[..5]
        .iter()
        .map(|field| field["value_state"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(
        states,
        [
            "static_unavailable",
            "thread_static",
            "literal",
            "placement_unknown",
            "value_type_unresolved"
        ],
        "{field}"
    );
    assert!(fields[..5].iter().all(|field| field.get("value").is_none()));
    assert_eq!(fields[5]["value"], 0);
}

#[test]
fn a_bad_member_does_not_hide_the_others() {
    let mut inline = Inline::of_struct(&[
        ("far", 0x7fff_0000, INT, 0),
        ("text", 0x10, STRING, 0),
        ("owner", 0x18, CLASS, 0),
        ("nameless", 0x20, INT, 0),
        ("untyped", 0x20, INT, 0),
        ("good", 0x20, INT, 0),
    ]);
    let array = inline.memory.field_array(inline.class);
    inline.memory.pointer(array + 3 * 0x28, 0);
    inline.memory.pointer(array + 4 * 0x28 + 8, 0);
    inline.memory.pointer(inline.member(0x10), 0x13);
    inline.memory.pointer(inline.member(0x18), HANDLE);
    inline.memory.put(inline.member(0x20), &[4]);
    let field = inline.field();
    let fields = &field["value"]["fields"];
    let error = &fields[0]["value_error"];
    assert_eq!(error["stage"], "managed_field_value", "{field}");
    assert_eq!(error["address"], hex(inline.member(0x7fff_0000)));
    assert_eq!(fields[1]["value_error"]["stage"], "managed_string");
    assert_eq!(fields[2]["value"]["address"], hex(HANDLE));
    let error = &fields[2]["value"]["managed_type_error"];
    assert_eq!(error["stage"], "managed_class");
    assert_eq!(fields[3]["name_error"]["stage"], "managed_field_name");
    assert_eq!(fields[3]["value"], 4);
    assert_eq!(fields[4]["type_error"]["stage"], "managed_field_type");
    assert_eq!(fields[4]["value_state"], "type_unknown");
    assert_eq!(fields[5]["value"], 4);
}

#[test]
fn a_struct_with_bad_fields_keeps_its_identity_and_the_fields_before_them() {
    let fields = [("good", 0x10, INT, 0), ("bad", 0x14, INT, 0)];
    let mut inline = Inline::of_struct(&fields);
    inline.memory.put(inline.member(0x10), &[3]);
    let array = inline.memory.field_array(inline.class);
    inline.memory.pointer(array + 0x28 + 0x10, inline.owner);
    for (pointer, stage, count) in [
        (array, "managed_field_class", 1),
        (0, "managed_fields", 0),
        (HANDLE, "managed_fields", 0),
    ] {
        inline.memory.pointer(inline.class + 0x80, pointer);
        let report = inspect_managed_object(&inline.memory, inline.object);
        assert_eq!(report["ok"], true, "{report}");
        let value = &report["fields"][0]["value"];
        assert_eq!(value["struct_type"]["class"], hex(inline.class));
        let error = &value["fields_errors"][0];
        assert_eq!(error["stage"], stage, "{report}");
        assert_eq!(error["declaring_class"], value["struct_type"]);
        assert_eq!(names(value), vec!["good"; count]);
        assert_eq!(report["fields"][1]["value"], 77);
        assert_eq!(
            report["values"],
            json!({"decoded": 1, "metadata_only": 0, "errors": 1})
        );
    }
}

/// Counts the reads that start at an address.
struct Counted(UnityMemory, u64, std::cell::Cell<usize>);

impl MemoryAccess for Counted {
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
        if address == self.1 {
            self.2.set(self.2.get() + 1);
        }
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

#[test]
fn the_fields_of_a_repeated_struct_are_read_once() {
    let pair = [("a", 0x10, VALUE, 0), ("b", 0x10, VALUE, 0)];
    let mut inline = Inline::of_struct(&pair);
    let value_type = inline.system[1];
    let (middle, middle_type) = inline.value_class("Middle", value_type, &pair);
    let (leaf, leaf_type) = inline.value_class("Leaf", value_type, &[("x", 0x10, INT, 0)]);
    for index in [0, 1] {
        inline.memory.field_type(inline.class, index, middle_type);
        inline.memory.field_type(middle, index, leaf_type);
    }
    let array = inline.memory.field_array(leaf);
    let memory = Counted(inline.memory, array, Default::default());
    let report = inspect_managed_object(&memory, inline.object);
    for (a, b) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let middle = &report["fields"][0]["value"]["fields"][a]["value"];
        let leaf = &middle["fields"][b]["value"];
        assert_eq!(leaf["fields"][0]["value"], 0, "{report}");
    }
    assert_eq!(memory.2.get(), 1);
}

impl Inline {
    /// Makes the first field an array with elements of the type at `element`, and `next` stays.
    /// Returns the array, which has these bytes for its elements.
    fn array(&mut self, element: u64, length: u64, bytes: &[u8]) -> u64 {
        let memory = &mut self.memory;
        let class = memory.class("Game", "Item[]", self.system[0]);
        memory.own_type(class, SZARRAY, element);
        let array = memory.allocate(0x20 + bytes.len());
        memory.instance_at(array, class);
        memory.pointer(array + 0x18, length);
        memory.put(array + 0x20, bytes);
        let ty = memory.managed_type(SZARRAY, element);
        memory.field_type(self.owner, 0, ty);
        let fields = memory.field_array(self.owner);
        memory.put(fields + 0x18, &0x18i32.to_le_bytes());
        memory.pointer(self.object + 0x18, array);
        array
    }

    /// An array of pointers.
    fn pointers(&mut self, element: u64, pointers: &[u64]) -> u64 {
        let bytes: Vec<u8> = pointers.iter().flat_map(|p| p.to_le_bytes()).collect();
        self.array(element, pointers.len() as u64, &bytes)
    }

    /// The state of an array whose elements are not read. It has its length, and no items.
    fn assert_array_state(&self, state: &str, length: u64) -> Value {
        let field = self.field();
        assert_eq!(field["value_state"], state, "{field}");
        assert_eq!(field["array"]["length"], length, "{field}");
        assert!(field["array"].get("items").is_none(), "{field}");
        field["array"].clone()
    }
}

/// An array of elements with this type code.
fn elements_of(bits: u32, length: u64, bytes: &[u8]) -> Inline {
    let mut inline = Inline::new("Unused", 1);
    let element = inline.memory.managed_type(bits, 3);
    inline.array(element, length, bytes);
    inline
}

/// The values of the items, whose indexes have to be right.
fn item_values(array: &Value) -> Vec<Value> {
    let items = array["items"].as_array().unwrap();
    assert_eq!(array["returned"], items.len(), "{array}");
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["index"], index, "{array}");
        assert_eq!(item.as_object().unwrap().len(), 2, "{array}");
    }
    items.iter().map(|item| item["value"].clone()).collect()
}

#[test]
fn arrays_of_every_primitive_decode() {
    macro_rules! check {
        ($($code:literal: $ty:ty),*) => {$(
            let values = [<$ty>::MIN, 0 as $ty, 1 as $ty, <$ty>::MAX];
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            for flags in [0, VALUE_TYPE] {
                let field = elements_of($code << 16 | flags, 4, &bytes).field();
                let expected: Vec<_> = values.iter().map(|v| json!(v)).collect();
                assert_eq!(item_values(&field["value"]), expected, "{field}");
            }
        )*};
    }
    check!(
        0x04: i8, 0x05: u8, 0x06: i16, 0x07: u16, 0x08: i32, 0x09: u32, 0x0a: i64, 0x0b: u64,
        0x0d: f64, 0x18: i64, 0x19: u64
    );
    let bytes: Vec<u8> = [-0.5f32, f32::NAN, 2.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let field = elements_of(0x0c << 16, 3, &bytes).field();
    let values = item_values(&field["value"]);
    assert_eq!(values, [json!(-0.5), json!("NaN"), json!(2.0)]);
    let field = elements_of(0x02 << 16, 3, &[0, 1, 2]).field();
    assert_eq!(item_values(&field["value"]), [false, true, true]);
    let field = elements_of(0x03 << 16, 2, &[0xac, 0x20, 0, 0xd8]).field();
    assert_eq!(
        item_values(&field["value"]),
        [
            json!({"code_unit": 0x20ac, "text": "€"}),
            json!({"code_unit": 0xd800})
        ]
    );
}

#[test]
fn an_array_has_its_address_class_length_and_element_type() {
    let mut inline = Inline::new("Unused", 1);
    let element = inline.memory.managed_type(INT, 3);
    let array = inline.array(element, 1, &[7, 0, 0, 0]);
    let class = u64::from_le_bytes(inline.memory.read(array, 8).unwrap().try_into().unwrap());
    assert_eq!(
        inline.field()["value"],
        json!({
            "address": hex(array),
            "managed_class": hex(class),
            "managed_type": {"name": "Item[]", "namespace": "Game"},
            "length": 1,
            "returned": 1,
            "truncated": false,
            "element_type": {
                "address": hex(element), "code": "0x8", "kind": "i4", "data": "0x3",
                "bits": "0x00080000", "byref": false, "value_type": true,
            },
            "items": [{"index": 0, "value": 7}],
        })
    );
}

#[test]
fn null_and_empty_arrays_differ() {
    let mut inline = elements_of(INT, 0, &[]);
    let value = inline.field()["value"].clone();
    assert_eq!(value["length"], 0);
    assert_eq!(value["truncated"], false);
    assert_eq!(value["items"], json!([]));
    inline.memory.pointer(inline.object + 0x18, 0);
    assert_eq!(inline.field().get("value"), Some(&Value::Null));
}

#[test]
fn arrays_are_cut_at_64_items() {
    for length in [63, 64, 65, 1000] {
        let bytes: Vec<u8> = (0..length as i32).flat_map(i32::to_le_bytes).collect();
        let value = elements_of(INT, length, &bytes).field()["value"].clone();
        let expected: Vec<_> = (0..length.min(64)).map(|v| json!(v)).collect();
        assert_eq!(item_values(&value), expected);
        assert_eq!(value["length"], length);
        assert_eq!(value["truncated"], length > 64);
        assert!(value.get("budget_exhausted").is_none(), "{value}");
    }
}

#[test]
fn a_bad_string_does_not_stop_the_items_after_it() {
    let mut inline = Inline::new("Unused", 1);
    let element = inline.memory.managed_type(STRING, 0);
    let units: Vec<u16> = "Ü😀".encode_utf16().collect();
    let text = string(&mut inline.memory, 3, &units);
    let empty = string(&mut inline.memory, 0, &[]);
    let negative = string(&mut inline.memory, -1, &[]);
    inline.pointers(element, &[text, 0, 0x13, HANDLE, negative, empty]);
    let value = inline.field()["value"].clone();
    let items = &value["items"];
    assert_eq!(value["returned"], 6, "{value}");
    assert_eq!(value["item_errors"], 3, "{value}");
    assert_eq!(items[0]["value"]["text"], "Ü😀");
    assert_eq!(items[1].get("value"), Some(&Value::Null));
    for (index, stage) in [
        (2, "managed_string"),
        (3, "managed_string_length"),
        (4, "managed_string_length"),
    ] {
        assert_eq!(items[index]["error"]["stage"], stage, "{value}");
        assert!(items[index].get("value").is_none());
    }
    assert_eq!(items[5]["value"]["text"], "");
}

#[test]
fn arrays_of_references_identify_each_object() {
    let mut inline = Inline::new("Unused", 1);
    let list = inline
        .memory
        .class("System.Collections.Generic", "List`1", inline.system[0]);
    let generic = inline.memory.allocate(0x20);
    inline.memory.pointer(generic + 0x18, list);
    inline.memory.pointer(list + 0x60, generic);
    let inner = inline.memory.managed_type(INT, 3);
    let classless = inline.memory.instance(0);
    for (bits, data) in [
        (CLASS, 5),
        (OBJECT_TYPE, 0),
        (GENERIC, generic),
        (SZARRAY, inner),
    ] {
        let element = inline.memory.managed_type(bits, data);
        let object = inline.object;
        inline.pointers(element, &[object, 0, object + 1, classless, object]);
        let value = inline.field()["value"].clone();
        let items = &value["items"];
        assert_eq!(value["item_errors"], 2, "{value}");
        for index in [0, 4] {
            let item = &items[index]["value"];
            assert_eq!(item["address"], hex(object), "{value}");
            assert_eq!(item["managed_type"]["name"], "Unit");
        }
        assert_eq!(items[1].get("value"), Some(&Value::Null));
        assert_eq!(items[2]["error"]["stage"], "managed_reference");
        assert_eq!(items[3]["value"]["address"], hex(classless));
        let error = &items[3]["value"]["managed_type_error"];
        assert_eq!(error["stage"], "managed_class", "{value}");
    }
    // Raw pointers are not followed.
    for code in [0x0f << 16, 0x1b << 16] {
        let element = inline.memory.managed_type(code, inner);
        inline.pointers(element, &[0x1235, 0]);
        let value = inline.field()["value"].clone();
        assert_eq!(
            item_values(&value),
            [json!({"address": "0x1235"}), Value::Null]
        );
    }
}

#[test]
fn arrays_of_enums_have_the_stride_of_their_integer() {
    macro_rules! check {
        ($($code:literal: $ty:ty),*) => {$(
            let mut inline = Inline::of_enum("Mode", $code << 16);
            let values = [<$ty>::MIN, 1 as $ty, <$ty>::MAX];
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            inline.array(inline.class + 0x20, 3, &bytes);
            let field = inline.field();
            let identity = json!({"name": "Mode", "namespace": "Game", "class": hex(inline.class)});
            assert_eq!(field["value"]["element_type"]["class"], identity, "{field}");
            let expected = values.map(|value| json!({"enum_type": identity, "value": value}));
            assert_eq!(item_values(&field["value"]), expected, "{field}");
        )*};
    }
    check!(
        0x04: i8, 0x05: u8, 0x06: i16, 0x07: u16, 0x08: i32, 0x09: u32, 0x0a: i64, 0x0b: u64
    );

    let mut inline = Inline::new("Mode", 2);
    let array = inline.array(inline.class + 0x20, 1, &[0; 4]);
    let error = inline.assert_error("managed_enum_value_field", "InvalidManagedClass");
    assert_eq!(error["array"], hex(array));
    assert_eq!(error["enum_type"]["name"], "Mode");
}

#[test]
fn the_class_of_an_array_settles_its_element_type_if_that_is_the_same() {
    let mut inline = Inline::of_enum("Mode", INT);
    inline.array(inline.class + 0x20, 1, &[6, 0, 0, 0]);
    for (data, resolved) in [(HANDLE, true), (HANDLE + 8, false)] {
        let element = inline.memory.managed_type(VALUE, data);
        let ty = inline.memory.managed_type(SZARRAY, element);
        inline.memory.field_type(inline.owner, 0, ty);
        if resolved {
            let field = inline.field();
            assert_eq!(field["value"]["items"][0]["value"]["value"], 6, "{field}");
        } else {
            inline.assert_array_state("element_type_unresolved", 1);
        }
    }
}

#[test]
fn arrays_of_structs_without_a_size_and_of_other_types_are_deferred() {
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    for length in [0, 3] {
        inline.array(inline.class + 0x20, length, &[0; 12]);
        let array = inline.assert_array_state("struct_array", length);
        assert_eq!(array["element_type"]["class"]["class"], hex(inline.class));
        let error = &array["element_size_error"];
        assert_eq!(error["stage"], "managed_struct_size_layout", "{error}");
    }
    for bits in [
        0x14 << 16,
        0x13 << 16,
        0x01 << 16,
        0x77 << 16,
        INT | 0x40 << 24,
    ] {
        let array =
            elements_of(bits, 2, &[0; 16]).assert_array_state("element_type_unsupported", 2);
        assert_eq!(array["element_type"]["bits"], format!("0x{bits:08x}"));
    }
    elements_of(VALUE, 2, &[0; 16]).assert_array_state("element_type_unresolved", 2);

    for element in [0, BASE + 4, HANDLE] {
        let mut inline = Inline::new("Unused", 1);
        inline.array(element, 2, &[0; 16]);
        let report = inspect_managed_object(&inline.memory, inline.object);
        let field = &report["fields"][0];
        assert_eq!(field["value_state"], "element_type_unknown", "{field}");
        assert_eq!(field["array"]["length"], 2);
        let error = &field["array"]["element_type_error"];
        assert_eq!(error["stage"], "managed_array_element_type");
        assert_eq!(report["fields"][1]["value"], 77);
    }
}

#[test]
fn an_impossible_length_or_array_is_an_error() {
    const INVALID: &str = "InvalidManagedArray";
    for length in [-1i64 as u64, i64::MIN as u64, 1 << 31, 1 << 32, 1 << 61] {
        let error = elements_of(INT, length, &[0; 8]).assert_error("managed_array_length", INVALID);
        assert!(error["array"].is_string(), "{error}");
    }
    // The longest array is possible, and what is not there is an error of its items.
    let value = elements_of(INT, i32::MAX as u64, &[0; 8]).field()["value"].clone();
    assert_eq!(value["length"], i32::MAX);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["returned"], 64);
    let items = value["items"].as_array().unwrap();
    let failed = items.iter().filter(|item| item.get("error").is_some());
    assert_eq!(value["item_errors"], failed.count(), "{value}");
    assert_eq!(items[1]["value"], 0);
    assert_eq!(items[63]["error"]["stage"], "managed_field_value");

    let mut inline = elements_of(INT, 1, &[0; 4]);
    let object = inline.object;
    for (pointer, stage, code) in [
        (8, "managed_array", INVALID),
        (object + 4, "managed_array", INVALID),
        (HANDLE, "managed_class", "ReadFailed"),
        // An object that is no array.
        (object, "managed_array_class", INVALID),
    ] {
        inline.memory.pointer(object + 0x18, pointer);
        inline.assert_error(stage, code);
    }
}

/// Has what is at the second address also at the first, where the user space ends.
struct High(UnityMemory, u64, u64);

impl MemoryAccess for High {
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
        match address.checked_sub(self.1) {
            Some(offset) => self.0.read(self.2 + offset, len),
            None => self.0.read(address, len),
        }
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

#[test]
fn an_array_ends_in_the_user_space() {
    const HIGH: u64 = 0x7fff_fffe_ffd0;
    // There is room for 4 integers after the header.
    for (length, fits) in [(4, true), (5, false), (i32::MAX as u64, false)] {
        let mut inline = Inline::new("Unused", 1);
        let element = inline.memory.managed_type(INT, 3);
        let array = inline.array(element, length, &[0; 32]);
        inline.memory.pointer(inline.object + 0x18, HIGH);
        let memory = High(inline.memory, HIGH, array);
        let report = inspect_managed_object(&memory, inline.object);
        let field = &report["fields"][0];
        if fits {
            assert_eq!(field["value"]["returned"], 4, "{field}");
        } else {
            let error = &field["value_error"];
            assert_eq!(error["stage"], "managed_array_length", "{field}");
            assert_eq!(error["error"]["code"], "InvalidManagedArray");
        }
    }
}

#[test]
fn arrays_are_read_across_pages() {
    let mut inline = Inline::new("Unused", 1);
    let element = inline.memory.managed_type(INT, 3);
    let array = inline.array(element, 4, &[0; 16]);
    let moved = inline.memory.allocate(0x2000).next_multiple_of(0x1000) + 0x1000 - 0x28;
    let header = inline.memory.read(array, 0x20).unwrap();
    inline.memory.put(moved, &header);
    for index in 0..4 {
        inline
            .memory
            .put(moved + 0x20 + index * 4, &[index as u8 + 1]);
    }
    inline.memory.pointer(inline.object + 0x18, moved);
    let mut memory = Paged(inline.memory);
    let report = inspect_managed_object(&memory, inline.object);
    assert_eq!(item_values(&report["fields"][0]["value"]), [1, 2, 3, 4]);

    // Without the second page, the items of the first one are kept.
    memory.0.0.truncate((moved + 0x28 - BASE) as usize);
    let report = inspect_managed_object(&memory, inline.object);
    let value = &report["fields"][0]["value"];
    assert_eq!(value["item_errors"], 2, "{value}");
    assert_eq!(value["items"][1]["value"], 2);
    for index in [2, 3] {
        let error = &value["items"][index]["error"];
        assert_eq!(error["stage"], "managed_field_value");
        assert_eq!(error["address"], hex(moved + 0x20 + index as u64 * 4));
    }
}

#[test]
fn all_arrays_of_an_object_share_their_limits() {
    // The same array in each of these fields.
    let report = |bits: u32, fields: usize, pointers: bool| {
        let mut inline = Inline::new("Unused", 1);
        let element = inline.memory.managed_type(bits, 0);
        let long = string(&mut inline.memory, 1024, &[0x61; 1024]);
        let array = if pointers {
            inline.pointers(element, &[long; 64])
        } else {
            inline.array(element, 64, &[0; 256])
        };
        let class = inline.memory.class("", "Many", 0);
        inline
            .memory
            .fields(class, &vec![("a", 0x10, SZARRAY, element); fields]);
        let object = inline.memory.instance(class);
        inline.memory.pointer(object + 0x10, array);
        inspect_managed_object(&inline.memory, object)
    };
    let many = report(INT, 18, false);
    for (index, field) in many["fields"].as_array().unwrap().iter().enumerate() {
        let value = &field["value"];
        assert_eq!(value["returned"], if index < 16 { 64 } else { 0 });
        assert_eq!(value["truncated"], index >= 16);
        assert_eq!(value.get("budget_exhausted").is_some(), index >= 16);
        assert_eq!(value["length"], 64);
    }

    let large = report(STRING, 4, true);
    let values = [0, 1, 2, 3].map(|index| &large["fields"][index]["value"]);
    assert_eq!(values[0]["returned"], 64);
    assert!(values[0].get("budget_exhausted").is_none());
    for value in &values[1..] {
        assert!(value["returned"].as_u64().unwrap() < 64);
        assert_eq!(value["truncated"], true);
        assert_eq!(value["budget_exhausted"], true);
    }
    let size: usize = values
        .iter()
        .flat_map(|value| value["items"].as_array().unwrap())
        .map(|item| item.to_string().len())
        .sum();
    assert!((120 * 1024..=128 * 1024).contains(&size), "{size}");
}

#[test]
fn an_array_in_a_struct_is_read() {
    let mut inline = Inline::of_struct(&[("items", 0x10, SZARRAY, 0), ("after", 0x18, INT, 0)]);
    let element = inline.memory.managed_type(INT, 3);
    let class = inline.memory.class("", "Int32[]", 0);
    inline.memory.own_type(class, SZARRAY, element);
    let array = inline.memory.allocate(0x28);
    inline.memory.instance_at(array, class);
    inline
        .memory
        .put(array + 0x18, &[2, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 6]);
    let ty = inline.memory.managed_type(SZARRAY, element);
    inline.memory.field_type(inline.class, 0, ty);
    inline.memory.pointer(inline.member(0x10), array);
    let field = inline.field();
    let members = &field["value"]["fields"];
    assert_eq!(item_values(&members[0]["value"]), [5, 6], "{field}");
    assert_eq!(members[1]["value"], 0);
}

#[test]
fn the_class_of_repeated_items_is_read_once() {
    let mut inline = Inline::new("Unused", 1);
    let class = inline.memory.class("Game", "Item", inline.system[0]);
    let items = [0; 64].map(|_| inline.memory.instance(class));
    let element = inline.memory.managed_type(CLASS, 5);
    inline.pointers(element, &items);
    let memory = Counted(inline.memory, class + 0x10, Default::default());
    let report = inspect_managed_object(&memory, inline.object);
    assert_eq!(report["fields"][0]["value"]["returned"], 64, "{report}");
    assert_eq!(memory.2.get(), 1);
}

/// An object whose first field is a `List<T>`, and `next` stays.
struct Listed {
    inline: Inline,
    class: u64,
    generic: u64,
    element: u64,
    list: u64,
    array: u64,
}

impl Listed {
    fn new(mut inline: Inline, element: u64, size: i32, capacity: u64, bytes: &[u8]) -> Self {
        let memory = &mut inline.memory;
        let (class, generic) = memory.list_class(inline.system[0], element);
        let (list, array) = memory.list(class, element, size, capacity, bytes);
        let ty = memory.managed_type(GENERIC, generic);
        memory.field_type(inline.owner, 0, ty);
        memory.pointer(inline.object + 0x18, list);
        Self {
            inline,
            class,
            generic,
            element,
            list,
            array,
        }
    }

    /// A list of integers that count from 1, which are in the whole array.
    fn of_ints(size: i32, capacity: u64) -> Self {
        let mut inline = Inline::new("Unused", 1);
        let element = inline.memory.managed_type(INT, 3);
        let bytes: Vec<u8> = (1..=capacity as i32).flat_map(i32::to_le_bytes).collect();
        Self::new(inline, element, size, capacity, &bytes)
    }

    fn of_pointers(mut inline: Inline, bits: u32, data: u64, pointers: &[u64]) -> Self {
        let element = inline.memory.managed_type(bits, data);
        let bytes: Vec<u8> = pointers.iter().flat_map(|p| p.to_le_bytes()).collect();
        let length = pointers.len();
        Self::new(inline, element, length as i32, length as u64, &bytes)
    }

    fn memory(&mut self) -> &mut UnityMemory {
        &mut self.inline.memory
    }

    fn value(&self) -> Value {
        let field = self.inline.field();
        assert!(field.get("value").is_some(), "{field}");
        field["value"].clone()
    }

    /// The error of the list, which always has its address.
    fn error(&self, stage: &str) -> Value {
        let error = self.inline.assert_error(stage, "InvalidManagedList");
        assert_eq!(error["list"]["address"], hex(self.list), "{error}");
        error
    }

    /// Makes the object one of a class that inherits the list and has these fields.
    fn inherit(&mut self, fields: &[(&str, i32, u32, u64)]) -> u64 {
        let parent = self.class;
        let class = self.memory().class("Game", "\u{e000}\u{200b}l", parent);
        self.memory().fields(class, fields);
        let list = self.list;
        self.memory().instance_at(list, class);
        class
    }
}

#[test]
fn a_list_has_its_size_as_length_and_nothing_past_it() {
    let listed = Listed::of_ints(2, 4);
    assert_eq!(
        listed.value(),
        json!({
            "address": hex(listed.list),
            "managed_class": hex(listed.class),
            "managed_type": {"name": "List`1", "namespace": "System.Collections.Generic"},
            "length": 2,
            "capacity": 4,
            "backing_array": hex(listed.array),
            "returned": 2,
            "truncated": false,
            "element_type": {
                "address": hex(listed.element), "code": "0x8", "kind": "i4", "data": "0x3",
                "bits": "0x00080000", "byref": false, "value_type": true,
            },
            "items": [{"index": 0, "value": 1}, {"index": 1, "value": 2}],
        })
    );
}

#[test]
fn null_empty_and_full_lists_differ() {
    for (size, capacity) in [(0, 0), (0, 4), (4, 4)] {
        let value = Listed::of_ints(size, capacity).value();
        assert_eq!(value["length"], size);
        assert_eq!(value["capacity"], capacity);
        assert_eq!(value["truncated"], false);
        assert_eq!(item_values(&value).len(), size as usize);
    }
    let mut listed = Listed::of_ints(1, 1);
    let field = listed.inline.object + 0x18;
    listed.memory().pointer(field, 0);
    assert_eq!(listed.value(), Value::Null);
    // Also if the class of the field could not be checked.
    let class = listed.class;
    listed.memory().pointer(class, 0);
    assert_eq!(listed.value(), Value::Null);
}

#[test]
fn lists_of_strings_enums_and_references_decode() {
    let mut inline = Inline::new("Unused", 1);
    let text = string(&mut inline.memory, 2, &[0x48, 0xe9]);
    let value = Listed::of_pointers(inline, STRING, 0, &[text, 0]).value();
    assert_eq!(value["items"][0]["value"]["text"], "H\u{e9}");
    assert_eq!(value["items"][1].get("value"), Some(&Value::Null));

    let inline = Inline::new("Unused", 1);
    let object = inline.object;
    let value = Listed::of_pointers(inline, CLASS, 5, &[object, 0]).value();
    assert_eq!(value["items"][0]["value"]["managed_type"]["name"], "Unit");
    assert_eq!(value["items"][1].get("value"), Some(&Value::Null));

    let inline = Inline::of_enum("Mode", 0x06 << 16);
    let element = inline.class + 0x20;
    let mut listed = Listed::new(inline, element, 2, 3, &[1, 0, 0xff, 0xff, 9, 0]);
    // The type in the metadata of the list is not the one that the class of the enum embeds.
    for copied in [false, true] {
        if copied {
            let copy = listed.memory().managed_type(VALUE, HANDLE);
            let ty = listed.memory().managed_type(SZARRAY, copy);
            let class = listed.class;
            listed.memory().field_type(class, 1, ty);
        }
        let values = item_values(&listed.value());
        assert_eq!(values.len(), 2);
        assert_eq!([&values[0]["value"], &values[1]["value"]], [1, -1]);
        assert_eq!(values[0]["enum_type"]["name"], "Mode");
    }
}

#[test]
fn a_bad_item_of_a_list_is_an_error_of_that_item() {
    let mut inline = Inline::new("Unused", 1);
    let text = string(&mut inline.memory, 1, &[0x61]);
    let value = Listed::of_pointers(inline, STRING, 0, &[0x13, text, HANDLE]).value();
    assert_eq!(value["returned"], 3);
    assert_eq!(value["item_errors"], 2, "{value}");
    assert_eq!(value["items"][0]["error"]["stage"], "managed_string");
    assert_eq!(value["items"][1]["value"]["text"], "a");
    assert_eq!(value["items"][2]["error"]["stage"], "managed_string_length");
}

#[test]
fn lists_are_cut_at_64_items_of_their_size() {
    for (size, capacity) in [(63, 128), (64, 128), (65, 128), (100, 100)] {
        let value = Listed::of_ints(size, capacity).value();
        let expected: Vec<_> = (1..=size.min(64)).map(|v| json!(v)).collect();
        assert_eq!(item_values(&value), expected);
        assert_eq!(value["length"], size);
        assert_eq!(value["capacity"], capacity);
        assert_eq!(value["truncated"], size > 64);
        assert!(value.get("budget_exhausted").is_none(), "{value}");
    }
}

#[test]
fn lists_and_arrays_share_the_limits_of_the_report() {
    let report = |bits: u32, fields: usize, strings: bool| {
        let mut inline = Inline::new("Unused", 1);
        let long = string(&mut inline.memory, 1024, &[0x61; 1024]);
        let mut listed = if strings {
            Listed::of_pointers(inline, bits, 0, &[long; 64])
        } else {
            Listed::of_ints(64, 64)
        };
        let (list, array) = (listed.list, listed.array);
        let (generic, element) = (listed.generic, listed.element);
        let pair = [
            ("list", 0x10, GENERIC, generic),
            ("array", 0x18, SZARRAY, element),
        ];
        let all: Vec<_> = pair.into_iter().cycle().take(fields).collect();
        let class = listed.memory().class("", "Many", 0);
        listed.memory().fields(class, &all);
        let object = listed.memory().instance(class);
        listed.memory().pointer(object + 0x10, list);
        listed.memory().pointer(object + 0x18, array);
        inspect_managed_object(&listed.inline.memory, object)
    };
    let many = report(INT, 18, false);
    for (index, field) in many["fields"].as_array().unwrap().iter().enumerate() {
        let value = &field["value"];
        assert_eq!(
            value["returned"],
            if index < 16 { 64 } else { 0 },
            "{field}"
        );
        assert_eq!(value["truncated"], index >= 16);
        assert_eq!(value.get("budget_exhausted").is_some(), index >= 16);
        assert_eq!(value["length"], 64);
    }
    let large = report(STRING, 3, true);
    let size: usize = (0..3)
        .flat_map(|index| large["fields"][index]["value"]["items"].as_array().unwrap())
        .map(|item| item.to_string().len())
        .sum();
    assert!((120 * 1024..=128 * 1024).contains(&size), "{size}");
    assert_eq!(large["fields"][2]["value"]["budget_exhausted"], true);
}

#[test]
fn an_invalid_list_size_keeps_what_is_known() {
    for size in [-1, i32::MIN, 5, i32::MAX] {
        let listed = Listed::of_ints(size, 4);
        let error = listed.error("managed_list_size");
        assert_eq!(error["address"], hex(listed.list + 0x18));
        assert_eq!(
            error["list"],
            json!({
                "address": hex(listed.list),
                "managed_class": hex(listed.class),
                "managed_type": {"name": "List`1", "namespace": "System.Collections.Generic"},
                "count": size,
                "capacity": 4,
                "backing_array": hex(listed.array),
            })
        );
    }
    // The array is not valid either.
    let mut listed = Listed::of_ints(-1, 4);
    let list = listed.list;
    listed.memory().pointer(list + 0x10, 0);
    let error = listed.error("managed_list_size");
    assert!(error["list"].get("capacity").is_none(), "{error}");
}

#[test]
fn a_list_without_a_valid_array_is_never_empty() {
    for size in [0, 2] {
        let mut listed = Listed::of_ints(size, 4);
        let (list, object) = (listed.list, listed.inline.object);
        for pointer in [0, 8, list + 4] {
            listed.memory().pointer(list + 0x10, pointer);
            let error = listed.error("managed_list_items");
            assert_eq!(error["list"]["count"], size);
            assert_eq!(error["list"]["backing_array"], hex(pointer));
        }
        for (pointer, stage, code) in [
            (object, "managed_array_class", "InvalidManagedArray"),
            (HANDLE, "managed_class", "ReadFailed"),
        ] {
            listed.memory().pointer(list + 0x10, pointer);
            let error = listed.inline.assert_error(stage, code);
            assert_eq!(error["list"]["count"], size);
            assert!(error["list"].get("capacity").is_none(), "{error}");
        }
        // An impossible length of the array.
        let array = listed.array;
        listed.memory().pointer(list + 0x10, array);
        listed.memory().pointer(array + 0x18, 1 << 31);
        let error = listed
            .inline
            .assert_error("managed_array_length", "InvalidManagedArray");
        assert_eq!(error["list"]["count"], size);
    }
    // An array with elements of another type.
    let mut listed = Listed::of_ints(2, 4);
    let (class, list) = (listed.class, listed.list);
    let bytes = listed.memory().managed_type(0x05 << 16, 0);
    let (_, other) = listed.memory().list(class, bytes, 4, 4, &[1; 4]);
    listed.memory().pointer(list + 0x10, other);
    assert_eq!(listed.error("managed_list_items")["list"]["capacity"], 4);
}

#[test]
fn a_list_that_cannot_be_read_is_an_error() {
    let mut listed = Listed::of_ints(1, 1);
    let field = listed.inline.object + 0x18;
    listed.memory().pointer(field, 0x13);
    let error = listed
        .inline
        .assert_error("managed_list", "InvalidManagedList");
    assert_eq!(error["list"], json!({"address": "0x13"}));
    listed.memory().pointer(field, HANDLE);
    let error = listed.inline.assert_error("managed_class", "ReadFailed");
    assert_eq!(error["list"], json!({"address": hex(HANDLE)}));

    // The size is past the end of the memory, and the array is not.
    let mut listed = Listed::of_ints(1, 7);
    let fields = listed.inline.memory.field_array(listed.class);
    let far = 0x7fff_0000i32.to_le_bytes();
    listed.memory().put(fields + 2 * 0x28 + 0x18, &far);
    let error = listed
        .inline
        .assert_error("managed_list_size", "ReadFailed");
    assert!(error["list"].get("count").is_none(), "{error}");
    assert_eq!(error["list"]["capacity"], 7);
}

#[test]
fn the_storage_of_a_list_is_found_by_its_declared_fields() {
    const ITEMS: (&str, i32, u32) = ("_items", 0x28, SZARRAY);
    const SIZE: (&str, i32, u32) = ("_size", 0x14, INT);
    let run = |fields: &[(&str, i32, u32)]| {
        let mut listed = Listed::of_ints(2, 4);
        let (class, element) = (listed.class, listed.element);
        let (list, array) = (listed.list, listed.array);
        let fields: Vec<_> = fields
            .iter()
            .map(|&(name, offset, bits)| (name, offset, bits, element))
            .collect();
        listed.memory().fields(class, &fields);
        // What is at the usual offsets is wrong.
        listed.memory().pointer(list + 0x10, 0);
        listed.memory().put(list + 0x14, &3i32.to_le_bytes());
        listed.memory().put(list + 0x18, &(-1i32).to_le_bytes());
        listed.memory().pointer(list + 0x28, array);
        listed
    };
    let shared = ("_items", 0, SZARRAY | STATIC);
    for fields in [&[SIZE, ITEMS][..], &[shared, ITEMS, SIZE]] {
        assert_eq!(item_values(&run(fields).value()), [1, 2, 3]);
    }
    let cases: [&[(&str, i32, u32)]; 12] = [
        &[],
        &[ITEMS],
        &[SIZE],
        &[("\u{e000}", 0x28, SZARRAY), ("\u{e001}", 0x14, INT)],
        &[ITEMS, ("size", 0x14, INT)],
        &[ITEMS, ITEMS, SIZE],
        &[ITEMS, SIZE, SIZE],
        &[shared, SIZE],
        &[("_items", 0x28, CLASS), SIZE],
        &[ITEMS, ("_size", 0x14, 0x09 << 16)],
        &[ITEMS, ("_size", 8, INT)],
        &[ITEMS, ("_size", 0x14, INT | 0x40 << 24)],
    ];
    for fields in cases {
        let listed = run(fields);
        let error = listed.error("managed_list_fields");
        assert_eq!(error["list"]["managed_class"], hex(listed.class));
    }
    // A field without a name could be the second of one of them.
    let mut listed = run(&[ITEMS, SIZE, ("lost", 0x30, INT)]);
    let fields = listed.inline.memory.field_array(listed.class);
    listed.memory().pointer(fields + 2 * 0x28, 0);
    listed
        .inline
        .assert_error("managed_field_name", "InvalidManagedClass");
    let class = listed.class;
    listed.memory().pointer(class + 0x80, 0);
    let error = listed
        .inline
        .assert_error("managed_fields", "InvalidManagedClass");
    assert_eq!(error["list"]["address"], hex(listed.list));
}

#[test]
fn a_class_that_inherits_a_list_needs_its_storage_to_be_the_only_one() {
    let mut listed = Listed::of_ints(2, 4);
    let class = listed.inherit(&[("\u{e000}", 0x28, INT, 0), ("_size", 0, INT | STATIC, 0)]);
    let value = listed.value();
    assert_eq!(item_values(&value), [1, 2]);
    assert_eq!(value["managed_class"], hex(class));
    assert_eq!(value["managed_type"]["name"], "\u{e000}\u{200b}l");
    // Such a class as the type of the field.
    let generic = listed.memory().allocate(0x20);
    listed.memory().pointer(generic + 0x18, class);
    listed.memory().pointer(class + 0x60, generic);
    let ty = listed.memory().managed_type(GENERIC, generic);
    let owner = listed.inline.owner;
    listed.memory().field_type(owner, 0, ty);
    assert_eq!(item_values(&listed.value()), [1, 2]);

    for field in [("_size", 0x28, INT, 0), ("_items", 0x28, SZARRAY, 0)] {
        let mut listed = Listed::of_ints(2, 4);
        let class = listed.inherit(&[field]);
        let error = listed.error("managed_list_fields");
        assert_eq!(error["list"]["managed_class"], hex(class));

        // The one that the list should have itself.
        let (list, element) = (listed.class, listed.element);
        let other = if field.0 == "_size" {
            ("_items", 0x10, SZARRAY, element)
        } else {
            ("_size", 0x18, INT, 0)
        };
        listed.memory().fields(list, &[other]);
        listed.error("managed_list_fields");
    }
}

#[test]
fn only_a_list_of_the_core_library_is_read() {
    // These are certainly something else, so they are references.
    let mut other_image = Listed::of_ints(2, 4);
    let class = other_image.class;
    other_image.memory().image(class, "Assembly-CSharp.dll");
    let renamed = |offset: u64, name: &[u8]| {
        let mut listed = Listed::of_ints(2, 4);
        let text = listed.memory().allocate(0x40);
        listed.memory().put(text, name);
        let class = listed.class;
        listed.memory().pointer(class + offset, text);
        listed
    };
    for listed in [
        other_image,
        renamed(0x10, "\u{e000}`1".as_bytes()),
        renamed(0x10, b"HashSet`1"),
        renamed(0x18, b"Game"),
    ] {
        let value = listed.value();
        assert_eq!(value["address"], hex(listed.list));
        assert_eq!(value["managed_class"], hex(listed.class));
        assert_eq!(value.as_object().unwrap().len(), 3, "{value}");
    }

    // Nothing says which library this is from.
    let mut listed = Listed::of_ints(2, 4);
    let class = listed.class;
    listed.memory().pointer(class, 0);
    listed.error("managed_list_image");
    listed.memory().pointer(class, HANDLE);
    let error = listed
        .inline
        .assert_error("managed_list_image", "ReadFailed");
    assert_eq!(error["list"]["managed_class"], hex(class));

    // The object is not the list that the type of the field promises.
    let mut listed = Listed::of_ints(2, 4);
    let (list, owner) = (listed.list, listed.inline.owner);
    listed.memory().instance_at(list, owner);
    let error = listed.error("managed_list_class");
    assert_eq!(error["list"]["managed_type"]["name"], "Unit");

    // Nor one of a generic instance, or of the core library.
    let element = listed.element;
    let object_class = listed.inline.system[0];
    let (other, generic) = listed.memory().list_class(object_class, element);
    listed.memory().instance_at(list, other);
    assert_eq!(listed.value()["managed_class"], hex(other));
    for cached in [0, owner] {
        listed.memory().pointer(generic + 0x18, cached);
        listed.error("managed_list_class");
    }
    listed.memory().pointer(generic + 0x18, other);
    listed.memory().image(other, "Assembly-CSharp.dll");
    listed.error("managed_list_class");
}

#[test]
fn lists_of_structs_without_a_size_and_of_unknown_types_are_deferred() {
    let inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    let (class, element) = (inline.class, inline.class + 0x20);
    let mut listed = Listed::new(inline, element, 2, 4, &[0; 16]);
    let offset = 0x18i32.to_le_bytes();
    let fields = listed.inline.memory.field_array(listed.inline.owner);
    listed.memory().put(fields + 0x18, &offset);
    let field = listed.inline.field();
    assert_eq!(field["value_state"], "struct_array", "{field}");
    let list = &field["list"];
    assert_eq!(list["address"], hex(listed.list));
    assert_eq!(list["length"], 2);
    assert_eq!(list["capacity"], 4);
    assert_eq!(list["element_type"]["class"]["class"], hex(class));
    assert!(list.get("items").is_none() && field.get("array").is_none());

    let mut inline = Inline::new("Unused", 1);
    let element = inline.memory.managed_type(VALUE, 3);
    let field = Listed::new(inline, element, 1, 1, &[0; 8]).inline.field();
    assert_eq!(field["value_state"], "element_type_unresolved", "{field}");
    assert_eq!(field["list"]["length"], 1);
}

#[test]
fn a_list_in_a_struct_is_read() {
    let mut inline = Inline::of_struct(&[("items", 0x10, GENERIC, 0), ("after", 0x18, INT, 0)]);
    let element = inline.memory.managed_type(INT, 3);
    let (class, generic) = inline.memory.list_class(inline.system[0], element);
    let (list, _) = inline
        .memory
        .list(class, element, 1, 2, &[5, 0, 0, 0, 6, 0, 0, 0]);
    let ty = inline.memory.managed_type(GENERIC, generic);
    inline.memory.field_type(inline.class, 0, ty);
    inline.memory.pointer(inline.member(0x10), list);
    inline.memory.put(inline.member(0x18), &[8]);
    let field = inline.field();
    let members = &field["value"]["fields"];
    assert_eq!(item_values(&members[0]["value"]), [5], "{field}");
    assert_eq!(members[0]["value"]["capacity"], 2);
    assert_eq!(members[1]["value"], 8);
}

#[test]
fn lists_that_are_items_are_references() {
    let mut inline = Inline::new("Unused", 1);
    let int = inline.memory.managed_type(INT, 3);
    let (class, generic) = inline.memory.list_class(inline.system[0], int);
    let (inner, _) = inline.memory.list(class, int, 1, 1, &[5, 0, 0, 0]);
    let expected = json!({
        "address": hex(inner),
        "managed_class": hex(class),
        "managed_type": {"name": "List`1", "namespace": "System.Collections.Generic"},
    });
    let listed = Listed::of_pointers(inline, GENERIC, generic, &[inner, 0]);
    assert_eq!(
        item_values(&listed.value()),
        [expected.clone(), Value::Null]
    );

    let mut inline = listed.inline;
    let element = inline.memory.managed_type(GENERIC, generic);
    inline.pointers(element, &[inner]);
    assert_eq!(item_values(&inline.field()["value"]), [expected]);
}

#[test]
fn the_fields_of_a_repeated_list_class_are_read_once() {
    let mut listed = Listed::of_ints(1, 1);
    let (owner, generic, list) = (listed.inline.owner, listed.generic, listed.list);
    let object = listed.inline.object;
    listed.memory().fields(
        owner,
        &[("a", 0x18, GENERIC, generic), ("b", 0x20, GENERIC, generic)],
    );
    listed.memory().pointer(object + 0x20, list);
    let fields = listed.inline.memory.field_array(listed.class);
    let memory = Counted(listed.inline.memory, fields, Default::default());
    let report = inspect_managed_object(&memory, object);
    for index in [0, 1] {
        assert_eq!(item_values(&report["fields"][index]["value"]), [1]);
    }
    assert_eq!(memory.2.get(), 1);
}

/// Where the known versions of an `Il2CppClass` have `instance_size` and `element_size`.
const SIZE_LAYOUTS: [(u64, u64); 6] = [
    (0xe8, 0xf0),
    (0xec, 0xf4),
    (0xf0, 0xf8),
    (0xf4, 0xfc),
    (0xf8, 0x100),
    (0xf8, 0x104),
];
const SIZES: (u64, u64) = SIZE_LAYOUTS[4];

impl Inline {
    /// Gives the classes around `array` the sizes that they have if its structs have `size` bytes.
    fn sized(&mut self, array: u64, layout: (u64, u64), size: u32) -> u64 {
        for class in [self.system[0], self.system[1]] {
            self.memory.sizes(class, layout, 0x10, 0, 0);
        }
        self.memory.sizes(self.class, layout, 0x10 + size, 0, 0);
        let class = self.class_of(array);
        self.memory.sizes(class, layout, 0x20, size, -1);
        class
    }

    fn class_of(&self, object: u64) -> u64 {
        let at = (object - BASE) as usize;
        u64::from_le_bytes(self.memory.0[at..at + 8].try_into().unwrap())
    }

    /// An array of the struct of `of_struct`, each with `size` of these bytes.
    fn structs(&mut self, length: u64, size: u32, bytes: &[u8]) -> u64 {
        let array = self.array(self.class + 0x20, length, bytes);
        self.sized(array, SIZES, size);
        array
    }

    fn size_error(&self, stage: &str) -> Value {
        let array = self.assert_array_state("struct_array", 2);
        assert!(array.get("element_size").is_none(), "{array}");
        let error = array["element_size_error"].clone();
        assert_eq!(error["stage"], stage, "{error}");
        error
    }
}

fn ints(values: impl IntoIterator<Item = i32>) -> Vec<u8> {
    values.into_iter().flat_map(i32::to_le_bytes).collect()
}

/// A struct of 0x30 bytes with a member of every kind, and the bytes of three of them. The string
/// of the second is not one.
fn mixed() -> (Inline, Vec<u8>) {
    let mut inline = Inline::of_struct(&[
        ("id", 0x10, INT, 0),
        ("name", 0x18, STRING, 0),
        ("mode", 0x20, VALUE, 0),
        ("owner", 0x28, CLASS, 0),
        ("inner", 0x30, VALUE, 0),
        ("last", 0x38, INT, 0),
    ]);
    let (value, parent) = (inline.system[1], inline.system[2]);
    let (_, mode) = inline.value_class("Mode", parent, &[("value__", 0x10, INT, 0)]);
    let (_, inner) = inline.value_class("Inner", value, &[("x", 0x10, INT, 0)]);
    inline.memory.field_type(inline.class, 2, mode);
    inline.memory.field_type(inline.class, 4, inner);
    let text = string(&mut inline.memory, 2, &[0x48, 0x69]);
    let mut bytes = Vec::new();
    for index in 0..3u64 {
        let name = if index == 1 { 0x13 } else { text };
        for word in [
            index,
            name,
            10 + index,
            inline.object,
            20 + index,
            30 + index,
        ] {
            bytes.extend(word.to_le_bytes());
        }
    }
    (inline, bytes)
}

fn assert_mixed(inline: &Inline, value: &Value) {
    assert_eq!(value["element_size"], 0x30, "{value}");
    assert_eq!(value["truncated"], false, "{value}");
    let items = item_values(value);
    assert_eq!(items.len(), 3);
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["struct_type"]["class"], hex(inline.class), "{item}");
        let fields = &item["fields"];
        assert_eq!(fields[0]["value"], index, "{item}");
        if index == 1 {
            assert_eq!(fields[1]["value_error"]["stage"], "managed_string");
        } else {
            assert_eq!(fields[1]["value"]["text"], "Hi", "{item}");
        }
        assert_eq!(fields[2]["value"]["value"], 10 + index, "{item}");
        assert_eq!(fields[2]["value"]["enum_type"]["name"], "Mode");
        assert_eq!(fields[3]["value"]["address"], hex(inline.object), "{item}");
        assert_eq!(fields[4]["value"]["fields"][0]["value"], 20 + index);
        assert_eq!(fields[5]["value"], 30 + index, "{item}");
    }
}

#[test]
fn structs_in_arrays_and_lists_decode_with_every_known_layout() {
    for layout in SIZE_LAYOUTS {
        let (mut inline, bytes) = mixed();
        let array = inline.array(inline.class + 0x20, 3, &bytes);
        inline.sized(array, layout, 0x30);
        assert_mixed(&inline, &inline.field()["value"]);

        let (inline, mut bytes) = mixed();
        let element = inline.class + 0x20;
        // What is after the size of the list is not read.
        bytes.extend([0xff; 0x30]);
        let mut listed = Listed::new(inline, element, 3, 4, &bytes);
        let fields = listed.inline.memory.field_array(listed.inline.owner);
        listed.memory().put(fields + 0x18, &0x18i32.to_le_bytes());
        let array = listed.array;
        listed.inline.sized(array, layout, 0x30);
        let value = listed.value();
        assert_eq!(value["capacity"], 4);
        assert_mixed(&listed.inline, &value);
    }
}

#[test]
fn inherited_members_of_structs_in_arrays_decode() {
    let mut inline = Inline::of_struct(&[("\u{e000}\u{200b}y", 0x14, INT, 0)]);
    let parent = inline.system[1];
    let (base, _) = inline.value_class("\u{e001}", parent, &[("x", 0x10, INT, 0)]);
    inline.memory.pointer(inline.class + 0x58, base);
    inline.structs(2, 8, &ints(1..=4));
    let items = item_values(&inline.field()["value"]);
    for (item, [x, y]) in items.iter().zip([[1, 2], [3, 4]]) {
        assert_eq!(item["struct_type"]["name"], "\u{e000}\u{200b}s");
        assert_eq!(names(item), ["x", "\u{e000}\u{200b}y"]);
        assert_eq!(item["fields"][0]["value"], x, "{item}");
        assert_eq!(item["fields"][1]["value"], y, "{item}");
    }
}

#[test]
fn items_whose_fields_cannot_be_listed_count_as_errors() {
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    inline.structs(2, 4, &ints([1, 2]));
    inline.memory.pointer(inline.class + 0x80, UNREADABLE);
    let value = inline.field()["value"].clone();
    assert_eq!(value["item_errors"], 2, "{value}");
    assert_eq!(item_values(&value).len(), 2);
}

#[test]
fn structs_of_a_size_that_is_not_certain_are_not_read() {
    const LAYOUT: &str = "managed_struct_size_layout";
    let new = || {
        let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
        let array = inline.structs(2, 4, &ints([1, 2]));
        let class = inline.class_of(array);
        (inline, class)
    };
    assert_eq!(item_values(&new().0.field()["value"]).len(), 2);

    // Both classes agree on these sizes, but no struct has them.
    for instance in [0, 8, 0xf, 0x10, 0x10 + 64 * 1024 + 1, 1 << 31, u32::MAX] {
        let (mut inline, array) = new();
        let class = inline.class;
        inline.memory.sizes(class, SIZES, instance, 0, 0);
        let size = instance.wrapping_sub(0x10);
        inline.memory.sizes(array, SIZES, 0x20, size, -1);
        inline.size_error("managed_struct_size");
    }
    for size in [0, 3, 8, 0x14, u32::MAX] {
        let (mut inline, array) = new();
        inline.memory.sizes(array, SIZES, 0x20, size, -1);
        let error = inline.size_error("managed_array_element_size");
        assert_eq!(error["error"]["code"], "InvalidManagedElementSize");
    }

    // No layout is right.
    let (mut inline, array) = new();
    inline.memory.sizes(array, SIZES, 0x20, 4, 0);
    inline.size_error(LAYOUT);
    for index in [0, 1] {
        let (mut inline, _) = new();
        let class = inline.system[index];
        inline.memory.sizes(class, SIZES, 0x18, 0, 0);
        inline.size_error(LAYOUT);
    }
    // Two are.
    let (mut inline, array) = new();
    inline.memory.put(array + 0x108, &[0xff; 4]);
    inline.size_error(LAYOUT);
    // The parents do not show one.
    let (mut inline, _) = new();
    let value_type = inline.system[1];
    inline.memory.pointer(value_type + 0x58, 0);
    inline.size_error(LAYOUT);
}

#[test]
fn the_largest_structs_are_64_kib() {
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    let mut bytes = vec![0; 2 * 64 * 1024];
    bytes[64 * 1024] = 9;
    inline.structs(2, 64 * 1024, &bytes);
    let items = item_values(&inline.field()["value"]);
    assert_eq!(items[1]["fields"][0]["value"], 9);

    // With the longest array they still have to end at a user-space address.
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    inline.structs(i32::MAX as u64, 64 * 1024, &[0; 8]);
    inline.assert_error("managed_array_length", "InvalidManagedArray");
}

#[test]
fn the_array_has_to_be_one_of_the_declared_struct() {
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    let array = inline.structs(2, 4, &ints([1, 2]));
    let array_class = inline.class_of(array);
    let parent = inline.system[1];
    let (_, other) = inline.value_class("Other", parent, &[("x", 0x10, INT, 0)]);
    let int = inline.memory.managed_type(INT, 3);
    for element in [other, int] {
        inline.memory.own_type(array_class, SZARRAY, element);
        inline.size_error("managed_array_element_class");
    }

    // A type that only refers to the metadata is known if the class of the array has the same.
    inline
        .memory
        .own_type(array_class, SZARRAY, inline.class + 0x20);
    for (data, resolved) in [(HANDLE, true), (HANDLE + 8, false)] {
        let element = inline.memory.managed_type(VALUE | VALUE_TYPE, data);
        let ty = inline.memory.managed_type(SZARRAY, element);
        inline.memory.field_type(inline.owner, 0, ty);
        if resolved {
            assert_eq!(item_values(&inline.field()["value"]).len(), 2);
        } else {
            inline.assert_array_state("element_type_unresolved", 2);
        }
    }
}

#[test]
fn at_most_64_structs_of_an_array_are_read() {
    for length in [0, 64, 65] {
        let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
        inline.structs(length, 4, &ints(0..length as i32));
        let value = &inline.field()["value"];
        let items = item_values(value);
        assert_eq!(items.len() as u64, length.min(64));
        assert_eq!(value["truncated"], length == 65);
        assert!(value.get("budget_exhausted").is_none());
        for (index, item) in items.iter().enumerate() {
            assert_eq!(item["fields"][0]["value"], index);
        }
    }
}

#[test]
fn structs_in_arrays_share_the_limits_of_the_report() {
    // The same array of 64 structs in two fields.
    let report = |members: usize| {
        let mut inline = Inline::of_struct(&vec![("x", 0x10, INT, 0); members]);
        let array = inline.structs(64, 4, &ints(0..64));
        let class = inline.memory.class("", "Many", 0);
        let fields = vec![("a", 0x10, SZARRAY, inline.class + 0x20); 2];
        inline.memory.fields(class, &fields);
        let object = inline.memory.instance(class);
        inline.memory.pointer(object + 0x10, array);
        let report = inspect_managed_object(&inline.memory, object);
        assert_eq!(report, inspect_managed_object(&inline.memory, object));
        report
    };
    for members in [1, 40, 100, 512] {
        let report = report(members);
        let values = [0, 1].map(|index| &report["fields"][index]["value"]);
        let size: usize = values
            .iter()
            .flat_map(|value| value["items"].as_array().unwrap())
            .map(|item| item.to_string().len())
            .sum();
        assert!(size <= 128 * 1024, "{size}");
        assert!(report.to_string().len() < 160 * 1024);
        for value in values {
            let all = item_values(value).len() == 64;
            assert_eq!(value["truncated"], !all);
            assert_eq!(value.get("budget_exhausted").is_some(), !all);
            assert!(all == (members == 1), "{members}");
        }
    }
}

#[test]
fn large_structs_that_are_not_reported_use_up_the_members() {
    // Each struct is too large for what an array may add, so only the members limit the work.
    let mut fields = vec![("x", 0x10, INT, 0); 512];
    let long = "n".repeat(250);
    fields.iter_mut().for_each(|field| field.0 = &long);
    let mut inline = Inline::of_struct(&fields);
    let array = inline.structs(1, 4, &[0; 4]);
    let class = inline.memory.class("", "Many", 0);
    let element = inline.class + 0x20;
    inline
        .memory
        .fields(class, &vec![("a", 0x10, SZARRAY, element); 20]);
    let object = inline.memory.instance(class);
    inline.memory.pointer(object + 0x10, array);
    let memory = Counted(inline.memory, array + 0x20, Default::default());
    let report = inspect_managed_object(&memory, object);
    for field in report["fields"].as_array().unwrap() {
        assert_eq!(field["value"]["returned"], 0);
        assert_eq!(field["value"]["budget_exhausted"], true);
    }
    assert_eq!(memory.2.get(), 4096);
}

#[test]
fn arrays_in_structs_in_arrays_are_read_to_the_depth_limit() {
    let mut inline = Inline::of_struct(&[
        ("next", 0x10, SZARRAY, 0),
        ("ints", 0x18, SZARRAY, 0),
        ("id", 0x20, INT, 0),
    ]);
    let int = inline.memory.managed_type(INT, 3);
    let int_class = inline.memory.class("", "Int32[]", 0);
    inline.memory.own_type(int_class, SZARRAY, int);
    let numbers = inline.memory.allocate(0x28);
    inline.memory.instance_at(numbers, int_class);
    inline.memory.pointer(numbers + 0x18, 2);
    inline.memory.put(numbers + 0x20, &ints([5, 6]));
    for (index, element) in [(0, inline.class + 0x20), (1, int)] {
        let ty = inline.memory.managed_type(SZARRAY, element);
        inline.memory.field_type(inline.class, index, ty);
    }
    let array = inline.structs(2, 0x18, &[0; 0x30]);
    for index in 0..2 {
        let item = array + 0x20 + index * 0x18;
        // The array is in its own items.
        inline.memory.pointer(item, array);
        inline.memory.pointer(item + 8, numbers);
        inline.memory.put(item + 0x10, &[7 + index as u8]);
    }
    let field = inline.field();
    let mut value = &field["value"];
    for _ in 0..4 {
        let items = value["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{value}");
        for (index, item) in items.iter().enumerate() {
            let fields = &item["value"]["fields"];
            assert_eq!(item_values(&fields[1]["value"]), [5, 6], "{item}");
            assert_eq!(fields[2]["value"], 7 + index, "{item}");
        }
        value = &items[1]["value"]["fields"][0]["value"];
    }
    for (index, item) in value["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(item["index"], index);
        assert_eq!(item["value_state"], "struct_depth_limit", "{item}");
        assert_eq!(item["struct_type"]["class"], hex(inline.class));
    }

    // With many items the report stays within its limits.
    let bytes: Vec<u8> = [array, numbers, 1]
        .map(u64::to_le_bytes)
        .concat()
        .repeat(64);
    let many = inline.structs(64, 0x18, &bytes);
    for index in 0..64 {
        inline.memory.pointer(many + 0x20 + index * 0x18, many);
    }
    let field = inline.field();
    assert!(field.to_string().len() < 160 * 1024);
    assert!(field["value"]["returned"].as_u64().unwrap() > 0);
    assert_eq!(field["value"]["budget_exhausted"], true);
}

/// The states, errors' stages or values of the fields of a report or struct.
fn outcomes(report: &Value) -> Vec<Value> {
    let fields = report["fields"].as_array().unwrap();
    fields
        .iter()
        .map(|field| match field.get("value_error") {
            Some(error) => error["stage"].clone(),
            None => field.get("value_state").unwrap_or(&field["value"]).clone(),
        })
        .collect()
}

#[test]
fn static_fields_of_every_supported_kind_decode() {
    let mut inline = Inline::of_enum("Mode", 0x07 << 16);
    let [base, value_type, _] = inline.system;
    // The type of a static field has the static bit, so it is never the one that a class embeds. Only
    // a generic instance leads to its class.
    let mode_class = inline.class;
    let (spot_class, _) = inline.value_class(
        "Spot",
        value_type,
        &[("x", 0x10, INT, 0), ("y", 0x14, INT, 0)],
    );
    let memory = &mut inline.memory;
    let [mode, spot] = [mode_class, spot_class].map(|class| {
        let generic = memory.allocate(0x20);
        memory.pointer(generic + 0x18, class);
        memory.pointer(class + 0x60, generic);
        generic
    });
    let element = memory.managed_type(INT, 0);
    let (list_class, generic) = memory.list_class(base, element);
    let words: Vec<u8> = [4i32, 5, 6]
        .into_iter()
        .flat_map(i32::to_le_bytes)
        .collect();
    let (list, array) = memory.list(list_class, element, 2, 3, &words);
    let text = string(memory, 2, &[0x48, 0xe9]);
    let class = memory.class("Game", "\u{e000}\u{200b}c", base);
    memory.fields(
        class,
        &[
            // The first is where an object would have its header.
            ("\u{e000}a", 0, INT | STATIC, 0),
            ("text", 0x8, STRING | STATIC, 0),
            ("mode", 0x10, GENERIC | VALUE_TYPE | STATIC, mode),
            ("owner", 0x18, CLASS | STATIC, 0),
            ("none", 0x20, CLASS | STATIC, 0),
            ("spot", 0x28, GENERIC | VALUE_TYPE | STATIC, spot),
            ("array", 0x30, SZARRAY | STATIC, element),
            ("list", 0x38, GENERIC | STATIC, generic),
            ("own", 0x10, INT, 0),
            // Its data is a metadata handle, which is not followed.
            ("plain", 0x28, VALUE | STATIC, HANDLE),
        ],
    );
    let object = memory.instance(class);
    memory.put(object + 0x10, &[99]);
    let storage = memory.statics(class, 0x40);
    memory.put(storage, &(-3i32).to_le_bytes());
    memory.pointer(storage + 0x8, text);
    memory.put(storage + 0x10, &[0x34, 0x12, 0xff]);
    memory.pointer(storage + 0x18, object);
    memory.put(storage + 0x28, &[7, 0, 0, 0, 8]);
    memory.pointer(storage + 0x30, array);
    memory.pointer(storage + 0x38, list);

    let report = inspect_managed_object(memory, object);
    assert_eq!(report["ok"], true, "{report}");
    let value = |index: usize| &report["fields"][index]["value"];
    assert_eq!(report["fields"][0]["placement"], "static");
    assert_eq!(value(0), -3, "{report}");
    assert_eq!(value(1)["text"], "H\u{e9}");
    assert_eq!(value(2)["value"], 0x1234, "{report}");
    assert_eq!(value(2)["enum_type"]["name"], "Mode");
    assert_eq!(value(3)["address"], hex(object));
    assert_eq!(value(3)["managed_type"], report["type"]);
    assert_eq!(report["fields"][4].get("value"), Some(&Value::Null));
    assert_eq!(value(5)["struct_type"]["name"], "Spot", "{report}");
    assert_eq!(outcomes(value(5)), [7, 8]);
    assert_eq!(value(6)["length"], 3, "{report}");
    assert_eq!(value(6)["items"][2], json!({"index": 2, "value": 6}));
    assert_eq!(value(7)["length"], 2, "{report}");
    assert_eq!(value(7)["capacity"], 3);
    assert_eq!(value(7)["items"][1], json!({"index": 1, "value": 5}));
    assert_eq!(value(8), 99);
    assert_eq!(report["fields"][9]["value_state"], "value_type_unresolved");
    assert_eq!(
        report["values"],
        json!({"decoded": 9, "metadata_only": 1, "errors": 0})
    );
}

#[test]
fn each_class_has_its_own_static_storage() {
    let mut memory = UnityMemory::new();
    let base = memory.class("Game", "\u{e000}b", 0);
    let middle = memory.class("Game", "Middle", base);
    let leaf = memory.class("Game", "\u{e000}c", middle);
    for class in [base, middle, leaf] {
        memory.fields(class, &[("\u{200b}s", 0x8, INT | STATIC, 0)]);
    }
    let object = memory.instance(leaf);
    for (class, value) in [(base, 1), (leaf, 3)] {
        let storage = memory.statics(class, 0x10);
        memory.put(storage + 8, &[value]);
    }
    // The storage that the others have does not stand in for a missing one.
    let report = inspect_managed_object(&memory, object);
    assert_eq!(
        outcomes(&report),
        [json!(1), json!("static_unavailable"), json!(3)],
        "{report}"
    );
    let storage = memory.statics(middle, 0x10);
    memory.put(storage + 8, &[2]);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(outcomes(&report), [1, 2, 3], "{report}");
    for (index, class) in [base, middle, leaf].into_iter().enumerate() {
        let declaring = &report["fields"][index]["declaring_class"];
        assert_eq!(declaring["class"], hex(class));
    }
}

#[test]
fn bad_static_storage_is_an_error_of_the_static_fields_only() {
    let fields = [
        ("shared", 0, INT | STATIC, 0),
        ("far", 0x7fff_0000, INT | STATIC, 0),
        ("per_thread", -1, INT | STATIC, 0),
        ("constant", 0, INT | LITERAL, 0),
        ("good", 0x10, INT, 0),
    ];
    let (mut memory, object, class) = object(&fields);
    memory.put(object + 0x10, &[5]);
    let storage = memory.allocate(0x10);
    memory.put(storage, &[6]);
    let (fields, address, value) = (
        json!("managed_static_fields"),
        json!("managed_static_address"),
        json!("managed_field_value"),
    );
    let none = json!("static_unavailable");
    for (pointer, shared, far) in [
        (0, &none, &none),
        (8, &fields, &fields),
        (storage + 4, &fields, &fields),
        (u64::MAX - 7, &fields, &fields),
        (0x7fff_ffff_0000, &fields, &fields),
        // The far field would be past the end of user space.
        (0x7fff_fffe_fff8, &value, &address),
        (HANDLE, &value, &value),
        (storage, &json!(6), &value),
    ] {
        memory.pointer(class + 0xb8, pointer);
        let report = inspect_managed_object(&memory, object);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["field_errors"], 0);
        assert_eq!(
            outcomes(&report),
            [
                shared.clone(),
                far.clone(),
                json!("thread_static"),
                json!("literal"),
                json!(5)
            ],
            "{report}"
        );
        for field in &report["fields"].as_array().unwrap()[..2] {
            let error = &field["value_error"];
            if error["stage"] == fields {
                assert_eq!(error["address"], hex(pointer));
                assert_eq!(error["error"]["code"], "InvalidManagedStatic");
            } else if error["stage"] == value {
                let offset = field["offset"].as_u64().unwrap();
                assert_eq!(error["address"], hex(pointer + offset));
                assert_eq!(error["error"]["code"], "ReadFailed");
            }
        }
    }
}

#[test]
fn an_unreadable_static_pointer_is_an_error_of_each_static_field() {
    let (mut memory, object, class) = object(&[
        ("a", 0, INT | STATIC, 0),
        ("b", 4, INT | STATIC, 0),
        ("good", 0x10, INT, 0),
    ]);
    memory.statics(class, 0x10);
    // The pointer is read once, and its error is that of each field.
    let memory = Unreadable(memory, class + 0xb8);
    let report = inspect_managed_object(&memory, object);
    assert_eq!(
        outcomes(&report),
        [
            json!("managed_static_fields"),
            json!("managed_static_fields"),
            json!(0)
        ],
        "{report}"
    );
    let error = &report["fields"][0]["value_error"];
    assert_eq!(error["address"], hex(class + 0xb8), "{error}");
    assert_eq!(error["error"]["code"], "ReadFailed");
    assert_eq!(report["values"]["errors"], 2);
}

/// Fails every read that starts at an address.
struct Unreadable(UnityMemory, u64);

impl MemoryAccess for Unreadable {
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
        if address == self.1 {
            return Err(TypedFailure::read_failed(address, len, "unreadable"));
        }
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

#[test]
fn static_members_of_a_struct_come_from_its_own_class() {
    // Like UnityEngine.Vector3, which has static fields of its own type.
    let mut inline = Inline::of_struct(&[
        ("x", 0x10, INT, 0),
        ("count", 0x10, INT | STATIC, 0),
        ("zero", 0x18, VALUE, 0),
        ("text", 0x20, STRING | STATIC, 0),
    ]);
    let (own, class) = (inline.class + 0x20, inline.class);
    let text = string(&mut inline.memory, 1, &[0x41]);
    let member = inline.member(0x10);
    inline.memory.put(member, &[1]);
    // Another type of the same class, which has the static bit.
    let generic = inline.memory.allocate(0x20);
    inline.memory.pointer(generic + 0x18, class);
    inline.memory.pointer(class + 0x60, generic);
    let shared = inline
        .memory
        .managed_type(GENERIC | VALUE_TYPE | STATIC, generic);
    inline.memory.field_type(class, 2, shared);
    let owner_storage = inline.memory.statics(inline.owner, 0x40);
    inline.memory.put(owner_storage + 0x10, &[0xee]);
    let storage = inline.memory.statics(class, 0x40);
    inline.memory.put(storage + 0x10, &[2]);
    inline.memory.put(storage + 0x18, &[3]);
    inline.memory.pointer(storage + 0x20, text);

    let field = inline.field();
    let members = &field["value"]["fields"];
    assert_eq!(members[0]["value"], 1, "{field}");
    assert_eq!(members[1]["value"], 2, "{field}");
    assert_eq!(members[2]["value_state"], "static_struct_recursion");
    assert_eq!(members[2]["struct_type"]["class"], hex(class));
    assert_eq!(members[3]["value"]["text"], "A", "{field}");

    // An object of the struct is no struct that is already reported, so its static one is read.
    inline.memory.instance_at(inline.object, class);
    let report = inspect_managed_object(&inline.memory, inline.object);
    let zero = &report["fields"][2]["value"];
    assert_eq!(zero["struct_type"]["class"], hex(class), "{report}");
    assert_eq!(zero["fields"][0]["value"], 3, "{report}");
    assert_eq!(zero["fields"][1]["value"], 2);
    assert_eq!(zero["fields"][2]["value_state"], "static_struct_recursion");

    // The type that the class embeds is still that of an instance member, which is an error.
    inline.memory.instance_at(inline.object, inline.owner);
    inline.memory.field_type(class, 2, own);
    let field = inline.field();
    let error = &field["value"]["fields"][2]["value_error"];
    assert_eq!(error["stage"], "managed_struct_cycle", "{field}");
}

/// An object whose first field is a `Dictionary<TKey, TValue>`, and `next` stays.
struct Mapped {
    inline: Inline,
    class: DictionaryClass,
    dictionary: u64,
    array: u64,
}

/// An entry with this `hashCode` and `next`, and what is after those.
fn entry(hash: i32, next: i32, rest: &[u8]) -> Vec<u8> {
    [&ints([hash, next])[..], rest].concat()
}

fn words(values: impl IntoIterator<Item = u64>) -> Vec<u8> {
    values.into_iter().flat_map(u64::to_le_bytes).collect()
}

impl Mapped {
    /// An entry has its key at 8. `counts` are the count, the free count and the free list.
    fn new(
        mut inline: Inline,
        types: [u64; 2],
        (value_at, stride): (i32, u32),
        counts: [i32; 3],
        capacity: u64,
        bytes: &[u8],
    ) -> Self {
        let memory = &mut inline.memory;
        let system = [inline.system[0], inline.system[1]];
        let class = memory.dictionary_class(system, types, value_at, stride);
        let (dictionary, array) = memory.dictionary(&class, counts, capacity, bytes);
        let ty = memory.managed_type(GENERIC, class.generic);
        memory.field_type(inline.owner, 0, ty);
        let fields = memory.field_array(inline.owner);
        memory.put(fields + 0x18, &0x18i32.to_le_bytes());
        memory.pointer(inline.object + 0x18, dictionary);
        Self {
            inline,
            class,
            dictionary,
            array,
        }
    }

    /// A dictionary of integers, whose entries have these `hashCode` and `next`. The keys count
    /// from 0, and each value is 100 more.
    fn of_ints(counts: [i32; 3], capacity: u64, links: &[(i32, i32)]) -> Self {
        let mut inline = Inline::new("Unused", 1);
        let int = inline.memory.managed_type(INT, 3);
        let mut bytes: Vec<u8> = (0..)
            .zip(links)
            .flat_map(|(key, &(hash, next))| entry(hash, next, &ints([key, key + 100])))
            .collect();
        // What has not been used must not show up.
        bytes.resize(capacity as usize * 16, 0x77);
        Self::new(inline, [int, int], (12, 16), counts, capacity, &bytes)
    }

    /// Two entries in use, and two that are free again.
    fn holes() -> Self {
        Self::of_ints([4, 2, 1], 7, &[(5, -1), (-1, 3), (12, 0), (-1, -1)])
    }

    fn full(count: i32) -> Self {
        let links: Vec<_> = (0..count).map(|hash| (hash, -1)).collect();
        Self::of_ints([count, 0, -1], count as u64, &links)
    }

    fn memory(&mut self) -> &mut UnityMemory {
        &mut self.inline.memory
    }

    /// Changes an integer of the dictionary.
    fn set(&mut self, offset: u64, value: i32) {
        let at = self.dictionary + offset;
        self.memory().put(at, &value.to_le_bytes());
    }

    fn value(&self) -> Value {
        let field = self.inline.field();
        assert!(field.get("value").is_some(), "{field}");
        field["value"].clone()
    }

    fn error_with(&self, stage: &str, code: &str) -> Value {
        let error = self.inline.assert_error(stage, code);
        let known = &error["dictionary"];
        assert_eq!(known["address"], hex(self.dictionary), "{error}");
        assert!(known.get("items").is_none(), "{error}");
        error
    }

    /// The error of the dictionary, which always has its address.
    fn error(&self, stage: &str) -> Value {
        self.error_with(stage, "InvalidManagedDictionary")
    }

    /// What is known about a dictionary that is not read for this reason.
    fn state(&self, state: &str) -> Value {
        let field = self.inline.field();
        assert_eq!(field["value_state"], state, "{field}");
        let known = field["dictionary"].clone();
        assert_eq!(known["address"], hex(self.dictionary), "{field}");
        assert!(known.get("items").is_none(), "{field}");
        known
    }
}

/// The indexes, keys and values of the items of a dictionary of integers.
fn int_entries(value: &Value) -> Vec<[i64; 3]> {
    let items = value["items"].as_array().unwrap();
    items
        .iter()
        .map(|item| ["index", "key", "value"].map(|key| item[key].as_i64().unwrap()))
        .collect()
}

#[test]
fn a_dictionary_has_only_its_entries_in_use() {
    let mapped = Mapped::holes();
    let int = |address: &Value| {
        json!({
            "address": address, "code": "0x8", "kind": "i4", "data": "0x3",
            "bits": "0x00080000", "byref": false, "value_type": true,
        })
    };
    let mut value = mapped.value();
    let entry_type = value.as_object_mut().unwrap().remove("entry_type").unwrap();
    assert_eq!(entry_type["address"], hex(mapped.class.entry + 0x20));
    assert_eq!(
        entry_type["class"],
        json!({"name": "Entry", "class": hex(mapped.class.entry)})
    );
    assert_eq!(
        value,
        json!({
            "address": hex(mapped.dictionary),
            "managed_class": hex(mapped.class.class),
            "managed_type": {
                "name": "Dictionary`2", "namespace": "System.Collections.Generic",
            },
            "count": 4,
            "free_count": 2,
            "length": 2,
            "capacity": 7,
            "backing_array": hex(mapped.array),
            "entry_size": 16,
            "key_type": int(&value["key_type"]["address"]),
            "value_type": int(&value["value_type"]["address"]),
            "scanned": 4,
            "returned": 2,
            "truncated": false,
            "items": [
                {"index": 0, "key": 0, "value": 100},
                {"index": 2, "key": 2, "value": 102},
            ],
        })
    );
}

#[test]
fn null_empty_cleared_and_full_dictionaries_differ() {
    let empty = |mapped: &Mapped, capacity: u64, count: i32| {
        let value = mapped.value();
        assert_eq!(value["length"], 0, "{value}");
        assert_eq!(value["count"], count);
        assert_eq!(value["free_count"], count);
        assert_eq!(value["capacity"], capacity);
        assert_eq!(value["scanned"], count);
        assert_eq!(value["returned"], 0);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["items"], json!([]));
    };
    empty(&Mapped::of_ints([0, 0, -1], 3, &[]), 3, 0);
    // All of its entries were removed one by one.
    empty(
        &Mapped::of_ints([3, 3, 2], 3, &[(-1, -1), (-1, 0), (-1, 1)]),
        3,
        3,
    );
    // It never had an entry.
    for free_list in [0, -1] {
        let mut mapped = Mapped::of_ints([0, 0, free_list], 0, &[]);
        let entries = mapped.dictionary + 0x18;
        mapped.memory().pointer(entries, 0);
        empty(&mapped, 0, 0);
        assert_eq!(mapped.value().get("backing_array"), Some(&Value::Null));
    }
    let full = Mapped::full(3).value();
    assert_eq!(full["length"], 3);
    assert_eq!(full["capacity"], 3);
    assert_eq!(int_entries(&full), [[0, 0, 100], [1, 1, 101], [2, 2, 102]]);

    let mut mapped = Mapped::full(3);
    let (field, class) = (mapped.inline.object + 0x18, mapped.class.class);
    mapped.memory().pointer(field, 0);
    assert_eq!(mapped.value(), Value::Null);
    // Also if the class of the field could not be checked.
    mapped.memory().pointer(class, 0);
    assert_eq!(mapped.value(), Value::Null);
}

#[test]
fn keys_and_values_of_every_kind_decode() {
    // Strings to an enum of two bytes, whose neighbors are not a part of it.
    let mut inline = Inline::of_enum("Mode", 0x06 << 16);
    let text = string(&mut inline.memory, 2, &[0x48, 0xe9]);
    let types = [inline.memory.managed_type(STRING, 0), inline.class + 0x20];
    let bytes = entry(1, -1, &words([text, 0xa5a5_fffe]));
    let value = Mapped::new(inline, types, (0x10, 0x18), [1, 0, -1], 1, &bytes).value();
    let item = &value["items"][0];
    assert_eq!(item["key"]["text"], "H\u{e9}", "{value}");
    assert_eq!(item["value"]["value"], -2, "{value}");
    assert_eq!(value["value_type"]["class"]["name"], "Mode", "{value}");

    // An enum to references, one of which is null.
    let mut inline = Inline::of_enum("Mode", INT);
    let object = inline.object;
    let types = [inline.class + 0x20, inline.memory.managed_type(CLASS, 5)];
    let bytes = [
        entry(1, -1, &words([7, object])),
        entry(2, 0, &words([8, 0])),
    ]
    .concat();
    let value = Mapped::new(inline, types, (0x10, 0x18), [2, 0, -1], 2, &bytes).value();
    let items = &value["items"];
    assert_eq!(items[0]["key"]["value"], 7, "{value}");
    assert_eq!(items[0]["value"]["managed_type"]["name"], "Unit");
    assert_eq!(items[1]["key"]["enum_type"]["name"], "Mode");
    assert_eq!(items[1].get("value"), Some(&Value::Null));

    // References to doubles.
    let mut inline = Inline::new("Unused", 1);
    let object = inline.object;
    let types = [CLASS, 0x0d << 16].map(|bits| inline.memory.managed_type(bits, 0));
    let bytes = entry(1, -1, &words([object, 2.5f64.to_bits()]));
    let value = Mapped::new(inline, types, (0x10, 0x18), [1, 0, -1], 1, &bytes).value();
    assert_eq!(value["items"][0]["key"]["address"], hex(object));
    assert_eq!(value["items"][0]["value"], 2.5, "{value}");

    // Structs to other structs.
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0), ("y", 0x14, INT, 0)]);
    let text = string(&mut inline.memory, 1, &[0x61]);
    let parent = inline.system[1];
    let fields = [("name", 0x10, STRING, 0), ("id", 0x18, INT, 0)];
    let (_, other) = inline.value_class("Info", parent, &fields);
    let types = [inline.class + 0x20, other];
    let bytes = entry(1, -1, &[ints([3, 4]), words([text, 5])].concat());
    let value = Mapped::new(inline, types, (0x10, 0x20), [1, 0, -1], 1, &bytes).value();
    let item = &value["items"][0];
    assert_eq!(outcomes(&item["key"]), [3, 4], "{value}");
    assert_eq!(item["value"]["struct_type"]["name"], "Info");
    assert_eq!(item["value"]["fields"][0]["value"]["text"], "a");
    assert_eq!(item["value"]["fields"][1]["value"], 5);
}

#[test]
fn a_bad_key_or_value_is_an_error_of_that_side() {
    let mut inline = Inline::new("Unused", 1);
    let text = string(&mut inline.memory, 1, &[0x61]);
    let types = [0; 2].map(|data| inline.memory.managed_type(STRING, data));
    let bytes: Vec<u8> = [[0x13, text], [text, HANDLE], [text, text], [0x13, 0x13]]
        .into_iter()
        .flat_map(|pair| entry(1, -1, &words(pair)))
        .collect();
    let value = Mapped::new(inline, types, (0x10, 0x18), [4, 0, -1], 4, &bytes).value();
    assert_eq!(value["returned"], 4);
    assert_eq!(value["item_errors"], 3, "{value}");
    let items = &value["items"];
    assert_eq!(items[0]["key_error"]["stage"], "managed_string");
    assert_eq!(items[0]["value"]["text"], "a");
    assert_eq!(items[1]["key"]["text"], "a");
    assert_eq!(items[1]["value_error"]["stage"], "managed_string_length");
    assert_eq!(items[2].as_object().unwrap().len(), 3, "{value}");
    assert_eq!(items[3]["key_error"]["stage"], "managed_string");
    assert_eq!(items[3]["value_error"]["stage"], "managed_string");
}

#[test]
fn dictionaries_are_cut_at_64_entries_in_use() {
    for count in [63, 64, 65, 100] {
        let value = Mapped::full(count).value();
        assert_eq!(value["length"], count);
        assert_eq!(value["scanned"], count);
        assert_eq!(value["returned"], count.min(64));
        assert_eq!(value["truncated"], count > 64);
        assert!(value.get("scan_truncated").is_none());
        assert!(value.get("budget_exhausted").is_none());
    }
    // Free entries do not count.
    let links: Vec<_> = (0..128)
        .map(|index| match index % 2 {
            0 => (index, -1),
            _ if index == 1 => (-1, -1),
            _ => (-1, index - 2),
        })
        .collect();
    let value = Mapped::of_ints([128, 64, 127], 128, &links).value();
    assert_eq!(value["truncated"], false, "{value}");
    let entries = int_entries(&value);
    assert_eq!(entries.len(), 64);
    assert_eq!(entries[63], [126, 126, 226]);
}

#[test]
fn a_limited_number_of_entries_is_looked_at() {
    // All are free but the last ones, which are past the limit of a dictionary.
    let free = |count: i32, used: i32| {
        let mut links: Vec<_> = (0..count).map(|index| (-1, index - 1)).collect();
        links.extend((0..used).map(|hash| (hash, -1)));
        Mapped::of_ints([count + used, count, count - 1], links.len() as u64, &links)
    };
    let value = free(4095, 1).value();
    assert_eq!(value["scanned"], 4096);
    assert!(value.get("scan_truncated").is_none(), "{value}");
    assert_eq!(int_entries(&value), [[4095, 4095, 4195]]);

    let value = free(4096, 2).value();
    assert_eq!(value["length"], 2);
    assert_eq!(value["scanned"], 4096);
    assert_eq!(value["scan_truncated"], true, "{value}");
    assert_eq!(value["returned"], 0);
    assert_eq!(value["truncated"], true);

    // The same dictionary in many fields.
    let mut mapped = free(4095, 1);
    let (generic, dictionary) = (mapped.class.generic, mapped.dictionary);
    let class = mapped.memory().class("", "Many", 0);
    mapped
        .memory()
        .fields(class, &[("a", 0x10, GENERIC, generic); 6]);
    let object = mapped.memory().instance(class);
    mapped.memory().pointer(object + 0x10, dictionary);
    let report = inspect_managed_object(&mapped.inline.memory, object);
    for (index, field) in report["fields"].as_array().unwrap().iter().enumerate() {
        let value = &field["value"];
        let all = index < 4;
        assert_eq!(value["length"], 1, "{field}");
        assert_eq!(value["scanned"], if all { 4096 } else { 0 }, "{field}");
        assert_eq!(value["returned"], u64::from(all), "{field}");
        assert_eq!(value["truncated"], !all, "{field}");
        assert_eq!(value.get("scan_truncated").is_some(), !all, "{field}");
    }
}

#[test]
fn large_entries_are_not_read_to_find_those_in_use() {
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0)]);
    let types = [inline.memory.managed_type(INT, 3), inline.class + 0x20];
    let mut bytes = Vec::new();
    for (hash, next, x) in [(1, -1, 5), (-1, -1, 6), (2, 0, 7)] {
        bytes.extend(entry(hash, next, &ints([x, x + 10])));
        bytes.resize(bytes.len().next_multiple_of(0x2000), 0xff);
    }
    let mut mapped = Mapped::new(inline, types, (12, 0x2000), [3, 1, 1], 3, &bytes);
    let value = mapped.value();
    assert_eq!(value["entry_size"], 0x2000);
    let items = value["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{value}");
    for (item, [index, key]) in items.iter().zip([[0, 5], [2, 7]]) {
        assert_eq!(item["index"], index);
        assert_eq!(item["key"], key);
        assert_eq!(outcomes(&item["value"]), [key + 10]);
    }
    let first = mapped.array + 0x20;
    mapped.memory().put(first + 0x2000, &[0; 4]);
    mapped.error("managed_dictionary_entries");
}

#[test]
fn dictionaries_share_the_limits_of_the_report() {
    let report = |mut mapped: Mapped, fields: usize| {
        let (generic, dictionary) = (mapped.class.generic, mapped.dictionary);
        let class = mapped.memory().class("", "Many", 0);
        mapped
            .memory()
            .fields(class, &vec![("a", 0x10, GENERIC, generic); fields]);
        let object = mapped.memory().instance(class);
        mapped.memory().pointer(object + 0x10, dictionary);
        inspect_managed_object(&mapped.inline.memory, object)
    };
    let many = report(Mapped::full(64), 18);
    for (index, field) in many["fields"].as_array().unwrap().iter().enumerate() {
        let value = &field["value"];
        let all = index < 16;
        assert_eq!(value["returned"], if all { 64 } else { 0 }, "{field}");
        assert_eq!(value["length"], 64);
        assert_eq!(value["truncated"], !all);
        assert_eq!(value.get("budget_exhausted").is_some(), !all);
    }

    // Keys and values both count.
    let mut inline = Inline::new("Unused", 1);
    let long = string(&mut inline.memory, 1024, &[0x61; 1024]);
    let types = [0; 2].map(|data| inline.memory.managed_type(STRING, data));
    let bytes = entry(1, -1, &words([long, long])).repeat(64);
    let counts = [64, 0, -1];
    let mapped = Mapped::new(inline, types, (0x10, 0x18), counts, 64, &bytes);
    let value = report(mapped, 1)["fields"][0]["value"].clone();
    assert!(value["returned"].as_u64().unwrap() < 64, "{value}");
    assert_eq!(value["budget_exhausted"], true);
    assert_eq!(value["truncated"], true);
    let size = value["items"].to_string().len();
    assert!((120 * 1024..=129 * 1024).contains(&size), "{size}");

    // So do the members of structs, of which a report may have 4096.
    let mut inline = Inline::of_struct(&[("x", 0x10, INT, 0); 100]);
    let types = [inline.memory.managed_type(INT, 3), inline.class + 0x20];
    let bytes = entry(1, -1, &ints([1, 2])).repeat(64);
    let mapped = Mapped::new(inline, types, (12, 16), counts, 64, &bytes);
    let report = report(mapped, 2);
    for index in [0, 1] {
        let value = &report["fields"][index]["value"];
        assert!(value["returned"].as_u64().unwrap() < 41, "{value}");
        assert_eq!(value["budget_exhausted"], true);
    }
    assert!(report.to_string().len() < 160 * 1024);
}

#[test]
fn invalid_counts_keep_what_is_known() {
    const COUNT: &str = "managed_dictionary_count";
    const FREE_COUNT: &str = "managed_dictionary_free_count";
    const FREE_LIST: &str = "managed_dictionary_free_list";
    for (counts, stage, offset) in [
        ([-1, 2, 1], COUNT, 0x20),
        ([i32::MIN, 2, 1], COUNT, 0x20),
        ([8, 2, 1], COUNT, 0x20),
        ([i32::MAX, 2, 1], COUNT, 0x20),
        ([4, -1, 1], FREE_COUNT, 0x28),
        ([4, 5, 1], FREE_COUNT, 0x28),
        ([4, i32::MAX, 1], FREE_COUNT, 0x28),
        ([0, 1, -1], FREE_COUNT, 0x28),
        ([4, 2, -1], FREE_LIST, 0x24),
        ([4, 2, 4], FREE_LIST, 0x24),
        ([4, 2, i32::MIN], FREE_LIST, 0x24),
        ([4, 0, 1], FREE_LIST, 0x24),
    ] {
        let mut mapped = Mapped::holes();
        for (offset, count) in [0x20, 0x28, 0x24].into_iter().zip(counts) {
            mapped.set(offset, count);
        }
        let error = mapped.error(stage);
        assert_eq!(error["address"], hex(mapped.dictionary + offset));
        assert_eq!(
            error["dictionary"],
            json!({
                "address": hex(mapped.dictionary),
                "managed_class": hex(mapped.class.class),
                "managed_type": {
                    "name": "Dictionary`2", "namespace": "System.Collections.Generic",
                },
                "count": counts[0],
                "free_count": counts[1],
                "free_list": counts[2],
                "capacity": 7,
                "backing_array": hex(mapped.array),
            })
        );
    }

    // A count that is past the end of the memory.
    for (index, stage, key) in [
        (2, COUNT, "count"),
        (4, FREE_COUNT, "free_count"),
        (3, FREE_LIST, "free_list"),
    ] {
        let mut mapped = Mapped::holes();
        let fields = mapped.inline.memory.field_array(mapped.class.class);
        let far = 0x7fff_0000i32.to_le_bytes();
        mapped.memory().put(fields + index * 0x28 + 0x18, &far);
        let known = &mapped.error_with(stage, "ReadFailed")["dictionary"];
        assert!(known.get(key).is_none(), "{known}");
        assert_eq!(known["capacity"], 7);
    }
}

#[test]
fn a_dictionary_without_a_valid_array_is_never_empty() {
    const ENTRIES: &str = "managed_dictionary_entries";
    // Without an array there are no entries.
    let mut mapped = Mapped::full(2);
    let entries = mapped.dictionary + 0x18;
    mapped.memory().pointer(entries, 0);
    let error = mapped.error("managed_dictionary_count");
    assert_eq!(error["dictionary"]["count"], 2);
    assert_eq!(error["dictionary"].get("backing_array"), Some(&Value::Null));
    mapped.set(0x20, 0);
    mapped.set(0x24, 1);
    mapped.error("managed_dictionary_free_list");

    for count in [0, 2] {
        let mut mapped = Mapped::full(2);
        mapped.set(0x20, count);
        let (object, array) = (mapped.inline.object, mapped.array);
        for pointer in [8, entries + 4] {
            mapped.memory().pointer(entries, pointer);
            let error = mapped.error(ENTRIES);
            assert_eq!(error["dictionary"]["count"], count);
            assert_eq!(error["dictionary"]["backing_array"], hex(pointer));
        }
        for (pointer, stage, code) in [
            (object, "managed_array_class", "InvalidManagedArray"),
            (HANDLE, "managed_class", "ReadFailed"),
        ] {
            mapped.memory().pointer(entries, pointer);
            let error = mapped.error_with(stage, code);
            assert_eq!(error["dictionary"]["count"], count);
            assert!(error["dictionary"].get("capacity").is_none(), "{error}");
        }
        mapped.memory().pointer(entries, array);
        mapped.memory().pointer(array + 0x18, 1 << 31);
        mapped.error_with("managed_array_length", "InvalidManagedArray");

        // An array of integers.
        let mut mapped = Mapped::full(2);
        mapped.set(0x20, count);
        let int = mapped.memory().managed_type(INT, 3);
        let (_, other) = mapped.memory().list(object, int, 0, 4, &[1; 16]);
        mapped.memory().pointer(entries, other);
        assert_eq!(mapped.error(ENTRIES)["dictionary"]["capacity"], 4);
    }

    // The entries end before the count.
    let mut mapped = Mapped::full(2);
    let (class, array) = (mapped.inline.class_of(mapped.array), mapped.array);
    let end = (BASE + mapped.inline.memory.0.len() as u64).next_multiple_of(16);
    let moved = mapped.memory().allocate(0x30);
    assert_eq!(moved, end);
    mapped.memory().pointer(moved, class);
    mapped.memory().pointer(moved + 0x18, 2);
    mapped.memory().pointer(entries, moved);
    mapped.error_with(ENTRIES, "PartialRead");
    mapped.memory().pointer(entries, array);
    assert_eq!(mapped.value()["returned"], 2);
}

#[test]
fn entries_that_disagree_with_the_counts_or_the_free_list_are_an_error() {
    const ENTRY: &str = "managed_dictionary_entry";
    const ENTRIES: &str = "managed_dictionary_entries";
    const FREE_LIST: &str = "managed_dictionary_free_list";
    let good = [(5, -1), (-1, 3), (12, 0), (-1, -1)];
    for (index, link, stage) in [
        // No entry, or not another one.
        (0, (5, 4), ENTRY),
        (0, (5, -2), ENTRY),
        (0, (5, i32::MAX), ENTRY),
        (1, (-1, i32::MIN), ENTRY),
        (1, (-1, 1), ENTRY),
        (2, (12, 2), ENTRY),
        // One in use leads to a free one.
        (2, (12, 3), ENTRY),
        // Another number of them is free.
        (3, (7, -1), ENTRIES),
        (0, (-1, -1), ENTRY),
        (2, (-1, -1), ENTRIES),
        // The free list is too short, too long, or has one in use.
        (1, (-1, -1), FREE_LIST),
        (1, (-1, 2), FREE_LIST),
        (3, (-1, 1), FREE_LIST),
        (3, (-1, 0), FREE_LIST),
    ] {
        let mut links = good;
        links[index] = link;
        let mapped = Mapped::of_ints([4, 2, 1], 7, &links);
        let error = mapped.error(stage);
        let known = &error["dictionary"];
        assert_eq!(known["length"], 2, "{error}");
        assert_eq!(known["capacity"], 7, "{error}");
        if stage == ENTRY {
            let index = error["index"].as_u64().unwrap();
            let next = mapped.array + 0x20 + index * 16 + 4;
            assert_eq!(error["address"], hex(next), "{error}");
        }
    }
    // Of three free entries the list has one twice, and it begins with one in use.
    let links = [(-1, 1), (-1, 0), (-1, -1), (1, -1)];
    for free_list in [0, 3] {
        Mapped::of_ints([4, 3, free_list], 4, &links).error(FREE_LIST);
    }
}

#[test]
fn the_storage_of_a_dictionary_is_found_by_its_declared_fields() {
    type Field = (&'static str, i32, u32);
    const ENTRIES: Field = ("_entries", 0x40, SZARRAY);
    const COUNT: Field = ("_count", 0x48, INT);
    const FREE_COUNT: Field = ("_freeCount", 0x4c, INT);
    const FREE_LIST: Field = ("_freeList", 0x50, INT);
    let run = |fields: &[Field]| {
        let mut mapped = Mapped::holes();
        let (dictionary, array) = (mapped.dictionary, mapped.array);
        let (class, element) = (mapped.class.class, mapped.class.entry + 0x20);
        let fields: Vec<_> = fields
            .iter()
            .map(|&(name, offset, bits)| (name, offset, bits, element))
            .collect();
        mapped.memory().fields(class, &fields);
        // What is at the usual offsets is wrong.
        mapped.memory().put(dictionary + 0x18, &[0xff; 0x18]);
        mapped.memory().pointer(dictionary + 0x40, array);
        for (offset, value) in [(0x48, 4), (0x4c, 2), (0x50, 1)] {
            mapped.set(offset, value);
        }
        mapped
    };
    let shared = ("_count", 0, INT | STATIC);
    for fields in [
        &[FREE_LIST, COUNT, ENTRIES, FREE_COUNT][..],
        &[shared, ENTRIES, COUNT, FREE_COUNT, FREE_LIST],
    ] {
        let value = run(fields).value();
        assert_eq!(int_entries(&value), [[0, 0, 100], [2, 2, 102]]);
    }

    let all = [ENTRIES, COUNT, FREE_COUNT, FREE_LIST];
    let mut cases = vec![vec![]];
    for (index, &(name, offset, bits)) in all.iter().enumerate() {
        let replaced = |field: Field| {
            let mut fields = all.to_vec();
            fields[index] = field;
            fields
        };
        // Missing, twice, renamed, static, of another type, in the header, and by reference.
        cases.push([&all[..index], &all[index + 1..]].concat());
        cases.push([&all[..], &[all[index]]].concat());
        cases.push(replaced(("\u{e000}\u{200b}", offset, bits)));
        cases.push(replaced((name.trim_start_matches('_'), offset, bits)));
        cases.push(replaced((name, offset, bits | STATIC)));
        cases.push(replaced((name, offset, 0x09 << 16)));
        cases.push(replaced((name, 8, bits)));
        cases.push(replaced((name, offset, bits | 0x40 << 24)));
    }
    for fields in cases {
        let mapped = run(&fields);
        let error = mapped.error("managed_dictionary_fields");
        let known = &error["dictionary"];
        assert_eq!(known["managed_class"], hex(mapped.class.class));
        assert_eq!(known["managed_type"]["name"], "Dictionary`2");
    }
    // A field without a name could be the second of one of them.
    let mut mapped = run(&[ENTRIES, COUNT, FREE_COUNT, FREE_LIST, ("lost", 0x58, INT)]);
    let class = mapped.class.class;
    let fields = mapped.inline.memory.field_array(class);
    mapped.memory().pointer(fields + 4 * 0x28, 0);
    mapped.error_with("managed_field_name", "InvalidManagedClass");
    mapped.memory().pointer(class + 0x80, 0);
    mapped.error_with("managed_fields", "InvalidManagedClass");
}

#[test]
fn the_fields_of_an_entry_are_found_by_their_names() {
    type Field = (&'static str, i32, u32);
    let run = |fields: &[Field]| {
        let mut mapped = Mapped::holes();
        let class = mapped.class.entry;
        let fields: Vec<_> = fields
            .iter()
            .map(|&(name, offset, bits)| (name, offset, bits, 3))
            .collect();
        mapped.memory().fields(class, &fields);
        mapped
    };
    // The order of the fields does not matter, and neither does a static one.
    let all: [Field; 4] = [
        ("value", 0x1c, INT),
        ("key", 0x18, INT),
        ("next", 0x14, INT),
        ("hashCode", 0x10, INT),
    ];
    let shared = [&[("key", 0, INT | STATIC)][..], &all].concat();
    for fields in [&all[..], &shared] {
        assert_eq!(
            int_entries(&run(fields).value()),
            [[0, 0, 100], [2, 2, 102]]
        );
    }
    // At the places of each other, they are read from there.
    let mut mapped = run(&[
        ("key", 0x10, INT),
        ("value", 0x14, INT),
        ("hashCode", 0x18, INT),
        ("next", 0x1c, INT),
    ]);
    let first = mapped.array + 0x20;
    let moved = [
        [50, 60, 1, -1],
        [51, 61, -1, 3],
        [52, 62, 2, 0],
        [53, 63, -1, -1],
    ];
    mapped.memory().put(first, &ints(moved.concat()));
    assert_eq!(int_entries(&mapped.value()), [[0, 50, 60], [2, 52, 62]]);

    let mut cases = vec![vec![]];
    for (index, &(name, offset, bits)) in all.iter().enumerate() {
        let replaced = |field: Field| {
            let mut fields = all.to_vec();
            fields[index] = field;
            fields
        };
        cases.push([&all[..index], &all[index + 1..]].concat());
        cases.push([&all[..], &[all[index]]].concat());
        cases.push(replaced(("\u{e000}\u{200b}", offset, bits)));
        cases.push(replaced((name, offset, bits | STATIC)));
        cases.push(replaced((name, 8, bits)));
        cases.push(replaced((name, offset, bits | 0x40 << 24)));
        // Over another field, and past the end of the entry.
        cases.push(replaced((
            name,
            if offset == 0x10 { 0x12 } else { offset - 2 },
            bits,
        )));
        cases.push(replaced((name, 0x1e, bits)));
        cases.push(replaced((name, 0x7fff_0000, bits)));
        if index > 1 {
            cases.push(replaced((name, offset, 0x09 << 16)));
        }
    }
    for fields in cases {
        let mapped = run(&fields);
        let error = mapped.error("managed_dictionary_entry_fields");
        assert_eq!(error["address"], hex(mapped.class.entry), "{fields:?}");
        assert_eq!(error["dictionary"]["length"], 2);
        assert_eq!(error["dictionary"]["capacity"], 7);
    }
}

#[test]
fn a_class_that_inherits_a_dictionary_needs_its_storage_to_be_the_only_one() {
    let inherited = |fields: &[(&str, i32, u32, u64)]| {
        let mut mapped = Mapped::holes();
        let (parent, dictionary) = (mapped.class.class, mapped.dictionary);
        let class = mapped.memory().class("Game", "\u{e000}\u{200b}d", parent);
        mapped.memory().fields(class, fields);
        mapped.memory().instance_at(dictionary, class);
        (mapped, class)
    };
    let expected = [[0, 0, 100], [2, 2, 102]];
    let (mut mapped, class) =
        inherited(&[("\u{e000}", 0x40, INT, 0), ("_count", 0, INT | STATIC, 0)]);
    let value = mapped.value();
    assert_eq!(int_entries(&value), expected);
    assert_eq!(value["managed_class"], hex(class));
    assert_eq!(value["managed_type"]["name"], "\u{e000}\u{200b}d");
    // Such a class as the type of the field.
    let generic = mapped.memory().allocate(0x20);
    mapped.memory().pointer(generic + 0x18, class);
    mapped.memory().pointer(class + 0x60, generic);
    let ty = mapped.memory().managed_type(GENERIC, generic);
    let owner = mapped.inline.owner;
    mapped.memory().field_type(owner, 0, ty);
    assert_eq!(int_entries(&mapped.value()), expected);

    for (name, bits) in [
        ("_entries", SZARRAY),
        ("_count", INT),
        ("_freeCount", INT),
        ("_freeList", INT),
    ] {
        let (mapped, class) = inherited(&[(name, 0x40, bits, 0)]);
        let error = mapped.error("managed_dictionary_fields");
        assert_eq!(error["dictionary"]["managed_class"], hex(class));
    }
}

#[test]
fn only_a_dictionary_of_the_core_library_is_read() {
    // These are certainly something else, so they are references.
    let mut other_image = Mapped::holes();
    let class = other_image.class.class;
    other_image.memory().image(class, "Assembly-CSharp.dll");
    let renamed = |offset: u64, name: &[u8]| {
        let mut mapped = Mapped::holes();
        let text = mapped.memory().allocate(0x40);
        mapped.memory().put(text, name);
        let class = mapped.class.class;
        mapped.memory().pointer(class + offset, text);
        mapped
    };
    for mapped in [
        other_image,
        renamed(0x10, "\u{e000}`2".as_bytes()),
        renamed(0x10, b"SortedDictionary`2"),
        renamed(0x18, b"Game"),
    ] {
        let value = mapped.value();
        assert_eq!(value["address"], hex(mapped.dictionary));
        assert_eq!(value["managed_class"], hex(mapped.class.class));
        assert_eq!(value.as_object().unwrap().len(), 3, "{value}");
    }

    // Nothing says which library this is from.
    let mut mapped = Mapped::holes();
    mapped.memory().pointer(class, 0);
    mapped.error("managed_dictionary_image");
    mapped.memory().pointer(class, HANDLE);
    mapped.error_with("managed_dictionary_image", "ReadFailed");

    // The object is not the dictionary that the type of the field promises.
    let mut mapped = Mapped::holes();
    let (dictionary, owner) = (mapped.dictionary, mapped.inline.owner);
    mapped.memory().instance_at(dictionary, owner);
    let error = mapped.error("managed_dictionary_class");
    assert_eq!(error["dictionary"]["managed_type"]["name"], "Unit");

    // Nor one of a generic instance.
    let mut mapped = Mapped::holes();
    let system = [mapped.inline.system[0], mapped.inline.system[1]];
    let other = mapped.memory().dictionary_class(system, [0; 2], 12, 16);
    mapped.memory().instance_at(dictionary, other.class);
    for cached in [0, owner] {
        mapped.memory().pointer(other.generic + 0x18, cached);
        mapped.error("managed_dictionary_class");
    }

    // The reference leads nowhere.
    let mut mapped = Mapped::holes();
    let field = mapped.inline.object + 0x18;
    for (pointer, stage, code) in [
        (0x13, "managed_dictionary", "InvalidManagedDictionary"),
        (HANDLE, "managed_class", "ReadFailed"),
    ] {
        mapped.memory().pointer(field, pointer);
        let error = mapped.inline.assert_error(stage, code);
        assert_eq!(error["dictionary"], json!({"address": hex(pointer)}));
    }
}

#[test]
fn dictionaries_of_unknown_types_or_sizes_are_deferred() {
    let known = |known: Value| {
        assert_eq!(known["managed_type"]["name"], "Dictionary`2", "{known}");
        assert_eq!(known["length"], 2, "{known}");
        assert_eq!(known["capacity"], 7, "{known}");
        known
    };
    // The classes do not agree on the size of an entry.
    let mut mapped = Mapped::holes();
    let entry_class = mapped.class.entry;
    mapped.memory().sizes(entry_class, SIZES, 0x28, 0, 0);
    let error = known(mapped.state("entry_size_unknown"))["entry_size_error"].clone();
    assert_eq!(error["stage"], "managed_array_element_size", "{error}");

    // The class of the entries is not one of a value type that is known.
    let mut mapped = Mapped::holes();
    mapped.memory().pointer(entry_class + 0x58, 0);
    known(mapped.state("entry_type_unresolved"));
    let mut mapped = Mapped::holes();
    let generic = mapped.inline.class_of(entry_class + 0x60);
    mapped.memory().pointer(generic + 0x18, 0);
    mapped.memory().pointer(entry_class + 0x78, 0);
    known(mapped.state("entry_type_unresolved"));

    // The type of the entries cannot be read.
    let mut mapped = Mapped::holes();
    let class = mapped.class.class;
    let ty = mapped.memory().managed_type(SZARRAY, HANDLE);
    mapped.memory().field_type(class, 1, ty);
    let error = known(mapped.state("entry_type_unknown"))["entry_type_error"].clone();
    assert_eq!(error["stage"], "managed_array_element_type", "{error}");

    // One side is not supported, or neither is.
    for (bits, state) in [
        (VALUE, "value_type_unresolved"),
        (0x14 << 16, "array"),
        (0x13 << 16, "unsupported_type"),
    ] {
        let mut mapped = Mapped::holes();
        let ty = mapped.memory().managed_type(bits, HANDLE);
        mapped.memory().field_type(entry_class, 3, ty);
        let value = mapped.value();
        assert_eq!(value["value_state"], state, "{value}");
        assert_eq!(
            value["items"],
            json!([{"index": 0, "key": 0}, {"index": 2, "key": 2}])
        );
        assert!(value.get("item_errors").is_none(), "{value}");
        mapped.memory().field_type(entry_class, 2, ty);
        let out = known(mapped.state("entry_types_unresolved"));
        assert_eq!(out["key_state"], state);
        assert_eq!(out["value_state"], state);
    }
}

#[test]
fn dictionaries_in_structs_and_static_fields_are_read() {
    let mut inline = Inline::of_struct(&[("map", 0x10, GENERIC, 0), ("after", 0x18, INT, 0)]);
    let system = [inline.system[0], inline.system[1]];
    let memory = &mut inline.memory;
    let int = memory.managed_type(INT, 3);
    let class = memory.dictionary_class(system, [int, int], 12, 16);
    let bytes = [entry(-1, -1, &[0; 8]), entry(1, -1, &ints([5, 6]))].concat();
    let (dictionary, _) = memory.dictionary(&class, [2, 1, 0], 2, &bytes);
    let ty = memory.managed_type(GENERIC, class.generic);
    memory.field_type(inline.class, 0, ty);
    inline.memory.pointer(inline.member(0x10), dictionary);
    inline.memory.put(inline.member(0x18), &[8]);
    let field = inline.field();
    let members = &field["value"]["fields"];
    assert_eq!(int_entries(&members[0]["value"]), [[1, 5, 6]], "{field}");
    assert_eq!(members[1]["value"], 8);

    let memory = &mut inline.memory;
    let holder = memory.class("Game", "Holder", system[0]);
    memory.fields(
        holder,
        &[
            ("map", 0x8, GENERIC | STATIC, class.generic),
            ("bad", 0x10, GENERIC | STATIC, class.generic),
            ("none", 0x18, GENERIC | STATIC, class.generic),
        ],
    );
    let storage = memory.statics(holder, 0x20);
    memory.pointer(storage + 8, dictionary);
    let (bad, _) = memory.dictionary(&class, [3, 1, 0], 2, &bytes);
    memory.pointer(storage + 0x10, bad);
    let object = memory.instance(holder);
    let report = inspect_managed_object(memory, object);
    let fields = &report["fields"];
    assert_eq!(fields[0]["value"], members[0]["value"], "{report}");
    let error = &fields[1]["value_error"];
    assert_eq!(error["stage"], "managed_dictionary_count", "{report}");
    assert_eq!(error["dictionary"]["count"], 3);
    assert_eq!(fields[2].get("value"), Some(&Value::Null));
}

#[test]
fn collections_that_are_items_of_others_are_references() {
    let mut inline = Inline::new("Unused", 1);
    let system = [inline.system[0], inline.system[1]];
    let memory = &mut inline.memory;
    let int = memory.managed_type(INT, 3);
    let class = memory.dictionary_class(system, [int, int], 12, 16);
    let bytes = entry(1, -1, &ints([5, 6]));
    let (inner, _) = memory.dictionary(&class, [1, 0, -1], 1, &bytes);
    let element = memory.managed_type(GENERIC, class.generic);
    let (list_class, generic) = memory.list_class(system[0], int);
    let (list, _) = memory.list(list_class, int, 1, 1, &[5, 0, 0, 0]);
    let list_type = memory.managed_type(GENERIC, generic);
    let reference = |object: u64, class: u64, name: &str| {
        json!({
            "address": hex(object),
            "managed_class": hex(class),
            "managed_type": {"name": name, "namespace": "System.Collections.Generic"},
        })
    };
    let map = reference(inner, class.class, "Dictionary`2");

    let bytes = entry(1, -1, &words([inner, list]));
    let types = [element, list_type];
    let mapped = Mapped::new(inline, types, (0x10, 0x18), [1, 0, -1], 1, &bytes);
    let list = reference(list, list_class, "List`1");
    assert_eq!(
        mapped.value()["items"],
        json!([{"index": 0, "key": map, "value": list}])
    );

    let listed = Listed::of_pointers(mapped.inline, GENERIC, class.generic, &[inner, 0]);
    assert_eq!(item_values(&listed.value()), [map.clone(), Value::Null]);
    let mut inline = listed.inline;
    inline.pointers(element, &[inner]);
    assert_eq!(item_values(&inline.field()["value"]), [map]);
}

#[test]
fn a_dictionary_in_a_struct_that_is_a_value_is_read() {
    // The dictionary has itself in its value, so only the depth of the structs ends it.
    let mut inline = Inline::of_struct(&[("map", 0x10, GENERIC, 0)]);
    let types = [inline.memory.managed_type(INT, 3), inline.class + 0x20];
    let bytes = entry(1, -1, &words([4, 0]));
    let mut mapped = Mapped::new(inline, types, (0x10, 0x18), [1, 0, -1], 1, &bytes);
    let (generic, class) = (mapped.class.generic, mapped.inline.class);
    let ty = mapped.memory().managed_type(GENERIC, generic);
    mapped.memory().field_type(class, 0, ty);
    let (at, dictionary) = (mapped.array + 0x20 + 0x10, mapped.dictionary);
    mapped.memory().pointer(at, dictionary);
    let mut value = mapped.value();
    for _ in 0..4 {
        assert_eq!(value["items"][0]["key"], 4, "{value}");
        value = value["items"][0]["value"]["fields"][0]["value"].clone();
    }
    let item = &value["items"][0];
    assert_eq!(item["key"], 4, "{item}");
    assert_eq!(item["value_state"], "struct_depth_limit", "{item}");
}

#[test]
fn the_fields_of_a_repeated_dictionary_class_are_read_once() {
    let mut mapped = Mapped::holes();
    let (generic, dictionary) = (mapped.class.generic, mapped.dictionary);
    let (owner, object) = (mapped.inline.owner, mapped.inline.object);
    mapped.memory().fields(
        owner,
        &[("a", 0x18, GENERIC, generic), ("b", 0x20, GENERIC, generic)],
    );
    mapped.memory().pointer(object + 0x20, dictionary);
    for class in [mapped.class.class, mapped.class.entry] {
        let fields = mapped.inline.memory.field_array(class);
        let bytes = mapped.inline.memory.0.clone();
        let memory = Counted(UnityMemory(bytes), fields, Default::default());
        let report = inspect_managed_object(&memory, object);
        for index in [0, 1] {
            assert_eq!(int_entries(&report["fields"][index]["value"]).len(), 2);
        }
        assert_eq!(memory.2.get(), 1);
    }
}

/// An `Inline` whose value type is only found through the metadata.
struct Indexed {
    inline: Inline,
    metadata: Metadata,
    /// The handle of the value type, which has the slot `SLOT`.
    handle: u64,
}

const SLOT: u64 = 5;

impl Indexed {
    fn new(mut inline: Inline, slots: u64) -> Self {
        let memory = &mut inline.memory;
        let metadata = memory.metadata(slots);
        let [object, value, parent] = inline.system;
        memory.load(&metadata, 0, object, 0x1c << 16);
        memory.load(&metadata, 1, value, CLASS);
        memory.load(&metadata, 2, parent, CLASS);
        memory.load(&metadata, 3, inline.owner, CLASS);
        let handle = memory.load(&metadata, SLOT, inline.class, VALUE);
        let ty = memory.managed_type(VALUE, handle);
        memory.field_type(inline.owner, 0, ty);
        Self {
            inline,
            metadata,
            handle,
        }
    }

    fn of_enum() -> Self {
        Self::new(Inline::of_enum("\u{e000}\u{200b}m", INT), 16)
    }

    /// Loads another struct with the integer `x`, and returns its class and handle.
    fn spot(&mut self, slot: u64) -> (u64, u64) {
        let value = self.inline.system[1];
        let fields = [("x", 0x10, INT, 0)];
        let (class, _) = self.inline.value_class("\u{e000}s", value, &fields);
        let memory = &mut self.inline.memory;
        (class, memory.load(&self.metadata, slot, class, VALUE))
    }

    fn report(&self) -> Value {
        let report = inspect_managed_object(&self.inline.memory, self.inline.object);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["field_errors"], 0, "{report}");
        report
    }

    /// The index, if the value type is unresolved and the other field is still read.
    fn unresolved(&self) -> Value {
        self.inline.assert_unresolved();
        self.report()["class_index"].clone()
    }

    /// Requires that there is no table to use, for this reason.
    fn refused(&self, stage: &str) {
        let index = self.unresolved();
        assert_eq!(index["error"]["stage"], stage, "{index}");
        assert!(index.get("table").is_none(), "{index}");
    }

    /// Requires that the class in the slot of the value type is not used, for this reason.
    fn bad_class(&self, stage: &str) {
        let index = self.unresolved();
        assert_eq!(index["table"], hex(self.metadata.table), "{index}");
        assert_eq!(index["errors"].as_array().unwrap().len(), 1, "{index}");
        assert_eq!(index["errors"][0]["stage"], stage, "{index}");
    }
}

/// Keeps the address and size of every read.
struct Logged(UnityMemory, std::cell::RefCell<Vec<(u64, u64)>>);

impl Logged {
    /// How many reads have a part of this range.
    fn count(&self, range: std::ops::Range<u64>) -> usize {
        let reads = self.1.borrow();
        let inside = |(at, len): &&(u64, u64)| *at < range.end && at + len > range.start;
        reads.iter().filter(inside).count()
    }
}

impl MemoryAccess for Logged {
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
        self.1.borrow_mut().push((address, len as u64));
        self.0.read(address, len)
    }

    fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
        self.0.write(address, bytes)
    }
}

#[test]
fn ordinary_enums_and_structs_are_found_by_their_handles() {
    let mut indexed = Indexed::of_enum();
    let (spot, spot_handle) = indexed.spot(9);
    let mode = indexed.handle;
    let (owner, object) = (indexed.inline.owner, indexed.inline.object);
    let memory = &mut indexed.inline.memory;
    memory.fields(
        owner,
        &[
            ("mode", 0x18, VALUE, mode),
            ("other", 0x1c, VALUE | VALUE_TYPE, mode),
            ("spot", 0x20, VALUE, spot_handle),
            ("other_spot", 0x24, VALUE, spot_handle),
        ],
    );
    memory.put(object + 0x18, &ints([3, -4, 5, 6]));
    let metadata = indexed.metadata;
    let memory = Logged(indexed.inline.memory, Default::default());
    let report = inspect_managed_object(&memory, object);
    let value = |index: usize| &report["fields"][index]["value"];
    for (index, number) in [(0, 3), (1, -4)] {
        assert_eq!(value(index)["value"], number, "{report}");
        let ty = &value(index)["enum_type"];
        assert_eq!(ty["class"], hex(indexed.inline.class), "{report}");
        assert_eq!(ty["name"], "\u{e000}\u{200b}m");
    }
    for (index, number) in [(2, 5), (3, 6)] {
        assert_eq!(value(index)["struct_type"]["class"], hex(spot), "{report}");
        assert_eq!(outcomes(value(index)), [number]);
    }
    assert_eq!(
        report["class_index"],
        json!({
            "table": hex(metadata.table),
            "metadata": hex(metadata.header),
            "metadata_version": 29,
            "slots": 16,
            "loaded": 6,
            "ambiguous": 0,
        })
    );
    // No handle is followed, and the module is searched once for all four fields.
    assert_eq!(
        memory.count(metadata.definitions..metadata.table - 0xff0),
        0
    );
    assert_eq!(memory.count(metadata.module..metadata.module + 0x1000), 1);
}

#[test]
fn nothing_is_searched_unless_a_value_type_needs_it() {
    let mut indexed = Indexed::of_enum();
    let (owner, object) = (indexed.inline.owner, indexed.inline.object);
    let memory = &mut indexed.inline.memory;
    memory.fields(
        owner,
        &[
            ("number", 0x18, INT, 0),
            ("owner", 0x20, CLASS, 0),
            ("text", 0x30, STRING, 0),
            ("embedded", 0x18, VALUE, 0),
        ],
    );
    memory.field_type(owner, 3, indexed.inline.class + 0x20);
    let metadata = indexed.metadata;
    let memory = Logged(indexed.inline.memory, Default::default());
    let report = inspect_managed_object(&memory, object);
    assert_eq!(report["values"]["decoded"], 4, "{report}");
    assert!(report.get("class_index").is_none(), "{report}");
    assert_eq!(memory.count(metadata.module..metadata.slot(16)), 0);
}

#[test]
fn static_enums_and_structs_are_found_by_their_handles() {
    let mut indexed = Indexed::of_enum();
    let (spot, spot_handle) = indexed.spot(9);
    let (mode, owner) = (indexed.handle, indexed.inline.owner);
    let memory = &mut indexed.inline.memory;
    memory.fields(
        owner,
        &[
            ("mode", 0x0, VALUE | STATIC, mode),
            ("spot", 0x8, VALUE | STATIC | VALUE_TYPE, spot_handle),
        ],
    );
    memory.fields(
        spot,
        &[
            ("x", 0x10, INT, 0),
            ("zero", 0, VALUE | STATIC, spot_handle),
        ],
    );
    memory.statics(spot, 0x10);
    let storage = memory.statics(owner, 0x10);
    memory.put(storage, &ints([-7, 0, 8]));
    let report = indexed.report();
    let value = |index: usize| &report["fields"][index]["value"];
    assert_eq!(report["fields"][0]["placement"], "static");
    assert_eq!(value(0)["value"], -7, "{report}");
    assert_eq!(value(1)["struct_type"]["class"], hex(spot), "{report}");
    assert_eq!(
        outcomes(value(1)),
        [json!(8), json!("static_struct_recursion")]
    );
}

#[test]
fn collections_of_structs_are_found_by_their_handles() {
    let new = || {
        let inline = Inline::of_struct(&[("x", 0x10, INT, 0), ("y", 0x14, INT, 0)]);
        let mut indexed = Indexed::new(inline, 16);
        let memory = &mut indexed.inline.memory;
        let fields = memory.field_array(indexed.inline.owner);
        memory.put(fields + 0x18, &0x18i32.to_le_bytes());
        let element = memory.managed_type(VALUE, indexed.handle);
        (indexed, element)
    };
    let check = |item: &Value, class: u64, expected: [i32; 2]| {
        assert_eq!(item["struct_type"]["class"], hex(class), "{item}");
        assert_eq!(outcomes(item), expected);
    };

    let (mut indexed, element) = new();
    let array = indexed.inline.array(element, 2, &ints([1, 2, 3, 4]));
    indexed.inline.sized(array, SIZES, 8);
    let field = indexed.inline.field();
    let items = item_values(&field["value"]);
    check(&items[0], indexed.inline.class, [1, 2]);
    check(&items[1], indexed.inline.class, [3, 4]);

    let (indexed, element) = new();
    let mut listed = Listed::new(indexed.inline, element, 1, 2, &ints([1, 2, 3, 4]));
    listed.inline.sized(listed.array, SIZES, 8);
    let value = listed.value();
    assert_eq!(value["returned"], 1, "{value}");
    check(&value["items"][0]["value"], listed.inline.class, [1, 2]);

    let (mut indexed, element) = new();
    let key = indexed.inline.memory.managed_type(INT, 0);
    let bytes = entry(5, -1, &ints([6, 7, 8, 0]));
    let mut inline = indexed.inline;
    inline.memory.sizes(inline.class, SIZES, 0x18, 0, 0);
    let mapped = Mapped::new(inline, [key, element], (12, 24), [1, 0, -1], 1, &bytes);
    let value = mapped.value();
    assert_eq!(value["items"][0]["key"], 6, "{value}");
    check(&value["items"][0]["value"], mapped.inline.class, [7, 8]);
}

#[test]
fn a_handle_of_two_classes_is_ambiguous() {
    let mut indexed = Indexed::of_enum();
    let (other, spot) = indexed.spot(9);
    let (twin, _) = indexed.spot(10);
    let (owner, mode) = (indexed.inline.owner, indexed.handle);
    let memory = &mut indexed.inline.memory;
    memory.own_type(twin, VALUE, mode);
    memory.fields(
        owner,
        &[
            ("a", 0x18, VALUE, mode),
            ("b", 0x1c, VALUE, mode),
            ("c", 0x20, VALUE, spot),
        ],
    );
    let report = indexed.report();
    assert_eq!(outcomes(&report)[..2], ["value_type_unresolved"; 2]);
    let third = &report["fields"][2]["value"];
    assert_eq!(third["struct_type"]["class"], hex(other), "{report}");
    assert_eq!(report["class_index"]["ambiguous"], 1, "{report}");
    assert!(report["class_index"].get("errors").is_none(), "{report}");
}

#[test]
fn without_one_proven_table_value_types_stay_unresolved() {
    const MODULE: &str = "managed_class_index_module";
    const METADATA: &str = "managed_class_index_metadata";
    const TABLE: &str = "managed_class_index_table";
    type Change = fn(&mut UnityMemory, &Metadata);
    let cases: [(&str, Change); 13] = [
        (MODULE, |memory, at| memory.put(at.module, b"ZM")),
        (MODULE, |memory, at| memory.put(at.module + 0x80, b"NE")),
        // The section is not writable, or not in the module.
        (MODULE, |memory, at| memory.put(at.module + 0x1d7, &[0x40])),
        (MODULE, |memory, at| memory.put(at.module + 0x1bb, &[1])),
        (METADATA, |memory, at| memory.pointer(at.pointers, 0)),
        (METADATA, |memory, at| memory.put(at.header, &[0])),
        (METADATA, |memory, at| memory.put(at.header + 4, &[24])),
        (METADATA, |memory, at| memory.put(at.header + 4, &[35])),
        // The size is not that of whole definitions, or those of the object are not among them.
        (METADATA, |memory, at| memory.put(at.header + 0xa4, &[1])),
        (METADATA, |memory, at| {
            memory.put(at.header + 0xa4, &0x58u32.to_le_bytes())
        }),
        (TABLE, |memory, at| memory.pointer(at.pointers + 8, 0)),
        // The class of the object is not in its slot.
        (TABLE, |memory, at| memory.pointer(at.slot(3), 0)),
        // A copy of the table.
        (TABLE, |memory, at| {
            let start = (at.table - BASE) as usize;
            let bytes = memory.0[start..start + at.slots as usize * 8].to_vec();
            let copy = memory.allocate(bytes.len());
            memory.put(copy, &bytes);
            memory.pointer(at.pointers + 0x10, copy);
        }),
    ];
    for (index, (stage, change)) in cases.into_iter().enumerate() {
        println!("case {index}");
        let mut indexed = Indexed::of_enum();
        change(&mut indexed.inline.memory, &indexed.metadata);
        indexed.refused(stage);
    }

    // The module is not loaded, as in a game without IL2CPP.
    let inline = Inline::of_enum("Mode", INT);
    let report = inspect_managed_object(&inline.memory, inline.object);
    assert!(report.get("class_index").is_none(), "{report}");
    let mut inline = inline;
    let ty = inline.memory.managed_type(VALUE, HANDLE);
    inline.memory.field_type(inline.owner, 0, ty);
    for (slot, class) in [(0, inline.system[0]), (1, inline.owner)] {
        inline.memory.own_type(class, CLASS, HANDLE + slot * 0x58);
    }
    inline.assert_unresolved();
    let report = inspect_managed_object(&inline.memory, inline.object);
    assert_eq!(report["class_index"]["error"]["stage"], MODULE, "{report}");

    // One class is not enough to prove a table.
    let mut indexed = Indexed::of_enum();
    let object = indexed.inline.system[0];
    indexed.inline.memory.pointer(object + 0x78, 0);
    indexed.refused("managed_class_index_anchors");
}

#[test]
fn a_bad_class_in_the_table_leaves_only_its_type_unresolved() {
    const CLASS_STAGE: &str = "managed_class_index_class";
    const IMAGE: &str = "managed_class_index_image";
    type Change = fn(&mut UnityMemory, u64, u64);
    let cases: [(&str, Change); 9] = [
        (CLASS_STAGE, |memory, slot, class| {
            memory.pointer(slot, class + 4)
        }),
        (CLASS_STAGE, |memory, slot, _| memory.pointer(slot, HANDLE)),
        (CLASS_STAGE, |memory, _, class| {
            memory.pointer(class + 0x78, 0)
        }),
        // The two embedded types have other codes, or both have that of a class.
        (CLASS_STAGE, |memory, _, class| {
            memory.put(class + 0x2a, &[0x12])
        }),
        (CLASS_STAGE, |memory, _, class| {
            memory.put(class + 0x2a, &[0x12]);
            memory.put(class + 0x3a, &[0x12]);
        }),
        // The class is that of another definition.
        (CLASS_STAGE, |memory, _, class| {
            memory.pointer(class + 0x20, HANDLE);
            memory.pointer(class + 0x30, HANDLE);
        }),
        (IMAGE, |memory, _, class| memory.pointer(class, 0)),
        (IMAGE, |memory, _, class| memory.image(class, "")),
        ("managed_type_name", |memory, _, class| {
            memory.pointer(class + 0x10, 0)
        }),
    ];
    for (index, (stage, change)) in cases.into_iter().enumerate() {
        println!("case {index}");
        let mut indexed = Indexed::of_enum();
        let (spot, handle) = indexed.spot(9);
        let class = indexed.inline.class;
        let slot = indexed.metadata.slot(SLOT);
        change(&mut indexed.inline.memory, slot, class);
        indexed.bad_class(stage);

        let (owner, mode) = (indexed.inline.owner, indexed.handle);
        let fields = [("a", 0x18, VALUE, mode), ("b", 0x1c, VALUE, handle)];
        indexed.inline.memory.fields(owner, &fields);
        let report = indexed.report();
        assert_eq!(outcomes(&report)[0], "value_type_unresolved", "{report}");
        let other = &report["fields"][1]["value"];
        assert_eq!(other["struct_type"]["class"], hex(spot), "{report}");
    }

    // A class that is not loaded is not an error.
    let mut indexed = Indexed::of_enum();
    let slot = indexed.metadata.slot(SLOT);
    indexed.inline.memory.pointer(slot, 0);
    let index = indexed.unresolved();
    assert!(index.get("errors").is_none(), "{index}");

    // Nor is a handle one if it is between two definitions or after the last.
    for handle in [indexed.handle + 4, indexed.metadata.handle(15) + 0x58] {
        let ty = indexed.inline.memory.managed_type(VALUE, handle);
        let owner = indexed.inline.owner;
        indexed.inline.memory.field_type(owner, 0, ty);
        indexed.bad_class("managed_class_index_metadata");
    }
}

#[test]
fn classes_and_their_table_may_cross_pages() {
    // The table always starts two slots before the end of a page.
    let mut indexed = Indexed::of_enum();
    let memory = &mut indexed.inline.memory;
    for offset in [0xfa0, 0xfe0, 0xff0] {
        memory.allocate_page(offset);
        let class = memory.class("Game", "Mode", indexed.inline.system[2]);
        assert_eq!(class % 0x1000, offset as u64);
        memory.fields(class, &[("value__", 0x10, INT, 0)]);
        memory.load(&indexed.metadata, SLOT, class, VALUE);
        let report = inspect_managed_object(memory, indexed.inline.object);
        let value = &report["fields"][0]["value"];
        assert_eq!(value["enum_type"]["class"], hex(class), "{report}");
    }
}

#[test]
fn at_most_8192_loaded_classes_are_read() {
    const WINDOW: u64 = 1024;
    let mut indexed = Indexed::new(Inline::of_enum("Mode", INT), 9 * WINDOW);
    // Every slot has a class, and the value types are in one window each.
    let filler = indexed.inline.system[0];
    for slot in SLOT + 1..9 * WINDOW {
        let at = indexed.metadata.slot(slot);
        indexed.inline.memory.pointer(at, filler);
    }
    indexed
        .inline
        .memory
        .pointer(indexed.metadata.slot(4), filler);
    let handles: Vec<u64> = (0..9)
        .map(|window| indexed.spot(window * WINDOW + 10).1)
        .collect();
    let fields: Vec<_> = handles
        .iter()
        .map(|handle| ("x", 0x18, VALUE, *handle))
        .collect();
    let owner = indexed.inline.owner;
    indexed.inline.memory.fields(owner, &fields);
    let report = indexed.report();
    for index in 0..8 {
        let value = &report["fields"][index]["value"];
        assert_eq!(value["struct_type"]["name"], "\u{e000}s", "{report}");
    }
    assert_eq!(outcomes(&report)[8], "value_type_unresolved", "{report}");
    let index = &report["class_index"];
    assert_eq!(index["slots"], 9 * WINDOW, "{index}");
    assert_eq!(index["loaded"], 8192, "{index}");
    assert_eq!(index["errors"][0]["stage"], "managed_class_index_limit");
}
