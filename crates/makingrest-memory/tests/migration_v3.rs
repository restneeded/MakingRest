//! Memory v2 phase 1: a store written by the schema v2 code migrates to v3 with its ids,
//! history, and feedback intact, writes a backup first, and searches the same.
//!
//! The fixture in `fixtures/memory/v2` was written by the store code at commit 44503b0,
//! before any memory v2 work. `expected.json` holds what that code read back from it,
//! including the result of each search, and the time the searches ran.

use makingrest_memory::{
    ChangeKind, Fingerprint, ManualClock, MemoryStore, Origin, PlatformTag, Query, RecordId,
    RecordKind, Scope, SqliteStore,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/memory/v2")
}

fn expected() -> Value {
    let text = std::fs::read_to_string(fixture_dir().join("expected.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The fixed queries the fixture's searches were run with, by name.
fn queries(app: &Scope, other: &Scope) -> Vec<(&'static str, Query)> {
    vec![
        (
            "build in app",
            Query {
                text: "build ready flag".into(),
                scope: Some(app.clone()),
                ..Query::default()
            },
        ),
        (
            "fingerprint",
            Query {
                text: "run build".into(),
                fingerprint: Some(Fingerprint::from_normalized("cmd:build exit 3")),
                scope: Some(app.clone()),
                ..Query::default()
            },
        ),
        (
            "cargo in app",
            Query {
                text: "cargo test fmt".into(),
                scope: Some(app.clone()),
                ..Query::default()
            },
        ),
        (
            "npm in other",
            Query {
                text: "npm install offline".into(),
                scope: Some(other.clone()),
                ..Query::default()
            },
        ),
        (
            "powershell anywhere",
            Query {
                text: "powershell windows".into(),
                ..Query::default()
            },
        ),
        (
            "everything in app",
            Query {
                scope: Some(app.clone()),
                ..Query::default()
            },
        ),
        (
            "inactive too",
            Query {
                text: "formatting ui".into(),
                include_inactive: true,
                ..Query::default()
            },
        ),
        (
            "lessons only",
            Query {
                text: "build install formatting".into(),
                kinds: vec![RecordKind::Lesson],
                include_inactive: true,
                ..Query::default()
            },
        ),
        (
            "windows platform",
            Query {
                text: "build npm".into(),
                platform: Some(PlatformTag::Linux),
                ..Query::default()
            },
        ),
    ]
}

fn search_ids(store: &SqliteStore, query: &Query) -> Vec<u64> {
    store
        .search(query)
        .unwrap()
        .into_iter()
        .map(|(r, _)| r.id.0)
        .collect()
}

fn expected_ids(expected: &Value, name: &str) -> Vec<u64> {
    expected["searches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no search named {name}"))["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect()
}

/// Copies the fixture into a temp folder and opens it, which runs the migration.
fn migrated() -> (tempfile::TempDir, PathBuf, SqliteStore, Value) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    std::fs::copy(fixture_dir().join("memory.db"), &path).unwrap();
    let expected = expected();
    let at = expected["generated_at_ms"].as_i64().unwrap();
    let store = SqliteStore::open(&path)
        .unwrap()
        .with_clock(Arc::new(ManualClock::new(at)));
    (dir, path, store, expected)
}

#[test]
fn a_v2_store_migrates_with_ids_history_and_feedback_intact() {
    let (_dir, path, store, expected) = migrated();
    assert_eq!(store.schema_version().unwrap(), 6);
    assert_eq!(store.meta("migrated_from").unwrap().as_deref(), Some("2"));

    let records = expected["records"].as_array().unwrap();
    assert_eq!(store.all(true).unwrap().len(), records.len());
    for want in records {
        let id = RecordId(want["id"].as_u64().unwrap());
        let got = store.get(id).unwrap();
        let label = format!("record {id}");
        assert_eq!(got.body.kind.as_str(), want["kind"], "{label}");
        assert_eq!(got.body.scope.to_db(), want["scope"], "{label}");
        assert_eq!(got.status.as_str(), want["status"], "{label}");
        let confidence = want["confidence"].as_f64().unwrap() as f32;
        assert!(
            (got.confidence.value() - confidence).abs() < 1e-6,
            "{label}"
        );
        assert_eq!(
            u64::from(got.confirmations),
            want["confirmations"].as_u64().unwrap(),
            "{label}"
        );
        assert_eq!(
            u64::from(got.contradictions),
            want["contradictions"].as_u64().unwrap(),
            "{label}"
        );
        assert_eq!(
            u64::from(got.feedback.shown),
            want["shown"].as_u64().unwrap(),
            "{label}"
        );
        assert_eq!(
            u64::from(got.feedback.helped),
            want["helped"].as_u64().unwrap(),
            "{label}"
        );
        assert_eq!(
            u64::from(got.feedback.misled),
            want["misled"].as_u64().unwrap(),
            "{label}"
        );
        assert_eq!(
            store.history(id).unwrap().len() as u64,
            want["history"].as_u64().unwrap(),
            "{label}"
        );
        assert_eq!(
            got.body.evidence.len() as u64,
            want["evidence"].as_u64().unwrap(),
            "{label}"
        );
        let linked: Vec<u64> = got.body.linked.iter().map(|l| l.0).collect();
        let want_linked: Vec<u64> = want["linked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap())
            .collect();
        assert_eq!(linked, want_linked, "{label}");
        assert_eq!(
            got.superseded_by.map(|s| s.0),
            want["superseded_by"].as_u64(),
            "{label}"
        );
        // New columns take their defaults on old rows.
        assert_eq!(got.body.meta.origin, Origin::Legacy, "{label}");
        assert_eq!(got.body.meta.topic, None, "{label}");
        assert_eq!(got.ckey, None, "{label}");
        assert_eq!(got.project_id, None, "{label}");
        assert!(!got.pinned, "{label}");
    }

    // The backup is a v2 copy of the store as it was before the migration.
    let backup = SqliteStore::backup_path_for(&path);
    assert!(backup.exists());
    let old = rusqlite::Connection::open(&backup).unwrap();
    let version: i64 = old
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let count: i64 = old
        .query_row("SELECT COUNT(*) FROM records", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count as usize, records.len());
}

#[test]
fn search_results_match_before_and_after_migration() {
    let (_dir, _path, store, expected) = migrated();
    let app = Scope::Project("app".into());
    let other = Scope::Project("other".into());
    for (name, query) in queries(&app, &other) {
        assert_eq!(
            search_ids(&store, &query),
            expected_ids(&expected, name),
            "{name}"
        );
    }
}

#[test]
fn claiming_keeps_search_results_under_the_new_id() {
    let (_dir, path, mut store, expected) = migrated();
    assert_eq!(
        store.unclaimed_projects().unwrap(),
        vec![("app".to_string(), 7), ("other".to_string(), 2)]
    );
    let id = store.project_for_name("app").unwrap();
    assert_eq!(store.project_name(&id).unwrap().as_deref(), Some("app"));
    assert_eq!(
        store.unclaimed_projects().unwrap(),
        vec![("other".to_string(), 2)]
    );

    let lesson = store.get(RecordId(2)).unwrap();
    assert_eq!(lesson.project_id.as_deref(), Some(id.as_str()));
    assert_eq!(lesson.body.scope, Scope::Project(id.clone()));
    let history = store.history(RecordId(2)).unwrap();
    let last = history.last().unwrap();
    assert_eq!(last.change, ChangeKind::Claimed);
    assert!(last.reason.contains("project:app"), "{}", last.reason);

    let app = Scope::Project(id.clone());
    let other = Scope::Project("other".into());
    for (name, query) in queries(&app, &other) {
        assert_eq!(
            search_ids(&store, &query),
            expected_ids(&expected, name),
            "{name}"
        );
    }

    // The same name maps to the same id next time, and nothing is claimed twice.
    assert_eq!(store.project_for_name("app").unwrap(), id);
    assert_eq!(store.history(RecordId(2)).unwrap().len(), history.len());

    // Opening again neither migrates nor backs up a second time.
    let backup = SqliteStore::backup_path_for(&path);
    let before = std::fs::metadata(&backup).unwrap().modified().unwrap();
    drop(store);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 6);
    assert_eq!(
        std::fs::metadata(&backup).unwrap().modified().unwrap(),
        before
    );
    assert_eq!(
        store.get(RecordId(2)).unwrap().project_id.as_deref(),
        Some(id.as_str())
    );
}

#[test]
fn a_new_store_starts_at_the_newest_schema_without_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 6);
    assert_eq!(store.meta("migrated_from").unwrap(), None);
    assert!(!SqliteStore::backup_path_for(&path).exists());
}

#[test]
fn a_v3_store_backfills_games_and_keeps_records_and_injections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let old_hash = "aa".repeat(32);
    let new_hash = "bb".repeat(32);
    let record_id;
    let other_hash = "cc".repeat(32);
    {
        let mut store = SqliteStore::open(&path).unwrap();
        record_id = store
            .record(makingrest_memory::RecordBody {
                kind: RecordKind::Lesson,
                source: makingrest_memory::Source::Model,
                scope: Scope::Project("app".into()),
                platforms: vec![],
                fingerprint: None,
                context: "when probing".into(),
                error: None,
                note: "use re_probe first".into(),
                attempted_fix: None,
                outcome: makingrest_memory::FixOutcome::Untried,
                evidence: vec![makingrest_memory::Evidence::Run("r1".into())],
                linked: vec![],
                meta: makingrest_memory::RecordMeta::new(Origin::Note),
            })
            .unwrap();
        store
            .log_injection(
                "r1",
                1,
                makingrest_memory::InjectionPhase::Start,
                &[(record_id, 5)],
            )
            .unwrap();
        // Simulate a store written by v3: add targets without game links, then drop
        // the v4 tables and lower the version.
        store
            .re_upsert_target(
                &makingrest_memory::ReTarget {
                    hash: old_hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 10,
                },
                Some("r1"),
            )
            .unwrap();
        store
            .re_upsert_target(
                &makingrest_memory::ReTarget {
                    hash: new_hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 11,
                },
                Some("r2"),
            )
            .unwrap();
        store
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &old_hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.hp",
                value: "+0x10",
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: None,
                run_id: Some("r1"),
            })
            .unwrap();
        store
            .re_upsert_target(
                &makingrest_memory::ReTarget {
                    hash: other_hash.clone(),
                    path: "C:\\Games\\Other\\other.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 12,
                },
                None,
            )
            .unwrap();
        store
            .re_upsert_target(
                &makingrest_memory::ReTarget {
                    hash: "ee".repeat(32),
                    path: "C:\\Games\\Demo\\bin\\engine.dll".into(),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 12,
                },
                Some("r3"),
            )
            .unwrap();
        store
            .re_upsert_target(
                &makingrest_memory::ReTarget {
                    hash: "dd".repeat(32),
                    path: "C:\\notes\\readme.md".into(),
                    kind: "note".into(),
                    arch: None,
                    size: 1,
                },
                None,
            )
            .unwrap();
        // Rewind to v3 and remove the v4 tables so open() runs the v4 migration.
        drop(store);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("DELETE FROM game_targets; DELETE FROM games; PRAGMA user_version = 3;")
            .unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), 6);
    assert!(path.with_file_name("memory.db.bak-v3").exists());
    assert_eq!(store.meta("migrated_from").unwrap().as_deref(), Some("3"));
    assert_eq!(
        store.get(record_id).unwrap().body.note,
        "use re_probe first"
    );
    assert_eq!(store.injections_for_run("r1").unwrap().len(), 1);
    let games = store.games().unwrap();
    assert_eq!(games.len(), 2, "{games:?}");
    let demo = store.find_game("demo").unwrap().unwrap();
    let targets = store.game_targets(&demo.id).unwrap();
    assert_eq!(targets.len(), 3);
    assert!(
        targets
            .iter()
            .find(|t| t.target_hash == new_hash)
            .unwrap()
            .is_current
    );
    assert!(
        targets
            .iter()
            .find(|t| t.target_hash == "ee".repeat(32))
            .unwrap()
            .is_current
    );
    let facts = store.re_facts(&old_hash, None, None, 10).unwrap();
    assert!(facts[0].stale, "{facts:?}");
    // The executable targets linked; the markdown target did not.
    assert!(store.find_game("other").unwrap().is_some());
    assert!(store.find_game(&"dd".repeat(32)).unwrap().is_none());
}
