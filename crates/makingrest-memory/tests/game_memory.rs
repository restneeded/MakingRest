//! Game profiles, target versions, and the TargetMemory read model.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::{BinaryRow, FactWrite};
use makingrest_memory::{
    CrashSignature, FixOutcome, GAME_BRIEF_TOKENS, GamePatch, MemoryStore, NewCrash, NewFact,
    Origin, Placed, Proposed, ReFactKind, ReStatus, ReTarget, RecordBody, RecordKind, RecordMeta,
    Scope, Source, SqliteStore, TargetMemory, Topic,
};
use makingrest_wbcore::source::{Provenance, Source as WbSource};
use makingrest_wbcore::{Confidence as WbConfidence, FactStatus};

fn target(hash: &str, path: &str, kind: &str, size: u64) -> ReTarget {
    ReTarget {
        hash: hash.to_string(),
        path: path.to_string(),
        kind: kind.to_string(),
        arch: Some("x86_64".into()),
        size,
    }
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
    assert!(store.game_profile(&other).unwrap().is_none());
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
