use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_dump::adapters::{il2cpp, mono, zircon};
use makingrest_dump::{
    EngineModel, Field, apply_to_db, import_file, import_json, split_type, value_type,
};
use makingrest_wbcore::ids::ValueType;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, EngineFamily, FactStatus, Source};
use serde_json::json;
use std::path::Path;

#[test]
fn zircon_mini_imports_into_the_normalized_model() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("dumps")
        .join("zircon-mini.json");
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Unreal);
    assert_eq!(model.source, "zircon@0.10.0");
    assert_eq!(model.class_count(), 2);
    assert_eq!(model.field_count(), 8);
    let player = model.find_class("Player").unwrap();
    assert_eq!(player.parent.as_deref(), Some("Entity"));
    assert_eq!(player.size, Some(96));
    let health = model.find_field("Player", "health").unwrap();
    assert_eq!(health.offset, 0x10);
    assert_eq!(health.ty, "f32");
    assert_eq!(health.size, 4);
    assert_eq!(model.enums[0].name, "ETeam");
    assert_eq!(model.enums[0].values.len(), 2);

    // Re-importing the raw JSON directly works too.
    let text = std::fs::read_to_string(&path).unwrap();
    let again = zircon::parse(&text).unwrap();
    assert_eq!(again, model);
    assert_eq!(import_json(&text).unwrap(), model);
}

#[test]
fn zircon_packages_import_classes_and_native_rvas() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dumps")
        .join("zircon-packages.json");
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Unreal);
    assert_eq!(model.source, "zircon@0.10.0");
    assert_eq!(model.class_count(), 2);
    let methods = |class: &str| -> Vec<(String, Option<u64>)> {
        let class = model.find_class(class).unwrap();
        let methods = class.methods.iter();
        methods.map(|m| (m.name.clone(), m.rva)).collect()
    };
    assert_eq!(
        methods("Actor"),
        [
            ("SetOwner".to_string(), Some(0x401000)),
            ("ReceiveTick".to_string(), None),
        ]
    );
    // Both functions keep the address they share.
    assert_eq!(
        methods("Hero"),
        [
            ("Jump".to_string(), Some(0x402a00)),
            ("Crouch".to_string(), Some(0x402a00)),
        ]
    );
    let hero = model.find_class("Hero").unwrap();
    assert_eq!(hero.size, Some(720));
    let parent = makingrest_dump::model::Parents::new(&model).parent(hero);
    assert_eq!(parent.unwrap().name, "Actor");

    // Classes of two packages with one name stay apart.
    let text = std::fs::read_to_string(&path).unwrap();
    let twice = zircon::parse(&text.replace("Hero", "Actor")).unwrap();
    let names: Vec<_> = twice.classes.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["/Script/Engine.Actor", "/Script/Game.Actor"]);
}

#[test]
fn dump_import_stores_fields_with_source_and_a_confirmed_layout_wins() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "d".repeat(64);
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("fixtures")
            .join("dumps")
            .join("zircon-mini.json"),
    )
    .unwrap();
    let model = import_json(&text).unwrap();
    let count = apply_to_db(&mut db, &binary, &model, Some("run-1")).unwrap();
    assert_eq!(count.fields, 8);
    let fact = db
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(fact.value["offset"], 0x10);
    assert_eq!(fact.sources[0].tool, "zircon");
    assert_eq!(fact.sources[0].version, "0.10.0");
    assert_eq!(fact.sources[0].run_id.as_deref(), Some("run-1"));
    assert_eq!(fact.sources[0].provenance, Provenance::Reflection);

    // Confirm the layout from a runtime read (second source), then import a conflicting
    // inferred layout: the confirmed view stays current and both revisions are visible.
    let confirmed = FactWrite {
        binary_id: binary.clone(),
        kind: "field".into(),
        key: "Player::health".into(),
        value: json!({"offset": 16, "ty": "f32", "size": 4}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: Source::new("makingrest-wb", "1.6.0", Provenance::RuntimeRead),
        evidence: Some("mem struct read".into()),
        carried_from: None,
    };
    db.record_fact(&confirmed).unwrap();
    let conflicting = r#"{
      "engine": "unreal",
      "source": "zircon@0.10.0",
      "classes": [{"name": "Player", "fields": [
        {"name": "health", "offset": "0x20", "ty": "f32", "size": 4, "confidence": "low"}
      ]}]
    }"#;
    let inferred = import_json(conflicting).unwrap();
    assert_eq!(
        inferred.find_field("Player", "health").unwrap().confidence,
        Confidence::Low
    );
    apply_to_db(&mut db, &binary, &inferred, None).unwrap();
    let current = db
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(
        current.status,
        FactStatus::Confirmed,
        "confirmed layout must remain current"
    );
    assert_eq!(current.value["offset"], 0x10);
    let explained = db.explain(current.id).unwrap();
    assert_eq!(
        explained.revisions.len(),
        3,
        "observed, confirmed, and inferred revisions are kept"
    );
    assert!(
        explained
            .revisions
            .iter()
            .any(|r| r.value["offset"] == 0x20 && r.status == FactStatus::Inferred)
    );
    assert!(
        explained
            .revisions
            .iter()
            .any(|r| r.value["offset"] == 0x10)
    );
}

#[test]
fn il2cpp_and_mono_text_adapters_produce_classes() {
    let il2cpp_text = r#"
// Namespace:
public class Player : Entity // TypeDefIndex: 1
{
    // Fields
    public float health; // 0x10
    public int team; // 0x14
    public void TakeDamage() { }
}
"#;
    let model = il2cpp::parse(il2cpp_text).unwrap();
    assert_eq!(model.engine, EngineFamily::UnityIl2Cpp);
    assert_eq!(model.find_field("Player", "health").unwrap().offset, 0x10);
    assert_eq!(model.find_field("Player", "team").unwrap().offset, 0x14);
    assert_eq!(
        model.find_class("Player").unwrap().parent.as_deref(),
        Some("Entity")
    );

    let mono_text = r#"
public class Inventory {
    public int count;
    public bool open;
}
"#;
    let mono_model = mono::parse(mono_text).unwrap();
    assert_eq!(mono_model.engine, EngineFamily::UnityMono);
    let inv = mono_model.find_class("Inventory").unwrap();
    assert_eq!(inv.fields.len(), 2);
    assert_eq!(inv.fields[0].confidence, Confidence::Low);
    assert_eq!(inv.fields[1].offset, 4);
}

#[test]
fn auto_detection_routes_ordinary_csharp_to_mono() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Inventory.cs");
    std::fs::write(
        &path,
        r#"public class Inventory {
    public int count;
    public bool open;
}
"#,
    )
    .unwrap();

    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::UnityMono);
    assert_eq!(model.find_class("Inventory").unwrap().fields.len(), 2);
}

#[test]
fn mono_reads_the_layout_dnspy_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Player.cs");
    std::fs::write(
        &path,
        r#"using System;

namespace Game
{
    // Token: 0x02000002 RID: 2
    [Serializable]
    public class Player : Entity
    {
        // Token: 0x06000001 RID: 1
        public void Hit(int amount = 1)
        {
            int left = this.health - amount;
            if (left < 0)
            {
                this.name = "} dead; {";
            }
        }

        public static bool operator ==(Player a, Player b)
        {
            return true;
        }

        public int Lives { get; set; } = 3;

        public bool Dead => this.health == 0;

        // Token: 0x04000001 RID: 1
        [Range(0, 100)]
        public int health = 100;

        private int[] slots = { 1, 2 };

        public Vector3 pos = new Vector3(0f, 1f, 0f);

        public struct Stats
        {
            public float speed;
        }

        internal string name;
    }

    public class Pool<TKey, TValue> : Base where TKey : IKey
    {
        public int count;
    }
}
"#,
    )
    .unwrap();

    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::UnityMono);
    let names = |class: &str| -> Vec<String> {
        let class = model.find_class(class).unwrap();
        class.fields.iter().map(|f| f.name.clone()).collect()
    };
    assert_eq!(names("Player"), ["health", "slots", "pos", "name"]);
    assert_eq!(names("Stats"), ["speed"]);
    assert_eq!(names("Pool<TKey, TValue>"), ["count"]);
    assert_eq!(model.class_count(), 3);
    let parent = |class: &str| model.find_class(class).unwrap().parent.clone();
    assert_eq!(parent("Player").as_deref(), Some("Entity"));
    assert_eq!(parent("Pool<TKey, TValue>").as_deref(), Some("Base"));
    let health = model.find_field("Player", "health").unwrap();
    assert_eq!(health.ty, "int");
    assert_eq!(health.access.as_deref(), Some("public"));
    assert_eq!(health.confidence, Confidence::Low);
}

#[test]
fn csharp_with_offset_comments_keeps_the_real_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Player.cs");
    std::fs::write(
        &path,
        "public class Player\n{\n    public float health; // 0x18\n}\n",
    )
    .unwrap();
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::UnityIl2Cpp);
    assert_eq!(model.find_field("Player", "health").unwrap().offset, 0x18);
}

#[test]
fn a_json_export_named_after_a_mono_tool_is_read_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dnspy-export.json");
    std::fs::write(
        &path,
        r#"{"engine": "unity_mono", "classes": [{"name": "Player", "fields": [
            {"name": "health", "offset": "0x10", "type": "float"}
        ]}]}"#,
    )
    .unwrap();
    let model = import_file(&path).unwrap();
    assert_eq!(model.find_field("Player", "health").unwrap().offset, 0x10);
}

#[test]
fn object_map_classes_inherit_their_key_and_keep_fields() {
    let model = import_json(
        r#"{
          "classes": {
            "Player": {
              "fields": [
                {"name": "health", "offset": "0x10", "type": "float"}
              ]
            }
          }
        }"#,
    )
    .unwrap();

    let health = model.find_field("Player", "health").unwrap();
    assert_eq!(health.offset, 0x10);
    assert_eq!(health.ty, "float");
}

fn fixture(name: &str) -> EngineModel {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dumps")
        .join(name);
    import_file(&path).unwrap()
}

fn field<'a>(model: &'a EngineModel, class: &str, name: &str) -> &'a Field {
    model
        .find_field(class, name)
        .unwrap_or_else(|| panic!("no {class}::{name}"))
}

fn class_names(model: &EngineModel) -> Vec<&str> {
    model.classes.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn a_dumper7_header_keeps_every_field_with_its_offset_size_and_bit() {
    let model = fixture("Engine_classes.hpp");
    assert_eq!(model.engine, EngineFamily::Unreal);
    // Forward declarations, fields, and functions that start with `class` are not classes.
    assert_eq!(class_names(&model), ["AActor", "APawn"]);
    let actor = model.find_class("AActor").unwrap();
    assert_eq!(actor.parent.as_deref(), Some("UObject"));
    assert_eq!(actor.size, Some(0x290));
    let layout: Vec<(&str, u64, u64)> = actor
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.offset, f.size))
        .collect();
    assert_eq!(
        layout,
        [
            ("PrimaryActorTick", 0x28, 0x30),
            ("bNetTemporary", 0x58, 1),
            ("bHidden", 0x58, 1),
            ("Pad_59", 0x59, 7),
            ("Owner", 0x60, 8),
            ("Children", 0x68, 0x10),
            ("Sockets", 0x78, 0x50),
            ("OnDestroyed", 0xC8, 0x10),
            ("AmmoSlots", 0xD8, 0x10),
        ]
    );
    // Bitfields share an offset, so only the bit tells them apart.
    assert_eq!(field(&model, "AActor", "bNetTemporary").bit, Some(0));
    assert_eq!(field(&model, "AActor", "bHidden").bit, Some(6));
    assert_eq!(field(&model, "AActor", "bHidden").ty, "uint8 : 1");
    assert_eq!(field(&model, "AActor", "Owner").ty, "class AActor*");
    assert_eq!(
        field(&model, "AActor", "Sockets").ty,
        "TMap<class FName, struct FVector>"
    );
    assert_eq!(field(&model, "AActor", "AmmoSlots").ty, "int32[0x4]");

    let pawn = model.find_class("APawn").unwrap();
    assert_eq!(pawn.parent.as_deref(), Some("AActor"));
    assert_eq!(pawn.size, Some(0x2F0));
    assert_eq!(field(&model, "APawn", "Health").offset, 0x290);

    // Functions are kept as declared, without those Dumper-7 adds to every class.
    let methods: Vec<(&str, Option<&str>)> = actor
        .methods
        .iter()
        .map(|m| (m.name.as_str(), m.signature.as_deref()))
        .collect();
    assert_eq!(
        methods,
        [
            ("K2_DestroyActor", Some("void K2_DestroyActor()")),
            (
                "K2_GetActorLocation",
                Some("struct FVector K2_GetActorLocation() const")
            ),
        ]
    );
    // A field of the base is found through the class that inherits it.
    assert_eq!(field(&model, "APawn", "Owner").offset, 0x60);
    assert!(model.find_field("APawn", "Missing").is_none());

    // What was read survives a trip through the exported JSON.
    let again = import_json(&model.to_value().to_string()).unwrap();
    assert_eq!(again.classes, model.classes);
}

#[test]
fn a_ue4ss_header_keeps_fields_sizes_and_enums() {
    let model = fixture("ue4ss-Engine.hpp");
    assert_eq!(class_names(&model), ["FHitResult", "APlayerState"]);
    assert_eq!(model.find_class("FHitResult").unwrap().size, Some(0x88));
    let actor = field(&model, "FHitResult", "Actor");
    assert_eq!((actor.offset, actor.size), (0x68, 8));
    assert_eq!(actor.ty, "TWeakObjectPtr<class AActor>");
    let state = model.find_class("APlayerState").unwrap();
    assert_eq!(state.size, Some(0x320));
    assert_eq!(state.fields.len(), 3);
    assert_eq!(field(&model, "APlayerState", "PawnPrivate").offset, 0x280);
    assert_eq!(model.enums.len(), 1);
    assert_eq!(model.enums[0].name, "ENetRole");
    assert_eq!(model.enums[0].values[2], ("ROLE_MAX".to_string(), 5));
}

fn unreal(text: &str) -> EngineModel {
    makingrest_dump::adapters::unreal::parse(text).unwrap()
}

#[test]
fn unreal_arrays_unions_and_nested_types_keep_their_place() {
    let model = unreal(
        "class UWorld;\nenum class ETeam : uint8;\n\
         class [[nodiscard]] UWorld : public SDK::UObject\n{\npublic:\n\
         \tint32 Grid[0x2][0x3]; // 0x0028(0x0018)(Edit)\n\
         \tunion\n\t{\n\t\tint32 Raw; // 0x0000(0x0004)()\n\t\tfloat Scale; // 0x0000(0x0004)()\n\
         \t} Value; // 0x0040(0x0004)()\n\
         \tstruct\n\t{\n\t\tint32 Low; // 0x0044(0x0004)()\n\t\tint32 High; // 0x0048(0x0004)()\n\
         \t} Pair; // 0x0044(0x0008)()\n\
         \tstruct FEntry\n\t{\n\t\tfloat Weight; // 0x0004(0x0004)()\n\t} Entry; // 0x0050(0x0008)()\n\
         \tunion\n\t{\n\t\tint32 A; // 0x0000(0x0004)()\n\t} Many[0x2]; // 0x0058(0x0008)()\n\
         \tint32 After; // 0x0060(0x0004)()\n};\n",
    );
    assert_eq!(class_names(&model), ["UWorld", "UWorld.FEntry"]);
    assert_eq!(model.classes[0].parent.as_deref(), Some("UObject"));
    let layout: Vec<(&str, &str, u64)> = model.classes[0]
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.ty.as_str(), f.offset))
        .collect();
    assert_eq!(
        layout,
        [
            ("Grid", "int32[0x2][0x3]", 0x28),
            ("Value.Raw", "int32", 0x40),
            ("Value.Scale", "float", 0x40),
            // These offsets were into the class already.
            ("Pair.Low", "int32", 0x44),
            ("Pair.High", "int32", 0x48),
            ("Entry", "FEntry", 0x50),
            ("Many", "struct[0x2]", 0x58),
            ("After", "int32", 0x60),
        ]
    );
    assert_eq!(field(&model, "UWorld.FEntry", "Weight").offset, 4);
    assert_eq!(
        split_type("struct SDK::FVector[0x2][3]"),
        ("FVector".to_string(), vec![2, 3])
    );
    assert_eq!(split_type("uint8 : 1"), ("uint8".to_string(), vec![]));
}

#[test]
fn unreal_enums_keep_their_values_in_every_spelling() {
    let model = unreal(
        "enum class ETeam : uint8 { None, Red = 4, Blue, Same = Red, Next };\n\
         enum class EBig : uint64\n{\n\tTop = 0xFFFFFFFFFFFFFFFF,\n\tWrapped,\n\
         \tDecimal = 18446744073709551615,\n\tNegative = -2,\n\
         \tUnknown = SOMETHING_ELSE,\n\tAfterUnknown,\n\tLast = 7,\n};\n\
         namespace EMood\n{\n\tenum Type\n\t{\n\t\tMOOD_Calm = 0,\n\t\tMOOD_MAX = 1\n\t};\n}\n",
    );
    let values = |name: &str| -> Vec<(&str, i64)> {
        let one = model.enums.iter().find(|e| e.name == name).unwrap();
        one.values.iter().map(|(n, v)| (n.as_str(), *v)).collect()
    };
    assert_eq!(
        values("ETeam"),
        [
            ("None", 0),
            ("Red", 4),
            ("Blue", 5),
            ("Same", 4),
            ("Next", 5)
        ]
    );
    // One value that cannot be read leaves out those that count on from it.
    assert_eq!(
        values("EBig"),
        [
            ("Top", -1),
            ("Wrapped", 0),
            ("Decimal", -1),
            ("Negative", -2),
            ("Last", 7)
        ]
    );
    assert_eq!(values("EMood.Type"), [("MOOD_Calm", 0), ("MOOD_MAX", 1)]);
    // A header with nothing but enums is also a dump when it comes as JSON.
    let again = import_json(&model.to_value().to_string()).unwrap();
    assert_eq!(again.enums, model.enums);
}

#[test]
fn unreal_parents_are_found_and_ambiguous_ones_left_alone() {
    let model = unreal(
        "namespace SDK\n{\n\
         class UObject\n{\n\tint32 Index; // 0x000C(0x0004)()\n};\n\
         class AActor : public UObject\n{\n\tfloat Health; // 0x0030(0x0004)()\n};\n\
         namespace Shop\n{\nclass AActor : public UObject\n{\n\tfloat Price; // 0x0030(0x0004)()\n};\n\
         class AItem : public AActor\n{\n\tint32 Id; // 0x0040(0x0004)()\n};\n}\n\
         class APawn : public SDK::AActor\n{\n\tfloat Speed; // 0x0040(0x0004)()\n};\n\
         class ALoop : public ALoop2\n{\n\tint32 A; // 0x0040(0x0004)()\n};\n\
         class ALoop2 : public ALoop\n{\n\tint32 B; // 0x0044(0x0004)()\n};\n}\n",
    );
    // The namespace of a class comes first, as in C++.
    assert_eq!(field(&model, "Shop.AItem", "Price").offset, 0x30);
    assert!(model.find_field("Shop.AItem", "Health").is_none());
    assert_eq!(field(&model, "APawn", "Health").offset, 0x30);
    assert!(model.find_field("APawn", "Price").is_none());
    assert_eq!(field(&model, "APawn", "Index").offset, 0xC);
    // Two classes that derive from each other end somewhere.
    assert_eq!(field(&model, "ALoop", "B").offset, 0x44);
    assert!(model.find_field("ALoop", "C").is_none());

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "e".repeat(64);
    apply_to_db(&mut db, &binary, &model, Some("run-2")).unwrap();
    let class = |name: &str| db.find_fact(&binary, "class", name).unwrap().unwrap();
    assert_eq!(class("Shop.AItem").value["parent"], "Shop.AActor");
    assert_eq!(class("APawn").value["parent"], "AActor");
    assert_eq!(class("APawn").sources[0].run_id.as_deref(), Some("run-2"));

    // Two classes with one name share their stored fields, so nothing inherits those.
    let twice = r#"{"engine": "unreal", "classes": [
        {"name": "Slot", "fields": [{"name": "a", "offset": 0, "type": "u32"}]},
        {"name": "Slot", "fields": [{"name": "b", "offset": 0, "type": "f32"}]},
        {"name": "Item", "parent": "Slot", "fields": [{"name": "c", "offset": 8, "type": "u32"}],
         "methods": [{"name": "Use", "rva": "0x1000", "signature": "void Use()"}]}
    ], "enums": [{"name": "ESlot", "values": [["Empty", 0]]}]}"#;
    let twice = import_json(twice).unwrap();
    assert!(twice.find_field("Item", "a").is_none());
    let binary = "f".repeat(64);
    apply_to_db(&mut db, &binary, &twice, None).unwrap();
    let item = db.find_fact(&binary, "class", "Item").unwrap().unwrap();
    assert_eq!(item.value["parent_ambiguous"], true);
    assert_eq!(item.value["methods"][0]["rva"], 0x1000);
    let slot = db.find_fact(&binary, "enum", "ESlot").unwrap().unwrap();
    assert_eq!(slot.value["values"], json!([["Empty", 0]]));
}

#[test]
fn an_unreal_header_is_recognised_by_its_comments_under_any_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("classes.txt");
    std::fs::write(
        &path,
        "class UWorld : public UObject\n{\n\tstruct FVector Origin; // 0x0030(0x0018)(Edit)\n\
         \tunion\n\t{\n\t\tint32 Raw; // 0x0048(0x0004)()\n\t};\n\
         \tfloat Scale; // 0x004C(0x0004)()\n};\n",
    )
    .unwrap();
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Unreal);
    assert_eq!(class_names(&model), ["UWorld"]);
    assert_eq!(field(&model, "UWorld", "Origin").offset, 0x30);
    assert_eq!(field(&model, "UWorld", "Raw").offset, 0x48);
    assert_eq!(field(&model, "UWorld", "Scale").offset, 0x4C);
}

#[test]
fn an_il2cpp_dump_keeps_structs_generics_and_nested_types() {
    let model = fixture("il2cpp-dump.cs");
    assert_eq!(model.engine, EngineFamily::UnityIl2Cpp);
    assert_eq!(
        class_names(&model),
        [
            "Player",
            "Player.HitInfo",
            "Player.<Respawn>d__12",
            "Pool<TKey, TValue>",
            // Two namespaces have a `Slot`, and each keeps its own fields.
            "UI.Slot",
            "Audio.Slot",
        ]
    );
    assert_eq!(field(&model, "Player.HitInfo", "damage").offset, 0xC);
    assert_eq!(
        field(&model, "Player.<Respawn>d__12", "<>4__this").offset,
        0x20
    );
    assert_eq!(field(&model, "UI.Slot", "index").offset, 0);
    assert_eq!(field(&model, "Audio.Slot", "volume").offset, 0x10);
    // The TypeDefIndex comment is not a parent.
    assert_eq!(model.find_class("Audio.Slot").unwrap().parent, None);
    let stats = field(&model, "Player", "stats");
    assert_eq!(stats.ty, "Dictionary<string, List<int>>");
    assert_eq!(stats.offset, 0x20);

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "e".repeat(64);
    let written = apply_to_db(&mut db, &binary, &model, None).unwrap();
    assert_eq!(
        db.facts_of_kind(&binary, "field").unwrap().len(),
        written.fields,
        "no two fields share a key"
    );
}

#[test]
fn il2cpp_statics_and_unknown_offsets_do_not_pass_for_instance_fields() {
    let model = fixture("il2cpp-dump.cs");
    let instance = field(&model, "Player", "instance");
    assert!(instance.is_static);
    assert_eq!(instance.offset, 0);
    assert!(!field(&model, "Player", "health").is_static);
    // A constant and a thread static have no offset.
    for name in ["MaxHealth", "Format", "scratch"] {
        assert!(model.find_field("Player", name).is_none(), "{name}");
    }
    // Il2CppDumper prints 0x0 for every field of an open generic class.
    let count = field(&model, "Pool<TKey, TValue>", "count");
    assert_eq!(count.confidence, Confidence::Low);
    // Offset 0 is real in a struct.
    let point = field(&model, "Player.HitInfo", "point");
    assert_eq!(point.confidence, Confidence::Medium);

    let sizes = ["nickname", "grade", "raw"].map(|name| field(&model, "Player", name).size);
    assert_eq!(sizes, [8, 2, 8]);

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "f".repeat(64);
    apply_to_db(&mut db, &binary, &model, None).unwrap();
    let fact = db.find_fact(&binary, "field", "Player::instance").unwrap();
    assert_eq!(fact.unwrap().value["static"], true);
}

#[test]
fn an_il2cpp_file_is_not_taken_for_an_unreal_dump() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Il2CppDumper.json");
    std::fs::write(
        &path,
        r#"{"engine": "unity_il2cpp", "classes": [{"name": "Player", "fields": []}]}"#,
    )
    .unwrap();
    assert_eq!(
        import_file(&path).unwrap().engine,
        EngineFamily::UnityIl2Cpp
    );
}

#[test]
fn mono_guesses_leave_out_statics_and_constants_and_keep_nested_names_apart() {
    let model = mono::parse(
        r#"
public class Player
{
    public const int Max = 100;
    private static Player instance;
    public bool alive;
    public int health;
    public string name;
    public char grade;
    public int[] slots;
    public Vector3 pos;
    public float speed;
    public struct Stats { public int kills; }
}
public class Enemy
{
    public struct Stats { public float rage; }
}
"#,
    )
    .unwrap();
    assert_eq!(
        class_names(&model),
        ["Player", "Player.Stats", "Enemy", "Enemy.Stats"]
    );
    assert!(model.find_class("Stats").is_none(), "the name is ambiguous");
    let player = model.find_class("Player").unwrap();
    let layout: Vec<(&str, u64)> = player
        .fields
        .iter()
        .filter(|f| !f.is_static)
        .map(|f| (f.name.as_str(), f.offset))
        .collect();
    assert_eq!(
        layout,
        [
            ("alive", 0),
            ("health", 4),
            ("name", 8),
            ("grade", 16),
            ("slots", 24),
            ("pos", 32),
            ("speed", 44),
        ]
    );
    assert!(field(&model, "Player", "instance").is_static);
    assert!(model.find_field("Player", "Max").is_none());
}

#[test]
fn declared_types_are_read_as_what_the_field_holds() {
    for (ty, size, expected) in [
        ("class AActor*", 8, ValueType::Ptr),
        ("int*", 8, ValueType::Ptr),
        ("int[]", 8, ValueType::Ptr),
        // A C# string field is a reference, not the text.
        ("string", 8, ValueType::Ptr),
        ("string", 0, ValueType::CStr),
        ("char", 2, ValueType::U16),
        ("uint8 : 1", 1, ValueType::U8),
        ("int32", 4, ValueType::I32),
        ("int32[0x4]", 16, ValueType::Bytes),
        ("struct FVector", 24, ValueType::Bytes),
        ("TObjectPtr<class AActor>", 8, ValueType::Ptr),
        ("TSubclassOf<class AActor>", 8, ValueType::Ptr),
        // This holds an index and a serial number, not an address.
        ("TWeakObjectPtr<class AActor>", 8, ValueType::Bytes),
        ("TEnumAsByte<ENetRole>", 1, ValueType::U8),
        ("enum class ETeam", 2, ValueType::U16),
        ("f32", 4, ValueType::F32),
    ] {
        assert_eq!(value_type(ty, size), expected, "{ty}");
    }
}
