//! What the game brief and `memory_search` find when a game has several modules.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::{BinaryRow, FactWrite};
use makingrest_memory::{
    CrashSignature, GAME_BRIEF_TOKENS, GameBrief, ManualClock, NewCrash, NewFact, ReFactKind,
    ReStatus, ReTarget, SqliteStore, TargetMemory,
};
use makingrest_wbcore::source::{Provenance, Source as WbSource};
use makingrest_wbcore::{Confidence as WbConfidence, FactStatus};
use std::sync::Arc;

const LAUNCHER: &str = "a0";
const CLIENT_OLD: &str = "a1";
const CLIENT: &str = "a2";
const OTHER_GAME: &str = "b1";

fn hash(byte: &str) -> String {
    byte.repeat(32)
}

struct Fixture {
    store: SqliteStore,
    clock: Arc<ManualClock>,
    game: String,
}

impl Fixture {
    /// A game with a launcher and a patched `client.dll`, and another game that has a
    /// `client.dll` too.
    fn new() -> Self {
        let clock = Arc::new(ManualClock::new(1_000));
        let store = SqliteStore::in_memory().unwrap().with_clock(clock.clone());
        let mut fixture = Self {
            store,
            clock,
            game: String::new(),
        };
        fixture.probe(OTHER_GAME, "D:\\Games\\Beta\\client.dll");
        fixture.game = fixture.probe(LAUNCHER, "D:\\Games\\Alpha\\Alpha.exe");
        for build in [CLIENT_OLD, CLIENT] {
            assert_eq!(
                fixture.probe(build, "D:\\Games\\Alpha\\client.dll"),
                fixture.game
            );
        }
        fixture
    }

    fn probe(&self, byte: &str, path: &str) -> String {
        self.clock.advance(1);
        let target = ReTarget {
            hash: hash(byte),
            path: path.into(),
            kind: "pe".into(),
            arch: Some("x86_64".into()),
            size: 10,
        };
        let link = self.store.re_upsert_target_linked(&target, None).unwrap();
        link.game_id.unwrap()
    }

    fn note(&self, byte: &str, key: &str, value: &str, status: ReStatus) -> i64 {
        self.note_from(byte, key, value, status, "ev_1")
    }

    fn note_from(
        &self,
        byte: &str,
        key: &str,
        value: &str,
        status: ReStatus,
        evidence: &str,
    ) -> i64 {
        self.clock.advance(1);
        let fact = NewFact {
            target_hash: &hash(byte),
            kind: ReFactKind::Offset,
            key,
            value,
            status,
            evidence_id: Some(evidence),
            run_id: None,
        };
        self.store.re_note_fact(&fact).unwrap().0
    }

    fn crash(&self, byte: &str, rva: u64) {
        let signature = CrashSignature {
            module: "client.dll".into(),
            rva,
            exception_code: 0xc000_0005,
        };
        self.store
            .re_record_crash(&NewCrash {
                signature: &signature,
                exception_name: "ACCESS_VIOLATION",
                target_hash: Some(&hash(byte)),
                dump_path: None,
                run_id: None,
            })
            .unwrap();
    }

    /// The brief of a run whose active target is the launcher.
    fn brief(&self, goal: Option<&str>) -> GameBrief {
        TargetMemory::new(&self.store, None)
            .game_brief(
                &self.game,
                Some(&hash(LAUNCHER)),
                goal,
                None,
                GAME_BRIEF_TOKENS,
            )
            .unwrap()
    }

    /// A search of the same run.
    fn search(&self, query: &str) -> Vec<String> {
        self.search_with(query, LAUNCHER)
    }

    fn search_with(&self, query: &str, active: &str) -> Vec<String> {
        TargetMemory::new(&self.store, None)
            .search_targets(query, Some(&self.game), Some(&hash(active)), 5)
            .unwrap()
    }
}

fn line_with<'a>(lines: impl IntoIterator<Item = &'a str>, text: &str) -> &'a str {
    let mut lines = lines.into_iter();
    lines
        .find(|line| line.contains(text))
        .unwrap_or_else(|| panic!("no line has {text}"))
}

#[test]
fn a_fact_of_another_module_is_found_while_the_launcher_is_active() {
    let f = Fixture::new();
    f.note(LAUNCHER, "Launcher.check", "+0xa0", ReStatus::Confirmed);
    f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Confirmed);

    let brief = f.brief(None);
    assert_eq!(
        brief.target_hash,
        Some(hash(LAUNCHER)),
        "still the active one"
    );
    let line = line_with(brief.text.lines(), "+0xa2");
    assert!(line.contains("[client.dll a2a2a2a2]"), "{line}");
    let line = line_with(brief.text.lines(), "+0xa0");
    assert!(line.contains("[alpha.exe a0a0a0a0]"), "{line}");

    let lines = f.search("player health");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("player.health = +0xa2 (re) [client.dll a2a2a2a2]"),
        "{lines:?}"
    );
}

#[test]
fn many_launcher_facts_do_not_push_the_other_module_out_of_the_brief() {
    let f = Fixture::new();
    f.note(CLIENT, "Zone.id", "+0xa2", ReStatus::Confirmed);
    for i in 0..60 {
        let key = format!("Launcher.field_{i}");
        f.note(LAUNCHER, &key, "+0xa0", ReStatus::Confirmed);
    }
    let brief = f.brief(None);
    assert!(brief.facts_omitted > 0, "the budget is tight");
    assert!(brief.tokens <= GAME_BRIEF_TOKENS);
    let facts: Vec<&str> = brief
        .text
        .lines()
        .filter(|line| line.starts_with("- offset"))
        .collect();
    assert!(
        facts[0].contains("alpha.exe"),
        "the active one leads: {facts:?}"
    );
    assert!(facts[1].contains("zone.id"), "{facts:?}");
}

#[test]
fn an_exact_match_beats_twenty_confirmed_distractors() {
    let f = Fixture::new();
    f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Inferred);
    for i in 0..20 {
        // Newer, stronger, and in the active module, with all of the words or some.
        let (key, value) = match i % 4 {
            0 => (format!("Player.health.max_{i}"), "+0x10"),
            1 => (format!("Aaa.field_{i}"), "copied from player health"),
            2 => (format!("Player.ammo_{i}"), "+0x10"),
            _ => (format!("Enemy.health_{i}"), "+0x10"),
        };
        f.note(LAUNCHER, &key, value, ReStatus::Confirmed);
    }
    for query in [
        "player health",
        "Player.health",
        "where is the player health offset",
    ] {
        let lines = f.search(query);
        assert!(lines[0].contains("player.health = +0xa2"), "{lines:?}");
        assert!(lines[1].contains("player.health.max"), "{lines:?}");
    }
    let brief = f.brief(Some("show the player health"));
    let first = line_with(brief.text.lines(), "- offset");
    assert!(first.contains("player.health = +0xa2 (inferred"), "{first}");
}

#[test]
fn equal_matches_rank_by_status_then_freshness_then_the_active_module() {
    let f = Fixture::new();
    f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Confirmed);
    f.note(LAUNCHER, "Player.health", "+0xa0", ReStatus::Confirmed);
    assert!(f.search_with("player health", LAUNCHER)[0].contains("+0xa0"));
    assert!(f.search_with("player health", CLIENT)[0].contains("+0xa2"));

    let stale = f.note(CLIENT, "Player.mana", "+0xc2", ReStatus::Confirmed);
    f.store.re_set_fact_state(stale, "stale").unwrap();
    f.note(LAUNCHER, "Player.mana", "+0xc0", ReStatus::Confirmed);
    assert!(f.search_with("player mana", CLIENT)[0].contains("+0xc0"));

    f.note(CLIENT, "Player.armor", "+0xd2", ReStatus::Observed);
    f.note(LAUNCHER, "Player.armor", "+0xd0", ReStatus::Confirmed);
    assert!(f.search_with("player armor", CLIENT)[0].contains("+0xd0"));
}

#[test]
fn stale_and_contradicted_facts_are_labelled() {
    let f = Fixture::new();
    let stale = f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Confirmed);
    f.store.re_set_fact_state(stale, "stale").unwrap();
    f.note(CLIENT, "Player.ammo", "+0xb1", ReStatus::Confirmed);
    f.note_from(CLIENT, "Player.ammo", "+0xb2", ReStatus::Confirmed, "ev_2");
    f.note(CLIENT, "Player.speed", "+0xc2", ReStatus::Confirmed);

    let brief = f.brief(None);
    assert_eq!(brief.stale_included, 1);
    let (current, old) = brief.text.split_once("Stale facts:").unwrap();
    assert!(!current.contains("+0xa2"), "{current}");
    let searched = f.search("player");
    let searched = || searched.iter().map(String::as_str);
    for (value, end) in [
        ("+0xa2", "[client.dll a2a2a2a2] [stale]"),
        ("+0xb2", "[client.dll a2a2a2a2] [conflict]"),
        ("+0xc2", "[client.dll a2a2a2a2]"),
    ] {
        for line in [
            line_with(current.lines().chain(old.lines()), value),
            line_with(searched(), value),
        ] {
            assert!(line.ends_with(end), "{line}");
        }
    }
}

#[test]
fn other_games_and_replaced_builds_stay_out() {
    let f = Fixture::new();
    f.note(OTHER_GAME, "Player.health", "+0xb1", ReStatus::Confirmed);
    f.note(CLIENT_OLD, "Player.health", "+0xa1", ReStatus::Confirmed);
    f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Observed);
    f.crash(CLIENT_OLD, 0x1111);
    f.crash(CLIENT, 0x2222);

    let brief = f.brief(None);
    let searched = f.search("client.dll player health").join("\n");
    for text in [&brief.text, &searched] {
        assert!(text.contains("+0xa2"), "{text}");
        assert!(!text.contains("+0xa1"), "{text}");
        assert!(!text.contains("+0xb1"), "{text}");
    }
    let crashes = f.search("access violation").join("\n");
    for text in [&brief.text, &crashes] {
        assert!(text.contains("client.dll+0x2222"), "{text}");
        assert!(!text.contains("client.dll+0x1111"), "{text}");
    }
    assert_eq!((brief.crashes_included, brief.crashes_omitted), (1, 0));

    // Another game's target named by mistake does not open that game.
    let mixed = f.search_with("player health", OTHER_GAME).join("\n");
    assert!(
        mixed.contains("+0xa2") && !mixed.contains("+0xb1"),
        "{mixed}"
    );

    // Without a game, every game is searched, still without replaced builds.
    let all = TargetMemory::new(&f.store, None)
        .search_targets("player health", None, None, 10)
        .unwrap()
        .join("\n");
    assert!(all.contains("+0xa2") && all.contains("+0xb1"), "{all}");
    assert!(!all.contains("+0xa1"), "{all}");

    // Asking about the old build itself shows it, marked as old.
    let old = TargetMemory::new(&f.store, None)
        .game_brief(&f.game, Some(&hash(CLIENT_OLD)), None, None, 500)
        .unwrap();
    let line = line_with(old.text.lines(), "+0xa1");
    assert!(
        line.ends_with("[client.dll a1a1a1a1] [old version]"),
        "{line}"
    );
}

#[test]
fn an_unlinked_target_counts_every_stored_fact() {
    let f = Fixture::new();
    let notes = ReTarget {
        hash: hash("c1"),
        path: "D:\\Work\\dump.bin".into(),
        kind: "binary".into(),
        arch: None,
        size: 10,
    };
    f.store.re_upsert_target(&notes, None).unwrap();
    assert_eq!(f.store.re_fact_count(&notes.hash).unwrap(), 0);
    f.note("c1", "Header.magic", "0x10", ReStatus::Confirmed);
    f.note("c1", "Header.size", "0x20", ReStatus::Refuted);
    let stale = f.note("c1", "Header.flags", "0x30", ReStatus::Observed);
    f.store.re_set_fact_state(stale, "stale").unwrap();
    f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Confirmed);

    assert_eq!(f.store.re_fact_count(&notes.hash).unwrap(), 3);
    let unlinked = TargetMemory::new(&f.store, None)
        .unlinked_targets()
        .unwrap();
    assert_eq!(unlinked.len(), 1, "{unlinked:?}");
    assert_eq!((&unlinked[0].hash, unlinked[0].facts), (&notes.hash, 3));
}

#[test]
fn binary_db_facts_of_other_modules_are_found_by_natural_words() {
    let f = Fixture::new();
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.upsert_binary(&BinaryRow {
        binary_id: hash(CLIENT),
        path: "D:\\Games\\Alpha\\client.dll".into(),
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
        binary_id: hash(CLIENT),
        kind: "offset".into(),
        key: "C_BaseEntity.m_iHealth".into(),
        value: serde_json::json!("+0xa2"),
        status: FactStatus::Confirmed,
        confidence: WbConfidence::High,
        source: WbSource::new("makingrest-wb", "1.5.0", Provenance::RuntimeRead),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
    let memory = TargetMemory::with_db(&f.store, db);
    let lines = memory
        .search_targets(
            "base entity health",
            Some(&f.game),
            Some(&hash(LAUNCHER)),
            5,
        )
        .unwrap();
    assert!(lines[0].contains("+0xa2 (db) [client.dll"), "{lines:?}");
}

#[test]
fn current_facts_cover_every_module_and_leave_out_what_no_longer_holds() {
    let f = Fixture::new();
    f.note(LAUNCHER, "Launcher.check", "+0xa0", ReStatus::Confirmed);
    f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Observed);
    f.note(CLIENT, "Player.ammo", "+0xa3", ReStatus::Refuted);
    f.note(CLIENT_OLD, "Player.health", "+0xa1", ReStatus::Confirmed);
    f.note(OTHER_GAME, "Player.health", "+0xb1", ReStatus::Confirmed);
    let stale = f.note(LAUNCHER, "Launcher.flags", "+0xa4", ReStatus::Confirmed);
    f.store.re_set_fact_state(stale, "stale").unwrap();

    let current = TargetMemory::new(&f.store, None).current_facts().unwrap();
    assert_eq!(current.targets, 3, "the replaced client.dll is not one");
    assert_eq!(current.facts.len(), 3, "{:?}", current.facts);
    assert_eq!(current.confirmed(), 2);
    assert_eq!(current.stale, 2);
}

#[test]
fn an_unconfirmed_fact_is_used_at_once_and_a_conflict_stays_open() {
    let f = Fixture::new();
    let id = f.note(CLIENT, "Player.health", "+0xa2", ReStatus::Observed);
    let brief = f.brief(None);
    assert!(
        brief.text.contains("player.health = +0xa2 (observed"),
        "{}",
        brief.text
    );

    // Two confirmed values disagree: the newer one stands, and says that it is disputed.
    f.note_from(
        CLIENT,
        "Player.health",
        "+0xa2",
        ReStatus::Confirmed,
        "ev_1",
    );
    f.note_from(
        CLIENT,
        "Player.health",
        "+0xa8",
        ReStatus::Confirmed,
        "ev_2",
    );
    let current = TargetMemory::new(&f.store, None).current_facts().unwrap();
    assert_eq!(current.facts.len(), 1);
    assert_eq!(current.facts[0].value, "+0xa8");
    assert!(current.facts[0].conflict);
    let history = f.store.re_fact_history(id).unwrap();
    let values: Vec<_> = history.iter().map(|r| r.value.as_str()).collect();
    assert_eq!(values, ["+0xa2", "+0xa2", "+0xa8"]);
}
