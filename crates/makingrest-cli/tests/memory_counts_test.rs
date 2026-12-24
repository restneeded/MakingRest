//! The game numbers of `makingrest memory stats`. They come from the same reader as the
//! app's Memory overview and review, whose tests expect the same counts for the same games.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::{BinaryRow, FactWrite};
use makingrest_memory::{NewFact, ReFactKind, ReStatus, ReTarget, SqliteStore, TargetMemory};
use makingrest_wbcore::source::{Provenance, Source};
use makingrest_wbcore::{Confidence, FactStatus};
use serde_json::json;
use std::path::Path;
use std::process::Command;

const LAUNCHER: &str = "e0";
const CLIENT_OLD: &str = "c0";
const CLIENT: &str = "c1";
const ASSEMBLY: &str = "a1";
const OTHER_CLIENT: &str = "b1";

fn open(state: &Path) -> SqliteStore {
    SqliteStore::open(state.join("memory.db")).unwrap()
}

fn probe(store: &SqliteStore, byte: &str, path: &str) -> String {
    let target = ReTarget {
        hash: byte.repeat(32),
        path: path.into(),
        kind: "pe".into(),
        arch: Some("x86_64".into()),
        size: 10,
    };
    let link = store.re_upsert_target_linked(&target, None).unwrap();
    link.game_id.unwrap()
}

fn note(store: &SqliteStore, byte: &str, key: &str, value: &str, status: ReStatus) -> i64 {
    store
        .re_note_fact(&NewFact {
            target_hash: &byte.repeat(32),
            kind: ReFactKind::Offset,
            key,
            value,
            status,
            evidence_id: Some("ev_1"),
            run_id: None,
        })
        .unwrap()
        .0
}

/// Records an inferred offset in `binary.db`, as the workbench does.
fn note_in_binary_db(state: &Path, byte: &str, path: &str, key: &str, value: &str) {
    let mut db = BinaryDb::open(&state.join("binary.db")).unwrap();
    db.upsert_binary(&BinaryRow {
        binary_id: byte.repeat(32),
        path: path.into(),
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
        binary_id: byte.repeat(32),
        kind: "offset".into(),
        key: key.into(),
        value: json!(value),
        status: FactStatus::Inferred,
        confidence: Confidence::Low,
        source: Source::new("makingrest-wb", "1.0.0", Provenance::RuntimeRead),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
}

/// The games of the app's memory view tests: one with a launcher, a patched `client.dll`,
/// and a `GameAssembly.dll`, and another with a `client.dll` of its own. Returns their ids.
fn seed_modules(state: &Path) -> (String, String) {
    let client = "C:\\Games\\Demo\\client.dll";
    let assembly = "C:\\Games\\Demo\\GameAssembly.dll";
    let store = open(state);
    let game = probe(&store, LAUNCHER, "C:\\Games\\Demo\\demo.exe");
    for (byte, path) in [(CLIENT_OLD, client), (CLIENT, client), (ASSEMBLY, assembly)] {
        assert_eq!(probe(&store, byte, path), game);
    }
    let other = probe(&store, OTHER_CLIENT, "C:\\Games\\Other\\client.dll");
    assert_ne!(other, game);
    use ReStatus::{Confirmed, Observed, Refuted};
    for (byte, key, value, status) in [
        (CLIENT_OLD, "Player.health", "+0xc0fa01", Confirmed),
        (LAUNCHER, "Launcher.check", "+0xe0fa02", Confirmed),
        (CLIENT, "Player.health", "+0xc1fa03", Observed),
        (CLIENT, "Player.ammo", "+0xc1fa04", Confirmed),
        (CLIENT, "Player.ammo", "+0xc1fa04", Refuted),
        (ASSEMBLY, "Health.max", "+0xa1fa05", Confirmed),
        (ASSEMBLY, "Health.regen", "+0xa1fa06", Observed),
        (OTHER_CLIENT, "Player.health", "+0xb1fa08", Confirmed),
    ] {
        note(&store, byte, key, value, status);
    }
    let stale = note(&store, ASSEMBLY, "Health.decay", "+0xa1fa07", Observed);
    store.re_set_fact_state(stale, "stale").unwrap();
    // Two conflicts, one with a confirmed fact, and a fact only the workbench knows.
    for (byte, path, key, value) in [
        (ASSEMBLY, assembly, "Health.max", "+0xa1fa09"),
        (ASSEMBLY, assembly, "Health.shield", "+0xa1fa0a"),
        (CLIENT, client, "Player.health", "+0xc1fa0b"),
    ] {
        note_in_binary_db(state, byte, path, key, value);
    }
    (game, other)
}

fn stats(state: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_makingrest"))
        .args(["memory", "stats", "--state-dir"])
        .arg(state)
        .env("MAKINGREST_KEY_STORE", "none")
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME")
        .output()
        .expect("the makingrest binary runs");
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{errors}");
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Checks the printed counts, and that they are what the shared reader says: current
/// targets, their facts, the confirmed ones, stale facts, and facts to confirm.
fn assert_counts(state: &Path, expected: [usize; 5]) {
    let [targets, facts, confirmed, stale, to_confirm] = expected;
    let text = stats(state);
    let games = format!(
        "games: 2 profiles, {targets} current targets, {facts} current-target facts ({confirmed} confirmed), {stale} old-version facts,"
    );
    assert!(text.contains(&games), "expected {games}\n{text}");
    let review = format!("facts to confirm: {to_confirm}\n");
    assert!(text.contains(&review), "expected {review}\n{text}");

    let store = open(state);
    let memory = TargetMemory::new(&store, Some(&state.join("binary.db")));
    let current = memory.current_facts().unwrap();
    let read = [
        current.targets,
        current.facts.len(),
        current.confirmed(),
        current.stale,
        current.to_confirm().total,
    ];
    assert_eq!(read, expected);
}

#[test]
fn stats_count_every_current_module_once() {
    let state = tempfile::tempdir().unwrap();
    let state = state.path();
    let (_, other) = seed_modules(state);
    assert_counts(state, [4, 6, 3, 2, 3]);

    // The other game ships the same launcher.
    open(state)
        .game_assign_target(&LAUNCHER.repeat(32), &other, None)
        .unwrap();
    assert_counts(state, [4, 6, 3, 2, 3]);

    // A stale confirmed fact moves from the confirmed to the stale ones, once.
    let store = open(state);
    let launcher = store.re_facts(&LAUNCHER.repeat(32), None, None, 10);
    store
        .re_set_fact_state(launcher.unwrap()[0].id, "stale")
        .unwrap();
    assert_counts(state, [4, 5, 2, 3, 3]);

    // A patch to one module takes its facts out and leaves the other modules alone.
    probe(&store, "c2", "C:\\Games\\Demo\\client.dll");
    assert_counts(state, [4, 4, 2, 4, 2]);
}

#[test]
fn stats_say_when_the_review_list_is_cut() {
    let state = tempfile::tempdir().unwrap();
    let state = state.path();
    let store = open(state);
    probe(&store, LAUNCHER, "C:\\Games\\Demo\\demo.exe");
    probe(&store, CLIENT, "C:\\Games\\Demo\\client.dll");
    let mut last = 0;
    for i in 0..45 {
        let byte = if i % 2 == 0 { LAUNCHER } else { CLIENT };
        let (key, value) = (format!("Field.f{i:02}"), format!("+0x{i:x}"));
        last = note(&store, byte, &key, &value, ReStatus::Observed);
    }
    let text = stats(state);
    assert!(
        text.contains("facts to confirm: 45. Review list limited: 40 of 45 shown, 5 remaining.\n"),
        "{text}"
    );
    // The cut is in the list only.
    assert!(
        text.contains("2 current targets, 45 current-target facts (0 confirmed)"),
        "{text}"
    );

    store.re_set_fact_state(last, "confirm").unwrap();
    let text = stats(state);
    assert!(text.contains("40 of 44 shown, 4 remaining."), "{text}");
    assert!(
        text.contains("45 current-target facts (1 confirmed)"),
        "{text}"
    );
}
