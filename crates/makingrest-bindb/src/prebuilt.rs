//! Exact-binary visual recipes shipped with MakingRest.
//!
//! These are adapters, not shared memory: their offsets are tied to one audited binary hash and
//! are installed locally before a scene is requested. Updated or look-alike binaries get nothing.

use crate::{BinaryDb, FactKey, FactWrite, RoleBinding};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{AddressRef, Confidence, FactStatus, PointerPath, Source, WbResult};
use serde_json::json;

const CS2_CLIENT: &str = "edbc26e5cc465fd161cd5cd6f83c2ad2e6b549adc82b198431d2df671108c1df";
const MODULE: &str = "client.dll";

/// Installs the adapter for `binary_id`, returning whether this exact binary has one.
pub fn apply_prebuilt_visual(db: &mut BinaryDb, binary_id: &str) -> WbResult<bool> {
    if binary_id != CS2_CLIENT {
        return Ok(false);
    }
    let source = Source::new("prebuilt-cs2", "27459479", Provenance::Derived);
    let finding = |key: &str, path: PointerPath| FactWrite {
        binary_id: binary_id.into(),
        kind: "finding".into(),
        key: key.into(),
        value: json!({"pointer_path": path}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: source.clone(),
        evidence: Some("cs2-27459479-live-layout".into()),
        carried_from: None,
    };
    let offset = |key: &str, offset: u64| FactWrite {
        binary_id: binary_id.into(),
        kind: "binding".into(),
        key: key.into(),
        value: json!({"offset": offset}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: source.clone(),
        evidence: Some("cs2-27459479-schema".into()),
        carried_from: None,
    };
    let global = |key, rva, offsets| {
        finding(
            key,
            PointerPath::new(AddressRef::module_rva(MODULE, rva), offsets),
        )
    };
    db.record_facts(&[
        global("cs2_view_matrix", 0x25643d0, vec![]),
        global("cs2_entity_system", 0x2714590, vec![]),
        global("cs2_local_pawn", 0x25362b8, vec![0x600]),
        offset("cs2_abs_origin", 0xc8),
        offset("cs2_health", 0x34c),
        offset("cs2_team", 0x3e7),
    ])?;

    let source_fact = |key: &str| FactKey {
        kind: if key.ends_with("origin") || key.ends_with("health") || key.ends_with("team") {
            "binding".into()
        } else {
            "finding".into()
        },
        key: key.into(),
    };
    let bind = |role: &str, key: &str, ty: &str, path: Vec<u64>| RoleBinding {
        role: role.into(),
        source: Some(source_fact(key)),
        ty: Some(ty.into()),
        path,
        evidence: vec!["cs2-27459479-live-layout".into()],
        ..Default::default()
    };
    let mut roles = vec![
        (
            bind("view_matrix", "cs2_view_matrix", "f32[16]", vec![]),
            true,
        ),
        (
            bind("entity_list", "cs2_entity_system", "source2_paged", vec![]),
            true,
        ),
        (
            RoleBinding {
                role: "list_stride".into(),
                stride: Some(8),
                evidence: vec!["cs2-27459479-live-layout".into()],
                ..Default::default()
            },
            true,
        ),
        (bind("local_player", "cs2_local_pawn", "ptr", vec![]), true),
        (
            bind(
                "world_position",
                "cs2_abs_origin",
                "f32[3]",
                vec![0x330, 0xc8],
            ),
            true,
        ),
        (bind("health", "cs2_health", "i32", vec![]), true),
        (bind("team", "cs2_team", "u8", vec![]), true),
    ];
    for role in ["head_position", "armor", "name", "skeleton_root"] {
        roles.push((
            RoleBinding {
                role: role.into(),
                absent: true,
                evidence: vec!["cs2-27459479-unverified-role".into()],
                ..Default::default()
            },
            true,
        ));
    }
    db.bind_visual_roles(binary_id, roles, &source)?;
    Ok(true)
}
