//! Managed analysis over the assemblies in `fixtures/dumps/unity-mono`. Nothing here needs
//! dnSpyEx except the ignored tests, which run the bundled one:
//!
//! ```text
//! cargo test -p makingrest-re --test managed -- --ignored --nocapture
//! ```

use makingrest_re::backends::AnalysisTools;
use makingrest_re::{DotnetAnalysis, DotnetIndex};
use makingrest_static::clr::ClrAssembly;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dumps/unity-mono/Assembly-CSharp.dll")
}

struct Game {
    analysis: DotnetAnalysis,
    _cache: tempfile::TempDir,
}

impl Game {
    fn new(dnspy: Option<PathBuf>) -> Self {
        let cache = tempfile::tempdir().unwrap();
        Game {
            analysis: DotnetAnalysis::new(dnspy, cache.path(), Duration::from_secs(120)),
            _cache: cache,
        }
    }

    /// The type a filter puts first.
    fn ty(&self, filter: &str) -> Value {
        let found = self
            .analysis
            .inspect_types(&fixture(), Some(filter), 5)
            .unwrap();
        found["types"][0].clone()
    }

    fn view(&self, function: &str, view: &str) -> Value {
        self.analysis
            .decompile(&fixture(), function, view)
            .unwrap_or_else(|e| panic!("{function} {view}: {e}"))
    }
}

fn named<'a>(rows: &'a Value, name: &str) -> &'a Value {
    let mut rows = rows.as_array().unwrap().iter();
    rows.find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

fn names(rows: &Value) -> Vec<&str> {
    let rows = rows.as_array().unwrap().iter();
    rows.map(|row| row["name"].as_str().unwrap()).collect()
}

#[test]
fn a_type_shows_its_base_interfaces_offsets_and_inherited_fields() {
    let game = Game::new(None);
    let player = game.ty("Player");
    assert_eq!(player["name"], "Game.Player");
    assert_eq!(player["base"], "Game.Entity");
    assert_eq!(player["size"], "0x60");
    assert_eq!(named(&player["members"], "alive")["offset"], "0x48");
    assert_eq!(
        named(&player["members"], "<Lives>k__BackingField")["offset"],
        "0x5c"
    );
    let health = named(&player["inherited"], "health");
    assert_eq!(health["offset"], "0x20");
    assert_eq!(health["from"], "Game.Entity");

    let entity = game.ty("Game.Entity");
    assert_eq!(entity["interfaces"], json!(["Game.IDamageable"]));
    // The names a disassembler and the source give a nested generic type.
    for name in ["Inventory.Entry", "Inventory`1+Entry`1", "Entry<TKey>"] {
        assert_eq!(
            game.ty(name)["name"],
            "Game.Inventory<T>.Entry<TKey>",
            "{name}"
        );
    }
    // A type parameter that the base class was given.
    let scores = game.ty("Scores");
    assert_eq!(scores["base"], "Game.Counter<short>");
    assert_eq!(named(&scores["inherited"], "total")["offset"], "0x14");
}

#[test]
fn static_and_constant_fields_have_no_instance_offset() {
    let game = Game::new(None);
    let entity = game.ty("Game.Entity");
    let max = named(&entity["members"], "MaxHealth");
    assert_eq!(
        (&max["kind"], &max["value"]),
        (&json!("const"), &json!("100"))
    );
    assert_eq!(
        (&max["offset"], &max["static_offset"]),
        (&Value::Null, &Value::Null)
    );
    let alive = named(&entity["members"], "Alive");
    assert_eq!(
        (&alive["kind"], &alive["static"]),
        (&json!("field"), &json!(true))
    );
    assert_eq!(
        (&alive["offset"], &alive["static_offset"]),
        (&Value::Null, &json!("0x0"))
    );
    let scratch = named(&entity["members"], "scratch");
    assert_eq!(scratch["static_offset"], Value::Null, "one for each thread");
    // Neither do the fields a type inherits include any.
    let player = game.ty("Player");
    assert_eq!(
        names(&player["inherited"]),
        ["health", "title", "m_CachedPtr"]
    );
    let team = game.ty("Team");
    assert_eq!(names(&team["members"]), ["None", "Red", "Blue"]);
    assert_eq!(team["members"][2]["value"], "5");
}

#[test]
fn callees_and_fields_have_the_names_of_the_types_that_declare_them() {
    let game = Game::new(None);
    let fire = game.view("Arena.Fire", "callees");
    assert_eq!(
        names(&fire["callees"]),
        [
            "Game.IDamageable.Hit",
            "Game.Counter<double>.Add",
            "Game.Entity.Hit",
            "Game.Arena.Fire",
            "System.Action..ctor",
            "System.Action.Invoke",
        ]
    );
    let total = named(&fire["fields"], "Game.Counter<double>.total");
    assert_eq!(total["access"], "write");
    assert_eq!(total["offset"], "0x18");
    let local = named(&fire["fields"], "Game.Player.Local");
    assert_eq!(
        (&local["static"], &local["offset"]),
        (&json!(true), &Value::Null)
    );

    // The body of a coroutine is in a class the compiler made for it.
    let respawn = game.view("Player.Respawn", "callees");
    assert_eq!(names(&respawn["callees"]), ["Game.Player.HitAll"]);
    assert_eq!(names(&respawn["fields"]), ["Game.Player.alive"]);
}

#[test]
fn callers_are_matched_by_method_and_not_by_text() {
    let game = Game::new(None);
    // `HitAll` contains `Hit`, and only the coroutine calls it.
    let all = game.view("Player.HitAll", "callers");
    assert_eq!(names(&all["callers"]), ["Game.Player.Respawn"]);
    assert_eq!(
        all["callers"][0]["compiled_as"],
        "Game.Player.<Respawn>d__15.MoveNext"
    );
    // Both overloads of `Hit`, through the base class and the interface as well.
    let hit = game.view("Player.Hit", "callers");
    assert_eq!(hit["overloads"].as_array().unwrap().len(), 2);
    let through: BTreeSet<&str> = hit["callers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["name"] == "Game.Arena.Fire")
        .map(|row| row["through"].as_str().unwrap())
        .collect();
    assert_eq!(
        through,
        BTreeSet::from(["Game.Entity.Hit", "Game.IDamageable.Hit"])
    );
    // A field has users too, also when it is named through a derived class.
    let health = game.view("Player.health", "callers");
    assert_eq!(health["field"], "Game.Entity.health");
    assert_eq!(health["offset"], "0x20");
    assert!(names(&health["callers"]).contains(&"Game.Entity.Hit"));
}

#[test]
fn names_that_fit_nothing_or_several_things_are_refused() {
    let game = Game::new(None);
    let error = |name: &str, view: &str| {
        let result = game.analysis.decompile(&fixture(), name, view);
        result.unwrap_err()
    };
    let hit = error("Hit", "callers");
    assert!(hit.contains("more than one"), "{hit}");
    assert!(hit.contains("Game.IDamageable.Hit"), "{hit}");
    let panel = error("Panel..ctor", "callers");
    assert!(
        panel.contains("UI.Panel") && panel.contains("Audio.Panel"),
        "{panel}"
    );
    assert!(error("Player.Missing", "callees").contains("no .NET method"));
    assert!(error("Player.health", "pseudocode").contains("is a field"));
    // An inherited method is found through the class that inherits it.
    let getter = game.view("Player.Health", "callees");
    assert_eq!(getter["function"], "Game.Entity.get_Health");
    // Names and references need no decompiler, but code does.
    assert!(error("Player.HitAll", "pseudocode").contains("dnSpyEx"));
}

#[test]
fn search_and_native_views_read_the_metadata() {
    let game = Game::new(None);
    let symbols = game
        .analysis
        .search_symbols(&fixture(), "health", 50)
        .unwrap();
    assert!(
        symbols
            .iter()
            .any(|s| s == "Game.Entity.health: protected int health (offset 0x20)"),
        "{symbols:#?}"
    );
    let found = game
        .analysis
        .search_procedures(&fixture(), "Take", 50)
        .unwrap();
    assert_eq!(found[0]["name"], "Game.IPool<T>.Take");
    assert_eq!(found[1]["name"], "Game.Inventory<T>.Take");
    let native = game.analysis.inspect_native(&fixture(), None, 50).unwrap();
    assert_eq!(native["native"][0]["entry_point"], "fire_ray");
    let bits = &native["structs"][0];
    assert_eq!(
        (&bits["type"], &bits["layout"]),
        (&json!("Game.Bits"), &json!("explicit"))
    );
    assert_eq!(named(&bits["fields"], "tail")["offset"], "0x6");
    // None of it ran dnSpyEx or built a project.
    assert_eq!(game.analysis.counters().analysis_runs, 0);
}

fn bundled_dnspy() -> Option<PathBuf> {
    let found = AnalysisTools::detect().dnspy;
    if found.is_none() {
        eprintln!("no bundled dnSpyEx; skipping");
    }
    found
}

#[test]
#[ignore = "needs the bundled dnSpyEx"]
fn live_dnspy_writes_the_member_that_was_asked_for() {
    let Some(dnspy) = bundled_dnspy() else { return };
    let game = Game::new(Some(dnspy));
    let hit = game.view("Player.Hit", "pseudocode");
    let code = hit["pseudocode"].as_str().unwrap();
    assert!(code.contains("Hit(int amount)"), "{code}");
    assert!(code.contains("Hit(int amount, Entity by)"), "{code}");
    assert!(!code.contains("HitAll"), "{code}");
    assert!(hit["calls"].to_string().contains("Game.Entity.Hit(int)"));
    assert_eq!(named(&hit["fields"], "Game.Player.stats")["offset"], "0x28");
    // dnSpyEx cannot be asked for these by name.
    let clear = game.view("Player.Slot<T>", "pseudocode");
    let code = clear["pseudocode"].as_str().unwrap();
    assert!(
        code.contains("class Slot<T>") && code.contains("enum Kind"),
        "{code}"
    );
    let take = game.view("Inventory.Take", "pseudocode");
    assert_eq!(take["calls"], json!(["Game.Inventory<T>.Make<T>()"]));
    let il = game.view("Inventory.Make", "assembly");
    let code = il["il"].as_str().unwrap();
    assert!(code.contains("Make<") && !code.contains("Take"), "{code}");
    // The second look comes from the cache.
    let runs = game.analysis.counters().analysis_runs;
    game.view("Inventory.Make", "assembly");
    assert_eq!(game.analysis.counters().analysis_runs, runs);
}

#[test]
#[ignore = "needs the bundled dnSpyEx and the .NET Framework"]
fn live_dnspy_reads_the_core_library_of_the_framework() {
    let Some(dnspy) = bundled_dnspy() else { return };
    let binary = PathBuf::from(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\mscorlib.dll");
    if !binary.is_file() {
        eprintln!("no mscorlib.dll; skipping");
        return;
    }
    let cache = tempfile::tempdir().unwrap();
    let analysis = DotnetAnalysis::new(Some(dnspy), cache.path(), Duration::from_secs(300));
    let types = analysis
        .inspect_types(&binary, Some("System.String"), 5)
        .expect("types");
    assert!(!types["types"].as_array().unwrap().is_empty(), "{types}");
    let trim = analysis
        .decompile(&binary, "System.String.Trim", "pseudocode")
        .expect("pseudocode");
    assert!(trim["pseudocode"].is_string(), "{trim}");
}

/// The text reader is what is left when metadata cannot be read, so it has to agree with it.
#[test]
#[ignore = "needs the bundled dnSpyEx"]
fn live_dnspy_project_text_agrees_with_the_metadata() {
    let Some(dnspy) = bundled_dnspy() else { return };
    let game = Game::new(Some(dnspy));
    // A real game can be checked as well: MAKINGREST_MONO_GAME=<...>\Managed\Assembly-CSharp.dll
    let real = std::env::var_os("MAKINGREST_MONO_GAME").map(PathBuf::from);
    for binary in std::iter::once(fixture()).chain(real) {
        let text: DotnetIndex = game.analysis.index(&binary).unwrap();
        let assembly = ClrAssembly::open(&binary).unwrap();
        let written: BTreeSet<&str> = text.types.iter().map(|ty| ty.name.as_str()).collect();
        let (mut types, mut fields, mut wrong) = (0, 0, Vec::new());
        for ty in assembly.types().iter().filter(|ty| !ty.is_generated()) {
            let name = ty.name.full();
            if !written.contains(name.as_str()) {
                wrong.push(name);
                continue;
            }
            types += 1;
            let found = text.types.iter().find(|t| t.name == name).unwrap();
            for field in &ty.fields {
                if field.name.starts_with(['<', '$']) || field.name == "value__" {
                    continue;
                }
                fields += 1;
                let same = found
                    .members
                    .iter()
                    .any(|m| m.name == field.name && m.kind != "method");
                if !same {
                    wrong.push(format!("{name}.{}", field.name));
                }
            }
        }
        eprintln!(
            "{}: {types} types and {fields} fields agree, {} do not: {:?}",
            binary.display(),
            wrong.len(),
            &wrong[..wrong.len().min(20)]
        );
        assert!(
            types > 10 && wrong.len() * 100 <= types + fields,
            "{wrong:#?}"
        );
    }
}
