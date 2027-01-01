//! The current facts of a binary, joined with what the cached shared snapshot says of it.
//!
//! Shared artifacts are shown as facts each time they are read and are never stored as facts.
//! Such a fact has a negative id and no source, so nothing can update it or share it again.
//! What the snapshot has of a role decides over the local fact: a usable artifact takes its
//! place, and one that is not usable makes it stale.

use crate::facts::{self, BinaryRow, FactRecord, db_err};
use crate::restmemory::{
    ArtifactEnvelope, ArtifactRole, ArtifactValue, LayoutValue, SignatureValue, check_shared,
    file_name, is_sha256,
};
use crate::shared;
use crate::visual::{self, FactKey, RoleBinding};
use makingrest_wbcore::address::{AddressRef, PointerPath};
use makingrest_wbcore::ids::{hex, unhex};
use makingrest_wbcore::{Confidence, FactStatus, TypedFailure};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Why a local fact is stale that the shared snapshot has no usable artifact for.
const WITHDRAWN: &str = "the shared artifact of it is withdrawn, expired, or in conflict";
const SIGNATURE: &str = "signature";

/// Whether the snapshot, and not the local DB, made this fact stale.
pub(crate) fn is_withdrawn(fact: &FactRecord) -> bool {
    fact.stale && fact.stale_reason.as_deref() == Some(WITHDRAWN)
}

/// Whether the fact is only a view of a shared artifact.
pub(crate) fn is_shared(fact: &FactRecord) -> bool {
    fact.id < 0
}

/// The current facts of a binary, or those of `kind`, in the order of the local ones.
pub(crate) fn facts(
    conn: &Connection,
    binary_id: &str,
    kind: Option<&str>,
) -> Result<Vec<FactRecord>, TypedFailure> {
    // Validity windows are in Unix seconds.
    let now = makingrest_wbcore::error::now_ms() / 1000;
    facts_at(conn, binary_id, kind, now as i64)
}

fn facts_at(
    conn: &Connection,
    binary_id: &str,
    kind: Option<&str>,
    now: i64,
) -> Result<Vec<FactRecord>, TypedFailure> {
    let _tx = shared::read_transaction(conn)?;
    let mut facts = match kind {
        Some(kind) => facts::facts_of_kind(conn, binary_id, kind)?,
        None => facts::facts_for(conn, binary_id)?,
    };
    // Nothing is shared of a binary that is not named by its hash.
    if !is_sha256(binary_id) {
        return Ok(facts);
    }
    let heads = shared::heads(conn, binary_id, None)?;
    if heads.is_empty() {
        return Ok(facts);
    }
    let stored = stored_binary(conn, binary_id)?;
    let mut slots: BTreeMap<(&str, &str), Vec<&ArtifactEnvelope>> = BTreeMap::new();
    for head in heads.iter().filter(|head| is_of(head, stored.as_ref())) {
        let slot = (head.artifact_role.as_str(), head.artifact_key.as_str());
        slots.entry(slot).or_default().push(head);
    }
    // The first digits of the hash keep the ids of two binaries apart.
    let first = i64::from_str_radix(&binary_id[..8], 16).unwrap_or_default() << 16;
    let mut id = -1 - first;
    for ((_, key), heads) in slots {
        let artifact = heads[0];
        let Some(replaces) = local_keys(artifact.artifact_role, key) else {
            continue;
        };
        // The game is not known here. When two games disagree on one binary, neither counts.
        let usable = heads.iter().all(|head| {
            head.artifact_value == artifact.artifact_value && usable(head, stored.as_ref(), now)
        });
        if !usable {
            for fact in &mut facts {
                if replaces
                    .iter()
                    .any(|(k, key)| fact.kind == *k && fact.key == *key)
                {
                    fact.stale = true;
                    fact.stale_reason = Some(WITHDRAWN.into());
                }
            }
            continue;
        }
        // Its joints mean nothing without a local skeleton that has a bone index for each.
        if matches!(artifact.artifact_value, ArtifactValue::SkeletonRecipe(_))
            && !has_semantic_rig(conn, binary_id)?
        {
            continue;
        }
        let mut made = Vec::new();
        for (kind, key, value) in projected(artifact, key).unwrap_or_default() {
            made.push(record(artifact, id, kind, key, value));
            id -= 1;
        }
        // An artifact that no role can be read with leaves the local facts as they are.
        let role = made.last().and_then(visual::role_name);
        if role.is_some_and(|role| !visual::accepts(role, &made)) {
            continue;
        }
        for fact in made {
            if kind.is_some_and(|kind| kind != fact.kind) {
                continue;
            }
            let local = facts
                .iter()
                .position(|f| f.kind == fact.kind && f.key == fact.key);
            match local {
                // The local one also has where it matches, which is not shared.
                Some(at) if fact.kind == SIGNATURE && confirms(&facts[at], &fact) => {}
                Some(at) => facts[at] = fact,
                None => facts.push(fact),
            }
        }
    }
    facts.sort_by_cached_key(|f| (f.kind.to_ascii_lowercase(), f.key.to_ascii_lowercase()));
    Ok(facts)
}

/// Whether the binary has a confirmed and usable local skeleton whose bone indexes are the
/// places of the semantic joints. It reads the facts of every kind, because those that were
/// asked for can lack the skeleton or the fact that locates it.
fn has_semantic_rig(conn: &Connection, binary_id: &str) -> Result<bool, TypedFailure> {
    let status = visual::status_of(&facts::facts_for(conn, binary_id)?);
    Ok(status.roles.iter().any(|role| {
        role.role == "skeleton_root"
            && role.status == FactStatus::Confirmed
            && role.ty.as_deref() == Some(visual::ROBRUN_RIG)
    }))
}

/// Identifies what the snapshot changes of the signatures of a binary. `None` when it
/// changes nothing.
pub(crate) fn signature_mark(
    conn: &Connection,
    binary_id: &str,
) -> Result<Option<String>, TypedFailure> {
    let facts = facts(conn, binary_id, Some(SIGNATURE))?;
    let mut changed = facts
        .iter()
        .filter(|f| is_shared(f) || is_withdrawn(f))
        .peekable();
    if changed.peek().is_none() {
        return Ok(None);
    }
    let mut hasher = DefaultHasher::new();
    for fact in changed {
        (&fact.key, fact.stale, fact.value.to_string()).hash(&mut hasher);
    }
    Ok(Some(format!("{:016x}", hasher.finish())))
}

fn stored_binary(conn: &Connection, binary_id: &str) -> Result<Option<BinaryRow>, TypedFailure> {
    conn.query_row(
        "SELECT path, size, arch FROM binaries WHERE binary_id = ?1",
        [binary_id],
        |r| {
            Ok(BinaryRow {
                binary_id: binary_id.to_string(),
                path: r.get(0)?,
                size: r.get::<_, i64>(1)? as u64,
                arch: r.get(2)?,
                image_base: None,
                pe_timestamp: None,
                engine: None,
                anti_cheat: None,
                first_seen: 0,
                updated_at: 0,
            })
        },
    )
    .optional()
    .map_err(db_err("read binary"))
}

/// Whether the artifact is of the module and architecture the DB knows the binary by. The DB
/// does not know them of every binary, and then its hash alone decides.
fn is_of(artifact: &ArtifactEnvelope, stored: Option<&BinaryRow>) -> bool {
    stored.is_none_or(|row| {
        (row.path.is_empty() || file_name(&row.path) == artifact.module_name)
            && row.arch.as_ref().is_none_or(|arch| *arch == artifact.arch)
    })
}

fn usable(artifact: &ArtifactEnvelope, stored: Option<&BinaryRow>, now: i64) -> bool {
    let size = stored.map(|row| row.size).filter(|size| *size != 0);
    check_shared(artifact, size.unwrap_or(artifact.byte_size), now).is_ok()
}

/// The kinds and keys of the local facts that say the same as the artifact with this key.
/// `None` when facts cannot say it.
fn local_keys(role: ArtifactRole, artifact_key: &str) -> Option<Vec<(&'static str, String)>> {
    let name = artifact_key
        .strip_prefix(role.as_str())?
        .strip_prefix('/')?;
    let names: &[&str] = match (role, name) {
        (ArtifactRole::Signature, _) => return Some(vec![(SIGNATURE, name.into())]),
        (ArtifactRole::Camera, "view_matrix")
        | (ArtifactRole::LocalPlayer, "local_player")
        | (ArtifactRole::Visibility, "visibility")
        | (ArtifactRole::BoneLink, "bone_links") => &[name],
        (ArtifactRole::EntityList, "entity_list") => &["entity_list", "list_stride"],
        _ => return None,
    };
    let binding = |name: &&str| ("binding", format!("visual::{name}"));
    Some(names.iter().map(binding).collect())
}

type Parts = Vec<(&'static str, String, Value)>;

/// The kind, key, and value of each fact of the artifact, the role's own binding last. It is
/// the inverse of what `restmemory` makes from facts. `None` when no facts can say it.
fn projected(artifact: &ArtifactEnvelope, artifact_key: &str) -> Option<Parts> {
    let (_, name) = artifact_key.split_once('/')?;
    let mut parts = Vec::new();
    let bind = |parts: &mut Parts, name: &str, binding: RoleBinding| {
        let binding = RoleBinding {
            role: name.into(),
            ..binding
        };
        let value = serde_json::to_value(binding).ok()?;
        parts.push(("binding", format!("visual::{name}"), value));
        Some(())
    };
    match &artifact.artifact_value {
        ArtifactValue::Signature(signature) => {
            let value = signature_value(signature, &artifact.module_name);
            parts.push((SIGNATURE, name.into(), value));
        }
        ArtifactValue::BoneLinks(value) => {
            let binding = RoleBinding {
                links: Some(value.links.iter().map(|&[a, b]| (a, b)).collect()),
                ..Default::default()
            };
            bind(&mut parts, name, binding)?;
        }
        // The caller has checked that these are the bone indexes of the local skeleton.
        ArtifactValue::SkeletonRecipe(recipe) => {
            let links = recipe.links.iter().map(|&[a, b]| (a as u32, b as u32));
            let binding = RoleBinding {
                links: Some(links.collect()),
                joint_names: recipe.joint_names.clone(),
                ..Default::default()
            };
            bind(&mut parts, name, binding)?;
        }
        ArtifactValue::Layout(layout) => {
            let (kind, value, ty, path) = located(artifact, layout)?;
            if artifact.artifact_role == ArtifactRole::EntityList {
                let stride = Some(layout.stride?);
                let binding = RoleBinding {
                    stride,
                    ..Default::default()
                };
                bind(&mut parts, "list_stride", binding)?;
            }
            let key = format!("shared::{name}");
            parts.push((kind, key.clone(), value));
            let binding = RoleBinding {
                source: Some(FactKey {
                    kind: kind.into(),
                    key,
                }),
                ty: Some(ty.into()),
                path,
                ..Default::default()
            };
            bind(&mut parts, name, binding)?;
        }
        ArtifactValue::BufferSelector(_) | ArtifactValue::Composition(_) => return None,
    }
    Some(parts)
}

/// The kind and value of the fact that locates the data of a layout, the type of what is
/// there, and the path through the entity's components.
fn located(
    artifact: &ArtifactEnvelope,
    layout: &LayoutValue,
) -> Option<(&'static str, Value, &'static str, Vec<u64>)> {
    let role = artifact.artifact_role;
    let square = |n: Option<u64>| n.is_none() || (role == ArtifactRole::Camera && n == Some(4));
    if layout.index.is_some()
        || layout.count.is_some()
        || layout.matrix.is_some()
        || !(square(layout.rows) && square(layout.columns))
        || (layout.stride.is_some() && role != ArtifactRole::EntityList)
    {
        return None;
    }
    let first = u64::try_from(layout.offset?).ok()?;
    let rest = layout.offsets.iter().flatten();
    let mut rest: Vec<u64> = rest
        .map(|&offset| u64::try_from(offset).ok())
        .collect::<Option<_>>()?;
    if role == ArtifactRole::Visibility {
        let field = rest.last().copied().unwrap_or(first);
        if !rest.is_empty() {
            rest.insert(0, first);
        }
        // Any value of the byte but 0 is visible.
        return Some(("field", json!({"offset": field, "ty": "u8"}), "u8", rest));
    }
    // A last offset of 0 is of a place that holds a pointer to the data.
    let pointer = rest.last() == Some(&0);
    let ty = match role {
        ArtifactRole::Camera => "f32[16]",
        ArtifactRole::EntityList if !pointer => "inline",
        ArtifactRole::EntityList | ArtifactRole::LocalPlayer if pointer => {
            rest.pop();
            "ptr"
        }
        _ => return None,
    };
    let base = AddressRef::module_rva(artifact.module_name.as_str(), first);
    Some(if rest.is_empty() {
        ("binding", json!({"address": base}), ty, rest)
    } else {
        let path = PointerPath::new(base, rest);
        ("finding", json!({"pointer_path": path}), ty, Vec::new())
    })
}

/// It has no `anchor_rva`: a shared signature does not say where it matches.
fn signature_value(signature: &SignatureValue, module: &str) -> Value {
    let part = |of: fn(&Option<u8>) -> u8| hex(&signature.bytes.iter().map(of).collect::<Vec<_>>());
    let mut value = json!({
        "bytes": part(|byte| byte.unwrap_or_default()),
        "mask": part(|byte| if byte.is_some() { 0xFF } else { 0 }),
        "module_hint": module,
    });
    if let Some(offset) = signature.offset {
        value["offset"] = json!(offset);
    }
    value
}

/// Whether a local signature is current and matches the same bytes as the shared one. What a
/// wildcard stands for can differ.
fn confirms(local: &FactRecord, shared: &FactRecord) -> bool {
    let pattern = |fact: &FactRecord| {
        let part = |name| unhex(fact.value.get(name)?.as_str()?).ok();
        let (bytes, mask) = (part("bytes")?, part("mask")?);
        let masked = bytes.iter().zip(&mask).map(|(byte, mask)| byte & mask);
        (bytes.len() == mask.len()).then(|| (masked.collect::<Vec<_>>(), mask.clone()))
    };
    !local.stale
        && local.status != FactStatus::Refuted
        && pattern(local).is_some_and(|local| Some(local) == pattern(shared))
}

fn record(
    artifact: &ArtifactEnvelope,
    id: i64,
    kind: &str,
    key: String,
    value: Value,
) -> FactRecord {
    FactRecord {
        id,
        binary_id: artifact.binary_sha256.clone(),
        kind: kind.into(),
        key,
        value,
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        revision: u32::try_from(artifact.revision).unwrap_or(u32::MAX),
        created_at: 0,
        updated_at: 0,
        carried_from: None,
        stale: false,
        stale_reason: None,
        sources: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BinaryDb;

    #[test]
    fn a_shared_fact_is_there_only_inside_its_window() {
        let id = "a".repeat(64);
        let artifact = json!({
            "schema_version": 1, "game_slug": "example-game", "binary_sha256": id,
            "module_name": "game.exe", "arch": "x64", "byte_size": 4096, "engine": "unreal",
            "artifact_role": "camera", "artifact_key": "camera/view_matrix",
            "artifact_value": {"offset": 4096}, "evidence_digest": "c".repeat(64),
            "revision": 1, "supersedes": null, "readiness": "validated",
            "valid_from": 10, "valid_until": 20,
        });
        let artifact = ArtifactEnvelope::from_json(&artifact.to_string()).unwrap();
        let mut db = BinaryDb::open_in_memory().unwrap();
        db.replace_shared_snapshot(1, &[artifact]).unwrap();
        for (now, count) in [(9, 0), (10, 2), (19, 2), (20, 0)] {
            assert_eq!(facts_at(db.conn(), &id, None, now).unwrap().len(), count);
        }
    }
}
