//! Synthetic replication timelines, joined to the objects of a synthetic Unreal target.

#[allow(dead_code)]
#[path = "support/unreal_memory.rs"]
mod unreal_memory;

use makingrest_access::unreal_replication::*;
use makingrest_access::{UnrealLayout, UnrealObject, UnrealPage, inspect_unreal_object};
use makingrest_wbcore::ids::{BinaryId, unhex};
use serde_json::{Value, json};
use unreal_memory::{layout, mounted};

const HERO: u64 = 7;
const RIVAL: u64 = 9;
const OPTIONS: ReplicationJoinOptions = ReplicationJoinOptions {
    now_us: 10_000,
    recent_us: 1_000,
    max_events: 64,
};

fn live() -> (UnrealObject, UnrealObject) {
    let (memory, game, _) = mounted();
    let layout = UnrealLayout::parse(&layout("game.exe", 0x100).to_string()).unwrap();
    let page = UnrealPage::new(0, 64).unwrap();
    let inspect = |at| inspect_unreal_object(&memory, &layout, at, page).unwrap();
    (inspect(game.hero), inspect(game.rival))
}

fn bound(net_id: u64, generation: u32, object: &UnrealObject) -> NetObject<'_> {
    NetObject {
        identity: NetIdentity { net_id, generation },
        observed_us: 9_900,
        object,
    }
}

fn packet(at: u64, net_id: u64, generation: u32, kind: &str, path: &str, payload: &str) -> Value {
    json!({
        "timestamp_us": at, "net_id": net_id, "generation": generation, "kind": kind,
        "path": path, "payload": payload, "truncated": false,
    })
}

fn text(packets: &[Value]) -> Vec<u8> {
    json!({"schema": 1, "packets": packets})
        .to_string()
        .into_bytes()
}

fn timeline(packets: &[Value]) -> ReplicationTimeline {
    parse_replication_json(&text(packets)).unwrap()
}

/// The same packets in the binary form.
fn binary(packets: &[Value]) -> Vec<u8> {
    let mut out = REPLICATION_MAGIC.to_vec();
    out.extend((packets.len() as u32).to_le_bytes());
    for packet in packets {
        let number = |name: &str| packet[name].as_u64().unwrap_or(0);
        let path = packet["path"].as_str().unwrap_or("");
        let payload = unhex(packet["payload"].as_str().unwrap_or("")).unwrap();
        out.extend(number("timestamp_us").to_le_bytes());
        out.extend(number("net_id").to_le_bytes());
        out.extend((number("generation") as u32).to_le_bytes());
        out.push(match packet["kind"].as_str() {
            None => 0,
            Some("property") => 1,
            Some(_) => 2,
        });
        out.push(packet["truncated"].as_bool().unwrap().into());
        out.extend((path.len() as u16).to_le_bytes());
        out.extend((payload.len() as u32).to_le_bytes());
        out.extend(path.as_bytes());
        out.extend(payload);
    }
    out
}

#[test]
fn recent_replication_is_told_from_dormant_memory_in_both_forms() {
    let (hero, rival) = live();
    let packets = [
        packet(8_999, HERO, 1, "property", "Actor.Health", "01"),
        packet(8_999, RIVAL, 1, "property", "Actor.Health", "02"),
        packet(9_000, HERO, 1, "property", "Actor.Health", "fb"),
        packet(9_500, HERO, 1, "rpc", "Actor.ServerFire", "0102"),
    ];
    let objects = [bound(HERO, 1, &hero), bound(RIVAL, 1, &rival)];
    let bytes = binary(&packets);
    let from_binary = parse_replication_binary(&bytes).unwrap();
    let from_json = timeline(&packets);
    assert_eq!(from_json.events(), from_binary.events());

    for (timeline, format, bytes) in [
        (from_json, "synthetic_json", text(&packets)),
        (from_binary, "synthetic_binary", bytes),
    ] {
        let report = join_replication(&timeline, &objects, OPTIONS).unwrap();
        let report = serde_json::to_value(report).unwrap();
        assert_eq!(report["provenance"]["format"], format);
        let hash = BinaryId::of_bytes(&bytes);
        assert_eq!(report["provenance"]["sha256"], hash.as_str());
        let first = &report["objects"][0];
        assert_eq!(first["object"]["name"], "Hero");
        assert_eq!(
            first["object"]["address"],
            format!("0x{:x}", hero.address.0)
        );
        assert_eq!(first["state"], "recent");
        assert_eq!(
            (&first["age_us"], &first["stale_events"]),
            (&json!(500), &json!(1))
        );
        let events = first["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            (&events[0]["packet"], &events[0]["kind"]),
            (&json!(2), &json!("property"))
        );
        assert_eq!(
            (&events[1]["packet"], &events[1]["kind"]),
            (&json!(3), &json!("rpc"))
        );
        assert_eq!(events[1]["path"], "Actor.ServerFire");
        assert_eq!(events[1]["payload"]["preview"], "0102");

        // It has an old event, which is not joined.
        let second = &report["objects"][1];
        assert_eq!(second["state"], "dormant");
        assert_eq!(second["last_event_us"], 8_999);
        assert_eq!(
            (&second["events"], &second["stale_events"]),
            (&json!([]), &json!(1))
        );
        assert_eq!(report["unmatched_count"], 0);
    }

    // Without any event it is dormant too.
    let report = join_replication(&timeline(&[]), &objects, OPTIONS).unwrap();
    assert_eq!(report.objects[0].state, ReplicationState::Dormant);
    assert_eq!(report.objects[0].last_event_us, None);
}

#[test]
fn a_respawn_with_the_same_net_id_ends_the_old_join() {
    let (old, new) = live();
    let before = packet(9_400, HERO, 1, "property", "Actor.Health", "01");
    let after = packet(9_600, HERO, 2, "property", "Actor.Health", "64");
    let only_old = [bound(HERO, 1, &old)];
    let report = join_replication(&timeline(&[before.clone()]), &only_old, OPTIONS).unwrap();
    assert_eq!(report.objects[0].state, ReplicationState::Recent);

    let respawned = timeline(&[before.clone(), after]);
    let report = join_replication(&respawned, &only_old, OPTIONS).unwrap();
    assert_eq!(report.objects[0].state, ReplicationState::Superseded);
    assert_eq!(report.objects[0].latest_generation, 2);
    assert!(report.objects[0].events.is_empty());
    assert_eq!(report.unmatched[0].identity.generation, 2);
    assert!(!report.unmatched[0].superseded);

    let both = [bound(HERO, 1, &old), bound(HERO, 2, &new)];
    let report = join_replication(&respawned, &both, OPTIONS).unwrap();
    assert!(report.objects[0].events.is_empty());
    assert_eq!(report.objects[1].state, ReplicationState::Recent);
    assert_eq!(report.objects[1].events.len(), 1);
    assert_eq!(report.objects[1].events[0].packet, 1);

    // The new object alone shows the respawn, and gets nothing of the old one.
    let report = join_replication(&timeline(&[before]), &both[1..], OPTIONS).unwrap();
    assert_eq!(report.objects[0].state, ReplicationState::Dormant);
    assert_eq!(report.objects[0].last_event_us, None);
    assert!(report.unmatched[0].superseded);
}

#[test]
fn a_truncated_packet_is_partial_and_no_event() {
    let (hero, _) = live();
    let whole = json!({
        "timestamp_us": 9_500, "net_id": HERO, "generation": 1, "kind": "rpc",
        "path": "Actor.Serv", "payload": "0a", "truncated": true,
    });
    let lost = json!({"timestamp_us": 9_600, "truncated": true});
    let packets = [whole, lost];
    let objects = [bound(HERO, 1, &hero)];
    for timeline in [
        timeline(&packets),
        parse_replication_binary(&binary(&packets)).unwrap(),
    ] {
        assert!(timeline.events().is_empty());
        let report = join_replication(&timeline, &objects, OPTIONS).unwrap();
        assert_eq!(report.objects[0].state, ReplicationState::Dormant);
        assert_eq!(report.objects[0].last_event_us, None);
        assert_eq!(report.objects[0].recent_partials, 1);
        assert_eq!(report.partial_count, 2);
        assert_eq!(report.partials[0].kind, Some(ReplicationKind::Rpc));
        assert_eq!(report.partials[0].captured.len, 1);
        assert_eq!(report.partials[1].net_id, None);
    }

    // The generation that is left in one still shows a respawn.
    let respawn = json!({
        "timestamp_us": 9_700, "net_id": HERO, "generation": 2, "truncated": true,
    });
    let event = packet(9_500, HERO, 1, "rpc", "Actor.ServerFire", "");
    let report = join_replication(&timeline(&[event, respawn]), &objects, OPTIONS).unwrap();
    assert_eq!(report.objects[0].state, ReplicationState::Superseded);
    assert!(report.objects[0].events.is_empty());
}

#[test]
fn an_object_that_was_inspected_long_ago_is_not_joined() {
    let (hero, _) = live();
    let recording = timeline(&[packet(9_500, HERO, 1, "rpc", "Actor.ServerFire", "")]);
    let mut object = bound(HERO, 1, &hero);
    object.observed_us = 8_999;
    let report = join_replication(&recording, &[object], OPTIONS).unwrap();
    assert_eq!(report.objects[0].state, ReplicationState::StaleObject);
    assert!(report.objects[0].events.is_empty());
}

#[test]
fn payloads_and_lists_are_bounded() {
    let (hero, _) = live();
    let payload = "ab".repeat(REPLICATION_PREVIEW + 1);
    let packets: Vec<_> = (0..5)
        .map(|at| packet(9_500 + at, HERO, 1, "property", "Actor.Blob", &payload))
        .collect();
    let options = ReplicationJoinOptions {
        max_events: 2,
        ..OPTIONS
    };
    let report = join_replication(&timeline(&packets), &[bound(HERO, 1, &hero)], options).unwrap();
    let object = &report.objects[0];
    assert_eq!((object.events.len(), object.events_omitted), (2, 3));
    assert_eq!(object.events[1].packet, 4);
    let kept = &object.events[0].payload;
    assert_eq!(kept.len, REPLICATION_PREVIEW + 1);
    assert_eq!(kept.preview, "ab".repeat(REPLICATION_PREVIEW));
    assert!(kept.preview_truncated);
    let hash = BinaryId::of_bytes(&[0xab; REPLICATION_PREVIEW + 1]);
    assert_eq!(kept.sha256, hash.as_str());

    let largest = packet(
        1,
        HERO,
        1,
        "rpc",
        "A.B",
        &"00".repeat(MAX_REPLICATION_PAYLOAD),
    );
    parse_replication_json(&text(&[largest])).unwrap();
    let larger = packet(
        1,
        HERO,
        1,
        "rpc",
        "A.B",
        &"00".repeat(MAX_REPLICATION_PAYLOAD + 1),
    );
    assert!(parse_replication_json(&text(&[larger.clone()])).is_err());
    assert!(parse_replication_binary(&binary(&[larger])).is_err());
    assert!(parse_replication_json(&vec![b' '; MAX_REPLICATION_BYTES + 1]).is_err());
}

#[test]
fn a_wrong_recording_is_refused() {
    let good = packet(5, HERO, 1, "rpc", "A.B", "01");
    for (name, value) in [
        ("net_id", json!(0)),
        ("net_id", Value::Null),
        ("generation", json!(0)),
        ("generation", Value::Null),
        ("kind", json!("actor")),
        ("kind", Value::Null),
        ("path", json!("")),
        ("path", json!("a\nb")),
        ("path", json!("p".repeat(MAX_REPLICATION_PATH + 1))),
        ("payload", json!("0")),
        ("payload", json!("0x01")),
        ("payload", Value::Null),
        ("timestamp_us", json!(-1)),
        ("truncated", Value::Null),
        ("position", json!([0, 0, 0])),
    ] {
        let mut wrong = good.clone();
        wrong[name] = value.clone();
        let error = parse_replication_json(&text(&[wrong])).unwrap_err();
        assert_eq!(error.code, "ReplicationTimelineInvalid", "{name} = {value}");
    }
    let earlier = packet(4, HERO, 1, "rpc", "A.B", "01");
    assert!(parse_replication_json(&text(&[good.clone(), earlier])).is_err());
    assert!(parse_replication_json(br#"{"schema": 2, "packets": []}"#).is_err());

    let bytes = binary(&[good]);
    for end in 0..bytes.len() {
        assert!(parse_replication_binary(&bytes[..end]).is_err(), "{end}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(parse_replication_binary(&longer).is_err());
    // The magic, the number of packets, the kind, the flag and the length of the payload.
    for at in [0, 11, 32, 33, 39] {
        let mut wrong = bytes.clone();
        wrong[at] = 0xff;
        assert!(parse_replication_binary(&wrong).is_err(), "{at}");
    }
}

#[test]
fn an_ambiguous_join_is_refused() {
    let (hero, rival) = live();
    let recording = timeline(&[packet(9_500, HERO, 1, "rpc", "A.B", "")]);
    let refused = |objects: &[NetObject], options| {
        let error = join_replication(&recording, objects, options).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
    };
    refused(&[bound(HERO, 1, &hero), bound(HERO, 1, &rival)], OPTIONS);
    refused(&[bound(HERO, 1, &hero), bound(RIVAL, 1, &hero)], OPTIONS);
    refused(&[bound(0, 1, &hero)], OPTIONS);
    refused(&[bound(HERO, 0, &hero)], OPTIONS);
    for (now_us, max_events) in [(9_499, 1), (10_000, 0), (10_000, MAX_OBJECT_EVENTS + 1)] {
        let options = ReplicationJoinOptions {
            now_us,
            max_events,
            ..OPTIONS
        };
        refused(&[], options);
    }
    let mut future = bound(HERO, 1, &hero);
    future.observed_us = 10_001;
    refused(&[future], OPTIONS);
}
