use makingrest_bindb::prebuilt::apply_prebuilt_visual;
use makingrest_bindb::restmemory::{ArtifactContext, ArtifactRole, Readiness, visual_artifact};
use makingrest_bindb::visual::Location;
use makingrest_bindb::{BinaryDb, BinaryRow, Feature};
use makingrest_wbcore::{AddressRef, PointerPath};

const CS2: &str = "edbc26e5cc465fd161cd5cd6f83c2ad2e6b549adc82b198431d2df671108c1df";
const ROBRUN: &str = "70cf467457f22a15dfb1a8707e0ce2fa99eb630ecd891dac6b9335776419249e";

#[test]
fn the_robrun_adapter_is_exact_ready_and_idempotent() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    assert!(apply_prebuilt_visual(&mut db, ROBRUN).unwrap());
    let visual = db.visual_status(ROBRUN, Feature::Overlay).unwrap();
    assert!(visual.ready(), "{visual:?}");
    let role = |name| visual.roles.iter().find(|r| r.role == name).unwrap();
    assert_eq!(role("view_matrix").ty.as_deref(), Some("robrun_camera"));
    assert_eq!(role("entity_list").ty.as_deref(), Some("robrun_entities"));
    assert_eq!(
        role("local_player").ty.as_deref(),
        Some("robrun_local_player")
    );
    assert_eq!(
        role("world_position").location,
        Location::ComponentPath {
            offsets: vec![0x68, 0x10]
        }
    );
    assert_eq!(role("health").location, Location::Absent);
    assert!(apply_prebuilt_visual(&mut db, ROBRUN).unwrap());
    assert_eq!(visual, db.visual_status(ROBRUN, Feature::Overlay).unwrap());
}

#[test]
fn the_cs2_adapter_is_exact_ready_and_idempotent() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    assert!(!apply_prebuilt_visual(&mut db, &"a".repeat(64)).unwrap());
    assert!(apply_prebuilt_visual(&mut db, CS2).unwrap());
    let visual = db.visual_status(CS2, Feature::Overlay).unwrap();
    assert!(visual.ready(), "{visual:?}");
    let role = |name| visual.roles.iter().find(|r| r.role == name).unwrap();
    assert_eq!(role("entity_list").ty.as_deref(), Some("source2_paged"));
    assert_eq!(
        role("world_position").location,
        Location::ComponentPath {
            offsets: vec![0x330, 0xc8]
        }
    );
    assert_eq!(
        role("local_player").location,
        Location::PointerPath {
            path: PointerPath::new(AddressRef::module_rva("client.dll", 0x25362b8), vec![0x600]),
        }
    );
    assert_eq!(role("health").ty.as_deref(), Some("i32"));
    assert_eq!(role("team").ty.as_deref(), Some("u8"));
    assert_eq!(role("skeleton_root").location, Location::Absent);
    assert!(apply_prebuilt_visual(&mut db, CS2).unwrap());
    assert_eq!(visual, db.visual_status(CS2, Feature::Overlay).unwrap());

    let binary = BinaryRow {
        binary_id: CS2.into(),
        path: "client.dll".into(),
        size: 1,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
        engine: Some("source".into()),
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    };
    let context = ArtifactContext {
        game_slug: "cs2",
        binary: &binary,
        evidence_digest: &"a".repeat(64),
        revision: 1,
        readiness: Readiness::ImplementedButLiveUnverified,
    };
    let facts = db.facts(CS2).unwrap();
    assert!(visual_artifact(&context, &facts, ArtifactRole::Camera).is_ok());
    assert!(visual_artifact(&context, &facts, ArtifactRole::LocalPlayer).is_ok());
    assert!(visual_artifact(&context, &facts, ArtifactRole::EntityList).is_err());
}
