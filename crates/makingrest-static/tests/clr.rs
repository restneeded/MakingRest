//! Managed metadata read from the assemblies in `fixtures/dumps/unity-mono`. The offsets
//! expected here are the ones Unity's own Mono runtime reports for those files.

use makingrest_static::clr::{ClrAssembly, ClrField, ClrType, TypeKind, UseKind};
use std::path::{Path, PathBuf};

fn managed() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps/unity-mono")
}

fn game() -> ClrAssembly {
    ClrAssembly::open(&managed().join("Assembly-CSharp.dll")).unwrap()
}

fn find<'a>(assembly: &'a ClrAssembly, name: &str) -> &'a ClrType {
    let mut types = assembly.types().iter();
    types
        .find(|ty| ty.name.full() == name)
        .unwrap_or_else(|| panic!("no type {name}"))
}

fn field<'a>(ty: &'a ClrType, name: &str) -> &'a ClrField {
    ty.fields.iter().find(|f| f.name == name).unwrap()
}

fn method(ty: &ClrType, signature: &str) -> u32 {
    let mut methods = ty.methods.iter();
    methods
        .find(|m| m.signature == signature)
        .unwrap_or_else(|| panic!("no {signature} in {:#?}", ty.methods))
        .token
}

fn instance_layout(ty: &ClrType) -> Vec<(&str, Option<u32>)> {
    ty.fields
        .iter()
        .filter(|f| !f.is_static)
        .map(|f| (f.name.as_str(), f.offset))
        .collect()
}

#[test]
fn nested_and_generic_types_keep_the_names_the_source_gave_them() {
    let assembly = game();
    let names: Vec<String> = assembly.types().iter().map(|t| t.name.full()).collect();
    for name in [
        "Game.Player.Stats",
        "Game.Player.Slot<T>",
        "Game.Player.Slot<T>.Kind",
        "Game.Inventory<T>",
        // The inner type repeats the outer one's parameter in the metadata.
        "Game.Inventory<T>.Entry<TKey>",
        "UI.Panel",
        "Audio.Panel",
    ] {
        assert!(names.iter().any(|n| n == name), "no {name} in {names:#?}");
    }
    let kinds = [
        ("Game.IDamageable", TypeKind::Interface),
        ("Game.Team", TypeKind::Enum),
        ("Game.Player.Stats", TypeKind::Struct),
        ("Game.Player", TypeKind::Class),
    ];
    for (name, kind) in kinds {
        assert_eq!(find(&assembly, name).kind, kind, "{name}");
    }
    let generated = |name: &str| {
        let mut types = assembly.types().iter();
        types
            .find(|t| t.name.full().contains(name))
            .unwrap()
            .is_generated()
    };
    assert!(generated("<Respawn>"));
    assert!(!generated("Inventory<T>.Entry"));
}

#[test]
fn base_classes_and_interfaces_are_told_apart() {
    let assembly = game();
    let of = |name: &str| {
        let ty = find(&assembly, name);
        let interfaces: Vec<String> = ty.interfaces.iter().map(|i| i.full()).collect();
        (ty.base.as_ref().map(|b| b.full()), interfaces)
    };
    let expect = |base: &str, interfaces: &[&str]| {
        let interfaces = interfaces.iter().map(|i| i.to_string()).collect::<Vec<_>>();
        (Some(base.to_string()), interfaces)
    };
    assert_eq!(
        of("Game.Entity"),
        expect("UnityEngine.MonoBehaviour", &["Game.IDamageable"])
    );
    assert_eq!(of("Game.Scores"), expect("Game.Counter<short>", &[]));
    assert_eq!(
        of("Game.Weapon"),
        expect("Game.Item", &["System.IComparable<Weapon>"])
    );
    assert_eq!(
        of("Game.Inventory<T>"),
        expect("System.Object", &["Game.IPool<T>"])
    );
}

#[test]
fn offsets_start_after_the_base_class_and_put_references_first() {
    let assembly = game();
    assert!(assembly.is_unity_mono());
    let entity = find(&assembly, "Game.Entity");
    assert_eq!(
        instance_layout(entity),
        [("health", Some(32)), ("title", Some(24))]
    );
    let player = find(&assembly, "Game.Player");
    assert_eq!(player.size, Some(96));
    assert_eq!(
        instance_layout(player),
        [
            ("alive", Some(72)),
            ("position", Some(76)),
            ("team", Some(88)),
            // A struct that holds a reference goes with the references.
            ("stats", Some(40)),
            ("bag", Some(56)),
            ("scores", Some(64)),
            ("<Lives>k__BackingField", Some(92)),
        ]
    );
    assert_eq!(field(player, "scores").ty, "Dictionary<string, List<int>>");
    assert_eq!(field(player, "stats").size, Some(16));
    // Sequential and explicit layouts keep the order and offsets they declare.
    assert_eq!(
        instance_layout(find(&assembly, "Game.Shared")),
        [("first", Some(16)), ("name", Some(24)), ("last", Some(32))]
    );
    let bits = find(&assembly, "Game.Bits");
    assert_eq!(bits.size, Some(8));
    assert_eq!(
        instance_layout(bits),
        [("raw", Some(0)), ("real", Some(0)), ("tail", Some(6))]
    );
    assert_eq!(
        instance_layout(find(&assembly, "Game.Player.Stats")),
        [("kills", Some(0)), ("rank", Some(8))]
    );
}

#[test]
fn inherited_fields_name_the_class_that_declares_them() {
    let assembly = game();
    let inherited = |name: &str| -> Vec<(String, String, Option<u32>)> {
        assembly
            .inherited_fields(find(&assembly, name))
            .into_iter()
            .map(|(owner, field)| {
                (
                    owner.full(),
                    format!("{} {}", field.ty, field.name),
                    field.offset,
                )
            })
            .collect()
    };
    let row =
        |owner: &str, field: &str, offset| (owner.to_string(), field.to_string(), Some(offset));
    assert_eq!(
        inherited("Game.Player"),
        [
            row("Game.Entity", "int health", 32),
            row("Game.Entity", "string title", 24),
            // This one is in another assembly.
            row("UnityEngine.Object", "IntPtr m_CachedPtr", 16),
        ]
    );
    // The type argument decides both the type and where the next field goes.
    assert_eq!(
        inherited("Game.Scores"),
        [
            row("Game.Counter<short>", "short first", 16),
            row("Game.Counter<short>", "int total", 20),
        ]
    );
    assert_eq!(
        instance_layout(find(&assembly, "Game.Scores")),
        [("best", Some(24))]
    );
}

#[test]
fn statics_and_constants_are_not_instance_fields() {
    let assembly = game();
    let entity = find(&assembly, "Game.Entity");
    let max = field(entity, "MaxHealth");
    assert_eq!(max.constant.as_deref(), Some("100"));
    assert_eq!(max.signature(), "public const int MaxHealth");
    assert_eq!((max.offset, max.size), (None, None));
    let alive = field(entity, "Alive");
    assert!(alive.is_static && !alive.is_const());
    assert_eq!(
        alive.offset,
        Some(0),
        "from the start of the static storage"
    );
    // Each thread has its own copy, which no offset finds.
    assert!(field(entity, "scratch").is_static);
    assert_eq!(field(entity, "scratch").offset, None);
    let greeting = field(find(&assembly, "Game.Player"), "Greeting");
    assert_eq!(greeting.constant.as_deref(), Some("\"class { hi; }\""));
    // A struct with a static field of its own type.
    assert!(field(find(&assembly, "Game.Player.Stats"), "Empty").is_static);
}

#[test]
fn an_offset_that_depends_on_something_unknown_is_not_given() {
    let assembly = game();
    let counter = find(&assembly, "Game.Counter<T>");
    assert_eq!(counter.size, None);
    assert_eq!(instance_layout(counter), [("first", None), ("total", None)]);
    // `List<T>` is a reference whatever T is.
    assert_eq!(
        instance_layout(find(&assembly, "Game.Inventory<T>")),
        [("used", Some(24)), ("items", Some(16))]
    );
    // The core library, which defines Nullable, is not in the fixture's folder.
    let arena = find(&assembly, "Game.Arena");
    assert_eq!(field(arena, "limit").ty, "int?");
    assert_eq!(field(arena, "scores").offset, Some(32));
    assert_eq!(field(arena, "round").offset, None);

    // Without the Unity assemblies beside it this may be any .NET program.
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("Assembly-CSharp.dll");
    std::fs::copy(managed().join("Assembly-CSharp.dll"), &copy).unwrap();
    let alone = ClrAssembly::open(&copy).unwrap();
    assert!(!alone.is_unity_mono());
    let fields = alone.types().iter().flat_map(|ty| &ty.fields);
    assert!(fields.clone().count() > 20);
    assert!(fields.clone().all(|field| field.offset.is_none()));
}

#[test]
fn method_bodies_name_the_calls_and_fields_they_use() {
    let assembly = game();
    let arena = find(&assembly, "Game.Arena");
    let uses = assembly.uses(method(arena, "public void Fire()"));
    let written: Vec<(String, String, Option<u32>)> = uses
        .iter()
        .map(|u| (u.kind.as_str().to_string(), u.full_name(), u.offset))
        .collect();
    let row = |kind: &str, name: &str, offset| (kind.to_string(), name.to_string(), offset);
    assert_eq!(
        written,
        [
            row("read", "Game.Arena.target", Some(16)),
            row("call", "Game.IDamageable.Hit", None),
            row("read", "Game.Arena.hits", Some(24)),
            row("call", "Game.Counter<double>.Add", None),
            row("read", "Game.Arena.hits", Some(24)),
            row("read", "Game.Arena.scores", Some(32)),
            row("read", "Game.Scores.best", Some(24)),
            row("write", "Game.Counter<double>.total", Some(24)),
            row("read", "Game.Player.Local", Some(0)),
            row("read", "Game.Arena.round", None),
            row("call", "Game.Entity.Hit", None),
            row("delegate", "Game.Arena.Fire", None),
            row("new", "System.Action..ctor", None),
            row("call", "System.Action.Invoke", None),
        ]
    );
    assert!(uses[8].is_static && !uses[0].is_static);

    let inventory = find(&assembly, "Game.Inventory<T>");
    let take = assembly.uses(method(inventory, "public T Take()"));
    let make = take.iter().find(|u| u.name == "Make").unwrap();
    assert_eq!(make.type_args, "<T>");
    assert_eq!(uses[1].type_args, "");

    let library = arena.methods.iter().find(|m| m.name == "Ray").unwrap();
    assert_eq!(
        library.import,
        Some(("plugin".to_string(), "fire_ray".to_string()))
    );
    assert!(
        library
            .signature
            .ends_with("int Ray(IntPtr from, out Vector3 hit)")
    );
}

#[test]
fn users_are_found_through_generic_instances_and_base_declarations() {
    let assembly = game();
    let names = |definitions: &[u32]| -> Vec<(String, UseKind)> {
        let users = assembly.users(definitions).into_iter();
        users
            .map(|(user, _, kind)| {
                let (ty, method) = assembly.method(user).unwrap();
                (format!("{}.{}", ty.name.full(), method.name), kind)
            })
            .collect()
    };
    let counter = find(&assembly, "Game.Counter<T>");
    assert_eq!(
        names(&[method(counter, "public void Add()")]),
        [("Game.Arena.Fire".to_string(), UseKind::Call)]
    );
    let total = field(counter, "total").token;
    assert_eq!(
        names(&[total]),
        [
            ("Game.Counter<T>.Add".to_string(), UseKind::Read),
            ("Game.Counter<T>.Add".to_string(), UseKind::Write),
            ("Game.Arena.Fire".to_string(), UseKind::Write),
        ]
    );
    // A generic method is called through its own kind of token.
    let inventory = find(&assembly, "Game.Inventory<T>");
    let make = method(inventory, "private static TItem Make<TItem>()");
    assert_eq!(
        names(&[make]),
        [("Game.Inventory<T>.Take".to_string(), UseKind::Call)]
    );

    // The compiler calls an override by the method it overrides.
    let hit = method(
        find(&assembly, "Game.Player"),
        "public override void Hit(int amount)",
    );
    assert!(names(&[hit]).is_empty());
    let mut declared: Vec<String> = assembly
        .declarations(hit)
        .into_iter()
        .map(|token| assembly.method(token).unwrap().0.name.full())
        .collect();
    declared.sort();
    assert_eq!(declared, ["Game.Entity", "Game.IDamageable"]);
}

#[test]
fn damaged_metadata_is_an_error_or_less_data_but_never_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let whole = std::fs::read(managed().join("Assembly-CSharp.dll")).unwrap();
    std::fs::copy(
        managed().join("UnityEngine.CoreModule.dll"),
        dir.path().join("UnityEngine.CoreModule.dll"),
    )
    .unwrap();
    let path = dir.path().join("Assembly-CSharp.dll");
    let read = |bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        let Ok(assembly) = ClrAssembly::open(&path) else {
            return;
        };
        for ty in assembly.types() {
            assembly.inherited_fields(ty);
            for method in &ty.methods {
                assembly.uses(method.token);
                assembly.declarations(method.token);
            }
        }
        assembly.users(&[0x0600_0001, 0x0400_0001]);
    };
    for cut in (0..whole.len()).step_by(397) {
        read(&whole[..cut]);
    }
    for at in (0x200..whole.len()).step_by(7) {
        let mut bytes = whole.clone();
        bytes[at] ^= 0xFF;
        read(&bytes);
    }
}
