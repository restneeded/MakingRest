//! The preferred route a game keeps between runs.

use makingrest_memory::{
    GAME_BRIEF_TOKENS, Origin, Placed, Proposed, ROUTE_SLOT, ReTarget, RecordKind, RecordStatus,
    SqliteStore, TargetMemory, Topic,
};

fn add_game(store: &SqliteStore, byte: &str, name: &str) -> String {
    store
        .re_upsert_target_linked(
            &ReTarget {
                hash: byte.repeat(32),
                path: format!("C:\\Games\\{name}\\{name}.exe"),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap()
}

fn route_of(store: &SqliteStore, game: &str) -> Option<String> {
    store.route_for_game(game).unwrap().map(|r| r.route)
}

#[test]
fn a_game_without_a_choice_has_no_route() {
    let store = SqliteStore::in_memory().unwrap();
    let game = add_game(&store, "aa", "demo");
    assert_eq!(store.route_for_game(&game).unwrap(), None);
    assert_eq!(store.route_for_game("unknown").unwrap(), None);
}

#[test]
fn the_same_choice_confirms_and_keeps_its_reason() {
    let mut store = SqliteStore::in_memory().unwrap();
    let game = add_game(&store, "aa", "demo");
    let first = store
        .set_route_for_game(&game, "r1", "process", "it read health")
        .unwrap();
    assert!(matches!(first, Placed::New(_)));
    let again = store
        .set_route_for_game(&game, "r2", "process", "still works")
        .unwrap();
    assert_eq!(again, Placed::Confirmed(first.id()));

    let route = store.route_for_game(&game).unwrap().unwrap();
    assert_eq!(route.record_id, first.id().0);
    assert_eq!(route.route, "process");
    assert_eq!(route.reason.as_deref(), Some("it read health"));
    assert_eq!(route.run_id.as_deref(), Some("r2"));
    assert_eq!(store.get(first.id()).unwrap().confirmations, 1);
    assert_eq!(store.records_for_game(&game, true).unwrap().len(), 1);
}

#[test]
fn a_different_choice_replaces_the_old_one_and_can_change_back() {
    let mut store = SqliteStore::in_memory().unwrap();
    let game = add_game(&store, "aa", "demo");
    let mut last = store
        .set_route_for_game(&game, "r1", "bridge-1", "first")
        .unwrap()
        .id();
    // Names that differ only by a number or an ending are still different routes.
    for (route, reason) in [
        ("bridge-2", "the first one closed"),
        ("bridges-2", "a plural"),
        ("bridge-1", "it is back"),
    ] {
        let placed = store
            .set_route_for_game(&game, "r2", route, reason)
            .unwrap();
        assert!(
            matches!(placed, Placed::Replaced { old, .. } if old == last),
            "{route}: {placed:?}"
        );
        assert_eq!(store.get(last).unwrap().status, RecordStatus::Superseded);
        last = placed.id();
        let now = store.route_for_game(&game).unwrap().unwrap();
        assert_eq!(now.route, route);
        assert_eq!(now.reason.as_deref(), Some(reason));
    }
}

#[test]
fn the_route_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let (game, saved) = {
        let mut store = SqliteStore::open(&path).unwrap();
        let game = add_game(&store, "aa", "demo");
        store
            .set_route_for_game(&game, "r1", "configured_bridge", "process reads failed")
            .unwrap();
        let saved = store.route_for_game(&game).unwrap();
        (game, saved)
    };
    assert!(saved.is_some());
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.route_for_game(&game).unwrap(), saved);
}

#[test]
fn games_keep_their_own_routes() {
    let mut store = SqliteStore::in_memory().unwrap();
    let one = add_game(&store, "aa", "one");
    let two = add_game(&store, "bb", "two");
    assert_ne!(one, two);
    store
        .set_route_for_game(&one, "r1", "process", "works")
        .unwrap();
    assert_eq!(route_of(&store, &two), None);
    let placed = store
        .set_route_for_game(&two, "r1", "process", "works here too")
        .unwrap();
    assert!(matches!(placed, Placed::New(_)));
    store
        .set_route_for_game(&two, "r2", "configured_bridge", "process stopped")
        .unwrap();
    assert_eq!(route_of(&store, &one).as_deref(), Some("process"));
    assert_eq!(route_of(&store, &two).as_deref(), Some("configured_bridge"));
}

#[test]
fn a_choice_after_a_merge_leaves_one_route() {
    let mut store = SqliteStore::in_memory().unwrap();
    let keep = add_game(&store, "aa", "one");
    let other = add_game(&store, "bb", "two");
    store
        .set_route_for_game(&keep, "r1", "process", "works")
        .unwrap();
    store
        .set_route_for_game(&other, "r1", "configured_bridge", "works")
        .unwrap();
    store.game_merge(&keep, &other).unwrap();

    // The merged id still leads to the game, and the older record can win again.
    store
        .set_route_for_game(&other, "r2", "process", "chosen again")
        .unwrap();
    assert_eq!(route_of(&store, &keep).as_deref(), Some("process"));
    assert_eq!(route_of(&store, &other).as_deref(), Some("process"));
    assert_eq!(store.records_for_game(&keep, false).unwrap().len(), 1);
}

#[test]
fn a_bad_route_or_game_is_refused() {
    let mut store = SqliteStore::in_memory().unwrap();
    let game = add_game(&store, "aa", "demo");
    let long = "a".repeat(65);
    for route in ["", "  ", "-", "Process", "two words", "a/b", &long] {
        assert!(
            store.set_route_for_game(&game, "r1", route, "why").is_err(),
            "{route:?}"
        );
    }
    assert!(
        store
            .set_route_for_game("unknown", "r1", "process", "why")
            .is_err()
    );
    assert_eq!(route_of(&store, &game), None);
}

#[test]
fn a_route_leaves_the_recipe_and_brief_alone() {
    let mut store = SqliteStore::in_memory().unwrap();
    let game = add_game(&store, "aa", "demo");
    for slot in ["wb.build", "wb.launch", "wb.verify", "wb.menu"] {
        store
            .place(Proposed {
                run_id: "r1".into(),
                project_id: None,
                game_id: Some(game.clone()),
                target_hash: None,
                kind: RecordKind::Fact,
                origin: Origin::Note,
                topic: Some(Topic::Recipe),
                slot: Some(slot.into()),
                trigger: format!("recipe {slot}"),
                action: format!("value of {slot}"),
                why: None,
                paths: vec![],
                check: None,
                evidence: vec![],
            })
            .unwrap();
    }
    let view = |store: &SqliteStore| {
        let memory = TargetMemory::new(store, None);
        (
            memory.recipe_for_game(&game).unwrap(),
            memory
                .game_brief(&game, None, None, None, GAME_BRIEF_TOKENS)
                .unwrap(),
            memory.games().unwrap(),
        )
    };
    let before = view(&store);
    assert_eq!(before.0.menu.as_ref().unwrap().action, "value of wb.menu");
    let placed = store
        .set_route_for_game(&game, "r1", "process", "works")
        .unwrap();
    let record = store.get(placed.id()).unwrap();
    assert_eq!(record.body.meta.slot.as_deref(), Some(ROUTE_SLOT));
    assert_eq!(view(&store), before);
}
