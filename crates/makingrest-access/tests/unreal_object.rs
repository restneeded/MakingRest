//! Objects of a synthetic Unreal target, by an explicit layout.

#[path = "support/unreal_memory.rs"]
mod unreal_memory;

use makingrest_access::{
    MemoryAccess, UnrealDiscoveredObject, UnrealLayout, UnrealObjectList, UnrealPage,
    UnrealSessionLayout, inspect_unreal_object, list_unreal_objects, unreal_refs,
};
#[cfg(windows)]
use makingrest_access::{ProcessRoot, roots::module_at};
use makingrest_wbcore::WbResult;
use serde_json::{Value, json};
use unreal_memory::*;

fn page(offset: usize, limit: usize) -> UnrealPage {
    UnrealPage::new(offset, limit).unwrap()
}

fn parsed(layout: &Value) -> UnrealLayout {
    UnrealLayout::parse(&layout.to_string()).unwrap()
}

fn inspect(memory: &UnrealMemory, object: u64, page: UnrealPage) -> WbResult<Value> {
    let layout = parsed(&layout("game.exe", 0x100));
    let report = inspect_unreal_object(memory, &layout, object, page)?;
    Ok(serde_json::to_value(report).unwrap())
}

fn refs(memory: &UnrealMemory, object: u64, page: UnrealPage) -> WbResult<Value> {
    let layout = parsed(&layout("game.exe", 0x100));
    let report = unreal_refs(memory, &layout, object, page)?;
    Ok(serde_json::to_value(report).unwrap())
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

fn property<'v>(report: &'v Value, name: &str) -> &'v Value {
    let properties = report["properties"].as_array().unwrap();
    let found = properties.iter().find(|property| property["name"] == name);
    &found.unwrap()["value"]
}

/// The source, label and target of each edge, sorted.
fn edges(list: &Value) -> Vec<(String, String, String)> {
    let name = |end: &Value| {
        let name = end.get("static_root").unwrap_or(&end["name"]);
        name.as_str().unwrap_or("?").to_string()
    };
    let edges = list["edges"].as_array().unwrap().iter();
    let mut edges: Vec<_> = edges
        .map(|edge| {
            let label = edge["label"].as_str().unwrap().to_string();
            (name(&edge["source"]), label, name(&edge["target"]))
        })
        .collect();
    edges.sort();
    edges
}

fn named(edges: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    let edges = edges.iter();
    edges
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

#[test]
fn an_object_has_its_typed_properties_and_nested_containers() {
    let (memory, game, _) = mounted();
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["address"], hex(game.hero));
    assert_eq!(report["name"], "Hero");
    assert_eq!(report["class"]["name"], "Actor");
    assert_eq!(report["class"]["address"], hex(game.actor_class));
    assert_eq!(report["outer"]["name"], "Main");
    assert_eq!(report["outer"]["class"]["name"], "Level");
    assert_eq!(report["complete"], true, "{report:#}");
    let index = memory.objects.iter().position(|at| *at == game.hero);
    assert_eq!(report["index"], json!(index));

    assert_eq!(
        property(&report, "Health"),
        &json!({"kind": "int", "value": -5})
    );
    assert_eq!(
        property(&report, "Speed"),
        &json!({"kind": "float", "value": 1.5})
    );
    assert_eq!(
        property(&report, "Tag"),
        &json!({"kind": "name", "value": "player"})
    );
    // A name in UTF-16.
    assert_eq!(property(&report, "Target")["target"]["name"], "Rivalin ä");

    let squads = property(&report, "Squads");
    assert_eq!(
        (&squads["container"], &squads["count"]),
        (&json!("map"), &json!(3))
    );
    assert_eq!(squads["free_slots"], 1);
    let slots = squads["elements"].as_array().unwrap();
    assert_eq!(slots.len(), 2);
    assert_eq!(
        (&slots[1]["ordinal"], &slots[1]["key"]["value"]),
        (&json!(2), &json!(9))
    );
    assert_eq!(slots[1]["value"]["count"], 0);
    let members = &slots[0]["value"]["elements"];
    assert_eq!(members[0]["value"]["target"]["address"], hex(game.rival));
    assert_eq!(members[1]["ordinal"], 1);
    assert_eq!(members[1]["value"]["target"]["address"], hex(game.hero));

    let friends = property(&report, "Friends");
    assert_eq!(friends["elements"].as_array().unwrap().len(), 1);
    assert_eq!(friends["elements"][0]["ordinal"], 1);
    assert_eq!(
        friends["elements"][0]["value"]["target"]["name"],
        "Rivalin ä"
    );
}

#[test]
fn references_go_through_containers_and_cycles_up_to_the_world() {
    let (memory, game, _) = mounted();
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    let rival = "Rivalin ä";
    let outgoing = [
        ("Hero", "Friends[1]", rival),
        ("Hero", "Squads[0].value[0]", rival),
        ("Hero", "Squads[0].value[1]", "Hero"),
        ("Hero", "Target", rival),
        ("Hero", "class", "Actor"),
        ("Hero", "outer", "Main"),
    ];
    assert_eq!(edges(&report["outgoing"]), named(&outgoing));
    let incoming = [
        ("Hero", "Squads[0].value[1]", "Hero"),
        ("Main", "Actors[0]", "Hero"),
        (rival, "Target", "Hero"),
    ];
    assert_eq!(edges(&report["incoming"]), named(&incoming));
    assert_eq!(report["complete"], true, "{report:#}");
    assert_eq!(report["objects_scanned"], memory.objects.len());

    let ancestry = &report["ancestry"];
    assert_eq!(ancestry["outers"][0]["name"], "Main");
    assert_eq!(ancestry["outers"][1]["name"], "Arena");
    assert_eq!(ancestry["end"], "root");
    assert_eq!(ancestry["world"]["address"], hex(game.world));

    let edge = report["outgoing"]["edges"].as_array().unwrap().iter();
    let edge = edge.clone().find(|e| e["label"] == "Squads[0].value[0]");
    assert_eq!(
        edge.unwrap()["path"],
        json!([
            {"property": "Squads"},
            {"container": "map", "ordinal": 0, "side": "value"},
            {"container": "array", "ordinal": 0},
        ])
    );
}

#[test]
fn a_static_root_refers_to_the_world() {
    let (memory, game, _) = mounted();
    let report = refs(&memory, game.world, page(0, 64)).unwrap();
    let incoming = [("GWorld", "GWorld", "Arena"), ("Main", "outer", "Arena")];
    assert_eq!(edges(&report["incoming"]), named(&incoming));
    let first = &report["incoming"]["edges"][0];
    assert_eq!(first["kind"], "static_root");
    assert_eq!(first["slot"], hex(memory.statics_at + 0x60));
    assert_eq!(report["ancestry"]["world"]["name"], "Arena");

    // Edges have pages too, which go on after the static roots.
    let second = refs(&memory, game.world, page(1, 1)).unwrap();
    assert_eq!(edges(&second["incoming"]), named(&incoming[1..]));
    assert_eq!(second["incoming"]["next_offset"], Value::Null);
    let first = refs(&memory, game.world, page(0, 1)).unwrap();
    assert_eq!(first["incoming"]["next_offset"], 1);
}

#[test]
fn outers_in_a_circle_end() {
    let (mut memory, game, _) = mounted();
    memory.set_outer(game.world, game.level);
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["ancestry"]["end"], "cycle");
    assert_eq!(report["ancestry"]["outers"].as_array().unwrap().len(), 2);
}

#[test]
fn a_large_array_has_pages_and_is_searched_in_few_requests() {
    let (mut memory, game, _) = mounted();
    let mut pointers = vec![game.rival; 3000];
    pointers[2999] = game.hero;
    let data = memory.array_of(game.level + VALUES, &pointers);

    let report = inspect(&memory, game.level, page(2990, 1024)).unwrap();
    let actors = property(&report, "Actors");
    assert_eq!(
        (&actors["offset"], &actors["next_offset"]),
        (&json!(2990), &Value::Null)
    );
    assert_eq!(actors["elements"].as_array().unwrap().len(), 10);
    assert_eq!(actors["elements"][9]["ordinal"], 2999);
    assert_eq!(actors["elements"][9]["address"], hex(data + 2999 * 8));
    assert_eq!(report["complete"], false);
    let report = inspect(&memory, game.level, page(0, 1024)).unwrap();
    assert_eq!(property(&report, "Actors")["next_offset"], 1024);

    memory.requests.borrow_mut().clear();
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert!(edges(&report["incoming"]).contains(&named(&[("Main", "Actors[2999]", "Hero")])[0]));
    let requests = memory.requests.borrow().len();
    assert!(requests < 100, "{requests} requests");

    // An unreadable page of the block is a gap, and nothing else is lost.
    memory.hole.set(Some((data + 0x1000, data + 0x2000)));
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["complete"], false);
    assert_eq!(report["gaps"][0]["label"], "Actors");
    assert_eq!(report["gap_count"], 1);
    assert_eq!(report["incoming"]["total"], 2);
}

#[test]
fn a_block_of_huge_elements_is_cut_by_its_bytes() {
    let (mut memory, game, _) = mounted();
    let inner = memory.property("", "ObjectProperty", 0);
    let huge = memory.container("Huge", "ArrayProperty", VALUES, 0x1_0000, &[inner]);
    let class = memory.class("Huge", &[huge]);
    let object = memory.object("Huge", class, 0);
    memory.pointer(object + VALUES, game.hero);
    memory.int(object + VALUES + 8, 1 << 24);
    memory.finish(game.world);
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["truncated"], true);
    assert!(report["elements_scanned"].as_u64().unwrap() < 1000);
}

#[test]
fn a_wrong_layout_is_refused_before_anything_is_read() {
    let good = layout("game.exe", 0x100);
    for (pointer, value) in [
        ("/schema", json!(2)),
        ("/module", json!("")),
        ("/object_array/rva", json!(0)),
        ("/object_array/rva", json!("0x104")),
        ("/object_array/stride", json!(0)),
        ("/object_array/item_object", json!(0x18)),
        ("/object_array/max_objects", json!(1u64 << 40)),
        ("/object_array/max_objects", json!("many")),
        ("/object/outer", json!(0x10)),
        ("/object/class", json!(0x11)),
        ("/object/class", json!(-8)),
        ("/class/properties", json!(0x10)),
        ("/property/next", json!("0xffffffffffffffff")),
        ("/property/inner", json!(0x38)),
        ("/container/count", json!(4)),
        ("/name/encoding", json!("name_pool")),
        ("/name/max_length", json!(0)),
        ("/static_roots/0/rva", json!(3)),
        ("/static_roots/0/name", json!("")),
    ] {
        let mut wrong = good.clone();
        *wrong.pointer_mut(pointer).unwrap() = value.clone();
        let error = UnrealLayout::parse(&wrong.to_string()).unwrap_err();
        assert_eq!(error.code, "UnrealLayoutInvalid", "{pointer} = {value}");
    }
    let mut unknown = good.clone();
    unknown["object"]["key"] = json!(1);
    assert!(UnrealLayout::parse(&unknown.to_string()).is_err());
    assert!(UnrealLayout::parse("{").is_err());

    // Names of a pool need to know where it is, and inline ones have none.
    let refused = |layout: &Value| {
        let error = UnrealLayout::parse(&layout.to_string()).unwrap_err();
        assert_eq!(error.code, "UnrealLayoutInvalid", "{}", layout["name"]);
    };
    let mut pooled = good.clone();
    pooled["name"]["encoding"] = json!("fname_pool_v1");
    refused(&pooled);
    pooled["name"]["pool"] = json!({
        "rva": "0x200", "blocks": "0x10", "block_count": 8,
        "max_blocks": 8192, "entries_per_block": "0x10000", "entry_stride": 2,
    });
    parsed(&pooled);
    for encoding in ["inline_length_v1", "fname_pool_encoded_v1", "name_pool"] {
        let mut wrong = pooled.clone();
        wrong["name"]["encoding"] = json!(encoding);
        refused(&wrong);
        wrong["name"].as_object_mut().unwrap().remove("pool");
        if encoding != "inline_length_v1" {
            refused(&wrong);
        }
    }
    for (key, value) in [
        ("max_blocks", json!(1)),
        ("max_blocks", json!(65536)),
        ("entries_per_block", json!(1)),
        ("blocks", json!(0x10_0000)),
        ("block_count", json!(0xc)),
        ("block_count", json!(0x18)),
        ("block_count", json!(0x10_0000)),
    ] {
        let mut edge = pooled.clone();
        edge["name"]["pool"][key] = value;
        parsed(&edge);
    }
    for (key, value) in [
        ("rva", json!(0)),
        ("rva", json!(0x204)),
        ("rva", json!(1u64 << 32)),
        ("blocks", json!(0x14)),
        ("blocks", json!(0x10_0008)),
        ("block_count", json!(0xa)),
        ("block_count", json!(0x10)),
        ("block_count", json!(0x14)),
        ("block_count", json!(0x10_0004)),
        ("max_blocks", json!(0)),
        ("max_blocks", json!(65537)),
        ("entries_per_block", json!(0)),
        ("entries_per_block", json!(65537)),
        ("entry_stride", json!(0)),
        ("entry_stride", json!(1)),
        ("entry_stride", json!(4)),
        ("unknown", json!(1)),
    ] {
        let mut wrong = pooled.clone();
        wrong["name"]["pool"][key] = value;
        refused(&wrong);
    }
    for key in [
        "rva",
        "blocks",
        "block_count",
        "max_blocks",
        "entries_per_block",
        "entry_stride",
    ] {
        let mut partial = pooled.clone();
        partial["name"]["pool"].as_object_mut().unwrap().remove(key);
        refused(&partial);
    }

    // An RVA outside the module is only known with the target, but before a read.
    let (memory, game, _) = mounted();
    let outside = parsed(&layout("game.exe", 0x1000));
    let error = inspect_unreal_object(&memory, &outside, game.hero, page(0, 1)).unwrap_err();
    assert_eq!(error.code, "UnrealLayoutMismatch");
    let other = parsed(&layout("other.exe", 0x100));
    assert!(unreal_refs(&memory, &other, game.hero, page(0, 1)).is_err());
    assert!(memory.requests.borrow().is_empty());
}

#[test]
fn a_session_layout_is_only_for_its_build_and_session() {
    let (memory, game, inner) = mounted();
    let build = "ab".repeat(32);
    let envelope = |session: &str| json!({"schema": 2, "binary_sha256": build, "runtime_session": session, "layout": inner});
    let code = |text: &str, build: &str, session: &str| {
        let error = UnrealSessionLayout::parse(text, build, session).unwrap_err();
        error.code.to_string()
    };
    const BUILD: &str = "UnrealLayoutBuildMismatch";
    const SESSION: &str = "UnrealLayoutSessionMismatch";

    // The same layout in two sessions, where each file is only good for its own.
    let (one, two) = (envelope("one").to_string(), envelope("two").to_string());
    assert_eq!(code(&one, &build, "two"), SESSION);
    assert_eq!(code(&two, &build, "one"), SESSION);
    assert_eq!(code(&one, &build, "One"), SESSION);
    assert_eq!(code(&one, &build, " "), SESSION);
    assert_eq!(code(&one, &"cd".repeat(32), "one"), BUILD);
    assert_eq!(code(&one, &build.to_uppercase(), "one"), BUILD);
    assert_eq!(code(&one, "", "one"), BUILD);

    for (key, expected) in [("binary_sha256", BUILD), ("runtime_session", SESSION)] {
        let mut wrong = envelope("one");
        for value in [json!(null), json!(1), json!(["one", build]), json!("")] {
            wrong[key] = value;
            assert_eq!(code(&wrong.to_string(), &build, "one"), expected);
        }
        wrong.as_object_mut().unwrap().remove(key);
        assert_eq!(code(&wrong.to_string(), &build, "one"), expected);
        // Twice is ambiguous, even with the same value.
        let twice = format!("{{\"{key}\": {}, {}", envelope("one")[key], &one[1..]);
        assert_eq!(code(&twice, &build, "one"), expected);
        // The pins are checked before the layout.
        wrong["layout"] = json!({});
        assert_eq!(code(&wrong.to_string(), &build, "one"), expected);
    }

    for (pointer, value) in [
        ("/schema", json!(1)),
        ("/schema", json!(3)),
        ("/layout/schema", json!(2)),
        ("/layout/object/outer", json!(0x10)),
        ("/layout", envelope("one")),
    ] {
        let mut wrong = envelope("one");
        *wrong.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            code(&wrong.to_string(), &build, "one"),
            "UnrealLayoutInvalid"
        );
    }
    let mut unknown = envelope("one");
    unknown["key"] = json!(1);
    assert_eq!(
        code(&unknown.to_string(), &build, "one"),
        "UnrealLayoutInvalid"
    );
    assert_eq!(code("[]", &build, "one"), "UnrealLayoutInvalid");

    // Neither file is taken for the other.
    assert_eq!(code(&inner.to_string(), &build, "one"), BUILD);
    let error = UnrealLayout::parse(&one).unwrap_err();
    assert_eq!(error.code, "UnrealLayoutInvalid");
    assert!(memory.requests.borrow().is_empty());

    let report = |layout: &UnrealLayout| {
        let report = inspect_unreal_object(&memory, layout, game.hero, page(0, 64)).unwrap();
        serde_json::to_value(report).unwrap()
    };
    let plain = report(&parsed(&inner));
    assert_eq!(plain["name"], "Hero");
    for (text, session) in [(&one, "one"), (&two, "two")] {
        let layout = UnrealSessionLayout::parse(text, &build, session).unwrap();
        assert_eq!(report(&layout), plain);
    }
}

#[test]
fn a_minidump_is_unsupported_and_not_read() {
    let (mut memory, game, _) = mounted();
    memory.kind = "minidump";
    for result in [
        inspect(&memory, game.hero, page(0, 1)),
        refs(&memory, game.hero, page(0, 1)),
    ] {
        assert_eq!(result.unwrap_err().code, "UnrealMinidumpUnsupported");
    }
    assert!(memory.requests.borrow().is_empty());
}

#[test]
fn bad_data_is_an_error_where_it_is() {
    // More objects than the layout allows: only the head of the array is read.
    let (mut memory, game, _) = mounted();
    memory.int(memory.statics_at + 0x28, 5000);
    let error = refs(&memory, game.hero, page(0, 1)).unwrap_err();
    assert_eq!(error.code, "UnrealLayoutMismatch");
    assert_eq!(memory.requests.borrow().len(), 1);

    let (mut memory, game, _) = mounted();
    memory.int(game.hero + SQUADS + 8, -1);
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(property(&report, "Squads")["kind"], "unreadable");
    assert_eq!(property(&report, "Health")["value"], -5);
    assert_eq!(report["complete"], false);

    // A class whose properties go round.
    let (mut memory, game, _) = mounted();
    let first = memory.property("First", "IntProperty", HEALTH);
    memory.pointer(first, first);
    memory.pointer(game.actor_class + 0x60, first);
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["properties"].as_array().unwrap().len(), 1);
    assert_eq!(report["properties_error"]["code"], "UnrealDataInvalid");

    // A type that is not read.
    let (mut memory, game, _) = mounted();
    let odd = memory.property("Odd", "StructProperty", HEALTH);
    memory.pointer(game.actor_class + 0x60, odd);
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(property(&report, "Odd")["kind"], "unsupported");
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["gaps"][0]["label"], "Odd");

    let (memory, game, _) = mounted();
    let error = inspect(&memory, game.hero + 8, page(0, 64)).unwrap_err();
    assert_eq!(error.code, "UnrealObjectNotFound");
}

#[test]
fn an_object_that_is_replaced_meanwhile_is_no_result() {
    let (memory, game, _) = mounted();
    inspect(&memory, game.hero, page(0, 64)).unwrap();
    let requests = memory.requests.take().len();
    memory
        .change
        .set(Some((requests - 1, game.hero + 0x18, game.world)));
    let error = inspect(&memory, game.hero, page(0, 64)).unwrap_err();
    assert_eq!(error.code, "UnrealObjectChanged");
}

/// So few that the objects of the target need several chunks.
const PER_CHUNK: usize = 3;

/// The target of [`mounted`] with a chunked object array, and where its chunks are.
fn chunked_target(per: usize) -> (UnrealMemory, Game, Value, u64, Vec<u64>) {
    let (mut memory, game, layout) = mounted();
    let (table, chunks) = memory.chunk(per);
    (memory, game, chunked(layout, per), table, chunks)
}

fn inspect_by(memory: &dyn MemoryAccess, layout: &Value, object: u64) -> WbResult<Value> {
    let report = inspect_unreal_object(memory, &parsed(layout), object, page(0, 64))?;
    Ok(serde_json::to_value(report).unwrap())
}

fn refs_by(memory: &dyn MemoryAccess, layout: &Value, object: u64) -> WbResult<Value> {
    let report = unreal_refs(memory, &parsed(layout), object, page(0, 64))?;
    Ok(serde_json::to_value(report).unwrap())
}

/// Everything that is reported on every object.
fn all_reports(memory: &dyn MemoryAccess, layout: &Value, objects: &[u64]) -> Value {
    let reports = objects.iter().map(|&object| {
        json!({
            "object": inspect_by(memory, layout, object).unwrap(),
            "refs": refs_by(memory, layout, object).unwrap(),
        })
    });
    reports.collect()
}

#[test]
fn a_chunked_array_has_the_same_reports_as_a_flat_one() {
    let (memory, _, flat) = mounted();
    let expected = all_reports(&memory, &flat, &memory.objects);
    let count = memory.objects.len();
    for per in [1, 2, PER_CHUNK, count - 1, count, count + 1, 200] {
        let (mut memory, _, layout, _, chunks) = chunked_target(per);
        assert_eq!(chunks.len(), count.div_ceil(per));
        assert_eq!(
            all_reports(&memory, &layout, &memory.objects),
            expected,
            "{per}"
        );
        // A provider like DMA, with small requests.
        memory.kind = "dma";
        memory.most = 40;
        assert_eq!(
            all_reports(&memory, &layout, &memory.objects),
            expected,
            "{per}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_chunked_array_is_read_from_a_process() {
    use std::sync::atomic::{AtomicU64, Ordering};
    /// The statics of the target in this process.
    static OWN: [AtomicU64; STATICS / 8] = [const { AtomicU64::new(0) }; STATICS / 8];

    let (memory, _, layout, ..) = chunked_target(PER_CHUNK);
    let mut expected = all_reports(&memory, &layout, &memory.objects);
    relative(&mut expected, &memory);

    let mut heap = vec![0u64; HEAP / 8];
    let mut memory = UnrealMemory::new(OWN.as_ptr() as u64, heap.as_mut_ptr() as u64);
    let game = game(&mut memory);
    memory.finish(game.world);
    memory.chunk(PER_CHUNK);
    let words = |bytes: &[u8]| -> Vec<u64> {
        let words = bytes.chunks_exact(8);
        words
            .map(|word| u64::from_le_bytes(word.try_into().unwrap()))
            .collect()
    };
    heap.copy_from_slice(&words(&memory.heap));
    for (slot, word) in OWN.iter().zip(words(&memory.statics)) {
        slot.store(word, Ordering::SeqCst);
    }
    let root = ProcessRoot::open(std::process::id()).unwrap();
    let modules = root.modules().unwrap();
    let module = module_at(&modules, memory.statics_at).unwrap();
    let layout = unreal_memory::layout(&module.name, memory.statics_at - module.base);
    let mut process = all_reports(&root, &chunked(layout, PER_CHUNK), &memory.objects);
    std::hint::black_box(&heap);
    relative(&mut process, &memory);
    assert_eq!(process, expected);
}

#[test]
fn an_object_array_has_exactly_one_form() {
    let flat = layout("game.exe", 0x100);
    let good = chunked(flat.clone(), PER_CHUNK);
    let refused = |layout: &Value| {
        let error = UnrealLayout::parse(&layout.to_string()).unwrap_err();
        assert_eq!(error.code, "UnrealLayoutInvalid", "{layout}");
    };
    parsed(&good);
    let keys = ["chunks", "chunk_count", "items_per_chunk"];
    for key in keys {
        // Without one of them, and a flat array with one of them.
        let mut partial = good.clone();
        partial["object_array"].as_object_mut().unwrap().remove(key);
        refused(&partial);
        let mut mixed = flat.clone();
        mixed["object_array"][key] = good["object_array"][key].clone();
        refused(&mixed);
    }
    let mut both = good.clone();
    both["object_array"]["items"] = flat["object_array"]["items"].clone();
    refused(&both);
    let mut neither = flat.clone();
    neither["object_array"]
        .as_object_mut()
        .unwrap()
        .remove("items");
    refused(&neither);

    for (key, value) in [
        ("items_per_chunk", json!(0)),
        ("items_per_chunk", json!(-1)),
        ("items_per_chunk", json!((1u64 << 20) + 1)),
        ("stride", json!(0)),
        ("stride", json!(0x1c)),
        ("chunks", json!("0x24")),
        ("chunks", json!("0x18")),
        ("chunk_count", json!("0x18")),
        ("chunk_count", json!("0x24")),
        ("chunk_count", json!("0xfffffffffffffffc")),
        ("pointer_encoding", json!("encoded_v1")),
        ("pointer_encoding", json!("xor")),
    ] {
        let mut wrong = good.clone();
        wrong["object_array"][key] = value;
        refused(&wrong);
    }
    for mut direct in [flat, good] {
        direct["object_array"]["pointer_encoding"] = json!("direct");
        parsed(&direct);
    }

    // The fields of the chunks have to be in the module too.
    let (memory, game, mut outside, ..) = chunked_target(PER_CHUNK);
    for key in ["chunks", "chunk_count"] {
        let inside = outside["object_array"][key].clone();
        outside["object_array"][key] = json!(0x1000);
        let error = inspect_by(&memory, &outside, game.hero).unwrap_err();
        assert_eq!(error.code, "UnrealLayoutMismatch");
        outside["object_array"][key] = inside;
    }
    assert!(memory.requests.borrow().is_empty());
}

#[test]
fn a_wrong_head_of_a_chunked_array_is_refused_before_its_chunks_are_read() {
    let refused = |change: &dyn Fn(&mut UnrealMemory)| {
        let (mut memory, game, layout, ..) = chunked_target(PER_CHUNK);
        change(&mut memory);
        for read in [inspect_by, refs_by] {
            let error = read(&memory, &layout, game.hero).unwrap_err();
            assert_eq!(error.code, "UnrealLayoutMismatch");
            assert_eq!(memory.requests.take().len(), 1);
        }
    };
    // Eight objects need three chunks.
    for chunks in [-1, 0, 2, (1 << 20) + 1, i32::MAX] {
        refused(&|memory| memory.int(memory.statics_at + CHUNK_COUNT, chunks));
    }
    // More objects than the chunks have room for, and than are allowed.
    for count in [-1, 13, 5000] {
        refused(&|memory| memory.int(memory.statics_at + COUNT, count));
    }
    // No pointer, and one whose chunks do not end in user space.
    for table in [0, 8, 0x2_0004, 0x7fff_fffe_fff8, u64::MAX - 7] {
        refused(&|memory| memory.pointer(memory.statics_at + CHUNKS, table));
    }
    // Without the head there is nothing.
    let (memory, game, layout, ..) = chunked_target(PER_CHUNK);
    let at = memory.statics_at + CHUNKS;
    memory.hole.set(Some((at, at + 8)));
    assert!(inspect_by(&memory, &layout, game.hero).is_err());
}

#[test]
fn a_chunk_that_is_not_there_is_a_gap_and_moves_no_index() {
    // The hero is in the last chunk, and one before it is bad.
    let (memory, game, layout, _, chunks) = chunked_target(PER_CHUNK);
    let whole = inspect_by(&memory, &layout, game.hero).unwrap();
    let count = memory.objects.len();

    // Null, not aligned, with an end outside of user space, and the same as another one.
    for (chunk, pointer) in [(0, 0), (0, 0x2_0004), (0, 0x7fff_fffe_fff8), (1, chunks[0])] {
        let (mut memory, game, layout, table, _) = chunked_target(PER_CHUNK);
        memory.pointer(table + chunk * 8, pointer);
        let report = inspect_by(&memory, &layout, game.hero).unwrap();
        assert_eq!(report["index"], whole["index"]);
        let report = refs_by(&memory, &layout, game.hero).unwrap();
        assert_eq!(report["object"]["index"], whole["index"]);
        assert_eq!(
            (&report["complete"], &report["gap_count"]),
            (&json!(false), &json!(1))
        );
        assert_eq!(report["gaps"][0]["label"], "object_array");
        assert_eq!(report["gaps"][0]["error"]["code"], "UnrealDataInvalid");
        assert_eq!(report["gaps"][0]["at"], hex(table + chunk * 8));
        assert_eq!(report["objects_scanned"], count - PER_CHUNK);
    }

    // A chunk that is not mapped.
    let (mut memory, game, layout, table, _) = chunked_target(PER_CHUNK);
    memory.pointer(table, 0x5000_0000);
    let report = refs_by(&memory, &layout, game.hero).unwrap();
    assert_eq!(report["object"]["index"], whole["index"]);
    assert_eq!(report["gap_count"], 1);
    assert_eq!(report["gaps"][0]["at"], hex(0x5000_0000));
    assert_eq!(report["objects_scanned"], count - PER_CHUNK);
    // An object of it is not found, and the failure says why that can be.
    let error = inspect_by(&memory, &layout, memory.objects[0]).unwrap_err();
    assert_eq!(error.code, "UnrealObjectNotFound");
    assert!(error.message.contains("1 parts of the array"), "{error:?}");

    // Without the pointers to the chunks no object is found.
    let (memory, game, layout, table, _) = chunked_target(PER_CHUNK);
    memory.hole.set(Some((table, table + 8)));
    let error = refs_by(&memory, &layout, game.hero).unwrap_err();
    assert_eq!(error.code, "UnrealObjectNotFound");
}

#[test]
fn an_unreadable_page_of_a_chunk_costs_only_its_own_read() {
    let per = 300;
    let (mut memory, game, _) = mounted();
    // The objects of the game are at the end of the second chunk.
    let filler = memory.heap_at + 0x1_f000;
    let listed = memory.objects.len();
    let fillers = (0..2 * per - listed).map(|index| filler + index as u64 * 8);
    let objects: Vec<_> = fillers.chain(memory.objects.iter().copied()).collect();
    memory.objects = objects;
    let (_, chunks) = memory.chunk(per);
    memory.int(memory.statics_at + COUNT, 2 * per as i32);
    let layout = chunked(layout("game.exe", 0x100), per);
    let hero = memory.objects.iter().position(|at| *at == game.hero);

    // The second of the three reads of the first chunk.
    let item = chunk_item(&chunks, per, 130);
    memory.hole.set(Some((item, item + 8)));
    let report = refs_by(&memory, &layout, game.hero).unwrap();
    assert_eq!(report["object"]["index"], json!(hero));
    assert_eq!(report["objects_scanned"], 2 * per - 128);
    let gaps = report["gaps"].as_array().unwrap();
    let array: Vec<_> = gaps
        .iter()
        .filter(|gap| gap["label"] == "object_array")
        .collect();
    assert_eq!(array.len(), 1);
    assert_eq!(array[0]["at"], hex(chunk_item(&chunks, per, 128) - 8));
}

#[test]
fn many_bad_chunks_are_counted_and_few_are_listed() {
    let (mut memory, game, layout) = mounted();
    let empty = 1000;
    let mut objects = vec![0; empty];
    objects.append(&mut memory.objects);
    memory.objects = objects;
    let (table, _) = memory.chunk(1);
    memory.int(memory.statics_at + COUNT, memory.objects.len() as i32);
    for chunk in 0..empty as u64 {
        memory.pointer(table + chunk * 8, 0);
    }
    let layout = chunked(layout, 1);
    memory.requests.borrow_mut().clear();
    let report = refs_by(&memory, &layout, game.hero).unwrap();
    assert_eq!(report["gap_count"], empty);
    assert_eq!(report["gaps"].as_array().unwrap().len(), 32);
    assert_eq!(report["objects_scanned"], memory.objects.len() - empty);
    assert!(memory.requests.borrow().len() < 100);
    let error = inspect_by(&memory, &layout, game.hero + 8).unwrap_err();
    assert!(error.message.contains("1000 parts"), "{error:?}");
}

#[test]
fn null_dangling_and_duplicate_items_are_the_same_in_both_forms() {
    let report = |per: Option<usize>| {
        let (mut memory, game, mut layout) = mounted();
        let hero = memory.objects.iter().position(|at| *at == game.hero);
        // Before the hero a null, and after the rival the hero again and something not mapped.
        memory.objects.insert(0, 0);
        memory.objects.extend([game.hero, 0x5000_0000]);
        memory.finish(game.world);
        if let Some(per) = per {
            memory.chunk(per);
            layout = chunked(layout, per);
        }
        let report = refs_by(&memory, &layout, game.hero).unwrap();
        assert_eq!(report["object"]["index"], json!(hero.unwrap() + 1));
        // Neither the null nor the second hero is an object of its own.
        assert_eq!(report["objects_scanned"], memory.objects.len() - 2);
        assert_eq!(report["incoming"]["total"], 3);
        assert_eq!(report["gap_count"], 1);
        assert_eq!(report["gaps"][0]["at"], hex(0x5000_0000));
        assert_eq!(report["gaps"][0]["label"], "object");
        json!([report, inspect_by(&memory, &layout, game.hero).unwrap()])
    };
    let flat = report(None);
    for per in [1, 2, PER_CHUNK, 64] {
        assert_eq!(report(Some(per)), flat, "{per}");
    }
}

/// So few that the names of the target need several blocks.
const PER_BLOCK: usize = 32;
/// Where the hero has the name that is the value of its property `Tag`.
const TAG: u64 = VALUES + 8;

/// The target of [`mounted`] with its names in a pool.
fn pooled_target(per: usize) -> (UnrealMemory, Game, Value, Pool) {
    let (mut memory, game, layout) = mounted();
    let pool = memory.pool(per);
    (memory, game, pooled(layout, per), pool)
}

#[test]
fn names_of_a_pool_have_the_same_reports_as_inline_ones() {
    let (memory, _, inline) = mounted();
    let expected = all_reports(&memory, &inline, &memory.objects);
    assert!(expected.to_string().contains("Rivalin ä"));
    let inline_requests = memory.requests.take().len();
    // The wide name needs all of a block with ten entries.
    for per in [10, 16, PER_BLOCK, 4096] {
        for items in [None, Some(1), Some(PER_CHUNK), Some(200)] {
            let (mut memory, _, mut layout) = mounted();
            if let Some(items) = items {
                memory.chunk(items);
                layout = chunked(layout, items);
            }
            let pool = memory.pool(per);
            assert_eq!(pool.blocks.len() > 1, per < 4096);
            let layout = pooled(layout, per);
            let reports = all_reports(&memory, &layout, &memory.objects);
            assert_eq!(reports, expected, "{per} {items:?}");
            let requests = memory.requests.take().len();
            assert!(
                requests < inline_requests * 2,
                "{requests}, not {inline_requests}"
            );
            // A provider like DMA, with small requests.
            memory.kind = "dma";
            memory.most = 40;
            let reports = all_reports(&memory, &layout, &memory.objects);
            assert_eq!(reports, expected, "{per} {items:?}");
        }
    }
}

#[test]
fn a_wrong_head_of_a_name_pool_is_refused_before_anything_else_is_read() {
    let refused = |change: &dyn Fn(&mut UnrealMemory)| {
        let (mut memory, game, layout, _) = pooled_target(PER_BLOCK);
        change(&mut memory);
        for read in [inspect_by, refs_by] {
            let error = read(&memory, &layout, game.hero).unwrap_err();
            assert_eq!(error.code, "UnrealLayoutMismatch");
            assert!(error.message.contains("name pool"), "{error:?}");
            assert_eq!(memory.requests.take().len(), 1);
        }
    };
    for count in [i32::MIN, -1, 0, MAX_POOL_BLOCKS + 1, i32::MAX] {
        refused(&|memory| memory.int(memory.statics_at + POOL_BLOCK_COUNT, count));
    }
    // No pointer, and one whose blocks do not end in user space.
    for table in [0, 8, 0x2_0004, 0x7fff_fffe_fff8, u64::MAX - 7] {
        refused(&|memory| memory.pointer(memory.statics_at + POOL_BLOCKS, table));
    }
    for at in [POOL_BLOCKS, POOL_BLOCK_COUNT] {
        let (memory, game, layout, _) = pooled_target(PER_BLOCK);
        let at = memory.statics_at + at;
        memory.hole.set(Some((at, at + 4)));
        assert!(inspect_by(&memory, &layout, game.hero).is_err());
    }

    // The head has to be in the module, which is known before a read.
    let (memory, game, layout, _) = pooled_target(PER_BLOCK);
    for key in ["rva", "blocks", "block_count"] {
        let mut outside = layout.clone();
        outside["name"]["pool"][key] = json!(0x1000);
        let error = inspect_by(&memory, &outside, game.hero).unwrap_err();
        assert_eq!(error.code, "UnrealLayoutMismatch");
    }
    assert!(memory.requests.borrow().is_empty());
}

/// Inspects the hero after a change that only its `Tag` can suffer from, and returns that value.
fn changed_tag(per: usize, change: impl Fn(&mut UnrealMemory, &Game, &Pool)) -> Value {
    let (mut memory, game, layout, pool) = pooled_target(per);
    let whole = inspect_by(&memory, &layout, game.hero).unwrap();
    change(&mut memory, &game, &pool);
    let report = inspect_by(&memory, &layout, game.hero).unwrap();
    for name in ["Health", "Speed", "Target", "Squads", "Friends"] {
        assert_eq!(property(&report, name), property(&whole, name));
    }
    let tag = property(&report, "Tag").clone();
    assert_eq!(report["complete"], tag["kind"] == "name");
    tag
}

fn refused_tag(
    (code, message): (&str, &str),
    per: usize,
    change: impl Fn(&mut UnrealMemory, &Game, &Pool),
) {
    let tag = changed_tag(per, change);
    assert_eq!(tag["kind"], "unreadable", "{message}");
    assert_eq!(tag["error"]["code"], code, "{tag}");
    let found = tag["error"]["message"].as_str().unwrap();
    assert!(found.contains(message), "{found}");
}

const INVALID: &str = "UnrealDataInvalid";

fn unmapped() -> String {
    makingrest_wbcore::TypedFailure::read_failed(0, 0, "")
        .code
        .to_string()
}

#[test]
fn a_name_index_outside_of_the_pool_is_an_error_of_that_name() {
    let end = |pool: &Pool| (pool.blocks.len() * pool.per_block) as i32;
    for past in [0, 1, 1000] {
        refused_tag((INVALID, "index"), PER_BLOCK, |memory, game, pool| {
            memory.int(game.hero + TAG, end(pool) + past);
        });
    }
    refused_tag((INVALID, "index"), PER_BLOCK, |memory, game, _| {
        memory.int(game.hero + TAG, -1);
    });

    // The last entry of the last block has only room for its header.
    let last = |header: u16| {
        move |memory: &mut UnrealMemory, game: &Game, pool: &Pool| {
            let index = end(pool) - 1;
            memory.int(game.hero + TAG, index);
            memory.put(pool.entry(index), &header.to_le_bytes());
        }
    };
    let empty = json!({"kind": "name", "value": ""});
    assert_eq!(changed_tag(4096, last(0)), empty);
    for header in [1 << 6, 1 << 6 | 1] {
        refused_tag((INVALID, "end of its block"), 4096, last(header));
    }
    // One before it there is room for two bytes.
    for (length, text, value) in [(2 << 6, *b"ab", "ab"), (1 << 6 | 1, [0xe4, 0], "ä")] {
        let tag = changed_tag(4096, |memory, game, pool| {
            let index = end(pool) - 2;
            memory.int(game.hero + TAG, index);
            memory.put(pool.entry(index), &u16::to_le_bytes(length));
            memory.put(pool.entry(index) + 2, &text);
        });
        assert_eq!(tag, json!({"kind": "name", "value": value}));
    }
    refused_tag((INVALID, "end of its block"), 4096, |memory, game, pool| {
        let index = end(pool) - 2;
        memory.int(game.hero + TAG, index);
        memory.put(pool.entry(index), &(2u16 << 6 | 1).to_le_bytes());
    });
}

#[test]
fn a_bad_block_of_the_name_pool_is_an_error_of_its_names() {
    // One more block, which only the tag is in.
    let add = |memory: &mut UnrealMemory, game: &Game, pool: &Pool, block: u64| {
        let blocks = pool.blocks.len();
        memory.int(memory.statics_at + POOL_BLOCK_COUNT, blocks as i32 + 1);
        memory.pointer(pool.table + blocks as u64 * 8, block);
        memory.int(game.hero + TAG, (blocks * pool.per_block) as i32);
    };
    for block in [0, 1, 0x2_0004, 0x7fff_fffe_fff8, u64::MAX - 7] {
        refused_tag((INVALID, "block"), PER_BLOCK, |memory, game, pool| {
            add(memory, game, pool, block);
        });
    }
    refused_tag((&unmapped(), ""), PER_BLOCK, |memory, game, pool| {
        add(memory, game, pool, 0x5000_0000);
    });
    // The pointer to the block cannot be read.
    refused_tag((&unmapped(), ""), PER_BLOCK, |memory, game, pool| {
        add(memory, game, pool, pool.blocks[0]);
        let slot = pool.table + pool.blocks.len() as u64 * 8;
        memory.hole.set(Some((slot, slot + 8)));
    });
}

#[test]
fn a_bad_entry_of_the_name_pool_is_an_error_of_its_name() {
    let tag = |memory: &UnrealMemory, game: &Game, pool: &Pool| {
        pool.entry(memory.name_word(game.hero + TAG))
    };
    // 64 are allowed, and there is room for more.
    for (length, allowed) in [(64, true), (65, false), (1023, false)] {
        let change = |memory: &mut UnrealMemory, game: &Game, pool: &Pool| {
            let index = 2048;
            memory.int(game.hero + TAG, index);
            memory.put(pool.entry(index), &(length << 6 | 0x3e_u16).to_le_bytes());
            memory.put(pool.entry(index) + 2, &[b'x'; 64]);
        };
        if allowed {
            assert_eq!(changed_tag(4096, change)["value"], "x".repeat(64));
        } else {
            refused_tag((INVALID, "a length of"), 4096, change);
        }
    }
    // No UTF-8, and a half of a surrogate pair.
    refused_tag((INVALID, "no text"), PER_BLOCK, |memory, game, pool| {
        memory.put(tag(memory, game, pool) + 2, &[0xff]);
    });
    refused_tag((INVALID, "no text"), PER_BLOCK, |memory, game, pool| {
        let entry = tag(memory, game, pool);
        memory.put(entry, &(1u16 << 6 | 1).to_le_bytes());
        memory.put(entry + 2, &0xd800u16.to_le_bytes());
    });
    // The header or the end of the text cannot be read.
    for (start, end) in [(0, 2), (6, 8)] {
        refused_tag((&unmapped(), ""), PER_BLOCK, |memory, game, pool| {
            let entry = tag(memory, game, pool);
            memory.hole.set(Some((entry + start, entry + end)));
        });
    }
}

#[test]
fn a_bad_name_of_an_object_costs_no_reference() {
    let (memory, game, layout, _) = pooled_target(PER_BLOCK);
    let whole = refs_by(&memory, &layout, game.rival).unwrap();
    for hole in [false, true] {
        let (mut memory, game, layout, _) = pooled_target(PER_BLOCK);
        let at = game.hero + NAME;
        let code = if hole {
            memory.hole.set(Some((at, at + 4)));
            unmapped()
        } else {
            memory.int(at, i32::MAX);
            INVALID.to_string()
        };
        let report = refs_by(&memory, &layout, game.rival).unwrap();
        for list in ["incoming", "outgoing"] {
            assert_eq!(report[list]["total"], whole[list]["total"]);
        }
        let incoming = report["incoming"]["edges"].as_array().unwrap();
        let hero = incoming
            .iter()
            .map(|edge| &edge["source"])
            .find(|source| source["address"] == hex(game.hero))
            .unwrap();
        assert_eq!(hero["name"], Value::Null);
        assert_eq!(hero["error"]["code"], code);
        assert_eq!(hero["class"]["name"], "Actor");
        // An object without a name is not inspected.
        let error = inspect_by(&memory, &layout, game.hero).unwrap_err();
        assert_eq!(error.code, code);
    }
}

fn list(memory: &UnrealMemory, layout: &Value, page: UnrealPage) -> UnrealObjectList {
    list_unreal_objects(memory, &parsed(layout), page, &|| false).unwrap()
}

/// The index and address of each listed object.
fn listed(list: &UnrealObjectList) -> Vec<(usize, u64)> {
    let objects = list.objects.iter();
    objects
        .map(|found| (found.object.index.unwrap() as usize, found.object.address.0))
        .collect()
}

/// The target with these objects in its array, flat or in chunks of `per`.
fn with_objects(objects: &[u64], per: Option<usize>) -> (UnrealMemory, Value) {
    let (mut memory, game, layout) = mounted();
    memory.objects = objects.to_vec();
    memory.finish(game.world);
    match per {
        Some(per) => {
            memory.chunk(per);
            (memory, chunked(layout, per))
        }
        None => (memory, layout),
    }
}

#[test]
fn listed_objects_have_pages_by_their_global_index() {
    let (a, b, c, d) = (0x5000_0000, 0x5000_0100, 0x5000_0200, 0x5000_0300);
    // With free items, one object twice, and nothing live at the end.
    let array = [0, a, b, 0, 0, a, c, d, 0, 0];
    for per in [None, Some(1), Some(PER_CHUNK), Some(64)] {
        let (memory, layout) = with_objects(&array, per);
        for (offset, limit, expected, next) in [
            (0, 2, vec![(1, a), (2, b)], Some(3)),
            (2, 1, vec![(2, b)], Some(3)),
            (3, 1, vec![(6, c)], Some(7)),
            // The items after the last object are no reason for one more page.
            (7, 1, vec![(7, d)], None),
            (3, 2, vec![(6, c), (7, d)], None),
            (0, 1024, vec![(1, a), (2, b), (6, c), (7, d)], None),
            (8, 1, vec![], None),
            (usize::MAX, 1024, vec![], None),
        ] {
            let list = list(&memory, &layout, page(offset, limit));
            assert_eq!(listed(&list), expected, "{per:?} {offset} {limit}");
            assert_eq!(list.objects_scanned, expected.len());
            assert_eq!(list.next_offset, next, "{per:?} {offset} {limit}");
            assert!(list.complete && list.gaps.is_empty() && list.gap_count == 0);
        }
    }
}

#[test]
fn large_pages_of_objects_list_each_once_in_few_requests() {
    // Only the heads of the objects are mapped. They are behind the heap of the target.
    let (_, game, _) = mounted();
    let objects: Vec<_> = (0..2200).map(|index| 0x4_0000 + index * 0x40).collect();
    for per in [None, Some(550)] {
        let (mut memory, layout) = with_objects(&objects, per);
        assert_eq!(memory.heap_at + memory.heap.len() as u64, objects[0]);
        for index in 0..objects.len() {
            let mut head = [0; 0x40];
            head[0x10..0x18].copy_from_slice(&game.actor_class.to_le_bytes());
            head[0x18..0x20].copy_from_slice(&objects[0].to_le_bytes());
            head[0x20..0x24].copy_from_slice(&4i32.to_le_bytes());
            head[0x24..0x28].copy_from_slice(format!("{index:04}").as_bytes());
            memory.heap.extend(head);
        }
        let (mut found, mut sizes, mut next) = (Vec::new(), Vec::new(), Some(0));
        while let Some(offset) = next {
            memory.requests.borrow_mut().clear();
            let list = list(&memory, &layout, page(offset, 1024));
            let requests = memory.requests.borrow().len();
            assert!(requests < 20, "{requests} requests");
            sizes.push(list.objects.len());
            found.extend(listed(&list));
            for UnrealDiscoveredObject { object, outer } in &list.objects {
                assert_eq!(object.name, Some(format!("{:04}", object.index.unwrap())));
                let class = object.class.as_ref().unwrap();
                assert_eq!(class.name.as_deref(), Some("Actor"));
                // The outer is on the first page only.
                let outer = outer.as_ref().unwrap();
                assert_eq!(
                    (outer.index, outer.name.as_deref()),
                    (Some(0), Some("0000"))
                );
                assert!(object.error.is_none() && outer.error.is_none());
            }
            next = list.next_offset;
        }
        assert_eq!(sizes, [1024, 1024, 152]);
        let expected: Vec<_> = objects.iter().copied().enumerate().collect();
        assert_eq!(found, expected);
    }
}

/// The target in every form: names inline or in a pool, and the array flat or in chunks.
fn every_form() -> Vec<(UnrealMemory, Game, Value)> {
    let forms = [(false, false), (false, true), (true, false), (true, true)];
    let forms = forms.into_iter().map(|(in_pool, in_chunks)| {
        let (mut memory, game, mut layout) = mounted();
        if in_chunks {
            memory.chunk(PER_CHUNK);
            layout = chunked(layout, PER_CHUNK);
        }
        if in_pool {
            memory.pool(PER_BLOCK);
            layout = pooled(layout, PER_BLOCK);
        }
        (memory, game, layout)
    });
    forms.collect()
}

fn list_json(memory: &UnrealMemory, layout: &Value) -> Vec<Value> {
    let list = list(memory, layout, page(0, 1024));
    assert!(list.complete && list.gap_count == 0);
    assert_eq!(list.objects.len(), memory.objects.len());
    let objects = list.objects.iter();
    objects
        .map(|object| serde_json::to_value(object).unwrap())
        .collect()
}

#[test]
fn listed_objects_have_their_names_classes_and_outers() {
    for (memory, game, layout) in every_form() {
        let objects = list_json(&memory, &layout);
        let at = |address: u64| {
            let index = memory.objects.iter().position(|at| *at == address);
            index.unwrap()
        };
        let class = |address: u64, name: &str| json!({"address": hex(address), "name": name});
        // After the classes of classes and of worlds.
        let level_class = memory.objects[2];
        assert_eq!(
            objects[at(game.hero)],
            json!({
                "address": hex(game.hero),
                "index": at(game.hero),
                "name": "Hero",
                "class": class(game.actor_class, "Actor"),
                "outer": {
                    "address": hex(game.level),
                    "index": at(game.level),
                    "name": "Main",
                    "class": class(level_class, "Level"),
                },
            })
        );
        assert_eq!(objects[at(game.rival)]["name"], "Rivalin ä");
        assert_eq!(objects[at(game.level)]["outer"]["name"], "Arena");
        assert_eq!(objects[at(game.world)]["outer"], Value::Null);

        // They are what the other reports have.
        for (object, &address) in objects.iter().zip(&memory.objects) {
            let mut expected = refs_by(&memory, &layout, address).unwrap()["object"].clone();
            expected["outer"] = inspect_by(&memory, &layout, address).unwrap()["outer"].clone();
            assert_eq!(object, &expected);
        }

        // A page with only the hero still knows its outer.
        let one = list(&memory, &layout, page(at(game.hero), 1));
        assert_eq!(json!(one.objects), json!([objects[at(game.hero)]]));

        // Neither the values nor the list of properties are read.
        memory.requests.borrow_mut().clear();
        list_json(&memory, &layout);
        let requests = memory.requests.take();
        for (start, size) in [(game.hero + VALUES, 0xa0), (game.actor_class + 0x60, 8)] {
            memory.hole.set(Some((start, start + size)));
            assert_eq!(list_json(&memory, &layout), objects);
            assert_eq!(memory.requests.take(), requests);
        }
    }
}

#[test]
fn a_listed_object_keeps_its_own_errors() {
    let (class_at, outer_at) = (0x10, 0x18);
    type Change<'a> = &'a dyn Fn(&mut UnrealMemory, &Game);
    type Check<'a> = &'a dyn Fn(&Value, &Game);
    // Checks the hero after a change, and that every object without a part in it is as before.
    let changed = |change: Change, check: Check, shared: fn(&Game) -> Option<u64>| {
        for (mut memory, game, layout) in every_form() {
            let whole = list_json(&memory, &layout);
            change(&mut memory, &game);
            let objects = list_json(&memory, &layout);
            for (object, whole) in objects.iter().zip(&whole) {
                assert_eq!(object["address"], whole["address"]);
                assert_eq!(object["index"], whole["index"]);
                if object["address"] == hex(game.hero) {
                    check(object, &game);
                    continue;
                }
                let parts = [whole, &whole["class"], &whole["outer"]];
                let suffers = shared(&game)
                    .is_some_and(|at| parts.iter().any(|part| part["address"] == hex(at)));
                if !suffers {
                    assert_eq!(object, whole);
                }
            }
        }
    };

    // Its name has no valid length or index, or cannot be read.
    let bad_name = |code: String| {
        move |hero: &Value, _: &Game| {
            assert_eq!(hero["name"], Value::Null);
            assert_eq!(hero["error"]["code"], code);
            assert_eq!(hero["class"]["name"], "Actor");
            assert_eq!(hero["outer"]["name"], "Main");
            assert_eq!(hero["outer"]["error"], Value::Null);
        }
    };
    changed(
        &|memory, game| memory.int(game.hero + NAME, i32::MAX),
        &bad_name(INVALID.into()),
        |_| None,
    );
    changed(
        &|memory, game| {
            let at = game.hero + NAME;
            memory.hole.set(Some((at, at + 4)));
        },
        &bad_name(unmapped()),
        |_| None,
    );

    // It has no class, or the name of its class is bad.
    changed(
        &|memory, game| memory.pointer(game.hero + class_at, 0),
        &|hero, _| {
            assert_eq!(hero["name"], "Hero");
            assert_eq!(hero["class"], Value::Null);
            assert_eq!(hero["error"]["code"], INVALID);
        },
        |_| None,
    );
    changed(
        &|memory, game| memory.int(game.actor_class + NAME, i32::MAX),
        &|hero, game| {
            assert_eq!(hero["name"], "Hero");
            let class = json!({"address": hex(game.actor_class), "name": null});
            assert_eq!(hero["class"], class);
            assert_eq!(hero["error"]["code"], INVALID);
            assert_eq!(hero["outer"]["name"], "Main");
        },
        |game| Some(game.actor_class),
    );

    // Its outer cannot be read, is no live object, or has a bad name.
    changed(
        &|memory, game| {
            let at = game.hero + outer_at;
            memory.hole.set(Some((at, at + 8)));
        },
        &|hero, _| {
            assert_eq!(hero["name"], "Hero");
            assert_eq!(hero["outer"], Value::Null);
            assert_eq!(hero["error"]["code"], unmapped());
        },
        |_| None,
    );
    changed(
        &|memory, game| memory.set_outer(game.hero, 0x5000_0000),
        &|hero, _| {
            assert_eq!(hero["error"], Value::Null);
            let outer =
                json!({"address": hex(0x5000_0000), "index": null, "name": null, "class": null});
            assert_eq!(hero["outer"], outer);
        },
        |_| None,
    );
    changed(
        &|memory, game| memory.int(game.level + NAME, i32::MAX),
        &|hero, game| {
            assert_eq!(hero["name"], "Hero");
            assert_eq!(hero["error"], Value::Null);
            assert_eq!(hero["outer"]["address"], hex(game.level));
            assert_eq!(hero["outer"]["name"], Value::Null);
            assert_eq!(hero["outer"]["error"]["code"], INVALID);
            assert_eq!(hero["outer"]["class"]["name"], "Level");
        },
        |game| Some(game.level),
    );
}

#[test]
fn gaps_of_the_array_are_listed_with_every_page_of_objects() {
    // A bad chunk moves no index.
    let (mut memory, _, layout, table, _) = chunked_target(PER_CHUNK);
    memory.pointer(table + 8, 0);
    let all: Vec<_> = memory.objects.iter().copied().enumerate().collect();
    let first = list(&memory, &layout, page(0, PER_CHUNK));
    assert_eq!(listed(&first), all[..PER_CHUNK]);
    assert_eq!(first.next_offset, Some(PER_CHUNK));
    let second = list(&memory, &layout, page(PER_CHUNK, 64));
    assert_eq!(listed(&second), all[2 * PER_CHUNK..]);
    assert_eq!(second.next_offset, None);
    for list in [first, second] {
        assert_eq!((list.complete, list.gap_count), (false, 1));
        assert_eq!(list.gaps[0].at.0, table + 8);
        assert_eq!(list.gaps[0].label, "object_array");
        assert_eq!(list.gaps[0].error.code, INVALID);
    }

    // An unreadable part of a flat array.
    let objects: Vec<_> = (0..300).map(|index| 0x5000_0000 + index * 0x10).collect();
    let (memory, layout) = with_objects(&objects, None);
    let items = u64::from_le_bytes(memory.statics[0x20..0x28].try_into().unwrap());
    memory.hole.set(Some((items, items + 8)));
    let report = list(&memory, &layout, page(0, 1));
    assert_eq!(listed(&report), [(128, objects[128])]);
    assert_eq!(report.next_offset, Some(129));
    assert_eq!((report.complete, report.gap_count), (false, 1));
    assert_eq!(report.gaps[0].at.0, items);

    // Many gaps are counted, and few are listed.
    let (mut memory, layout) = with_objects(&objects, Some(1));
    memory.pointer(memory.statics_at + CHUNKS, memory.heap_at + 0x1_e000);
    memory.put(memory.heap_at + 0x1_e000, &[0; 300 * 8]);
    let report = list(&memory, &layout, page(0, 1));
    assert_eq!((report.gaps.len(), report.gap_count), (32, 300));
    assert_eq!((report.objects_scanned, report.next_offset), (0, None));
    assert!(!report.complete);
}

#[test]
fn a_cancelled_listing_of_objects_has_no_partial_page() {
    let (flat, _, flat_layout) = mounted();
    let (parts, _, parts_layout, ..) = chunked_target(PER_CHUNK);
    for (memory, layout) in [(flat, flat_layout), (parts, parts_layout)] {
        let layout = parsed(&layout);
        // Before the array is read, while it is, also for a page after its end, and before a window.
        for (offset, allowed, reads) in [
            (0, 0, false),
            (0, 1, true),
            (usize::MAX, 1, true),
            (0, 2, true),
        ] {
            memory.requests.borrow_mut().clear();
            let asked = std::cell::Cell::new(0);
            let cancelled = || asked.replace(asked.get() + 1) >= allowed;
            let page = page(offset, 64);
            let error = list_unreal_objects(&memory, &layout, page, &cancelled).unwrap_err();
            assert_eq!(error.code, "UnrealDiscoveryCancelled");
            assert_eq!(asked.get(), allowed + 1);
            assert_eq!(!memory.requests.borrow().is_empty(), reads);
        }
    }
}

#[test]
fn a_chunk_that_is_replaced_meanwhile_is_no_result() {
    let (memory, game, layout, table, chunks) = chunked_target(PER_CHUNK);
    inspect_by(&memory, &layout, game.hero).unwrap();
    let requests = memory.requests.take().len();
    let index = memory.objects.iter().position(|at| *at == game.hero);
    let index = index.unwrap();
    let slot = table + (index / PER_CHUNK) as u64 * 8;
    for (at, value) in [
        (slot, chunks[0]),
        (chunk_item(&chunks, PER_CHUNK, index), game.world),
    ] {
        let (memory, ..) = chunked_target(PER_CHUNK);
        memory.change.set(Some((requests - 1, at, value)));
        let error = inspect_by(&memory, &layout, game.hero).unwrap_err();
        assert_eq!(error.code, "UnrealObjectChanged");
    }
}
