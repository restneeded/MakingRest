//! Brings what signatures locate from the earlier version of a file to the one there now.

use crate::{PeFile, Signature, find_all};
use makingrest_bindb::{BinaryDb, BinaryRow, CarryReport, carry_missing_signatures};
use makingrest_wbcore::{BinaryId, Source, TypedFailure, WbResult};
use std::path::{Path, PathBuf};

/// Carries the signatures `binary_id` does not have yet, and the visual roles they locate,
/// from the version of the file at `path` before it. An earlier version is a binary stored
/// with the same path, or one of `older`, which the caller knows to be the same module.
/// `None` when there was nothing to carry or that carry already ran to its end. One that
/// failed runs again on the next call.
pub fn relocate_signatures(
    db: &mut BinaryDb,
    path: &Path,
    binary_id: &str,
    older: &[String],
    source: &Source,
) -> WbResult<Option<CarryReport>> {
    relocate_signatures_from_copy(db, path, path, binary_id, older, source)
}

/// `relocate_signatures` for a file on another machine: `path` is its full path there, and
/// `file` a copy of it here to scan. Nothing stored names the copy.
pub fn relocate_signatures_from_copy(
    db: &mut BinaryDb,
    path: &Path,
    file: &Path,
    binary_id: &str,
    older: &[String],
    source: &Source,
) -> WbResult<Option<CarryReport>> {
    let current = path.to_string_lossy();
    // A relative path says nothing about which folder it was in.
    let here =
        |row: &BinaryRow| Path::new(&row.path).is_absolute() && same_file(&row.path, &current);
    let rows = db.binaries()?;
    // When a file already stored for this path comes back, the ones seen after it are not
    // its earlier versions.
    let seen = rows
        .iter()
        .find(|row| row.binary_id == binary_id && here(row))
        .map(|row| row.first_seen);
    // Newest first. It already has what could be carried from the ones before it.
    let mut from = None;
    for row in &rows {
        if row.binary_id != binary_id
            && seen.is_none_or(|seen| row.first_seen <= seen)
            && (older.contains(&row.binary_id) || here(row))
            && !db.facts_of_kind(&row.binary_id, "signature")?.is_empty()
        {
            from = Some(row.binary_id.clone());
            break;
        }
    }
    let Some(from) = from else {
        return Ok(None);
    };
    let mark = db.carry_mark(&from)?;
    if db.finished_carry(binary_id)?.as_ref() == Some(&mark) {
        return Ok(None);
    }
    let bytes = std::fs::read(file).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", file.display()),
            "check file permissions",
        )
    })?;
    if BinaryId::of_bytes(&bytes).0 != binary_id {
        // Replaced again since it was hashed: these are not the bytes of `binary_id`.
        return Ok(None);
    }
    let size = bytes.len() as u64;
    let scan = signature_scan(PeFile::parse(bytes)?);
    let report = carry_missing_signatures(db.conn_mut(), &from, binary_id, scan, source)?;
    db.upsert_binary(&BinaryRow {
        binary_id: binary_id.to_string(),
        path: stored_path(&current),
        size,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    })?;
    // Read again: a signature that was not found is stale now, which is a write to rom.
    let mark = db.carry_mark(&from)?;
    db.set_finished_carry(binary_id, &mark)?;
    Ok(Some(report))
}

/// The scan a carry uses: the RVA of every match in the executable sections of `pe`.
pub fn signature_scan(pe: PeFile) -> impl Fn(&[u8], &[u8]) -> Vec<u64> {
    move |bytes, mask| {
        let sig = Signature {
            bytes: bytes.to_vec(),
            mask: mask.to_vec(),
        };
        let mut matches = Vec::new();
        for section in pe.sections.iter().filter(|s| s.executable) {
            if let Some(raw) = pe.bytes_at_rva(section.rva, section.raw_size as usize) {
                for pos in find_all(raw, &sig) {
                    let rva = section.rva + pos as u64;
                    if !matches.contains(&rva) {
                        matches.push(rva);
                    }
                }
            }
        }
        matches.sort_unstable();
        matches
    }
}

pub fn same_file(a: &str, b: &str) -> bool {
    let canonical = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
    let a = canonical(a);
    let b = canonical(b);
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

/// The path to keep in a binary row, which must mean the same file from any folder.
pub fn stored_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}
