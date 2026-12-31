//! The cache of a shared snapshot, as it is stored in a DB file.

use makingrest_bindb::restmemory::{
    ArtifactContext, ArtifactEnvelope, ArtifactRole, Readiness, local_artifacts,
};
use makingrest_bindb::{BinaryDb, BinaryRow};
use serde_json::{Value, json};
use std::path::Path;

fn artifact(changes: Value) -> ArtifactEnvelope {
    let mut artifact = json!({
        "schema_version": 1,
        "game_slug": "example-game",
        "binary_sha256": "a".repeat(64),
        "module_name": "game.exe",
        "arch": "x64",
        "byte_size": 4096,
        "engine": "unreal",
        "artifact_role": "camera",
        "artifact_key": "camera/view_matrix",
        "artifact_value": {"offset": 4096},
        "evidence_digest": "c".repeat(64),
        "revision": 1,
        "supersedes": null,
        "readiness": "validated",
        "valid_from": null,
        "valid_until": null,
    });
    for (field, value) in changes.as_object().unwrap() {
        artifact[field] = value.clone();
    }
    if let Some(before) = artifact["revision"].as_u64().filter(|r| *r > 1) {
        artifact["supersedes"] = json!(before - 1);
    }
    ArtifactEnvelope::from_json(&artifact.to_string()).unwrap()
}

fn revision(number: u64, readiness: &str) -> ArtifactEnvelope {
    artifact(json!({"revision": number, "readiness": readiness}))
}

/// What is usable for the binary, which has no local facts.
fn usable(db: &BinaryDb) -> Vec<ArtifactEnvelope> {
    let binary: BinaryRow = serde_json::from_value(json!({
        "binary_id": "a".repeat(64), "path": "C:\\Games\\Game.exe", "size": 4096, "arch": "x64",
    }))
    .unwrap();
    let context = ArtifactContext {
        game_slug: "example-game",
        binary: &binary,
        evidence_digest: &"d".repeat(64),
        revision: 1,
        readiness: Readiness::ImplementedButLiveUnverified,
    };
    local_artifacts(db, &context, None).unwrap().artifacts
}

fn read_only(path: &Path) -> BinaryDb {
    BinaryDb::open_read_only(path).unwrap().unwrap()
}

#[test]
fn a_snapshot_is_there_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let mut db = BinaryDb::open(&path).unwrap();
    assert_eq!(db.load_shared_snapshot().unwrap(), (0, vec![]));
    // An artifact and an older retraction of one slot belong to one snapshot.
    let snapshot = [revision(3, "validated"), revision(2, "retracted")];
    db.replace_shared_snapshot(u64::MAX, &snapshot).unwrap();
    drop(db);

    for db in [read_only(&path), BinaryDb::open(&path).unwrap()] {
        let (sequence, mut envelopes) = db.load_shared_snapshot().unwrap();
        envelopes.sort_by_key(|a| std::cmp::Reverse(a.revision));
        assert_eq!((sequence, &envelopes[..]), (u64::MAX, &snapshot[..]));
        assert_eq!(usable(&db), snapshot[..1]);
    }
}

#[test]
fn a_cache_can_mix_artifact_versions() {
    let v2 = |changes: Value| {
        let mut all = json!({
            "schema_version": 2, "provenance": "static_tool", "learned_at": 1_700_000_000_123u64,
        });
        let changes = changes.as_object().unwrap().clone();
        all.as_object_mut().unwrap().extend(changes);
        artifact(all)
    };
    let list = json!({"artifact_role": "entity_list", "artifact_key": "entity_list/a"});
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    for (sequence, snapshot) in [
        (1, [revision(1, "validated"), v2(list.clone())]),
        (
            2,
            [v2(json!({"revision": 2, "supersedes": 1})), artifact(list)],
        ),
    ] {
        let mut db = BinaryDb::open(&path).unwrap();
        db.replace_shared_snapshot(sequence, &snapshot).unwrap();
        drop(db);
        let (found, mut envelopes) = read_only(&path).load_shared_snapshot().unwrap();
        envelopes.sort_by(|a, b| a.artifact_key.cmp(&b.artifact_key));
        assert_eq!((found, &envelopes[..]), (sequence, &snapshot[..]));
    }
}

#[test]
fn a_retraction_holds_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    for (sequence, snapshot, hits) in [
        (1, revision(1, "validated"), 1),
        (2, revision(2, "retracted"), 0),
        (3, revision(1, "validated"), 0),
        (4, revision(3, "validated"), 1),
    ] {
        let mut db = BinaryDb::open(&path).unwrap();
        db.replace_shared_snapshot(sequence, &[snapshot]).unwrap();
        drop(db);
        assert_eq!(usable(&read_only(&path)).len(), hits, "{sequence}");
    }
}

#[test]
fn a_rollback_replaces_newer_revisions_and_drops_the_rest() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let old = revision(1, "validated");
    let list = artifact(json!({"artifact_role": "entity_list", "artifact_key": "entity_list/a"}));
    db.replace_shared_snapshot(1, std::slice::from_ref(&old))
        .unwrap();
    db.replace_shared_snapshot(2, &[revision(2, "validated"), list])
        .unwrap();
    assert_eq!(usable(&db).len(), 2);
    db.replace_shared_snapshot(3, std::slice::from_ref(&old))
        .unwrap();
    assert_eq!(db.load_shared_snapshot().unwrap(), (3, vec![old.clone()]));
    assert_eq!(usable(&db), [old]);
}

#[test]
fn a_refused_snapshot_changes_nothing() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let cached = [revision(2, "validated")];
    db.replace_shared_snapshot(5, &cached).unwrap();

    let other = artifact(json!({"artifact_key": "camera/other"}));
    let mut malformed = other.clone();
    malformed.game_slug = "C:\\Users\\somebody".into();
    let mut no_predecessor = other.clone();
    no_predecessor.revision = 2;
    let invalid = "SharedSnapshotInvalid";
    let outdated = "SharedSnapshotOutdated";
    for (sequence, snapshot, code) in [
        (6, vec![other.clone(), malformed], invalid),
        (6, vec![other.clone(), no_predecessor], invalid),
        (6, vec![other.clone(), other.clone()], invalid),
        (
            6,
            vec![revision(1, "validated"), revision(2, "stale")],
            invalid,
        ),
        (0, vec![], invalid),
        (4, vec![other.clone()], outdated),
        (5, vec![other.clone()], outdated),
        (5, vec![], outdated),
    ] {
        let failure = db.replace_shared_snapshot(sequence, &snapshot).unwrap_err();
        assert_eq!(failure.code, code);
        assert!(!failure.to_string().contains("somebody"));
        assert_eq!(db.load_shared_snapshot().unwrap(), (5, cached.to_vec()));
    }
    // The same snapshot again is no error.
    db.replace_shared_snapshot(5, &cached).unwrap();
}

#[test]
fn a_write_that_fails_halfway_is_rolled_back() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let cached = revision(1, "validated");
    db.replace_shared_snapshot(1, std::slice::from_ref(&cached))
        .unwrap();
    db.conn()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON shared_artifacts
             WHEN NEW.artifact_key = 'camera/z' BEGIN SELECT RAISE(ABORT, 'full'); END",
        )
        .unwrap();
    let last = artifact(json!({"artifact_key": "camera/z"}));
    let failure = db.replace_shared_snapshot(2, &[revision(2, "retracted"), last]);
    assert_eq!(failure.unwrap_err().code, "DbError");
    assert_eq!(
        db.load_shared_snapshot().unwrap(),
        (1, vec![cached.clone()])
    );
    // The retraction before it is not known either.
    assert_eq!(usable(&db), [cached]);
}

#[test]
fn only_the_exact_binary_and_role_are_returned() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let camera = revision(2, "retracted");
    let list = artifact(json!({"artifact_role": "entity_list", "artifact_key": "entity_list/a"}));
    let other = artifact(json!({"binary_sha256": "b".repeat(64)}));
    db.replace_shared_snapshot(1, &[list.clone(), other.clone(), camera.clone()])
        .unwrap();
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let get = |binary: &str, role| db.shared_artifacts(binary, role).unwrap();
    assert_eq!(get(&a, None), [camera.clone(), list.clone()]);
    assert_eq!(get(&a, Some(ArtifactRole::Camera)), [camera]);
    assert_eq!(get(&a, Some(ArtifactRole::EntityList)), [list]);
    assert_eq!(get(&a, Some(ArtifactRole::Signature)), []);
    assert_eq!(get(&b, None), [other]);
    assert_eq!(get(&"c".repeat(64), None), []);
    for bad in ["", "A", &"A".repeat(64)] {
        assert!(db.shared_artifacts(bad, None).is_err());
    }
}

#[test]
fn a_damaged_cache_is_an_error_until_its_snapshot_is_stored_again() {
    let snapshot = [revision(1, "validated")];
    for damage in [
        "UPDATE shared_artifacts SET envelope = '{\"private-text\": 1}'",
        "UPDATE shared_artifacts SET envelope = replace(envelope, 'validated', 'retracted')",
        "UPDATE shared_artifacts SET envelope = replace(envelope, 'example-game', 'other')",
    ] {
        let mut db = BinaryDb::open_in_memory().unwrap();
        db.replace_shared_snapshot(1, &snapshot).unwrap();
        db.conn().execute_batch(damage).unwrap();
        for failure in [
            db.load_shared_snapshot().unwrap_err(),
            db.shared_artifacts(&"a".repeat(64), None).unwrap_err(),
        ] {
            assert_eq!(failure.code, "SharedCacheCorrupt");
            assert!(!failure.to_string().contains("private"));
        }
        db.replace_shared_snapshot(1, &snapshot).unwrap();
        assert_eq!(db.load_shared_snapshot().unwrap().1, snapshot);
    }
}

#[test]
fn reading_only_never_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    assert!(BinaryDb::open_read_only(&path).unwrap().is_none());
    assert!(!path.exists());

    // A DB of a build from before there was a cache.
    let db = BinaryDb::open(&path).unwrap();
    db.conn()
        .execute_batch("DROP TABLE shared_artifacts; DROP TABLE shared_retractions")
        .unwrap();
    drop(db);
    let files = || {
        let entries = std::fs::read_dir(dir.path()).unwrap();
        let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        (names, std::fs::read(&path).unwrap())
    };
    let before = files();
    let mut db = read_only(&path);
    assert_eq!(db.load_shared_snapshot().unwrap(), (0, vec![]));
    assert_eq!(db.shared_artifacts(&"a".repeat(64), None).unwrap(), []);
    assert_eq!(usable(&db), []);
    let snapshot = [revision(1, "validated")];
    assert!(db.replace_shared_snapshot(1, &snapshot).is_err());
    drop(db);
    assert_eq!(files(), before);

    // Opening it for writing adds the cache, and then it is only read again.
    let mut db = BinaryDb::open(&path).unwrap();
    db.replace_shared_snapshot(1, &snapshot).unwrap();
    drop(db);
    let before = files();
    let mut db = read_only(&path);
    assert_eq!(usable(&db), snapshot);
    assert!(db.replace_shared_snapshot(2, &[]).is_err());
    drop(db);
    assert_eq!(files(), before);
}
