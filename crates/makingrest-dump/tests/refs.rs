//! Questions about an obfuscated game that its dump answers: what holds a class, which
//! collections have it, and how to get to it from a static field.

use makingrest_bindb::BinaryDb;
use makingrest_dump::il2cpp::Types;
use makingrest_dump::il2cpp::refs::{RefQuery, RefReport, Start};
use makingrest_dump::{apply_to_db, import_file};
use makingrest_wbcore::FactStatus;
use serde_json::{Value, json};

/// The players of an observed game: `hzm` is the character, `hnn` its rig. No static field has
/// the players, and the only readable name, `RoleType`, is of a dialogue plugin.
const GAME: &str = r#"
// Image 0: UnityEngine.CoreModule.dll - 0
// Image 1: TalkSystem.dll - 4
// Image 2: Assembly-CSharp.dll - 6

// Namespace: UnityEngine
public class Component // TypeDefIndex: 0
{
	// Fields
	private IntPtr m_CachedPtr; // 0x10
}

// Namespace: UnityEngine
public class Transform : Component // TypeDefIndex: 1
{}

// Namespace: UnityEngine
public class Renderer : Component // TypeDefIndex: 2
{}

// Namespace: UnityEngine
public class SkinnedMeshRenderer : Renderer // TypeDefIndex: 3
{}

// Namespace: TalkSystem
public enum RoleType // TypeDefIndex: 4
{
	// Fields
	public int value__; // 0x0
	public const RoleType Player = 0;
}

// Namespace: TalkSystem.Runtime
public class TalkRole // TypeDefIndex: 5
{
	// Fields
	public RoleType role; // 0x10
	public Transform anchor; // 0x18
}

// Namespace: 
public class hzm : Component // TypeDefIndex: 6
{
	// Fields
	private hnn <bfmm>k__BackingField; // 0x30
	private int bfmn; // 0x38
}

// Namespace: 
public class hnn : Component // TypeDefIndex: 7
{
	// Fields
	private Transform root; // 0x20
	private Transform[] bones; // 0x28
	private SkinnedMeshRenderer skin; // 0x30
}

// Namespace: 
public class hzk // TypeDefIndex: 8
{
	// Fields
	private readonly Dictionary<int, hzm> bfla; // 0x18
	private readonly Dictionary<hzm, float> bflb; // 0x20
	private List<hzm> bflc; // 0x28
	private Action<hzm> bfld; // 0x30
}

// Namespace: 
public class hzj // TypeDefIndex: 9
{
	// Fields
	private static hzj bfka; // 0x0
	private hzk bfkb; // 0x10
}

// Namespace: 
public class hzp : hzm // TypeDefIndex: 10
{}

// Namespace: 
public class hzq // TypeDefIndex: 11
{
	// Fields
	private hzp local; // 0x10
}
"#;

/// The types as an import stored them, so no dump is at hand when they are asked.
fn stored(dump: &str) -> Types {
    stored_with(dump, |_| {})
}

/// The same, after `change` was made to the value of each field.
fn stored_with(dump: &str, change: impl Fn(&mut Value)) -> Types {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dump.cs");
    std::fs::write(&file, dump).unwrap();
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    apply_to_db(&mut db, &binary, &import_file(&file).unwrap(), None).unwrap();
    let classes = db.facts_of_kind(&binary, "class").unwrap();
    let mut fields = db.facts_of_kind(&binary, "field").unwrap();
    fields.iter_mut().for_each(|fact| change(&mut fact.value));
    Types::of_facts(
        classes.iter().map(|fact| (fact.key.as_str(), &fact.value)),
        fields
            .iter()
            .map(|fact| (&fact.value, fact.status == FactStatus::Inferred)),
    )
    .unwrap()
}

fn query() -> RefQuery {
    RefQuery {
        derived: false,
        namespaces: Vec::new(),
        excluded: Vec::new(),
        depth: 6,
        limit: 20,
    }
}

#[track_caller]
fn ask(types: &Types, class: &str, query: &RefQuery) -> RefReport {
    let (at, _) = types.find(class).unwrap();
    types.references(at, query)
}

/// Each way as `Class::field+offset`, from the owner on.
fn ways(report: &RefReport) -> Vec<(Start, String)> {
    let step = |step: &makingrest_dump::il2cpp::refs::Reference| {
        let field = step.field.as_deref().unwrap_or("base");
        let offset = step.offset.as_deref().unwrap_or("?");
        format!("{}::{field}+{offset}", step.class)
    };
    let owners = report.owners.iter();
    owners
        .map(|chain| {
            let path: Vec<String> = chain.path.iter().map(step).collect();
            (chain.start, path.join(" -> "))
        })
        .collect()
}

fn fields(references: &Value) -> Vec<&str> {
    let references = references.as_array().unwrap().iter();
    references.map(|r| r["field"].as_str().unwrap()).collect()
}

#[test]
fn the_collections_of_the_players_are_found_with_their_keys() {
    let report = ask(&stored(GAME), "hzm", &query());
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(
        value["collections"],
        json!([
            {"class": "hzk", "field": "bfla", "offset": "0x18", "ty": "Dictionary<int, hzm>",
             "how": "dictionary_value", "key": "int"},
            {"class": "hzk", "field": "bflb", "offset": "0x20", "ty": "Dictionary<hzm, float>",
             "how": "dictionary_key"},
            {"class": "hzk", "field": "bflc", "offset": "0x28", "ty": "List<hzm>",
             "how": "element"},
        ])
    );
    // A delegate that takes one does not hold one.
    assert_eq!(fields(&value["references"]), ["bfld"]);
    assert_eq!(value["references"][0]["how"], "argument");
    assert_eq!(
        (report.collection_count, report.reference_count),
        (3, 1),
        "{value}"
    );
    assert!(!report.truncated);
}

#[test]
fn the_rig_leads_back_over_the_player_to_a_static_field() {
    let types = stored(GAME);
    let report = ask(&types, "hnn", &query());
    let [held] = report.references.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(
        (held.class.as_str(), held.offset.as_deref()),
        ("hzm", Some("0x30"))
    );
    let ways = ways(&report);
    assert_eq!(
        ways[0],
        (
            Start::Static,
            "hzj::bfka+0x0 -> hzj::bfkb+0x10 -> hzk::bfla+0x18 -> \
             hzm::<bfmm>k__BackingField+0x30"
                .to_string()
        )
    );
    // The local player is of a subclass, which has the rig as well.
    assert!(
        ways.contains(&(
            Start::Unreferenced,
            "hzq::local+0x10 -> hzm::<bfmm>k__BackingField+0x30".to_string()
        )),
        "{ways:?}"
    );
    // The same facts give the same answer.
    assert_eq!(ask(&stored(GAME), "hnn", &query()), report);
}

#[test]
fn a_way_stops_at_the_depth_asked_for() {
    let types = stored(GAME);
    let short = RefQuery {
        depth: 1,
        ..query()
    };
    assert_eq!(
        ways(&ask(&types, "hnn", &short)),
        [(Start::Depth, "hzm::<bfmm>k__BackingField+0x30".to_string())]
    );
}

#[test]
fn a_type_of_a_plugin_is_told_from_one_of_the_game() {
    let types = stored(GAME);
    let report = ask(&types, "RoleType", &query());
    assert_eq!(report.class.namespace.as_deref(), Some("TalkSystem"));
    assert_eq!(report.class.assembly.as_deref(), Some("TalkSystem.dll"));
    assert_eq!(report.class.kind, "enum");
    assert_eq!(
        json!(report.by_namespace),
        json!({"TalkSystem.Runtime": 1}),
        "nothing of the game has it"
    );

    // What is inside the namespace goes with it, but not what only starts alike.
    for (excluded, left) in [("TalkSystem", 0), ("Talk", 1), ("global", 1)] {
        let query = RefQuery {
            excluded: vec![excluded.into()],
            ..query()
        };
        let report = ask(&types, "RoleType", &query);
        assert_eq!(
            (report.reference_count, report.filtered),
            (left, 1 - left),
            "{excluded}"
        );
        assert_eq!(report.owner_count, left, "{excluded}");
    }
}

#[test]
fn transforms_and_renderers_lead_back_to_the_player() {
    let types = stored(GAME);
    let game = RefQuery {
        namespaces: vec!["global".into()],
        ..query()
    };
    let report = ask(&types, "Transform", &game);
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(fields(&value["references"]), ["root"]);
    assert_eq!(fields(&value["collections"]), ["bones"]);
    assert_eq!(value["collections"][0]["how"], "array");
    assert_eq!(report.filtered, 1, "the anchor of the plugin");
    let first = &ways(&report)[0];
    assert_eq!(first.0, Start::Static);
    assert!(
        first
            .1
            .ends_with("hzm::<bfmm>k__BackingField+0x30 -> hnn::root+0x20"),
        "{first:?}"
    );

    // The game declares the subclass.
    assert_eq!(ask(&types, "Renderer", &game).reference_count, 0);
    let derived = RefQuery {
        derived: true,
        ..game
    };
    let report = ask(&types, "Renderer", &derived);
    assert_eq!((report.subclasses, report.reference_count), (1, 1));
    assert_eq!(report.references[0].offset.as_deref(), Some("0x30"));
}

#[test]
fn a_loop_of_classes_ends() {
    let types = stored(
        "// Image 0: Assembly-CSharp.dll - 0\n\n\
         // Namespace: \npublic class a // TypeDefIndex: 0\n{\n\t// Fields\n\
         \tpublic b x; // 0x10\n\tpublic a next; // 0x18\n}\n\n\
         // Namespace: \npublic class b // TypeDefIndex: 1\n{\n\t// Fields\n\
         \tpublic a y; // 0x10\n\tpublic c z; // 0x18\n}\n\n\
         // Namespace: \npublic class c // TypeDefIndex: 2\n{}\n",
    );
    assert_eq!(
        ways(&ask(&types, "c", &query())),
        [(Start::Cycle, "a::x+0x10 -> b::z+0x18".to_string())]
    );
}

#[test]
fn a_static_field_is_one_owner_however_many_bases_lead_on() {
    let types = stored(
        "// Image 0: Assembly-CSharp.dll - 0\n\n\
         // Namespace: \npublic class t // TypeDefIndex: 0\n{}\n\n\
         // Namespace: \npublic class a // TypeDefIndex: 1\n{\n\t// Fields\n\
         \tpublic t x; // 0x10\n}\n\n\
         // Namespace: \npublic class b : a // TypeDefIndex: 2\n{\n\t// Fields\n\
         \tpublic static b me; // 0x0\n\tpublic t y; // 0x18\n}\n",
    );
    let report = ask(&types, "t", &query());
    assert_eq!(report.owner_count, 1);
    assert_eq!(
        ways(&report),
        [(Start::Static, "b::me+0x0 -> a::x+0x10".to_string())]
    );
}

#[test]
fn a_large_dump_gives_a_small_answer() {
    let mut dump = String::from("// Image 0: Assembly-CSharp.dll - 0\n\n");
    dump.push_str("// Namespace: \npublic class hzm // TypeDefIndex: 0\n{}\n\n");
    for at in 1..=3000 {
        dump.push_str(&format!(
            "// Namespace: N{}\npublic class c{at} // TypeDefIndex: {at}\n{{\n\t// Fields\n\
             \tprivate hzm one; // 0x10\n\tprivate Dictionary<int, hzm> all; // 0x18\n\
             \tprivate c{} next; // 0x20\n}}\n\n",
            at % 40,
            at % 3000 + 1,
        ));
    }
    let report = ask(&stored(&dump), "hzm", &query());
    assert_eq!(
        (report.reference_count, report.collection_count),
        (3000, 3000)
    );
    assert_eq!(
        (report.references.len(), report.collections.len()),
        (20, 20)
    );
    assert!(report.owners.len() <= 20);
    assert!(report.by_namespace.len() <= 10);
    assert!(report.truncated);
    let size = serde_json::to_string_pretty(&report).unwrap().len();
    assert!(size < 32 * 1024, "{size}");
}

#[test]
fn a_reference_keeps_the_module_of_its_static_path() {
    let path = json!({"module": "Game.exe", "base_rva": "0x5000", "offsets": ["0xb8", "0x0"]});
    let types = stored_with(GAME, |field| {
        if field["field"] == "bfka" {
            field["static_path"] = path.clone();
        }
    });
    let report = ask(&types, "hzj", &query());
    let [held] = report.references.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(held.static_path, Some(path));
}
