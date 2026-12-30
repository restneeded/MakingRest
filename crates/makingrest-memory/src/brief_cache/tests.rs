use super::*;
use crate::{
    CrashSignature, FixStatus, GamePatch, NewCrash, NewFact, ReFactKind, ReStatus, ReTarget,
    RecordId, RecordKind, Scope, SqliteStore, TargetMemory, Topic,
};
use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::{BinaryRow, FactWrite};
use makingrest_bindb::restmemory::ArtifactEnvelope;
use makingrest_bindb::survival::carry_from_signatures;
use makingrest_wbcore::source::{Provenance, Source};
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const EXE: &str = "a1";
const DLL: &str = "a2";
const BUDGET: usize = 700;
/// Reading the token of each database is all a hit costs.
const HIT: usize = 2;

type Statements = Arc<Mutex<Vec<String>>>;

fn hash(byte: &str) -> String {
    byte.repeat(32)
}

fn trace(conn: &mut Connection, seen: &Statements) {
    let seen = seen.clone();
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |event: TraceEvent<'_>| {
            // Trigger subprograms are reported as comments.
            if let TraceEvent::Stmt(stmt, text) = event
                && !text.starts_with("--")
            {
                seen.lock().unwrap().push(stmt.sql().into_owned());
            }
        }),
    )
    .unwrap();
}

/// A brief and the statements it ran.
struct Asked {
    brief: GameBrief,
    statements: Vec<String>,
}

#[derive(Clone, Copy)]
struct Ask<'a> {
    target: Option<&'a str>,
    goal: Option<&'a str>,
    mode: Option<&'a str>,
    budget: usize,
}

const PLAIN: Ask<'static> = Ask {
    target: None,
    goal: None,
    mode: None,
    budget: BUDGET,
};

/// Both databases on disk, and a cache of its own.
struct Rig {
    dir: TempDir,
    cache: BriefCache,
    game: String,
    fact: i64,
    db_fact: i64,
    note: RecordId,
}

impl Rig {
    fn new() -> Self {
        let mut rig = Self {
            dir: TempDir::new().unwrap(),
            cache: BriefCache::new(),
            game: String::new(),
            fact: 0,
            db_fact: 0,
            note: RecordId(0),
        };
        let mut store = rig.store();
        rig.game = probe(&store, EXE, "D:\\Games\\Alpha\\Alpha.exe");
        assert_eq!(probe(&store, DLL, "D:\\Games\\Alpha\\client.dll"), rig.game);
        for i in 0..20 {
            note_fact(&store, EXE, &format!("Field.f{i}"), "+0x10");
        }
        rig.fact = note_fact(&store, DLL, "Player.health", "+0xa2");
        rig.note = store
            .add_note(
                RecordKind::Lesson,
                Scope::Game(rig.game.clone()),
                "attaching to Alpha",
                "wait for the main menu before the first read",
                None,
            )
            .unwrap();
        crash(&store, 0x1234);

        let mut db = rig.db();
        db.upsert_binary(&binary_row()).unwrap();

        rig.db_fact = db
            .record_fact(&db_fact("Entity.origin", "+0xb1"))
            .unwrap()
            .id;
        rig
    }

    fn memory_path(&self) -> PathBuf {
        self.dir.path().join("memory.db")
    }

    fn binary_path(&self) -> PathBuf {
        self.dir.path().join("binary.db")
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(self.memory_path()).unwrap()
    }

    fn db(&self) -> BinaryDb {
        BinaryDb::open(&self.binary_path()).unwrap()
    }

    /// Asks over new connections, as every caller does.
    fn ask_in(&self, cache: &BriefCache, ask: Ask<'_>) -> Asked {
        let seen = Statements::default();
        let mut store = self.store();
        trace(&mut store.conn, &seen);
        let mut db = self.db();
        trace(db.conn_mut(), &seen);
        let brief = TargetMemory::with_db(&store, db)
            .game_brief_from(
                cache, &self.game, ask.target, ask.goal, ask.mode, ask.budget,
            )
            .unwrap();
        let statements = seen.lock().unwrap().clone();
        Asked { brief, statements }
    }

    fn ask(&self, ask: Ask<'_>) -> Asked {
        self.ask_in(&self.cache, ask)
    }

    /// The brief a caller without a cache would get.
    fn fresh(&self) -> GameBrief {
        self.ask_in(&BriefCache::new(), PLAIN).brief
    }

    /// Fills the cache and checks that it answers.
    fn warm(&self) -> GameBrief {
        self.ask(PLAIN);
        let hit = self.ask(PLAIN);
        assert_eq!(hit.statements.len(), HIT, "{:#?}", hit.statements);
        hit.brief
    }

    /// Checks that `change` is seen by the next brief, and returns the briefs around it.
    fn changes(&mut self, what: &str, change: impl FnOnce(&mut Rig)) -> (GameBrief, GameBrief) {
        let before = self.warm();
        change(self);
        let asked = self.ask(PLAIN);
        assert!(asked.statements.len() > HIT, "{what} left the old brief");
        assert_eq!(asked.brief, self.fresh(), "{what}");
        (before, asked.brief)
    }

    /// Like `changes`, for a change the text shows.
    fn shows(&mut self, what: &str, change: impl FnOnce(&mut Rig)) {
        let (before, after) = self.changes(what, change);
        assert_ne!(before.text, after.text, "{what}");
    }
}

fn probe(store: &SqliteStore, byte: &str, path: &str) -> String {
    let target = ReTarget {
        hash: hash(byte),
        path: path.into(),
        kind: "pe".into(),
        arch: Some("x86_64".into()),
        size: 10,
    };
    let link = store.re_upsert_target_linked(&target, None).unwrap();
    link.game_id.unwrap()
}

fn note_fact(store: &SqliteStore, byte: &str, key: &str, value: &str) -> i64 {
    let fact = NewFact {
        target_hash: &hash(byte),
        kind: ReFactKind::Offset,
        key,
        value,
        status: ReStatus::Confirmed,
        evidence_id: Some("ev_1"),
        run_id: None,
    };
    store.re_note_fact(&fact).unwrap().0
}

fn crash(store: &SqliteStore, rva: u64) -> String {
    let signature = CrashSignature {
        module: "client.dll".into(),
        rva,
        exception_code: 0xc000_0005,
    };
    store
        .re_record_crash(&NewCrash {
            signature: &signature,
            exception_name: "ACCESS_VIOLATION",
            target_hash: Some(&hash(DLL)),
            dump_path: None,
            run_id: None,
        })
        .unwrap();
    signature.key()
}

fn binary_row() -> BinaryRow {
    BinaryRow {
        binary_id: hash(DLL),
        path: "D:\\Games\\Alpha\\client.dll".into(),
        size: 10,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 1,
        updated_at: 1,
    }
}

fn db_fact(key: &str, value: &str) -> FactWrite {
    FactWrite {
        binary_id: hash(DLL),
        kind: "offset".into(),
        key: key.into(),
        value: serde_json::json!(value),
        status: makingrest_wbcore::FactStatus::Confirmed,
        confidence: makingrest_wbcore::Confidence::High,
        source: source(),
        evidence: None,
        carried_from: None,
    }
}

fn source() -> Source {
    Source::new("makingrest-wb", "2.0.0", Provenance::RuntimeRead)
}

#[test]
fn a_repeated_brief_is_the_same_and_only_reads_the_tokens() {
    let rig = Rig::new();
    let first = rig.ask(PLAIN);
    // The first one also creates the triggers. A cold cache shows what rendering costs.
    let render = rig.ask_in(&BriefCache::new(), PLAIN);
    assert_eq!(first.brief, render.brief);
    for _ in 0..5 {
        let again = rig.ask(PLAIN);
        assert_eq!(again.brief, first.brief);
        assert_eq!(again.statements.len(), HIT, "{:#?}", again.statements);
    }
    println!(
        "statements: {} first, {} rendering, {HIT} cached",
        first.statements.len(),
        render.statements.len()
    );
    assert!(render.statements.len() > 5 * HIT);
}

#[test]
fn the_public_brief_uses_the_shared_cache() {
    let rig = Rig::new();
    let seen = Statements::default();
    let mut counts = Vec::new();
    for _ in 0..2 {
        let mut store = rig.store();
        trace(&mut store.conn, &seen);
        TargetMemory::new(&store, Some(&rig.binary_path()))
            .game_brief(&rig.game, None, None, None, BUDGET)
            .unwrap();
        counts.push(std::mem::take(&mut *seen.lock().unwrap()).len());
    }
    assert!(counts[0] > 1);
    assert_eq!(counts[1], 1, "only the token of memory.db");
}

#[test]
fn each_request_has_its_own_brief() {
    let rig = Rig::new();
    let (exe, dll) = (hash(EXE), hash(DLL));
    let asks = [
        PLAIN,
        Ask {
            budget: 60,
            ..PLAIN
        },
        Ask { budget: 0, ..PLAIN },
        Ask {
            target: Some(&exe),
            ..PLAIN
        },
        Ask {
            target: Some(&dll),
            ..PLAIN
        },
        Ask {
            goal: Some("show the player health"),
            ..PLAIN
        },
        Ask {
            mode: Some("external"),
            ..PLAIN
        },
    ];
    let first: Vec<Asked> = asks.iter().map(|ask| rig.ask(*ask)).collect();
    for (ask, first) in asks.iter().zip(&first) {
        assert!(first.statements.len() > HIT, "not answered by another");
        assert_eq!(first.brief, rig.ask_in(&BriefCache::new(), *ask).brief);
        assert!(first.brief.tokens <= ask.budget);
        let again = rig.ask(*ask);
        assert_eq!(again.statements.len(), HIT);
        assert_eq!(again.brief, first.brief);
    }
    assert!(first[1].brief.facts_omitted > first[0].brief.facts_omitted);
}

#[test]
fn every_change_to_target_facts_and_crashes_is_seen() {
    let mut rig = Rig::new();
    rig.shows("a new fact", |r| {
        note_fact(&r.store(), DLL, "Player.ammo", "+0xc3");
    });
    rig.shows("a conflict", |r| {
        let fact = NewFact {
            target_hash: &hash(DLL),
            kind: ReFactKind::Offset,
            key: "Player.health",
            value: "+0xa9",
            status: ReStatus::Confirmed,
            evidence_id: Some("ev_2"),
            run_id: None,
        };
        r.store().re_note_fact(&fact).unwrap();
    });
    rig.shows("a conflict settled in the revisions alone", |r| {
        let settled = r.store().conn.execute(
            "UPDATE re_fact_revisions SET settles = 1 WHERE fact_id = ?1",
            params![r.fact],
        );
        assert!(settled.unwrap() > 0);
    });
    rig.shows("a stale mark", |r| {
        assert!(r.store().re_set_fact_state(r.fact, "stale").unwrap());
    });
    rig.shows("a confirmation", |r| {
        assert!(r.store().re_set_fact_state(r.fact, "confirm").unwrap());
    });
    rig.shows("a refutation", |r| {
        assert!(r.store().re_set_fact_state(r.fact, "refute").unwrap());
    });
    rig.shows("a stale target", |r| {
        let marked = r.store().re_mark_target_facts_stale(&hash(DLL), "patched");
        assert!(marked.unwrap() > 0);
    });
    rig.shows("a new crash", |r| {
        crash(&r.store(), 0x9999);
    });
    rig.shows("a repeated crash", |r| {
        crash(&r.store(), 0x9999);
    });
    rig.shows("a diagnosis", |r| {
        let store = r.store();
        let key = crash(&store, 0x1234);
        let cause = Some("a null entity");
        let dll = hash(DLL);
        assert!(
            store
                .re_set_crash_diagnosis(&key, Some(&dll), cause, FixStatus::Diagnosed)
                .unwrap()
        );
    });
}

#[test]
fn every_change_to_games_and_targets_is_seen() {
    let mut rig = Rig::new();
    rig.shows("an edited game", |r| {
        let patch = GamePatch {
            name: Some("Alpha Two".into()),
            engine: Some("Source 2".into()),
            ..Default::default()
        };
        r.store().game_update(&r.game, &patch).unwrap();
    });
    rig.shows("a patched build", |r| {
        let game = probe(&r.store(), "a3", "D:\\Games\\Alpha\\client.dll");
        assert_eq!(game, r.game);
    });
    rig.shows("an assigned target", |r| {
        let mut store = r.store();
        probe(&store, "c1", "D:\\Games\\Gamma\\engine.dll");
        note_fact(&store, "c1", "Engine.tick", "+0xd4");
        store
            .game_assign_target(&hash("c1"), &r.game, None)
            .unwrap();
    });
    rig.shows("a merged game", |r| {
        let mut store = r.store();
        let other = probe(&store, "b1", "D:\\Games\\Beta\\Beta.exe");
        assert_ne!(other, r.game);
        note_fact(&store, "b1", "Beta.flag", "+0xe5");
        store.game_merge(&r.game, &other).unwrap();
    });
}

#[test]
fn every_change_to_notes_is_seen() {
    let mut rig = Rig::new();
    let scope = Scope::Game(rig.game.clone());
    rig.shows("a new note", |r| {
        r.store()
            .add_note(
                RecordKind::Mistake,
                scope.clone(),
                "scanning Alpha",
                "the first match is a decoy, use the second",
                None,
            )
            .unwrap();
    });
    rig.shows("a note linked to the game", |r| {
        let mut store = r.store();
        let id = store
            .add_note(
                RecordKind::Lesson,
                Scope::Global,
                "building overlays",
                "present hooks need the swap chain of the main window",
                Some(Topic::ALL[0]),
            )
            .unwrap();
        store.link_record_game(id, Some(&r.game), None).unwrap();
    });
    rig.shows("an edited note", |r| {
        r.store()
            .edit_record(r.note, "attaching to Alpha", "wait for the lobby instead")
            .unwrap();
    });
    rig.changes("a pinned note", |r| {
        r.store().set_pinned(r.note, true).unwrap();
    });
    rig.shows("a note that helped", |r| {
        r.store().note_feedback(r.note, true, true).unwrap();
    });
    let mut exported = String::new();
    rig.shows("a deleted note", |r| {
        let mut store = r.store();
        exported = store.export(None, "test").unwrap();
        store.delete(r.note).unwrap();
    });
    rig.shows("a restored note", |r| {
        r.store().restore(r.note).unwrap();
    });
    rig.shows("a purged note", |r| {
        r.store().purge(r.note).unwrap();
    });
    rig.shows("an import", |r| {
        let text = exported.replace("the lobby instead", "the intro video to end");
        let report = r.store().import(&text, None).unwrap();
        assert_eq!(report.added.len(), 1, "{report:?}");
    });
}

#[test]
fn every_change_to_the_binary_db_is_seen() {
    let mut rig = Rig::new();
    rig.shows("a new fact", |r| {
        r.db()
            .record_fact(&db_fact("Entity.team", "+0xb2"))
            .unwrap();
    });
    rig.shows("a new revision", |r| {
        let written = r.db().record_fact(&db_fact("Entity.origin", "+0xb3"));
        r.db_fact = written.unwrap().id;
    });
    for op in ["stale", "confirm", "refute"] {
        rig.shows(op, |r| r.db().update_fact_status(r.db_fact, op).unwrap());
    }
    rig.shows("a stale mark", |r| {
        let mut db = r.db();
        let fact = db.record_fact(&db_fact("Entity.team", "+0xb4")).unwrap();
        db.mark_stale(fact.id, "patched").unwrap();
    });
    rig.shows("an import", |r| {
        let mut other = BinaryDb::open_in_memory().unwrap();
        other.upsert_binary(&binary_row()).unwrap();
        other
            .record_fact(&db_fact("Entity.flags", "+0xb5"))
            .unwrap();
        r.db().import_jsonl(&other.export_jsonl().unwrap()).unwrap();
    });
    rig.shows("carried signatures", |r| {
        let mut db = r.db();
        let mut write = db_fact("sig.view_matrix", "");
        write.kind = "signature".into();
        write.value = serde_json::json!({"bytes": "488b05", "mask": "ffffff", "anchor_rva": 16});
        db.record_fact(&write).unwrap();
        r.warm();
        let report = carry_from_signatures(
            db.conn_mut(),
            &hash(DLL),
            &hash(EXE),
            |_, _| vec![32],
            &source(),
        )
        .unwrap();
        assert_eq!(report.carried.len(), 1);
    });
    for (sequence, readiness) in [(1, "validated"), (2, "retracted")] {
        rig.shows(&format!("a {readiness} shared artifact"), |r| {
            let artifact = serde_json::json!({
                "schema_version": 1, "game_slug": "alpha", "binary_sha256": hash(DLL),
                "module_name": "client.dll", "arch": "x64", "byte_size": 10,
                "engine": "unknown", "artifact_role": "camera",
                "artifact_key": "camera/view_matrix", "artifact_value": {"offset": 4096},
                "evidence_digest": hash("c1"), "revision": sequence,
                "supersedes": (sequence > 1).then_some(sequence - 1), "readiness": readiness,
                "valid_from": null, "valid_until": null,
            });
            let artifact = ArtifactEnvelope::from_json(&artifact.to_string()).unwrap();
            r.db()
                .replace_shared_snapshot(sequence, &[artifact])
                .unwrap();
        });
    }
    rig.shows("a deleted binary", |r| {
        r.db().delete_binary(&hash(DLL)).unwrap();
    });
}

#[test]
fn what_the_brief_does_not_show_keeps_it() {
    let rig = Rig::new();
    let before = rig.warm();
    let mut store = rig.store();
    store
        .log_injection("run", 1, crate::InjectionPhase::ALL[0], &[(rig.note, 12)])
        .unwrap();
    store.note_feedback(rig.note, true, false).unwrap();
    store.note_feedback(rig.note, false, false).unwrap();
    store.touch(rig.note).unwrap();
    let asked = rig.ask(PLAIN);
    assert_eq!(asked.statements.len(), HIT);
    assert_eq!(asked.brief, before);
    assert_eq!(asked.brief, rig.fresh());
}

#[test]
fn a_reopened_database_is_never_answered_with_an_old_brief() {
    let mut rig = Rig::new();
    let old = rig.warm();
    let copy = rig.dir.path().join("old.db");
    std::fs::copy(rig.memory_path(), &copy).unwrap();
    rig.shows("a write before the reopen", |r| {
        note_fact(&r.store(), DLL, "Player.ammo", "+0xc3");
    });
    let new = rig.warm();
    let newer = rig.dir.path().join("new.db");
    std::fs::copy(rig.memory_path(), &newer).unwrap();

    // An older copy put back at the same path has its own token.
    std::fs::copy(&copy, rig.memory_path()).unwrap();
    assert_eq!(rig.ask(PLAIN).brief, old);
    // The same number of writes as before, but another value.
    note_fact(&rig.store(), DLL, "Player.ammo", "+0xc4");
    let other = rig.ask(PLAIN);
    assert!(other.statements.len() > HIT);
    assert!(other.brief.text.contains("+0xc4"));
    assert!(!other.brief.text.contains("+0xc3"));

    std::fs::copy(&newer, rig.memory_path()).unwrap();
    assert_eq!(rig.ask(PLAIN).brief, new);

    // Without binary.db its facts are gone, though memory.db is the same.
    let store = rig.store();
    let missing = rig.dir.path().join("missing.db");
    let brief = TargetMemory::new(&store, Some(&missing))
        .game_brief_from(&rig.cache, &rig.game, None, None, None, BUDGET)
        .unwrap();
    assert!(new.text.contains("+0xb1"));
    assert!(!brief.text.contains("+0xb1"));
}

#[test]
fn a_rolled_back_write_keeps_the_brief_and_an_open_one_is_not_cached() {
    let rig = Rig::new();
    let before = rig.warm();
    // Opening a store waits for the writer, so the other one is opened first.
    let (store, reader) = (rig.store(), rig.store());
    let brief = |store: &SqliteStore| {
        TargetMemory::with_db(store, rig.db())
            .game_brief_from(&rig.cache, &rig.game, None, None, None, BUDGET)
            .unwrap()
    };
    store.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    store
        .conn
        .execute(
            "UPDATE re_facts SET value = '+0xdead' WHERE id = ?1",
            params![rig.fact],
        )
        .unwrap();
    assert!(brief(&store).text.contains("+0xdead"), "its own write");
    assert_eq!(brief(&reader), before, "not seen by others");
    store.conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(brief(&store), before);
    assert_eq!(rig.ask(PLAIN).statements.len(), HIT);
}

#[test]
fn a_lost_trigger_is_put_back_and_the_brief_rendered_again() {
    let mut rig = Rig::new();
    rig.shows("a write without its trigger", |r| {
        let store = r.store();
        store
            .conn
            .execute_batch("DROP TRIGGER brief_gen_v1_re_facts_INSERT; DROP TRIGGER brief_gen_v1_re_fact_revisions_INSERT")
            .unwrap();
        note_fact(&store, DLL, "Player.ammo", "+0xc3");
    });
    rig.shows("a write after it was put back", |r| {
        note_fact(&r.store(), DLL, "Player.armor", "+0xc4");
    });
}

#[test]
fn a_busy_or_read_only_database_is_rendered_without_the_cache() {
    let rig = Rig::new();
    let wait = |conn: &Connection| -> i64 {
        conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap()
    };
    let (writer, store) = (rig.store(), rig.store());
    let usual = wait(&store.conn);
    let memory = TargetMemory::with_db(&store, rig.db());
    let brief = || {
        memory
            .game_brief_from(&rig.cache, &rig.game, None, None, None, BUDGET)
            .unwrap()
    };
    writer.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let busy = brief();
    writer.conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(wait(&store.conn), usual, "the timeout is put back");
    store.conn.execute_batch("PRAGMA query_only = 1").unwrap();
    assert_eq!(brief(), busy);
    assert!(rig.cache.0.lock().unwrap().is_empty());
    store.conn.execute_batch("PRAGMA query_only = 0").unwrap();
    assert_eq!(brief(), busy);
    assert_eq!(rig.cache.0.lock().unwrap().len(), 1);
}

#[test]
fn an_unknown_game_stays_an_error() {
    let rig = Rig::new();
    let store = rig.store();
    let memory = TargetMemory::with_db(&store, rig.db());
    for _ in 0..2 {
        let asked = memory.game_brief_from(&rig.cache, "nope", None, None, None, BUDGET);
        assert!(asked.is_err());
    }
}

/// A table added to the brief must be watched, or its writes would go unseen.
#[test]
fn every_table_the_brief_reads_is_watched() {
    let rig = Rig::new();
    rig.warm();
    let asked = rig.ask_in(&BriefCache::new(), PLAIN);
    let mut known: BTreeSet<&str> = MEMORY_TABLES
        .iter()
        .chain(BINARY_TABLES)
        .map(|watched| watched.table)
        .collect();
    known.extend(["brief_generation", "sqlite_master", "evidence", "links"]);
    let mut read = BTreeSet::new();
    for sql in &asked.statements {
        let words: Vec<&str> = sql
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '(')
            .filter(|word| !word.is_empty())
            .collect();
        for pair in words.windows(2) {
            let after = pair[0].trim_start_matches('(');
            if (after.eq_ignore_ascii_case("from") || after.eq_ignore_ascii_case("join"))
                && !pair[1].starts_with('(')
            {
                read.insert(pair[1].to_string());
            }
        }
    }
    for table in ["games", "re_facts", "re_crashes", "records", "facts"] {
        assert!(read.contains(table), "{read:?}");
    }
    let unknown: Vec<&String> = read
        .iter()
        .filter(|table| !known.contains(table.as_str()))
        .collect();
    assert!(unknown.is_empty(), "{unknown:?}");
}

/// A new column of `records` must be put on one side or the other.
#[test]
fn every_record_column_is_watched_or_left_out_on_purpose() {
    let store = SqliteStore::in_memory().unwrap();
    let mut stmt = store
        .conn
        .prepare("SELECT name FROM pragma_table_info('records')")
        .unwrap();
    let columns: BTreeSet<String> = stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let decided: BTreeSet<String> = RECORD_COLUMNS
        .iter()
        .chain(&["shown", "misled", "last_used_at"])
        .map(|name| name.to_string())
        .collect();
    assert_eq!(columns, decided);
}

#[test]
fn old_and_surplus_briefs_are_dropped() {
    let cache = BriefCache::new();
    let start = Instant::now();
    let key = |budget| BriefKey {
        memory: [1; 16],
        binary: None,
        game_id: "g".into(),
        target_hash: None,
        goal: None,
        mode: None,
        budget,
    };
    for budget in 0..CAPACITY {
        cache.put(key(budget), GameBrief::default(), start);
    }
    // Used, so the next one in line goes instead.
    assert!(cache.get(&key(0), start).is_some());
    cache.put(key(CAPACITY), GameBrief::default(), start);
    assert!(cache.get(&key(0), start).is_some());
    assert!(cache.get(&key(1), start).is_none());
    assert!(
        cache
            .get(&key(2), start + TTL - Duration::from_secs(1))
            .is_some()
    );
    assert!(
        cache.get(&key(2), start + TTL).is_none(),
        "use does not extend it"
    );
}
