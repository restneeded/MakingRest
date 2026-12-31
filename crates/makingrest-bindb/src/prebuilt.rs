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
const ROBRUN_ASSEMBLY: &str = "70cf467457f22a15dfb1a8707e0ce2fa99eb630ecd891dac6b9335776419249e";
const ROBRUN_LAUNCHER: &str = "89ab65ab2bf782077184c961663a62f1cb2a8f44bde0deeb453bac0b935025c7";

/// The engine module of an exact launcher whose scene recipe is shipped. This keeps a fresh
/// launcher-led session on the same audited adapter; no path, title, or module-name guess is used.
pub fn prebuilt_engine_for_launcher(binary_id: &str) -> Option<&'static str> {
    (binary_id == ROBRUN_LAUNCHER).then_some(ROBRUN_ASSEMBLY)
}

/// Installs the adapter for `binary_id`, returning whether this exact binary has one.
pub fn apply_prebuilt_visual(db: &mut BinaryDb, binary_id: &str) -> WbResult<bool> {
    if binary_id == ROBRUN_ASSEMBLY {
        return apply_robrun(db, binary_id);
    }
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

fn apply_robrun(db: &mut BinaryDb, binary_id: &str) -> WbResult<bool> {
    let source = Source::new("prebuilt-robrun", "27459479", Provenance::Derived);
    let root = PointerPath::new(AddressRef::module_rva("UnityPlayer.dll", 0x2277bb8), vec![]);
    let finding = |key: &str| FactWrite {
        binary_id: binary_id.into(),
        kind: "finding".into(),
        key: key.into(),
        value: json!({"pointer_path": root.clone()}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: source.clone(),
        evidence: Some("robrun-27459479-gom-unity-entry".into()),
        carried_from: None,
    };
    db.record_facts(&[
        finding("robrun_camera"),
        finding("robrun_entities"),
        finding("robrun_local_player"),
    ])?;
    let bind = |role: &str, key: &str, ty: &str, path: Vec<u64>| RoleBinding {
        role: role.into(),
        source: Some(FactKey {
            kind: "finding".into(),
            key: key.into(),
        }),
        ty: Some(ty.into()),
        path,
        evidence: vec!["robrun-27459479-live-layout".into()],
        ..Default::default()
    };
    let mut roles = vec![
        (
            bind("view_matrix", "robrun_camera", "robrun_camera", vec![]),
            true,
        ),
        (
            bind("entity_list", "robrun_entities", "robrun_entities", vec![]),
            true,
        ),
        (
            RoleBinding {
                role: "list_stride".into(),
                stride: Some(8),
                evidence: vec!["robrun-27459479-live-layout".into()],
                ..Default::default()
            },
            true,
        ),
        (
            bind(
                "local_player",
                "robrun_local_player",
                "robrun_local_player",
                vec![],
            ),
            true,
        ),
    ];
    let position = FactWrite {
        binary_id: binary_id.into(),
        kind: "binding".into(),
        key: "robrun_render_position".into(),
        value: json!({"offset": 0x10}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: source.clone(),
        evidence: Some("robrun-27459479-render-position".into()),
        carried_from: None,
    };
    let rig = FactWrite {
        binary_id: binary_id.into(),
        kind: "binding".into(),
        key: "robrun_native_rig".into(),
        value: json!({"offset": 0}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: source.clone(),
        evidence: Some("robrun-27459479-native-rig".into()),
        carried_from: None,
    };
    db.record_facts(&[position, rig])?;
    roles.push((
        RoleBinding {
            role: "world_position".into(),
            source: Some(FactKey {
                kind: "binding".into(),
                key: "robrun_render_position".into(),
            }),
            ty: Some("f32[3]".into()),
            path: vec![0x58, 0x10],
            evidence: vec!["robrun-27459479-render-position".into()],
            ..Default::default()
        },
        true,
    ));
    roles.push((
        RoleBinding {
            role: "skeleton_root".into(),
            source: Some(FactKey {
                kind: "binding".into(),
                key: "robrun_native_rig".into(),
            }),
            ty: Some("robrun_rig".into()),
            path: vec![],
            evidence: vec!["robrun-27459479-native-rig".into()],
            ..Default::default()
        },
        true,
    ));
    roles.push((
        RoleBinding {
            role: "bone_links".into(),
            links: Some(vec![
                (0, 1),
                (1, 2),
                (2, 3),
                (3, 4),
                (4, 5),
                (3, 6),
                (6, 7),
                (7, 8),
                (8, 9),
                (3, 10),
                (10, 11),
                (11, 12),
                (12, 13),
                (0, 14),
                (14, 15),
                (15, 16),
                (16, 20),
                (0, 17),
                (17, 18),
                (18, 19),
                (19, 21),
            ]),
            evidence: vec!["robrun-27459479-native-rig".into()],
            ..Default::default()
        },
        true,
    ));
    for role in ["head_position", "health", "armor", "team", "name"] {
        roles.push((
            RoleBinding {
                role: role.into(),
                absent: true,
                evidence: vec!["robrun-27459479-unverified-role".into()],
                ..Default::default()
            },
            true,
        ));
    }
    db.bind_visual_roles(binary_id, roles, &source)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_robrun_launcher_selects_its_engine_adapter() {
        assert_eq!(
            prebuilt_engine_for_launcher(ROBRUN_LAUNCHER),
            Some(ROBRUN_ASSEMBLY)
        );
        assert_eq!(prebuilt_engine_for_launcher(ROBRUN_ASSEMBLY), None);
        assert_eq!(prebuilt_engine_for_launcher(CS2_CLIENT), None);
    }
}
