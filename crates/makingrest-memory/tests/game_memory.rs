//! Game profiles, target versions, and the TargetMemory read model.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::{BinaryRow, FactWrite};
use makingrest_memory::{
    CrashSignature, FactOutcome, FixOutcome, GAME_BRIEF_TOKENS, GamePatch, MemoryStore, NewCrash,
    NewFact, Origin, Placed, Proposed, ReFactKind, ReStatus, ReTarget, RecordBody, RecordKind,
    RecordMeta, Scope, Source, SqliteStore, TargetMemory, Topic,
};
use makingrest_wbcore::source::{Provenance, Source as WbSource};
use makingrest_wbcore::{Confidence as WbConfidence, FactStatus};
use std::sync::{Arc, Barrier};

fn target(hash: &str, path: &str, kind: &str, size: u64) -> ReTarget {
    ReTarget {
        hash: hash.to_string(),
        path: path.to_string(),
        kind: kind.to_string(),
        arch: Some("x86_64".into()),
        size,
    }
}

/// Puts a store back at schema v5, so the next open settles game identity again.
fn rewind_to_v5(path: &std::path::Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "DROP INDEX game_targets_one_current;
         ALTER TABLE game_targets DROP COLUMN module;
         PRAGMA user_version = 5;",
    )
    .unwrap();
    conn
}

fn add_recipe(store: &mut SqliteStore, game: &str, slot: &str, action: &str) -> u64 {
    let mut meta = RecordMeta::new(Origin::Note);
    meta.topic = Some(Topic::Recipe);
    meta.slot = Some(slot.to_string());
    meta.game_id = Some(game.to_string());
    store
        .record(RecordBody {
            kind: RecordKind::Fact,
            source: Source::Model,
            scope: Scope::Game(game.to_string()),
            platforms: vec![],
            fingerprint: None,
            context: format!("cheat recipe for {game}"),
            error: None,
            note: action.to_string(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta,
        })
        .unwrap()
        .0
}

#[test]
fn generic_game_names_use_the_install_folder_and_heal_on_migration() {
    let state = tempfile::tempdir().unwrap();
    let db = state.path().join("memory.db");
    let path = "D:\\SteamLibrary\\steamapps\\common\\Counter-Strike Global Offensive\\game\\bin\\win64\\client.dll";
    let game = {
        let store = SqliteStore::open(&db).unwrap();
        let link = store
            .re_upsert_target_linked(&target(&"ab".repeat(32), path, "pe", 10), None)
            .unwrap();
        assert_eq!(
            link.game_name.as_deref(),
            Some("Counter-Strike Global Offensive")
        );
        let game = link.game_id.unwrap();
        let mut store = store;
        store
            .game_update(
                &game,
                &GamePatch {
                    name: Some("cs2-cheats".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        game
    };
    drop(rewind_to_v5(&db));
    {
        let store = SqliteStore::open(&db).unwrap();
        assert_eq!(
            store.game_profile(&game).unwrap().unwrap().name,
            "Counter-Strike Global Offensive"
        );
        let mut store = store;
        store
            .game_update(
                &game,
                &GamePatch {
                    name: Some("My private game".into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    drop(rewind_to_v5(&db));
    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(
        store.game_profile(&game).unwrap().unwrap().name,
        "My private game"
    );
}

#[test]
fn gmod_variants_share_one_game_with_current_targets_per_module() {
    let state = tempfile::tempdir().unwrap();
    let db = state.path().join("memory.db");
    let mut launcher = target(&"aa".repeat(32), "D:\\Games\\GarrysMod\\gmod.exe", "pe", 10);
    launcher.arch = Some("x86".into());
    let mut launcher64 = target(
        &"bb".repeat(32),
        "D:\\Games\\GarrysMod\\gmod_win64.exe",
        "pe",
        11,
    );
    launcher64.arch = Some("x64".into());
    let mut engine = target(
        &"cc".repeat(32),
        "D:\\Games\\GarrysMod\\bin\\engine.dll",
        "pe",
        12,
    );
    engine.arch = Some("x86".into());
    let nested = target(
        &"dd".repeat(32),
        "D:\\Games\\GarrysMod\\garrysmod\\bin\\lua_shared.dll",
        "pe",
        13,
    );
    let game = {
        let store = SqliteStore::open(&db).unwrap();
        let game = store
            .re_upsert_target_linked(&launcher, None)
            .unwrap()
            .game_id
            .unwrap();
        assert_eq!(
            store
                .re_upsert_target_linked(&launcher64, None)
                .unwrap()
                .game_id
                .as_deref(),
            Some(game.as_str())
        );
        assert_eq!(
            store
                .re_upsert_target_linked(&engine, None)
                .unwrap()
                .game_id
                .as_deref(),
            Some(game.as_str())
        );
        assert_eq!(
            store
                .re_upsert_target_linked(&nested, None)
                .unwrap()
                .game_id
                .as_deref(),
            Some(game.as_str())
        );
        let targets = store.game_targets(&game).unwrap();
        assert_eq!(targets.len(), 4);
        assert_eq!(targets.iter().filter(|target| target.is_current).count(), 4);
        assert!(targets.iter().any(|target| {
            target.target_hash == launcher64.hash && target.role == "launcher" && target.is_current
        }));
        assert!(targets.iter().any(|target| {
            target.target_hash == engine.hash && target.role == "engine" && target.is_current
        }));
        assert!(targets.iter().any(|target| {
            target.target_hash == launcher.hash && target.role == "launcher" && target.is_current
        }));
        assert!(targets.iter().any(|target| {
            target.target_hash == nested.hash && target.role == "module" && target.is_current
        }));
        store
            .re_note_fact(&NewFact {
                target_hash: &launcher64.hash,
                kind: ReFactKind::Offset,
                key: "Launcher.health",
                value: "+0x10",
                status: ReStatus::Confirmed,
                evidence_id: None,
                run_id: Some("gmod-launcher"),
            })
            .unwrap();
        store
            .re_note_fact(&NewFact {
                target_hash: &engine.hash,
                kind: ReFactKind::Offset,
                key: "Engine.health",
                value: "+0x20",
                status: ReStatus::Confirmed,
                evidence_id: None,
                run_id: Some("gmod-engine"),
            })
            .unwrap();
        let duplicate_root = "d:/games/garrysmod".to_string();
        drop(store);
        let conn = rewind_to_v5(&db);
        conn.execute(
            "INSERT INTO games (id, name, exe_name, install_root, created_at, updated_at)
             VALUES ('gmod-old', 'gmod', 'gmod.exe', ?1, 0, 0)",
            [duplicate_root],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO games (id, name, exe_name, install_root, created_at, updated_at)
             VALUES ('lua-shared', 'garrysmod', 'lua_shared.dll', 'd:/games/garrysmod/garrysmod', 0, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, role, is_current, first_seen, last_seen)
             VALUES ('lua-shared', ?1, ?2, 'x86', 13, 'module', 1, 0, 0)",
            [nested.hash, nested.path],
        )
        .unwrap();
        drop(conn);
        game
    };
    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(store.games().unwrap().len(), 1);
    let canonical = store.game_profile(&game).unwrap().unwrap();
    assert_eq!(canonical.name, "GarrysMod");
    assert_eq!(
        store.game_profile("gmod-old").unwrap().unwrap().id,
        canonical.id
    );
    assert_eq!(
        store.game_profile("lua-shared").unwrap().unwrap().id,
        canonical.id
    );
    assert_eq!(store.find_game("gmod").unwrap().unwrap().id, canonical.id);
    let brief = TargetMemory::new(&store, None)
        .game_brief(&canonical.id, None, None, None, 500)
        .unwrap();
    assert!(brief.text.contains("launcher.health"), "{:?}", brief.text);
    assert!(brief.text.contains("engine.health"), "{:?}", brief.text);
}

#[test]
fn linking_a_target_creates_a_game_and_a_new_version_marks_old_facts_stale() {
    let store = SqliteStore::in_memory().unwrap();
    let old = "aa".repeat(32);
    let new = "bb".repeat(32);
    let link = store
        .re_upsert_target_linked(
            &target(&old, "C:\\Games\\Demo\\demo.exe", "pe", 10),
            Some("r1"),
        )
        .unwrap();
    assert!(link.created_game);
    assert!(!link.new_version);
    let game = link.game_id.clone().unwrap();
    let profile = store.game_profile(&game).unwrap().unwrap();
    assert_eq!(profile.name, "demo");
    assert_eq!(profile.exe_name, "demo.exe");

    store
        .re_note_fact(&NewFact {
            target_hash: &old,
            kind: ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10 f32",
            status: ReStatus::Confirmed,
            evidence_id: None,
            run_id: Some("r1"),
        })
        .unwrap();

    let changed = store
        .re_upsert_target_linked(
            &target(&new, "C:\\Games\\Demo\\demo.exe", "pe", 11),
            Some("r2"),
        )
        .unwrap();
    assert_eq!(changed.game_id.as_deref(), Some(game.as_str()));
    assert!(changed.new_version);
    assert_eq!(changed.previous_hash.as_deref(), Some(old.as_str()));
    assert_eq!(changed.stale_facts, 1);
    let targets = store.game_targets(&game).unwrap();
    assert_eq!(targets.len(), 2);
    assert!(
        targets
            .iter()
            .find(|t| t.target_hash == new)
            .unwrap()
            .is_current
    );
    let facts = store.re_facts(&old, None, None, 10).unwrap();
    assert!(facts[0].stale);
    assert!(
        facts[0]
            .stale_reason
            .as_deref()
            .unwrap()
            .contains("newer version")
    );

    // Non-executable probes stay unlinked.
    let notes = store
        .re_upsert_target_linked(
            &target(&"cc".repeat(32), "C:\\Games\\notes.md", "note", 1),
            None,
        )
        .unwrap();
    assert!(notes.game_id.is_none());
}

#[test]
fn a_missing_binary_db_is_fine_and_db_facts_merge_with_re_facts() {
    let store = SqliteStore::in_memory().unwrap();
    let hash = "ab".repeat(32);
    let link = store
        .re_upsert_target_linked(&target(&hash, "C:\\Games\\Demo\\demo.exe", "pe", 10), None)
        .unwrap();
    let game = link.game_id.unwrap();
    store
        .re_note_fact(&NewFact {
            target_hash: &hash,
            kind: ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10 f32",
            status: ReStatus::Observed,
            evidence_id: Some("ev_1"),
            run_id: Some("r1"),
        })
        .unwrap();
    let memory = TargetMemory::new(&store, None);
    assert!(!memory.has_db());
    let facts = memory.facts_for_target(&hash).unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].source, "re");

    // Now add a structured binary.db fact for the same key, which should outrank the RE
    // observation and still leave the RE row visible with a conflict marker.
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.upsert_binary(&BinaryRow {
        binary_id: hash.clone(),
        path: "C:\\Games\\Demo\\demo.exe".into(),
        size: 10,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
        engine: Some("Unity".into()),
        anti_cheat: Some("None".into()),
        first_seen: 1,
        updated_at: 1,
    })
    .unwrap();
    db.record_fact(&FactWrite {
        binary_id: hash.clone(),
        kind: "offset".into(),
        key: "Player.hp".into(),
        value: serde_json::json!("+0x18 f32"),
        status: FactStatus::Observed,
        confidence: WbConfidence::High,
        source: WbSource::new("makingrest-wb", "1.3.5", Provenance::RuntimeRead).with_run("r2"),
        evidence: Some("ev_2".into()),
        carried_from: None,
    })
    .unwrap();
    let memory = TargetMemory::with_db(&store, db);
    let facts = memory.facts_for_target(&hash).unwrap();
    assert_eq!(facts.len(), 2);
    let current = facts.iter().find(|f| !f.outranked).unwrap();
    assert_eq!(current.source, "db");
    assert_eq!(current.value, "+0x18 f32");
    assert!(current.conflict);
    let re = facts.iter().find(|f| f.source == "re").unwrap();
    assert!(re.outranked && re.conflict);

    let detail = memory.game(&game, GAME_BRIEF_TOKENS).unwrap().unwrap();
    assert!(!detail.brief.text.contains("+0x10"));
    assert!(detail.brief.text.contains("+0x18"));
    assert_eq!(detail.brief.records_included, 0);

    let lines = memory
        .search_targets("Player hp", Some(&game), Some(&hash), 5)
        .unwrap();
    assert!(lines.iter().any(|l| l.contains("+0x18")), "{lines:?}");
}

#[test]
fn game_brief_is_capped_and_includes_recipe_crashes_and_lessons() {
    let mut store = SqliteStore::in_memory().unwrap();
    let hash = "ac".repeat(32);
    let game = store
        .re_upsert_target_linked(
            &target(&hash, "C:\\Games\\Hollow\\hollow.exe", "pe", 10),
            Some("r1"),
        )
        .unwrap()
        .game_id
        .unwrap();
    let mut meta = RecordMeta::new(Origin::Note);
    meta.topic = Some(Topic::Target);
    meta.game_id = Some(game.clone());
    meta.target_hash = Some(hash.clone());
    let lesson = store
        .record(RecordBody {
            kind: RecordKind::Lesson,
            source: Source::Model,
            scope: Scope::Game(game.clone()),
            platforms: vec![],
            fingerprint: None,
            context: "when drawing the ESP".into(),
            error: None,
            note: "read health through the confirmed offset".into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta,
        })
        .unwrap()
        .0;
    for i in 0..40 {
        store
            .re_note_fact(&NewFact {
                target_hash: &hash,
                kind: ReFactKind::Offset,
                key: &format!("Player.field_{i}"),
                value: &format!("+0x{:x} f32", 0x10 + i * 4),
                status: if i < 5 {
                    ReStatus::Confirmed
                } else {
                    ReStatus::Observed
                },
                evidence_id: None,
                run_id: Some("r1"),
            })
            .unwrap();
    }
    store
        .re_record_crash(&NewCrash {
            signature: &CrashSignature {
                module: "hollow.dll".into(),
                rva: 0x1234,
                exception_code: 0xc0000005,
            },
            exception_name: "ACCESS_VIOLATION",
            target_hash: Some(&hash),
            dump_path: None,
            run_id: Some("r1"),
        })
        .unwrap();
    add_recipe(
        &mut store,
        &game,
        "wb.build",
        "$env:MAKINGREST_WB build --mode external",
    );
    add_recipe(
        &mut store,
        &game,
        "wb.launch",
        "$env:MAKINGREST_WB launch --pid 42",
    );
    add_recipe(&mut store, &game, "wb.menu", "default");
    add_recipe(
        &mut store,
        &game,
        "wb.verify",
        "verify with the overlay visible",
    );

    let memory = TargetMemory::new(&store, None);
    let brief = memory
        .game_brief(
            &game,
            None,
            Some("make the aimbot menu"),
            Some("external"),
            260,
        )
        .unwrap();
    assert!(
        brief.tokens <= 260,
        "{} tokens: {}",
        brief.tokens,
        brief.text
    );
    assert!(brief.facts_omitted + brief.facts_included == 40);
    assert!(brief.limit == 260);
    assert!(brief.text.starts_with("Game memory: hollow (hollow.exe)"));
    assert!(brief.text.contains("mode external"));
    assert!(brief.text.contains("Open crashes:"));
    assert!(brief.text.contains("Recipe:"));
    assert!(brief.text.contains("Game notes:"));
    assert!(brief.record_ids.contains(&lesson));

    // A tiny budget keeps the header and drops everything else.
    let tiny = memory.game_brief(&game, None, None, None, 12).unwrap();
    assert!(tiny.tokens <= 12, "{}", tiny.text);
    assert!(tiny.facts_included == 0);
}

#[test]
fn game_scoped_records_survive_slot_replacement_merge_and_profile_update() {
    let mut store = SqliteStore::in_memory().unwrap();
    let hash = "ad".repeat(32);
    let game = store
        .re_upsert_target_linked(&target(&hash, "C:\\Games\\Demo\\demo.exe", "pe", 10), None)
        .unwrap()
        .game_id
        .unwrap();
    let old = add_recipe(&mut store, &game, "wb.build", "old build");
    let new = add_recipe(&mut store, &game, "wb.build", "new build");
    let records = store.records_for_game(&game, false).unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.iter().any(|r| r.id.0 == old && r.id.0 == old));
    assert!(records.iter().any(|r| r.id.0 == new));

    // A game-scoped fact is visible to a query with the game and hidden without it.
    let mut meta = RecordMeta::new(Origin::Note);
    meta.topic = Some(Topic::Engine);
    meta.game_id = Some(game.clone());
    meta.target_hash = Some(hash.clone());
    let fact_id = store
        .record(RecordBody {
            kind: RecordKind::Fact,
            source: Source::Model,
            scope: Scope::Game(game.clone()),
            platforms: vec![],
            fingerprint: None,
            context: "engine for demo".into(),
            error: None,
            note: "Unity IL2CPP".into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta,
        })
        .unwrap();
    let with_game = store
        .query(&makingrest_memory::Query {
            text: "unity il2cpp".into(),
            scope: Some(Scope::Project("Desktop".into())),
            game_id: Some(game.clone()),
            target_hash: Some(hash.clone()),
            ..Default::default()
        })
        .unwrap();
    assert!(with_game.iter().any(|r| r.id == fact_id));

    // A game-scoped record outranks a global one at similar wording and confidence.
    let mut global_meta = RecordMeta::new(Origin::Note);
    global_meta.topic = Some(Topic::Engine);
    let global = store
        .record_with_confidence(
            RecordBody {
                kind: RecordKind::Fact,
                source: Source::Model,
                scope: Scope::Global,
                platforms: vec![],
                fingerprint: None,
                context: "unity il2cpp note".into(),
                error: None,
                note: "unity il2cpp global".into(),
                attempted_fix: None,
                outcome: FixOutcome::Untried,
                evidence: vec![],
                linked: vec![],
                meta: global_meta,
            },
            makingrest_memory::Confidence::new(0.55),
        )
        .unwrap();
    let mut game_meta = RecordMeta::new(Origin::Note);
    game_meta.topic = Some(Topic::Engine);
    game_meta.game_id = Some(game.clone());
    let game_record = store
        .record_with_confidence(
            RecordBody {
                kind: RecordKind::Fact,
                source: Source::Model,
                scope: Scope::Game(game.clone()),
                platforms: vec![],
                fingerprint: None,
                context: "unity il2cpp note".into(),
                error: None,
                note: "unity il2cpp for this game".into(),
                attempted_fix: None,
                outcome: FixOutcome::Untried,
                evidence: vec![],
                linked: vec![],
                meta: game_meta,
            },
            makingrest_memory::Confidence::new(0.5),
        )
        .unwrap();
    let ranked = store
        .retrieve(&makingrest_memory::Query {
            text: "unity il2cpp".into(),
            scope: Some(Scope::Project("Desktop".into())),
            game_id: Some(game.clone()),
            target_hash: Some(hash.clone()),
            max_records: 5,
            ..Default::default()
        })
        .unwrap();
    let ids: Vec<u64> = ranked.iter().map(|s| s.record.id.0).collect();
    assert!(
        ids.iter().position(|id| *id == game_record.0) < ids.iter().position(|id| *id == global.0),
        "{ids:?}"
    );

    // Recipe slots are replaced per game by a newer value.
    let recipe = |action: &str| Proposed {
        run_id: "r1".into(),
        project_id: None,
        game_id: Some(game.clone()),
        target_hash: Some(hash.clone()),
        kind: RecordKind::Fact,
        origin: Origin::Note,
        topic: Some(Topic::Recipe),
        slot: Some("wb.build".into()),
        trigger: "build the cheat".into(),
        action: action.into(),
        why: None,
        paths: vec![],
        check: None,
        evidence: vec![],
    };
    let old_build = store.place(recipe("old build")).unwrap();
    let new_build = store.place(recipe("new build")).unwrap();
    assert!(matches!(new_build, Placed::Replaced { old, .. } if old == old_build.id()));
    assert_eq!(
        store.get(old_build.id()).unwrap().status,
        makingrest_memory::RecordStatus::Superseded
    );
    let memory = TargetMemory::new(&store, None);
    let recipe_now = memory.recipe_for_game(&game).unwrap();
    assert_eq!(recipe_now.build.unwrap().action, "new build");
    let without_game = store
        .query(&makingrest_memory::Query {
            text: "unity il2cpp".into(),
            scope: Some(Scope::Project("Desktop".into())),
            ..Default::default()
        })
        .unwrap();
    assert!(!without_game.iter().any(|r| r.id == fact_id));

    let updated = store
        .game_update(
            &game,
            &GamePatch {
                name: Some("Demo Remastered".into()),
                engine: Some("Unity".into()),
                anti_cheat: Some("EAC".into()),
                preferred_mode: Some("internal".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.name, "Demo Remastered");
    assert_eq!(updated.engine.as_deref(), Some("Unity"));
    assert_eq!(updated.preferred_mode.as_deref(), Some("internal"));

    // Merge a duplicate game into it: targets and records move.
    let other_hash = "ae".repeat(32);
    let other = store
        .re_upsert_target_linked(
            &target(&other_hash, "C:\\Elsewhere\\demo-copy.exe", "pe", 9),
            None,
        )
        .unwrap()
        .game_id
        .unwrap();
    assert_ne!(game, other);
    store.game_merge(&game, &other).unwrap();
    assert_eq!(store.game_profile(&other).unwrap().unwrap().id, game);
    let targets = store.game_targets(&game).unwrap();
    assert!(targets.iter().any(|t| t.target_hash == other_hash));
    assert!(store.find_game("demo").unwrap().is_some());

    // Assign an unlinked target to a new named game.
    let loose_hash = "af".repeat(32);
    store
        .re_upsert_target_linked(
            &target(&loose_hash, "C:\\Games\\Loose\\loose.exe", "note", 2),
            None,
        )
        .unwrap();
    let assigned = store
        .game_assign_target(&loose_hash, "Loose Game", None)
        .unwrap();
    assert_eq!(assigned.name, "Loose Game");
    let memory = TargetMemory::new(&store, None);
    let unlinked = memory.unlinked_targets().unwrap();
    assert!(!unlinked.iter().any(|t| t.hash == loose_hash));
}

#[test]
fn parallel_target_links_leave_exactly_one_current_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = SqliteStore::open(&path).unwrap();
    let original = "aa".repeat(32);
    let game = store
        .re_upsert_target_linked(&target(&original, "game.exe", "pe", 10), None)
        .unwrap()
        .game_id
        .unwrap();
    drop(store);

    let first_store = SqliteStore::open(&path).unwrap();
    let second_store = SqliteStore::open(&path).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let first_barrier = barrier.clone();
    let first_hash = "bb".repeat(32);
    let first = std::thread::spawn(move || {
        first_barrier.wait();
        first_store.re_upsert_target_linked(&target(&first_hash, "game.exe", "pe", 11), None)
    });
    let second_barrier = barrier.clone();
    let second_hash = "cc".repeat(32);
    let second = std::thread::spawn(move || {
        second_barrier.wait();
        second_store.re_upsert_target_linked(&target(&second_hash, "game.exe", "pe", 12), None)
    });
    first.join().unwrap().unwrap();
    second.join().unwrap().unwrap();

    let store = SqliteStore::open(&path).unwrap();
    let targets = store.game_targets(&game).unwrap();
    assert_eq!(targets.len(), 3);
    assert_eq!(targets.iter().filter(|target| target.is_current).count(), 1);
}

#[test]
fn migration_repairs_legacy_multiple_current_targets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = SqliteStore::open(&path).unwrap();
    let game = store
        .re_upsert_target_linked(&target(&"da".repeat(32), "game.exe", "pe", 10), None)
        .unwrap()
        .game_id
        .unwrap();
    store
        .re_upsert_target_linked(&target(&"db".repeat(32), "game.exe", "pe", 11), None)
        .unwrap();
    drop(store);
    let conn = rewind_to_v5(&path);
    conn.execute(
        "UPDATE game_targets SET is_current = 1 WHERE game_id = ?1",
        [&game],
    )
    .unwrap();
    drop(conn);

    let store = SqliteStore::open(&path).unwrap();
    let targets = store.game_targets(&game).unwrap();
    assert_eq!(targets.iter().filter(|target| target.is_current).count(), 1);
}

#[test]
fn binary_only_targets_are_included_in_unified_search() {
    let store = SqliteStore::in_memory().unwrap();
    let hash = "ba".repeat(32);
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.upsert_binary(&BinaryRow {
        binary_id: hash.clone(),
        path: "binary-only.exe".into(),
        size: 10,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 1,
        updated_at: 1,
    })
    .unwrap();
    db.record_fact(&FactWrite {
        binary_id: hash,
        kind: "offset".into(),
        key: "BinaryOnly.health".into(),
        value: serde_json::json!("+0x4242 f32"),
        status: FactStatus::Confirmed,
        confidence: WbConfidence::High,
        source: WbSource::new("makingrest-wb", "1.6.0", Provenance::RuntimeRead),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
    let memory = TargetMemory::with_db(&store, db);
    let lines = memory.search_targets("BinaryOnly", None, None, 10).unwrap();
    assert!(
        lines.iter().any(|line| line.contains("+0x4242")),
        "{lines:?}"
    );
}

#[test]
fn an_existing_corrupt_binary_db_returns_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("binary.db");
    std::fs::write(&path, b"not a sqlite database").unwrap();
    let store = SqliteStore::in_memory().unwrap();
    let memory = TargetMemory::new(&store, Some(&path));
    let error = memory
        .search_targets("anything", None, None, 10)
        .unwrap_err();
    assert!(
        error.to_string().contains("could not open binary DB"),
        "{error}"
    );
}

#[test]
fn merging_games_preserves_project_scope_and_rewrites_game_links() {
    let mut store = SqliteStore::in_memory().unwrap();
    let keep = store
        .re_upsert_target_linked(&target(&"ca".repeat(32), "keep.exe", "pe", 10), None)
        .unwrap()
        .game_id
        .unwrap();
    let other = store
        .re_upsert_target_linked(&target(&"cb".repeat(32), "other.exe", "pe", 10), None)
        .unwrap()
        .game_id
        .unwrap();
    let mut meta = RecordMeta::new(Origin::Note);
    meta.game_id = Some(other.clone());
    let id = store
        .record(RecordBody {
            kind: RecordKind::Fact,
            source: Source::Model,
            scope: Scope::Project("project-one".into()),
            platforms: vec![],
            fingerprint: None,
            context: "project note linked to a game".into(),
            error: None,
            note: "keep the project scope during a game merge".into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta,
        })
        .unwrap();
    store.game_merge(&keep, &other).unwrap();
    let record = store.get(id).unwrap();
    assert_eq!(record.body.scope, Scope::Project("project-one".into()));
    assert_eq!(record.project_id.as_deref(), Some("project-one"));
    assert_eq!(record.game_id.as_deref(), Some(keep.as_str()));
    assert_eq!(record.body.meta.game_id.as_deref(), Some(keep.as_str()));
}

#[test]
fn a_revision_conflict_shows_in_the_merged_view() {
    let store = SqliteStore::in_memory().unwrap();
    let hash = "a7".repeat(32);
    let game = store
        .re_upsert_target_linked(&target(&hash, "C:\\Games\\Demo\\demo.exe", "pe", 10), None)
        .unwrap()
        .game_id
        .unwrap();
    let note = |key: &str, value: &str, evidence: &str| {
        store
            .re_note_fact(&NewFact {
                target_hash: &hash,
                kind: ReFactKind::Offset,
                key,
                value,
                status: ReStatus::Confirmed,
                evidence_id: Some(evidence),
                run_id: None,
            })
            .unwrap()
            .1
    };
    note("Player.hp", "+0x10", "ev_1");
    note("Player.mp", "+0x20", "ev_1");
    assert_eq!(note("Player.hp", "+0x18", "ev_2"), FactOutcome::Conflict);

    // One row per key, so the conflict can only come from the fact's own revisions.
    let memory = TargetMemory::new(&store, None);
    let detail = memory.game(&game, GAME_BRIEF_TOKENS).unwrap().unwrap();
    for facts in [memory.facts_for_target(&hash).unwrap(), detail.facts] {
        assert_eq!(facts.len(), 2);
        for fact in facts {
            assert_eq!(fact.conflict, fact.key == "player.hp", "{fact:?}");
        }
    }
}

#[test]
fn a_fresh_fact_outranks_a_stale_one_of_equal_status() {
    let hash = "a8".repeat(32);
    let merged = |stale_source: &str, re_status: ReStatus| {
        let store = SqliteStore::in_memory().unwrap();
        store
            .re_upsert_target_linked(&target(&hash, "C:\\Games\\Demo\\demo.exe", "pe", 10), None)
            .unwrap();
        let (id, _) = store
            .re_note_fact(&NewFact {
                target_hash: &hash,
                kind: ReFactKind::Offset,
                key: "player.hp",
                value: "+0x10",
                status: re_status,
                evidence_id: None,
                run_id: None,
            })
            .unwrap();
        let mut db = BinaryDb::open_in_memory().unwrap();
        db.upsert_binary(&BinaryRow {
            binary_id: hash.clone(),
            path: "C:\\Games\\Demo\\demo.exe".into(),
            size: 10,
            arch: Some("x86_64".into()),
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: 1,
            updated_at: 1,
        })
        .unwrap();
        db.record_fact(&FactWrite {
            binary_id: hash.clone(),
            kind: "offset".into(),
            key: "player.hp".into(),
            value: serde_json::json!("+0x18"),
            status: FactStatus::Confirmed,
            confidence: WbConfidence::High,
            source: WbSource::new("makingrest-wb", "1.6.0", Provenance::RuntimeRead),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
        if stale_source == "db" {
            let fact = db.facts(&hash).unwrap().remove(0);
            db.mark_stale(fact.id, "the offset moved").unwrap();
        } else {
            store.re_set_fact_state(id, "stale").unwrap();
        }
        let facts = TargetMemory::with_db(&store, db)
            .facts_for_target(&hash)
            .unwrap();
        assert_eq!(facts.len(), 2);
        let mut kept = facts.into_iter().filter(|fact| !fact.outranked);
        let winner = kept.next().unwrap();
        assert!(kept.next().is_none());
        winner.source
    };
    // binary.db normally wins a structured tie, but not with a stale fact.
    assert_eq!(merged("db", ReStatus::Confirmed), "re");
    assert_eq!(merged("re", ReStatus::Confirmed), "db");
    // A weaker status does not win by being fresh.
    assert_eq!(merged("db", ReStatus::Observed), "db");
}
