//! What a run reads from the central RestMemory before its first brief for a target, against
//! the routes of the real server on a loopback port.

use super::restmemory::{remote, restmemory_config, sync};
use super::restmemory_share::{Server, camera, configure, finish, open, record};
use super::*;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::{BinaryInfo, Mode, WorkbenchSession, WorkbenchSettings};

const LATEST: &str = "/v1/snapshots/latest";
const NOTHING: [&str; 0] = [];

/// A server that has published the camera of the binary of `game_with_a_fact`.
fn published() -> Server {
    let server = Server::new();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);
    let shared = finish(&mut h, Some(&game));
    assert_eq!(shared[0]["submitted"], 1, "{shared:?}");
    server.seen();
    server.reads();
    server
}

/// Links a binary to a game of its own name, as `re_probe` does.
fn link(h: &mut Harness, name: &str, hash: &str) -> String {
    let target = ReTarget {
        hash: hash.into(),
        path: format!("C:\\Games\\{name}\\{name}.exe"),
        kind: "pe".into(),
        arch: Some("x86_64".into()),
        size: 10,
    };
    let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
    link.game_id.unwrap()
}

fn on_game(h: &Harness, game: &str) -> SupervisorSettings {
    let mut s = settings();
    s.game_id = Some(game.into());
    s.binary_db = Some(h.path("binary.db"));
    s.run_dir = Some(h.path("runs").join("run-1"));
    s
}

/// The lookups that were logged, without how long each took.
fn lookups(events: &[Event]) -> Vec<Value> {
    let reused = |e: &&Event| e.data["action"] == "restmemory_reused";
    let mut found: Vec<Value> = events
        .iter()
        .filter(reused)
        .map(|e| e.data.clone())
        .collect();
    for data in &mut found {
        let elapsed = data.as_object_mut().unwrap().remove("elapsed_ms");
        assert!(elapsed.is_some_and(|ms| ms.is_u64()), "{data}");
    }
    found
}

/// Runs to the end on `s`. Returns what the first request showed and the lookups.
#[track_caller]
fn run(h: &mut Harness, s: SupervisorSettings) -> (String, Vec<Value>) {
    h.log = InMemoryEventLog::new();
    h.tasks = TaskStore::in_memory().unwrap();
    let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
    let executor = s.executor_of.is_some();
    let report = h.start(&mut model, GoalContract::new("say hello", 5, 60), s);
    if executor {
        assert!(matches!(report.outcome, Outcome::Finished { .. }));
    } else {
        assert_needs_review(&report, "looked");
    }
    (user_texts(&model, 0).join("\n"), lookups(h.log.events()))
}

/// The camera is found, and each other role is a miss.
#[track_caller]
fn assert_camera_hit(lookups: &[Value], outcome: &str) {
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    let data = &lookups[0];
    assert_eq!(data["outcome"], outcome);
    assert_eq!(data["hits"], json!({"camera": 1}));
    assert_eq!(data["misses"].get("camera"), None);
    assert_eq!(data["misses"]["signature"], 1);
}

#[track_caller]
fn assert_no_hit(lookups: &[Value], outcome: &str) {
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    assert_eq!(lookups[0]["outcome"], outcome);
    assert_eq!(lookups[0]["hits"], json!({}));
    assert_eq!(lookups[0]["misses"]["camera"], 1);
}

#[test]
fn a_published_artifact_is_in_the_first_brief() {
    let server = published();
    let mut h = Harness::new();
    let (game, hash) = game_with_a_fact(&mut h);
    let s = on_game(&h, &game);
    // When it is off nothing is read, and the brief has only what is known here.
    configure(&h, &server.endpoint, "enabled = false");
    let (first, found) = run(&mut h, s.clone());
    assert!(first.contains("player.hp = +0x10 f32"), "{first}");
    assert!(!first.contains("view_matrix"), "{first}");
    assert!(found.is_empty() && !h.path("binary.db").exists());

    configure(&h, &server.endpoint, "");
    let (first, found) = run(&mut h, s.clone());
    assert_eq!(first.matches("Game memory:").count(), 1, "{first}");
    assert!(first.contains("player.hp = +0x10 f32"), "{first}");
    assert!(first.contains("view_matrix"), "{first}");
    assert_camera_hit(&found, "updated");
    let keys: Vec<_> = found[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["action", "hits", "misses", "outcome", "step"]);
    let text = found[0].to_string();
    for private in [&hash, &server.endpoint, "demo", "Games", "4096"] {
        assert!(!text.contains(private), "{private}: {text}");
    }
    let reads = server.reads();
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(reads[0], LATEST);
    // It is logged before the brief that has it.
    let actions: Vec<_> = h.events(EventKind::Memory);
    let at = |action: &str| actions.iter().position(|e| e["action"] == action).unwrap();
    assert!(at("restmemory_reused") < at("injected"));

    // The next run has the snapshot already.
    assert_camera_hit(&run(&mut h, s).1, "unchanged");
    assert_eq!(server.reads(), [LATEST]);
}

#[test]
fn what_the_server_already_has_is_not_submitted_again() {
    let server = Server::new();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);
    assert_eq!(finish(&mut h, Some(&game))[0]["submitted"], 1);
    let shared = finish(&mut h, Some(&game));
    assert_eq!(shared[0]["unchanged"], 1, "{shared:?}");
    assert_eq!(shared[0]["submitted"], 0, "{shared:?}");
    assert_eq!(shared[0]["conflicts"], 0, "{shared:?}");
}

#[test]
fn another_binary_or_module_has_no_hit() {
    let server = published();
    for (name, hash) in [("demo", "cd".repeat(32)), ("other", "ab".repeat(32))] {
        let mut h = Harness::new();
        configure(&h, &server.endpoint, "");
        let game = link(&mut h, name, &hash);
        let s = on_game(&h, &game);
        assert_no_hit(&run(&mut h, s).1, "updated");
    }
}

#[test]
fn a_binary_the_store_knows_otherwise_has_no_hit() {
    let server = published();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (game, hash) = game_with_a_fact(&mut h);
    let write: FactWrite = serde_json::from_value(json!({
        "binary_id": hash, "kind": "field", "key": "Entity::hp",
        "value": {"offset": 80, "ty": "f32"}, "status": "observed",
        "source": {"tool": "read", "version": "1", "at": 1},
    }))
    .unwrap();
    let mut db = open(&h);
    db.record_fact(&write).unwrap();
    db.conn()
        .execute(
            "UPDATE binaries SET size = 11 WHERE binary_id = ?1",
            [&hash],
        )
        .unwrap();
    let s = on_game(&h, &game);
    assert_no_hit(&run(&mut h, s).1, "updated");
}

#[test]
fn without_a_server_the_cache_is_used_or_the_run_goes_on() {
    let server = published();
    let endpoint = server.endpoint.clone();
    let mut cached = Harness::new();
    configure(&cached, &endpoint, "");
    let (game, _) = game_with_a_fact(&mut cached);
    let s = on_game(&cached, &game);
    assert_camera_hit(&run(&mut cached, s.clone()).1, "updated");
    drop(server);

    let (first, found) = run(&mut cached, s.clone());
    assert!(first.contains("view_matrix"), "{first}");
    assert_camera_hit(&found, "failed");
    assert!(!found[0].to_string().contains(&endpoint));
    // So is it when the config cannot be understood.
    configure(&cached, &endpoint, "enable = false");
    assert_camera_hit(&run(&mut cached, s).1, "invalid_config");

    let mut empty = Harness::new();
    configure(&empty, &endpoint, "");
    let (game, _) = game_with_a_fact(&mut empty);
    let s = on_game(&empty, &game);
    let (first, found) = run(&mut empty, s);
    assert!(first.contains("player.hp = +0x10 f32"), "{first}");
    assert!(!first.contains("view_matrix"), "{first}");
    assert_no_hit(&found, "failed");
}

#[test]
fn only_enabled_turns_the_reading_off_and_not_share() {
    let server = published();
    let mut h = Harness::new();
    let (game, _) = game_with_a_fact(&mut h);
    let s = on_game(&h, &game);
    configure(&h, &server.endpoint, "enabled = false");
    let (first, found) = run(&mut h, s.clone());
    assert!(first.contains("Game memory:"), "{first}");
    assert_eq!(found, Vec::<Value>::new());

    configure(&h, &server.endpoint, "");
    let mut none = s.clone();
    none.game_id = Some("none".into());
    assert!(run(&mut h, none).1.is_empty(), "game disabled");
    let mut child = s.clone();
    child.executor_of = Some(ExecutorOf {
        run: "run-0".into(),
        number: 1,
        planner: None,
        areas: None,
    });
    assert!(run(&mut h, child).1.is_empty(), "executor");
    assert_eq!(server.reads(), NOTHING);

    configure(&h, &server.endpoint, "share = false");
    let (first, found) = run(&mut h, s);
    assert!(first.contains("view_matrix"), "{first}");
    assert_camera_hit(&found, "updated");
}

/// Makes the binary the one of the workbench session in `wb`.
fn open_binary(wb: &Path, name: &str, hash: &str) {
    let mut session = WorkbenchSession::new(Mode::External);
    session.set_binary(BinaryInfo {
        path: format!("C:\\Games\\{name}\\{name}.exe"),
        sha256: hash.into(),
        size: 10,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
    });
    session.save(&wb.join("session.json")).unwrap();
}

#[test]
fn each_target_is_looked_up_once_also_after_a_resume() {
    let server = published();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (demo, other) = ("ab".repeat(32), "cd".repeat(32));
    let wb = h.path("wb");
    std::fs::create_dir_all(&wb).unwrap();
    let mut setup = Setup::new(h.dir.path());
    setup.settings.binary_db = Some(h.path("binary.db"));
    setup.settings.run_dir = Some(h.path("runs").join("run-1"));
    setup.settings.workbench = Some(WorkbenchSettings {
        workbench_dir: Some(wb.clone()),
        ..Default::default()
    });
    let s = setup.settings.clone();
    let state = setup.with(&mut h, |sup| {
        // Nothing is asked before there is a target.
        sup.follow_target().unwrap();
        assert_eq!(server.reads(), NOTHING);
        open_binary(&wb, "demo", &demo);
        sup.follow_target().unwrap();
        let notes = sup.pending_notes.join("\n");
        assert!(notes.contains("view_matrix"), "{notes}");
        assert_eq!(server.reads().len(), 2);
        sup.follow_target().unwrap();
        assert_eq!(server.reads(), NOTHING);
        // Another target, and back to the first.
        open_binary(&wb, "other", &other);
        sup.follow_target().unwrap();
        assert_eq!(server.reads(), [LATEST]);
        open_binary(&wb, "demo", &demo);
        sup.follow_target().unwrap();
        assert_eq!(server.reads(), NOTHING);
        sup.state.clone()
    });
    let found = lookups(h.log.events());
    assert_eq!(found.len(), 2, "{found:?}");
    assert_camera_hit(&found[..1], "updated");
    assert_no_hit(&found[1..], "unchanged");

    // A new session of the run has had the brief for its target, but not for another one.
    let mut setup = Setup::new(h.dir.path());
    (setup.settings, setup.state, setup.resumed) = (s, state, true);
    setup.with(&mut h, |sup| {
        sup.reuse_artifacts().unwrap();
        sup.follow_target().unwrap();
        assert_eq!(server.reads(), NOTHING);
        open_binary(&wb, "other", &other);
        for _ in 0..2 {
            sup.follow_target().unwrap();
        }
        assert_eq!(server.reads(), [LATEST]);
    });
    assert_eq!(lookups(h.log.events()).len(), 3);
}

#[test]
fn a_resumed_run_does_not_look_up_the_target_it_was_briefed_on() {
    let server = published();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (game, _) = game_with_a_fact(&mut h);
    let s = on_game(&h, &game);
    let mut model = script(json!([]));
    h.start(&mut model, GoalContract::new("say hello", 5, 60), s.clone());
    assert_eq!(server.reads().len(), 2);

    let events = h.log.events().to_vec();
    let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = resume_run(services, "run-1", &events, s, None, None).unwrap();
    assert_needs_review(&report, "looked");
    assert_eq!(server.reads(), NOTHING);
    assert_eq!(lookups(h.log.events()).len(), 1);
    let shown = user_texts(&model, 0).join("\n");
    assert!(shown.contains("view_matrix"), "{shown}");
}

fn confirm(h: &Harness, hash: &str, kind: &str, key: &str, value: Value) {
    record(h, hash, "run-1", "confirmed", kind, key, value);
}

fn bind(h: &Harness, hash: &str, role: &str, mut value: Value) {
    value["role"] = json!(role);
    confirm(h, hash, "binding", &format!("visual::{role}"), value);
}

/// A server that has published every visual role an artifact can say, also the visibility,
/// which only a later feature than the overlay needs.
fn published_all() -> Server {
    let server = Server::new();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);
    for (role, key, rva) in [
        ("entity_list", "list", 0x2000),
        ("local_player", "player", 0x3000),
    ] {
        let at = json!({"address": {"kind": "module_rva", "module": "demo.exe", "rva": rva}});
        confirm(&h, &hash, "binding", key, at);
        let value = json!({"ty": "ptr", "source": {"kind": "binding", "key": key}});
        bind(&h, &hash, role, value);
    }
    bind(&h, &hash, "list_stride", json!({"stride": 16}));
    local_roles(&h, &hash);
    bind(&h, &hash, "bone_links", json!({"links": [[0, 1], [1, 2]]}));
    let visible = json!({"offset": 0x80, "ty": "bool"});
    confirm(&h, &hash, "field", "Entity::visible", visible);
    let source = json!({"kind": "field", "key": "Entity::visible"});
    bind(
        &h,
        &hash,
        "visibility",
        json!({"ty": "bool", "source": source}),
    );
    let shared = finish(&mut h, Some(&game));
    assert_eq!(shared[0]["submitted"], 5, "{shared:?}");
    server.seen();
    server.reads();
    server
}

/// The overlay roles that no artifact can say.
fn local_roles(h: &Harness, hash: &str) {
    for (role, key, offset, field, ty) in [
        ("world_position", "Entity::position", 0x30, "f32", "f32[3]"),
        ("skeleton_root", "Entity::bones", 0x70, "ptr", "ptr"),
    ] {
        confirm(
            h,
            hash,
            "field",
            key,
            json!({"offset": offset, "ty": field}),
        );
        let value = json!({"ty": ty, "source": {"kind": "field", "key": key}});
        bind(h, hash, role, value);
    }
    for role in ["head_position", "health", "armor", "team", "name"] {
        bind(h, hash, role, json!({"absent": true}));
    }
}

/// The visual lines in the first request of a run on `s` for `contract`.
fn visual_lines(h: &mut Harness, s: SupervisorSettings, contract: GoalContract) -> Vec<String> {
    h.log = InMemoryEventLog::new();
    h.tasks = TaskStore::in_memory().unwrap();
    let mut model = script(json!([]));
    h.start(&mut model, contract, s);
    let texts = user_texts(&model, 0);
    let first = texts.join("\n");
    assert_eq!(first.matches("Game memory:").count(), 1, "{first}");
    // It is a line of the brief, not a note of its own.
    for note in texts.iter().flat_map(|text| text.split("\n\n")) {
        assert!(!note.contains("Visual data:") || note.contains("Game memory:"));
    }
    let lines = first.lines().filter(|l| l.contains("Visual data:"));
    lines.map(str::to_string).collect()
}

fn visual_contract() -> GoalContract {
    let mut contract = GoalContract::new("say hello", 5, 60);
    contract.add_visual("the overlay is drawn");
    contract
}

#[test]
fn a_visual_goal_is_told_that_the_shared_artifacts_complete_the_overlay() {
    let server = published_all();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (game, hash) = game_with_a_fact(&mut h);
    local_roles(&h, &hash);
    let s = on_game(&h, &game);
    assert_eq!(
        visual_lines(&mut h, s.clone(), visual_contract()),
        ["Visual data: READY for overlay"]
    );
    let plain = GoalContract::new("say hello", 5, 60);
    assert_eq!(visual_lines(&mut h, s, plain), NOTHING);
}

#[test]
fn a_visual_goal_is_told_which_roles_the_overlay_lacks() {
    let server = published();
    let mut h = Harness::new();
    let (game, hash) = game_with_a_fact(&mut h);
    let s = on_game(&h, &game);
    // Without a store there is nothing to say, and looking does not make one.
    configure(&h, &server.endpoint, "enabled = false");
    assert_eq!(visual_lines(&mut h, s.clone(), visual_contract()), NOTHING);
    assert!(!h.path("binary.db").exists());

    // Only the camera is shared, and a stride is of no use without its list.
    configure(&h, &server.endpoint, "");
    local_roles(&h, &hash);
    bind(&h, &hash, "list_stride", json!({"stride": 16}));
    assert_eq!(
        visual_lines(&mut h, s, visual_contract()),
        [
            "Visual data: INCOMPLETE for overlay; missing entity_list, local_player, bone_links; invalid list_stride"
        ]
    );
}

#[test]
fn a_visual_goal_on_another_binary_lacks_every_role() {
    let server = published_all();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let game = link(&mut h, "demo", &"cd".repeat(32));
    let s = on_game(&h, &game);
    assert_eq!(
        visual_lines(&mut h, s, visual_contract()),
        [
            "Visual data: INCOMPLETE for overlay; missing view_matrix, entity_list, list_stride, local_player, world_position, head_position, health, armor, team, name, skeleton_root, bone_links"
        ]
    );
}

#[test]
fn a_compaction_keeps_the_visual_line_without_another_lookup() {
    let server = published_all();
    let mut h = Harness::new();
    configure(&h, &server.endpoint, "");
    let (_, hash) = game_with_a_fact(&mut h);
    local_roles(&h, &hash);
    // More facts than a reset has room for.
    for i in 0..200 {
        note_offset(&mut h, &hash, &format!("Player.field_{i}"), "+0x10 f32");
    }
    let wb = h.path("wb");
    std::fs::create_dir_all(&wb).unwrap();
    open_binary(&wb, "demo", &hash);
    let mut setup = Setup::new(h.dir.path());
    setup.settings.binary_db = Some(h.path("binary.db"));
    setup.settings.run_dir = Some(h.path("runs").join("run-1"));
    setup.settings.workbench = Some(WorkbenchSettings {
        workbench_dir: Some(wb),
        ..Default::default()
    });
    const READY: &str = "Visual data: READY for overlay";
    setup.with(&mut h, |sup| {
        sup.contract.add_visual("the overlay is drawn");
        sup.follow_target().unwrap();
        let notes = sup.pending_notes.join("\n");
        assert_eq!(notes.matches(READY).count(), 1, "{notes}");
        // The snapshot and its five artifacts.
        assert_eq!(server.reads().len(), 6);

        assert_eq!(sup.maybe_compact(CompactMode::Requested).unwrap(), None);
        sup.follow_target().unwrap();
        let mut texts: Vec<String> = sup.messages.iter().map(|m| m.text()).collect();
        texts.append(&mut sup.pending_notes.clone());
        let text = texts.join("\n");
        assert_eq!(text.matches(READY).count(), 1, "{text}");
        assert!(sup.state.game_brief.as_ref().unwrap().ends_with(READY));
        assert_eq!(server.reads(), NOTHING);
    });
    assert_eq!(lookups(h.log.events()).len(), 1);
}

#[test]
fn a_sync_that_takes_too_long_is_not_waited_for() {
    let h = Harness::new();
    // It takes connections and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", silent.local_addr().unwrap());
    configure(&h, &endpoint, "");
    let config = restmemory_config(h.dir.path(), None).unwrap().unwrap();
    let remote = remote(config).unwrap().unwrap();
    let started = Instant::now();
    let outcome = sync(remote, h.path("binary.db"), Duration::from_millis(100));
    assert_eq!(outcome, "timed_out");
    assert!(started.elapsed() < Duration::from_secs(4));
    let db = BinaryDb::open(&h.path("binary.db")).unwrap();
    assert_eq!(db.load_shared_snapshot().unwrap().0, 0);
}
