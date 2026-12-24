//! Game and module identity: one install is one game, every module tracks its own current
//! version, and identity is settled once per schema migration rather than on every open.

use makingrest_memory::{
    FixOutcome, GameTarget, ManualClock, MemoryStore, NewFact, Origin, ReFactKind, ReStatus,
    ReTarget, RecordBody, RecordKind, RecordMeta, Scope, Source, SqliteStore, TargetLink,
};
use rusqlite::Connection;
use rusqlite::types::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

fn hash(byte: &str) -> String {
    byte.repeat(32)
}

fn probe(store: &SqliteStore, byte: &str, path: &str) -> TargetLink {
    probe_arch(store, byte, path, "x86_64")
}

fn probe_arch(store: &SqliteStore, byte: &str, path: &str, arch: &str) -> TargetLink {
    store
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash(byte),
                path: path.into(),
                kind: "pe".into(),
                arch: Some(arch.into()),
                size: 10,
            },
            None,
        )
        .unwrap()
}

fn game_of(store: &SqliteStore, byte: &str, path: &str) -> String {
    probe(store, byte, path).game_id.unwrap()
}

fn note(store: &SqliteStore, byte: &str, key: &str) {
    store
        .re_note_fact(&NewFact {
            target_hash: &hash(byte),
            kind: ReFactKind::Offset,
            key,
            value: "+0x10",
            status: ReStatus::Confirmed,
            evidence_id: None,
            run_id: None,
        })
        .unwrap();
}

fn stale(store: &SqliteStore, byte: &str) -> bool {
    let facts = store.re_facts(&hash(byte), None, None, 10).unwrap();
    assert!(!facts.is_empty(), "no facts for {byte}");
    facts.iter().any(|fact| fact.stale)
}

fn module(target: &GameTarget) -> String {
    let path = target.exe_path.to_lowercase();
    path.rsplit(['\\', '/']).next().unwrap().to_string()
}

/// Module file name to the first two characters of its current hash.
fn current(store: &SqliteStore, game: &str) -> BTreeMap<String, String> {
    store
        .game_targets(game)
        .unwrap()
        .into_iter()
        .filter(|target| target.is_current)
        .map(|target| (module(&target), target.target_hash[..2].to_string()))
        .collect()
}

/// Turns a store into what schema v5 left on disk: current flags per role, no module
/// column, and the old version number. The caller then writes the damage v5 did.
fn as_v5(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "DROP INDEX game_targets_one_current;
         ALTER TABLE game_targets DROP COLUMN module;
         PRAGMA user_version = 5;",
    )
    .unwrap();
    conn
}

fn dump(conn: &Connection) -> BTreeMap<String, Vec<Vec<Value>>> {
    let names: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    names
        .into_iter()
        .map(|name| {
            let mut stmt = conn.prepare(&format!("SELECT * FROM \"{name}\"")).unwrap();
            let columns = stmt.column_count();
            let rows = stmt
                .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (name, rows)
        })
        .collect()
}

#[test]
fn sibling_modules_of_one_game_are_all_current() {
    let store = SqliteStore::in_memory().unwrap();
    let root = "D:\\Games\\Hollow";
    let modules = [
        ("a1", "Hollow.exe"),
        ("a2", "GameAssembly.dll"),
        ("a3", "UnityPlayer.dll"),
        ("a4", "baselib.dll"),
        ("a5", "steam_api64.dll"),
    ];
    let mut game = None;
    for (byte, module) in modules {
        let link = probe(&store, byte, &format!("{root}\\{module}"));
        assert!(!link.new_version, "{module}: {link:?}");
        assert_eq!(link.previous_hash, None, "{module}");
        assert_eq!(link.stale_facts, 0, "{module}");
        note(&store, byte, "Player.hp");
        let id = link.game_id.unwrap();
        assert_eq!(*game.get_or_insert(id.clone()), id, "{module}");
    }
    let game = game.unwrap();
    assert_eq!(current(&store, &game).len(), modules.len());
    for (byte, module) in modules {
        assert!(!stale(&store, byte), "{module}");
    }

    // A patch replaces the one module it touches, whatever the case of its name.
    let patch = probe(&store, "b2", &format!("{root}\\gameassembly.DLL"));
    assert!(patch.new_version);
    assert_eq!(patch.previous_hash.as_deref(), Some(hash("a2").as_str()));
    assert_eq!(patch.stale_facts, 1);
    assert_eq!(current(&store, &game)["gameassembly.dll"], "b2");
    assert_eq!(current(&store, &game).len(), modules.len());
    assert!(stale(&store, "a2"));
    for byte in ["a1", "a3", "a4", "a5"] {
        assert!(!stale(&store, byte), "{byte}");
    }

    // The role is still a label on each target.
    let roles: BTreeMap<String, String> = store
        .game_targets(&game)
        .unwrap()
        .into_iter()
        .map(|target| (module(&target), target.role))
        .collect();
    assert_eq!(roles["hollow.exe"], "launcher");
    assert_eq!(roles["gameassembly.dll"], "engine");
    assert_eq!(roles["baselib.dll"], "module");
}

#[test]
fn two_unity_games_with_the_same_dll_names_stay_separate() {
    let store = SqliteStore::in_memory().unwrap();
    let one = game_of(&store, "a1", "D:\\Games\\Alpha\\GameAssembly.dll");
    note(&store, "a1", "Player.hp");
    let two = game_of(&store, "b1", "D:\\Games\\Beta\\GameAssembly.dll");
    note(&store, "b1", "Player.hp");
    assert_ne!(one, two);
    // Both games ship the same build of the engine.
    for game in ["Alpha", "Beta"] {
        let link = probe(&store, "cc", &format!("D:\\Games\\{game}\\UnityPlayer.dll"));
        assert!(!link.created_game && !link.new_version, "{link:?}");
    }
    note(&store, "cc", "Engine.version");
    assert_eq!(store.games().unwrap().len(), 2);
    assert_eq!(current(&store, &one).len(), 2);
    assert_eq!(current(&store, &two).len(), 2);
    assert!(!stale(&store, "a1") && !stale(&store, "b1"));

    // Alpha updates its engine. Beta still runs the old one, so its facts stay fresh.
    let patch = probe(&store, "dd", "D:\\Games\\Alpha\\UnityPlayer.dll");
    assert_eq!(patch.game_id.as_deref(), Some(one.as_str()));
    assert!(patch.new_version);
    assert_eq!(patch.stale_facts, 0);
    assert_eq!(current(&store, &two)["unityplayer.dll"], "cc");
    assert!(!stale(&store, "cc"));
    // Once Beta updates too, nothing runs it.
    probe(&store, "dd", "D:\\Games\\Beta\\UnityPlayer.dll");
    assert!(stale(&store, "cc"));
}

#[test]
fn common_engine_layouts_are_one_game_each() {
    let layouts: &[(&str, &[&str])] = &[
        (
            "cs2",
            &[
                "D:\\SteamLibrary\\steamapps\\common\\Counter-Strike Global Offensive\\game\\bin\\win64\\cs2.exe",
                "D:\\SteamLibrary\\steamapps\\common\\Counter-Strike Global Offensive\\game\\bin\\win64\\engine2.dll",
                "D:\\SteamLibrary\\steamapps\\common\\Counter-Strike Global Offensive\\game\\csgo\\bin\\win64\\client.dll",
                "D:\\SteamLibrary\\steamapps\\common\\Counter-Strike Global Offensive\\game\\csgo\\bin\\win64\\server.dll",
            ],
        ),
        (
            "source 2 outside steam",
            &[
                "E:\\Stuff\\Deadlock\\game\\citadel\\bin\\win64\\client.dll",
                "E:\\Stuff\\Deadlock\\game\\bin\\win64\\deadlock.exe",
            ],
        ),
        (
            "unity mono",
            &[
                "D:\\Games\\Valley\\Valley_Data\\Managed\\Assembly-CSharp.dll",
                "D:\\Games\\Valley\\Valley.exe",
                "D:\\Games\\Valley\\UnityPlayer.dll",
                "D:\\Games\\Valley\\MonoBleedingEdge\\EmbedRuntime\\mono-2.0-bdwgc.dll",
                "D:\\Games\\Valley\\Valley_Data\\Plugins\\x86_64\\steam_api64.dll",
            ],
        ),
        (
            "unreal",
            &[
                "D:\\Games\\Deep Dig\\DigGame\\Binaries\\Win64\\DigGame-Win64-Shipping.exe",
                "D:\\Games\\Deep Dig\\DigGame.exe",
                "D:\\Games\\Deep Dig\\DigGame\\Binaries\\Win64\\steam_api64.dll",
                "D:\\Games\\Deep Dig\\Engine\\Binaries\\ThirdParty\\PhysX3\\Win64\\PhysX3_x64.dll",
                "D:\\Games\\Deep Dig\\Engine\\Binaries\\Win64\\CrashReportClient.exe",
            ],
        ),
        (
            "unreal straight in the games folder",
            &[
                "D:\\Games\\Solo\\Binaries\\Win64\\Solo-Win64-Shipping.exe",
                "D:\\Games\\Solo\\Binaries\\Win64\\Solo.dll",
            ],
        ),
        (
            "source 1",
            &[
                "D:\\Games\\GarrysMod\\hl2.exe",
                "D:\\Games\\GarrysMod\\garrysmod\\bin\\client.dll",
                "D:\\Games\\GarrysMod\\bin\\win64\\engine.dll",
            ],
        ),
        (
            "a verbatim path and a plain one",
            &[
                "\\\\?\\D:\\Games\\Demo\\demo.exe",
                "d:/games/demo/bin/engine.dll",
            ],
        ),
    ];
    for (label, paths) in layouts {
        // Whichever module is probed first, the rest join its game.
        for reversed in [false, true] {
            let store = SqliteStore::in_memory().unwrap();
            let mut order: Vec<(usize, &&str)> = paths.iter().enumerate().collect();
            if reversed {
                order.reverse();
            }
            for (i, path) in order {
                probe(&store, &format!("a{i}"), path);
            }
            let games = store.games().unwrap();
            assert_eq!(games.len(), 1, "{label}, reversed {reversed}: {games:?}");
            assert_eq!(
                current(&store, &games[0].id).len(),
                paths.len(),
                "{label}, reversed {reversed}"
            );
        }
    }
}

#[test]
fn loose_files_in_a_shared_folder_are_not_one_game() {
    for folder in [
        "C:\\Users\\sam\\Downloads",
        "C:\\Users\\sam\\Desktop",
        "C:\\Users\\sam",
        "D:\\Games",
        "D:",
    ] {
        let store = SqliteStore::in_memory().unwrap();
        let foo = game_of(&store, "a1", &format!("{folder}\\foo.exe"));
        let bar = game_of(&store, "a2", &format!("{folder}\\bar.exe"));
        assert_ne!(foo, bar, "{folder}");
    }
}

#[test]
fn a_launcher_name_only_matches_when_it_is_distinctive_and_the_roots_agree() {
    let store = SqliteStore::in_memory().unwrap();
    let game = game_of(&store, "a1", "C:\\Games\\Hollow\\hollow.exe");
    // The same install folder in another library, and a report with no folder at all.
    assert_eq!(
        game_of(&store, "a2", "E:\\Library\\Hollow\\hollow.exe"),
        game
    );
    assert_eq!(game_of(&store, "a3", "hollow.exe"), game);
    // The moved install brings its modules along.
    assert_eq!(game_of(&store, "a4", "E:\\Library\\Hollow\\fmod.dll"), game);
    // The same file name in an unrelated folder is another game.
    assert_ne!(
        game_of(&store, "a5", "E:\\Library\\Mirror\\hollow.exe"),
        game
    );

    // Names that many games use never match on their own.
    let store = SqliteStore::in_memory().unwrap();
    let first = game_of(&store, "b1", "C:\\Games\\One\\game.exe");
    assert_ne!(game_of(&store, "b2", "game.exe"), first);
    let module = game_of(&store, "b3", "C:\\Games\\Two\\physics.dll");
    assert_ne!(game_of(&store, "b4", "physics.dll"), module);
}

#[test]
fn a_target_whose_architecture_is_learned_later_keeps_one_current_version() {
    let store = SqliteStore::in_memory().unwrap();
    let path = "D:\\Games\\Demo\\demo.exe";
    let game = probe_arch(&store, "a1", path, "").game_id.unwrap();
    probe(&store, "a2", path);
    // The first build turns out to be x64 as well, and is the one just seen.
    probe(&store, "a1", path);
    let targets = store.game_targets(&game).unwrap();
    assert_eq!(targets.len(), 2);
    assert_eq!(current(&store, &game)["demo.exe"], "a1");
    assert_eq!(targets.iter().filter(|t| t.is_current).count(), 1);
}

#[test]
fn an_old_profile_id_is_never_given_to_another_game() {
    let mut store = SqliteStore::in_memory().unwrap();
    let keep = game_of(&store, "a1", "D:\\Games\\Keep\\keep.exe");
    let other = game_of(&store, "a2", "D:\\Games\\Other\\other.exe");
    store.game_merge(&keep, &other).unwrap();
    let fresh = game_of(&store, "a3", "D:\\Elsewhere\\other.exe");
    assert_ne!(fresh, other);
    assert_eq!(store.game_profile(&other).unwrap().unwrap().id, keep);
    assert_eq!(store.game_profile(&fresh).unwrap().unwrap().id, fresh);
}

#[test]
fn reopening_a_store_changes_no_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = SqliteStore::open(&path).unwrap().with_clock(clock.clone());
    for (byte, module) in [
        ("a1", "D:\\Games\\Alpha\\Alpha.exe"),
        ("a2", "D:\\Games\\Alpha\\GameAssembly.dll"),
        ("a3", "D:\\Games\\Alpha\\UnityPlayer.dll"),
        (
            "a4",
            "D:\\Games\\Alpha\\Alpha_Data\\Plugins\\x86_64\\fmod.dll",
        ),
        ("b1", "E:\\Library\\Alpha\\Alpha.exe"),
        ("b2", "D:\\Games\\Beta\\GameAssembly.dll"),
        ("b3", "loose.exe"),
    ] {
        clock.advance(1);
        probe(&store, byte, module);
        note(&store, byte, "Player.hp");
    }
    drop(store);

    let watcher = Connection::open(&path).unwrap();
    let version = |conn: &Connection| -> i64 {
        conn.query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap()
    };
    let before = (dump(&watcher), version(&watcher));
    for _ in 0..3 {
        drop(SqliteStore::open(&path).unwrap());
    }
    for (table, rows) in dump(&watcher) {
        assert!(rows == before.0[&table], "{table} changed");
    }
    // Not even a write that puts back what was there.
    assert_eq!(version(&watcher), before.1);
}

#[test]
fn migration_recovers_siblings_the_old_schema_marked_stale() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let clock = Arc::new(ManualClock::new(1_000));
    let store = SqliteStore::open(&path).unwrap().with_clock(clock.clone());
    let root = "D:\\Games\\Hollow";
    let mut game = String::new();
    for (byte, module) in [
        ("a1", "GameAssembly.dll"),
        ("a2", "GameAssembly.dll"),
        ("a3", "UnityPlayer.dll"),
        ("a4", "fmod.dll"),
        ("a5", "baselib.dll"),
    ] {
        clock.advance(10);
        game = game_of(&store, byte, &format!("{root}\\{module}"));
        note(&store, byte, "Player.hp");
    }
    note(&store, "a4", "Fmod.version");
    drop(store);
    let conn = as_v5(&path);
    // v5 kept one engine and one plain module current, and staled every sibling.
    conn.execute_batch(&format!(
        "UPDATE game_targets SET is_current = 0;
         UPDATE game_targets SET is_current = 1 WHERE target_hash IN ('{a3}', '{a5}');
         UPDATE re_facts SET stale = 1, stale_reason = 'newer version a3a3a3a3a3a3 is current'
          WHERE target_hash IN ('{a1}', '{a2}');
         UPDATE re_facts SET stale = 1, stale_reason = 'newer version a5a5a5a5a5a5 is current'
          WHERE target_hash = '{a4}';
         UPDATE re_facts SET stale_reason = 'marked stale in the app'
          WHERE target_hash = '{a4}' AND key LIKE 'fmod%';",
        a1 = hash("a1"),
        a2 = hash("a2"),
        a3 = hash("a3"),
        a4 = hash("a4"),
        a5 = hash("a5"),
    ))
    .unwrap();
    drop(conn);

    let store = SqliteStore::open(&path).unwrap();
    assert!(path.with_file_name("memory.db.bak-v5").exists());
    let now = current(&store, &game);
    assert_eq!(now.len(), 4, "{now:?}");
    assert_eq!(now["gameassembly.dll"], "a2");
    for byte in ["a2", "a3", "a5"] {
        assert!(!stale(&store, byte), "{byte}");
    }
    // The build that really was replaced stays stale, and says by what.
    let old = &store.re_facts(&hash("a1"), None, None, 10).unwrap()[0];
    assert!(old.stale);
    assert_eq!(
        old.stale_reason.as_deref(),
        Some("newer version a2a2a2a2a2a2 is current")
    );
    // Only identity's own marks are undone, not a person's.
    let facts = store.re_facts(&hash("a4"), None, None, 10).unwrap();
    let marks: BTreeMap<&str, bool> = facts.iter().map(|f| (f.key.as_str(), f.stale)).collect();
    assert!(!marks["player.hp"]);
    assert!(marks["fmod.version"]);
}

#[test]
fn migration_separates_games_the_old_schema_merged_by_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let clock = Arc::new(ManualClock::new(1_000));
    let mut store = SqliteStore::open(&path).unwrap().with_clock(clock.clone());
    let alpha = game_of(&store, "a1", "D:\\Games\\Alpha\\GameAssembly.dll");
    note(&store, "a1", "Player.hp");
    clock.advance(10);
    let beta = game_of(&store, "b1", "D:\\Games\\Beta\\GameAssembly.dll");
    note(&store, "b1", "Player.hp");
    clock.advance(10);
    game_of(&store, "b2", "D:\\Games\\Beta\\UnityPlayer.dll");
    let mut meta = RecordMeta::new(Origin::Note);
    meta.game_id = Some(beta.clone());
    meta.target_hash = Some(hash("b1"));
    let record = store
        .record(RecordBody {
            kind: RecordKind::Fact,
            source: Source::Model,
            scope: Scope::Game(beta.clone()),
            platforms: vec![],
            fingerprint: None,
            context: "beta health".into(),
            error: None,
            note: "beta keeps health in a float".into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta,
        })
        .unwrap();
    // What v5 made of it: one game holding both installs, with Beta as an alias.
    store.game_merge(&alpha, &beta).unwrap();
    assert!(stale(&store, "a1"));
    drop(store);
    drop(as_v5(&path));

    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.games().unwrap().len(), 2);
    let split = store.game_profile(&beta).unwrap().unwrap();
    assert_eq!(split.id, beta);
    assert_eq!(split.install_root, "d:/games/beta");
    assert_eq!(current(&store, &alpha).len(), 1);
    assert_eq!(current(&store, &beta).len(), 2);
    assert!(!stale(&store, "a1") && !stale(&store, "b1"));
    let record = store.get(record).unwrap();
    assert_eq!(record.body.scope, Scope::Game(beta.clone()));
    assert_eq!(record.game_id.as_deref(), Some(beta.as_str()));
}

#[test]
fn migration_joins_an_install_the_old_schema_split() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = SqliteStore::open(&path).unwrap();
    let root = "D:\\SteamLibrary\\steamapps\\common\\Counter-Strike Global Offensive\\game";
    let game = game_of(&store, "a1", &format!("{root}\\bin\\win64\\cs2.exe"));
    drop(store);
    let conn = as_v5(&path);
    conn.execute_batch(&format!(
        "INSERT INTO games (id, name, exe_name, install_root, created_at, updated_at)
         VALUES ('csgo', 'csgo', 'client.dll', 'd:/steamlibrary/steamapps/common/counter-strike global offensive/game/csgo', 0, 0);
         INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, role, is_current, first_seen, last_seen)
         VALUES ('csgo', '{}', '{root}\\csgo\\bin\\win64\\client.dll', 'x86_64', 1, 'client', 1, 0, 0);",
        hash("a2")
    ))
    .unwrap();
    drop(conn);

    let store = SqliteStore::open(&path).unwrap();
    let games = store.games().unwrap();
    assert_eq!(games.len(), 1, "{games:?}");
    assert_eq!(games[0].name, "Counter-Strike Global Offensive");
    assert_eq!(
        games[0].install_root,
        "d:/steamlibrary/steamapps/common/counter-strike global offensive"
    );
    for id in [&game, "csgo"] {
        assert_eq!(store.game_profile(id).unwrap().unwrap().id, games[0].id);
    }
    assert_eq!(current(&store, &games[0].id).len(), 2);
}
