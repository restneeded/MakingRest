//! What an updated game file gets from the version before it, once it is linked.

use super::*;
use makingrest_bindb::{BinaryDb, FactWrite};

const WRITER: [u8; 8] = [0x48, 0x8B, 0x05, 0x11, 0x22, 0x33, 0x44, 0xC3];
const TWICE: [u8; 8] = [0x49, 0x8B, 0x05, 0x55, 0x66, 0x77, 0x88, 0xC3];
const GONE: [u8; 8] = [0x4C, 0x8B, 0x05, 0x99, 0xAA, 0xBB, 0xCC, 0xC3];

/// A 64-bit image whose only section is executable, at RVA 0x1000, with each pattern at its
/// offset.
fn image(patterns: &[(usize, [u8; 8])]) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x400];
    let mut put = |at: usize, data: &[u8]| bytes[at..at + data.len()].copy_from_slice(data);
    put(0, b"MZ");
    put(0x3c, &0x80u32.to_le_bytes());
    put(0x80, b"PE\0\0");
    put(0x84, &0x8664u16.to_le_bytes());
    put(0x86, &1u16.to_le_bytes());
    put(0x94, &0xF0u16.to_le_bytes());
    put(0x98, &0x20bu16.to_le_bytes());
    put(0x98 + 56, &0x2000u32.to_le_bytes());
    put(0x98 + 108, &16u32.to_le_bytes());
    let section = 0x98 + 0xF0;
    put(section, b".text");
    put(section + 8, &0x200u32.to_le_bytes());
    put(section + 12, &0x1000u32.to_le_bytes());
    put(section + 16, &0x200u32.to_le_bytes());
    put(section + 20, &0x200u32.to_le_bytes());
    put(section + 36, &0x6000_0020u32.to_le_bytes());
    for (at, pattern) in patterns {
        put(0x200 + at, pattern);
    }
    bytes
}

fn target(path: &Path, bytes: &[u8]) -> ReTarget {
    ReTarget {
        hash: makingrest_wbcore::BinaryId::of_bytes(bytes).0,
        path: path.to_string_lossy().into_owned(),
        kind: "pe".into(),
        arch: Some("x86_64".into()),
        size: bytes.len() as u64,
    }
}

fn record(db: &mut BinaryDb, binary: &str, kind: &str, key: &str, value: Value) {
    let write: FactWrite = serde_json::from_value(json!({
        "binary_id": binary, "kind": kind, "key": key, "value": value, "status": "observed",
        "source": {"tool": "read", "version": "1", "at": 1},
    }))
    .unwrap();
    db.record_fact(&write).unwrap();
}

/// Signatures, a raw offset, and a visual role on each of the two.
fn discover(db: &mut BinaryDb, binary: &str) {
    for (key, bytes) in [("writer", WRITER), ("twice", TWICE), ("gone", GONE)] {
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let value = json!({"bytes": hex, "mask": "ff".repeat(8), "module_hint": "demo.exe",
            "anchor_rva": 0x1020});
        record(db, binary, "signature", key, value);
    }
    let health = json!({"offset": 0x50, "ty": "f32"});
    record(db, binary, "field", "Entity::health", health);
    let roles = [
        json!({"role": "view_matrix", "source": {"kind": "signature", "key": "writer"},
            "ty": "f32[16]", "operand": 3, "next": 7, "evidence": ["read"]}),
        json!({"role": "health", "source": {"kind": "field", "key": "Entity::health"},
            "ty": "f32", "evidence": ["read"]}),
    ];
    let roles = roles.map(|role| (serde_json::from_value(role).unwrap(), false));
    let source =
        makingrest_wbcore::Source::new("test", "1", makingrest_wbcore::source::Provenance::Derived);
    db.bind_visual_roles(binary, roles.into(), &source).unwrap();
}

/// Follows the target a few times in a new session. Returns what it logged about a carry.
fn session(h: &mut Harness, game: &str) -> Vec<Value> {
    let logged = h.log.events().len();
    let mut setup = hinted(h, "engine: unreal");
    setup.settings.game_id = Some(game.into());
    setup.settings.binary_db = Some(h.path("binary.db"));
    setup.with(h, |sup| {
        for _ in 0..3 {
            sup.follow_target().unwrap();
        }
    });
    h.log.events()[logged..]
        .iter()
        .filter(|e| {
            let action = e.data["action"].as_str().unwrap_or_default();
            action.contains("carr")
        })
        .map(|e| e.data.clone())
        .collect()
}

#[test]
fn a_carry_that_failed_after_the_link_runs_in_the_next_session_and_only_once() {
    let mut h = Harness::new();
    let path = h.path("demo.exe");
    let old = target(&path, &image(&[(0x20, WRITER)]));
    let bytes = image(&[(0x80, WRITER), (0x40, TWICE), (0x60, TWICE)]);
    let new = target(&path, &bytes);

    let first = h.memory.re_upsert_target_linked(&old, None).unwrap();
    let game = first.game_id.unwrap();
    h.memory
        .set_route_for_game(&game, "parent", "configured_bridge", "it worked")
        .unwrap();
    note_offset(&mut h, &old.hash, "Player.hp", "+0x10 f32");
    let open = |h: &Harness| BinaryDb::open(&h.path("binary.db")).unwrap();
    discover(&mut open(&h), &old.hash);

    // The router links the new version first, so no later link says it is new.
    std::thread::sleep(Duration::from_millis(5));
    let link = h
        .memory
        .re_upsert_target_linked(&new, Some("run-1"))
        .unwrap();
    assert!(link.new_version);
    let again = h
        .memory
        .re_upsert_target_linked(&new, Some("run-1"))
        .unwrap();
    assert!(!again.new_version);

    // The file cannot be read: the run goes on, and says so once.
    let failed = session(&mut h, &game);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["action"], "signature_carry_failed");
    assert_eq!(failed[0]["code"], "FileReadFailed");
    assert_eq!(failed[0]["target_hash"], new.hash);
    assert!(open(&h).facts(&new.hash).unwrap().is_empty());

    std::fs::write(&path, &bytes).unwrap();
    let carried = session(&mut h, &game);
    assert_eq!(carried.len(), 1, "{carried:?}");
    assert_eq!(carried[0]["action"], "signatures_carried");
    assert_eq!(carried[0]["from"], old.hash);
    assert_eq!(carried[0]["carried"], 1);
    assert_eq!(carried[0]["visual_roles"], json!(["view_matrix"]));
    assert_eq!(carried[0]["ambiguous"], json!(["twice (2 matches)"]));
    assert_eq!(carried[0]["missing"], json!(["gone"]));

    let db = open(&h);
    let signatures = db.facts_of_kind(&new.hash, "signature").unwrap();
    assert_eq!(signatures.len(), 1);
    assert_eq!(signatures[0].key, "writer");
    assert_eq!(signatures[0].value["anchor_rva"], 0x1080);
    // No raw offset comes along, nor the role on one.
    assert!(db.facts_of_kind(&new.hash, "field").unwrap().is_empty());
    let feature = makingrest_bindb::visual::Feature::Overlay;
    let status = db.visual_status(&new.hash, feature).unwrap();
    let roles: Vec<_> = status.roles.iter().map(|r| r.role).collect();
    assert_eq!(roles, ["view_matrix"]);
    assert!(
        h.memory
            .re_facts(&new.hash, None, None, 10)
            .unwrap()
            .is_empty()
    );
    let facts = h.memory.re_facts(&old.hash, None, None, 10).unwrap();
    assert!(facts.len() == 1 && facts[0].stale, "{facts:?}");
    let route = h.memory.route_for_game(&game).unwrap().unwrap();
    assert_eq!(route.route, "configured_bridge");

    // It ran to its end, so the next session has nothing to do.
    let before = db.export_jsonl().unwrap();
    assert_eq!(session(&mut h, &game), Vec::<Value>::new());
    assert_eq!(db.export_jsonl().unwrap(), before);
}

#[test]
fn following_a_target_makes_no_binary_store() {
    let mut h = Harness::new();
    let path = h.path("demo.exe");
    let target = target(&path, &image(&[]));
    let link = h
        .memory
        .re_upsert_target_linked(&target, Some("run-1"))
        .unwrap();
    assert!(session(&mut h, &link.game_id.unwrap()).is_empty());
    assert!(!h.path("binary.db").exists());
}
