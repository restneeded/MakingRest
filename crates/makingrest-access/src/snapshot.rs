//! Snapshots and diffs for goal-to-field. A snapshot stores readable, committed regions
//! (optionally only one module) so a before/after action can be compared without scanning
//! the entire address space on every step.

use crate::roots::{MemoryAccess, ModuleInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Snapshot file schema.
pub const SNAPSHOT_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRegion {
    pub base: u64,
    pub size: u64,
    pub protection: String,
    pub kind: String,
    #[serde(with = "hex_bytes")]
    pub bytes: Vec<u8>,
}

/// Memory a snapshot should hold but could not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedRange {
    pub base: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema: u32,
    pub tag: String,
    pub pid: u32,
    /// When the process behind `pid` started, which tells one launch from another that
    /// was given the same pid. [`snapshot`] leaves it empty for the caller that holds the
    /// process to fill in. Older snapshot files do not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<u64>,
    /// What the memory was read through: `process`, `configured_bridge`, or another root's
    /// name. [`snapshot`] leaves it empty for the caller that chose the root to fill in.
    /// Older snapshot files do not have it, so their provider is unknown. [`diff`] rejects two
    /// snapshots whose known providers differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_id: Option<String>,
    pub taken_at: u64,
    pub modules: Vec<ModuleInfo>,
    pub regions: Vec<SnapshotRegion>,
    pub bytes: u64,
    /// Whether a size limit left memory out.
    pub truncated: bool,
    /// Memory within the limits that could not be read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedRange>,
}

/// What a snapshot that is not one of raw memory says it is.
#[derive(Deserialize)]
struct SnapshotKind {
    kind: Option<String>,
}

/// What a snapshot of any kind says about the process it was taken from.
pub(crate) struct Origin<'a> {
    pub tag: &'a str,
    pub pid: u32,
    pub process_start_time: Option<u64>,
    pub provider: Option<&'a str>,
    pub binary_id: Option<&'a str>,
    pub modules: &'a [ModuleInfo],
    /// The command that takes such a snapshot.
    pub command: &'static str,
}

impl Snapshot {
    fn origin(&self) -> Origin<'_> {
        Origin {
            tag: &self.tag,
            pid: self.pid,
            process_start_time: self.process_start_time,
            provider: self.provider.as_deref(),
            binary_id: self.binary_id.as_deref(),
            modules: &self.modules,
            command: "mem snap",
        }
    }

    pub fn save(&self, path: &Path) -> WbResult<()> {
        save_json(self, path)
    }

    pub fn load(path: &Path) -> WbResult<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            TypedFailure::new(
                "SnapshotReadFailed",
                format!("could not read snapshot {}: {e}", path.display()),
                "run `makingrest-wb mem snap` again",
            )
        })?;
        serde_json::from_str(&text).map_err(|e| {
            if let Ok(SnapshotKind { kind: Some(kind) }) = serde_json::from_str(&text) {
                return TypedFailure::new(
                    "SnapshotKindMismatch",
                    format!(
                        "snapshot {} is a `{kind}` snapshot, not one of raw memory",
                        path.display()
                    ),
                    "compare snapshots of `mem unity-snapshot` with `makingrest-wb mem unity-diff`, and take raw ones with `mem snap`",
                );
            }
            TypedFailure::new(
                "SnapshotInvalid",
                format!("snapshot {} is not valid JSON: {e}", path.display()),
                "run `makingrest-wb mem snap` again",
            )
        })
    }
}

/// Saves a snapshot of any kind. If that fails, the one that was at `path` is kept.
pub(crate) fn save_json(snapshot: &impl Serialize, path: &Path) -> WbResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            TypedFailure::new(
                "SnapshotWriteFailed",
                format!("could not create {}: {e}", parent.display()),
                "check the workbench folder is writable",
            )
        })?;
    }
    let text = serde_json::to_string(snapshot).map_err(|e| {
        TypedFailure::new("SnapshotWriteFailed", e.to_string(), "report this as a bug")
    })?;
    // Written beside the target then renamed, so a failed save keeps the old snapshot.
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(TypedFailure::new(
            "SnapshotWriteFailed",
            format!("could not write {}: {e}", tmp.display()),
            "check the workbench folder is writable",
        ));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(TypedFailure::new(
            "SnapshotWriteFailed",
            format!("could not replace {}: {e}", path.display()),
            "close anything holding the snapshot and try again",
        ));
    }
    Ok(())
}

/// Captures readable committed regions. `module` limits capture to one module's range;
/// `max_region_bytes` clips a single region and `max_total_bytes` stops the snapshot. A
/// region larger than the root can read at once is read in parts. Memory that cannot be read
/// is listed in `skipped`, but a bridge that stops working fails the snapshot.
pub fn snapshot(
    root: &dyn MemoryAccess,
    tag: &str,
    binary_id: Option<String>,
    module: Option<&str>,
    max_region_bytes: usize,
    max_total_bytes: usize,
) -> WbResult<Snapshot> {
    let modules = root.modules().unwrap_or_default();
    let range = match module {
        Some(name) => {
            let m = crate::roots::find_module(&modules, name)?;
            Some((m.base, m.base.saturating_add(m.size)))
        }
        None => None,
    };
    let regions = root.regions()?;
    let mut out = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    let mut skipped = Vec::new();
    for region in regions {
        if total >= max_total_bytes {
            truncated = true;
            break;
        }
        if !region.readable() || region.protection.contains("guard") || region.size == 0 {
            continue;
        }
        let (start, end) = match range {
            Some((lo, hi)) => {
                let s = region.base.max(lo);
                let e = region.base.saturating_add(region.size).min(hi);
                if e <= s {
                    continue;
                }
                (s, e)
            }
            None => (region.base, region.base.saturating_add(region.size)),
        };
        let mut want = (end - start) as usize;
        if want > max_region_bytes {
            want = max_region_bytes;
            truncated = true;
        }
        if total + want > max_total_bytes {
            want = max_total_bytes - total;
            truncated = true;
        }
        if want == 0 {
            continue;
        }
        for (base, bytes) in read_parts(root, start, want, &mut skipped)? {
            total += bytes.len();
            out.push(SnapshotRegion {
                base,
                size: bytes.len() as u64,
                protection: region.protection.clone(),
                kind: region.kind.clone(),
                bytes,
            });
        }
    }
    Ok(Snapshot {
        schema: SNAPSHOT_SCHEMA,
        tag: tag.to_string(),
        pid: root.info().pid.unwrap_or(0),
        process_start_time: None,
        provider: None,
        binary_id,
        taken_at: makingrest_wbcore::error::now_ms(),
        modules,
        regions: out,
        bytes: total as u64,
        truncated,
        skipped,
    })
}

/// Reads `len` bytes at `start` in parts the root can return. Gives each unbroken run of
/// bytes with its address, and adds what could not be read to `skipped`.
fn read_parts(
    root: &dyn MemoryAccess,
    start: u64,
    len: usize,
    skipped: &mut Vec<SkippedRange>,
) -> WbResult<Vec<(u64, Vec<u8>)>> {
    let mut runs: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut done = 0;
    while done < len {
        let at = start + done as u64;
        let want = (len - done).min(root.max_read().max(1));
        let bytes = match root.read(at, want) {
            Ok(bytes) => bytes,
            // The bridge itself failed, so nothing after this can be read either.
            Err(e) if e.code.starts_with("Bridge") => return Err(e),
            Err(_) => Vec::new(),
        };
        let got = bytes.len();
        if got < want {
            skipped.push(SkippedRange {
                base: at + got as u64,
                size: (want - got) as u64,
            });
        }
        match runs.last_mut() {
            Some((base, run)) if *base + run.len() as u64 == at => run.extend(bytes),
            _ if got > 0 => runs.push((at, bytes)),
            _ => {}
        }
        done += want;
    }
    Ok(runs)
}

/// Which changes to report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffFilter {
    /// Minimum absolute integer delta. Default 1.
    #[serde(default = "one")]
    pub int_delta_min: u64,
    /// Minimum absolute float difference. Default 0.0001.
    #[serde(default = "float_eps")]
    pub float_eps: f32,
    /// Report pointer-looking values. Default true.
    #[serde(default = "yes")]
    pub pointers: bool,
    /// Maximum results. Default 256.
    #[serde(default = "max_results")]
    pub max_results: usize,
    /// Restrict reporting to one module name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
}

fn one() -> u64 {
    1
}
fn float_eps() -> f32 {
    0.0001
}
fn yes() -> bool {
    true
}
fn max_results() -> usize {
    256
}

impl Default for DiffFilter {
    fn default() -> Self {
        Self {
            int_delta_min: 1,
            float_eps: 0.0001,
            pointers: true,
            max_results: 256,
            module: None,
        }
    }
}

/// One changed address. Values are interpreted as both u32 and f32 at the same address.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub address: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rva: Option<u64>,
    pub size: u32,
    pub old: u32,
    pub new: u32,
    pub delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_f32: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_f32: Option<f32>,
    pub pointer_like: bool,
}

/// Returned when two snapshots have no qualifying change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoChange {
    pub regions_scanned: usize,
    pub bytes_compared: u64,
}

/// Whether two snapshots are known to come from one launch of the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMatch {
    /// Both recorded the same process start time.
    Verified,
    /// At least one has no start time, so they may be from different launches.
    Unverified,
}

impl LaunchMatch {
    /// What to tell the reader of a comparison that could not be checked.
    pub fn warning(self) -> Option<&'static str> {
        match self {
            Self::Verified => None,
            Self::Unverified => Some(
                "these snapshots may come from different launches: at least one has no process \
                 start time; recapture both while the game runs, not through DMA, to be sure",
            ),
        }
    }
}

/// Result of comparing two snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffResult {
    pub launch: LaunchMatch,
    pub changes: Vec<Change>,
    pub regions_scanned: usize,
    pub bytes_compared: u64,
    pub addresses_scanned: u64,
    /// Modules only the second snapshot has. One that moved is in both lists. Memory either
    /// list covers is left out of the comparison, since it held different things.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules_loaded: Vec<ModuleInfo>,
    /// Modules only the first snapshot has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules_unloaded: Vec<ModuleInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_change: Option<NoChange>,
}

/// Compares the memory both snapshots hold, wherever their regions start and end: a heap
/// that grew or a page whose protection changed moves the edges but not the data. Aligned
/// 4-byte values are filtered by integer delta, float epsilon, and pointer shape.
pub fn diff(before: &Snapshot, after: &Snapshot, filter: &DiffFilter) -> WbResult<DiffResult> {
    let launch = ensure_compatible(before, after)?;
    let modules_loaded = missing_from(&after.modules, &before.modules);
    let modules_unloaded = missing_from(&before.modules, &after.modules);
    let module_filter = filter.module.as_deref().map(|s| s.to_ascii_lowercase());
    if let Some(want) = &module_filter
        && let Some(changed) = modules_loaded
            .iter()
            .chain(&modules_unloaded)
            .find(|m| m.name.to_ascii_lowercase() == *want)
    {
        return Err(module_mismatch(
            [&before.tag, &after.tag],
            &[changed],
            "recapture both snapshots while the module stays loaded",
        ));
    }
    let mut changes = Vec::new();
    let mut regions_scanned = 0usize;
    let mut bytes_compared = 0u64;
    let mut addresses_scanned = 0u64;
    let shared = shared_ranges(before, after, &modules_loaded, &modules_unloaded);
    for (base, old, new) in shared {
        let len = old.len();
        regions_scanned += 1;
        bytes_compared += len as u64;
        for off in (0..=len - 4).step_by(4) {
            addresses_scanned += 1;
            let ob = &old[off..off + 4];
            let nb = &new[off..off + 4];
            if ob == nb {
                continue;
            }
            let old_u = u32::from_le_bytes(ob.try_into().unwrap());
            let new_u = u32::from_le_bytes(nb.try_into().unwrap());
            let old_f = f32::from_le_bytes(ob.try_into().unwrap());
            let new_f = f32::from_le_bytes(nb.try_into().unwrap());
            let addr = base + off as u64;
            if let Some(want) = &module_filter {
                let name = module_at(&before.modules, addr)
                    .map(|m| m.name.to_ascii_lowercase())
                    .unwrap_or_default();
                if &name != want {
                    continue;
                }
            }
            let int_delta = (new_u as i64) - (old_u as i64);
            let int_hit = (int_delta.unsigned_abs()) >= filter.int_delta_min.max(1);
            let float_hit = old_f.is_finite()
                && new_f.is_finite()
                && old_f != new_f
                && ((new_f - old_f).abs()) >= filter.float_eps;
            let pointer_like = filter.pointers && looks_like_pointer(old, new, off, len);
            if !(int_hit || float_hit || pointer_like) {
                continue;
            }
            let module = module_at(&before.modules, addr).cloned();
            changes.push(Change {
                address: addr,
                module: module.as_ref().map(|m| m.name.clone()),
                rva: module.as_ref().map(|m| addr - m.base),
                size: 4,
                old: old_u,
                new: new_u,
                delta: int_delta,
                old_f32: old_f.is_finite().then_some(old_f),
                new_f32: new_f.is_finite().then_some(new_f),
                pointer_like,
            });
            if changes.len() >= filter.max_results {
                break;
            }
        }
        if changes.len() >= filter.max_results {
            break;
        }
    }
    changes.sort_by_key(|c| c.address);
    let no_change = if changes.is_empty() {
        Some(NoChange {
            regions_scanned,
            bytes_compared,
        })
    } else {
        None
    };
    Ok(DiffResult {
        launch,
        changes,
        regions_scanned,
        bytes_compared,
        addresses_scanned,
        modules_loaded,
        modules_unloaded,
        no_change,
    })
}

/// The modules of `list` that `other` does not have at the same place.
fn missing_from(list: &[ModuleInfo], other: &[ModuleInfo]) -> Vec<ModuleInfo> {
    list.iter()
        .filter(|m| !other.contains(m))
        .cloned()
        .collect()
}

/// The address ranges both snapshots captured, with the bytes each one has there. Ranges
/// start on a 4-byte boundary, hold at least one value, and leave out changed modules.
fn shared_ranges<'a>(
    before: &'a Snapshot,
    after: &'a Snapshot,
    loaded: &[ModuleInfo],
    unloaded: &[ModuleInfo],
) -> Vec<(u64, &'a [u8], &'a [u8])> {
    let end = |r: &SnapshotRegion| r.base.saturating_add(r.bytes.len() as u64);
    let mut changed: Vec<(u64, u64)> = loaded
        .iter()
        .chain(unloaded)
        .map(|m| (m.base, m.base.saturating_add(m.size)))
        .collect();
    changed.sort_unstable();
    let mut new_regions: Vec<&SnapshotRegion> = after.regions.iter().collect();
    new_regions.sort_by_key(|r| r.base);
    let mut out = Vec::new();
    for old in &before.regions {
        let first = new_regions.partition_point(|new| end(new) <= old.base);
        for new in new_regions[first..]
            .iter()
            .take_while(|new| new.base < end(old))
        {
            // An image where private memory was is a new mapping, not a changed value.
            if old.kind != new.kind {
                continue;
            }
            let stop = end(old).min(end(new));
            let mut push = |from: u64, to: u64| {
                let from = from.next_multiple_of(4);
                if to >= from.saturating_add(4) {
                    let part = |r: &'a SnapshotRegion| {
                        &r.bytes[(from - r.base) as usize..(to - r.base) as usize]
                    };
                    out.push((from, part(old), part(new)));
                }
            };
            let mut from = old.base.max(new.base);
            for (lo, hi) in &changed {
                if *hi <= from || *lo >= stop {
                    continue;
                }
                push(from, *lo);
                from = *hi;
            }
            push(from, stop);
        }
    }
    out
}

fn ensure_compatible(before: &Snapshot, after: &Snapshot) -> WbResult<LaunchMatch> {
    if before.schema != SNAPSHOT_SCHEMA || after.schema != SNAPSHOT_SCHEMA {
        return Err(TypedFailure::new(
            "SnapshotSchemaMismatch",
            format!(
                "snapshot schemas {} and {} are not supported; expected {}",
                before.schema, after.schema, SNAPSHOT_SCHEMA
            ),
            "recapture both snapshots with this version of MakingRest",
        ));
    }
    ensure_same_origin(&before.origin(), &after.origin())
}

/// Refuses two snapshots of different targets, launches, providers or modules.
pub(crate) fn ensure_same_origin(before: &Origin, after: &Origin) -> WbResult<LaunchMatch> {
    if before.pid != after.pid || before.binary_id != after.binary_id {
        return Err(TypedFailure::new(
            "SnapshotTargetMismatch",
            format!(
                "snapshots `{}` and `{}` come from different targets",
                before.tag, after.tag
            ),
            "diff snapshots captured from the same process and binary",
        ));
    }
    let launch = match (before.process_start_time, after.process_start_time) {
        (Some(first), Some(second)) if first == second => LaunchMatch::Verified,
        (Some(_), Some(_)) => {
            return Err(TypedFailure::new(
                "SnapshotLaunchMismatch",
                format!(
                    "snapshots `{}` and `{}` come from different launches that had the same pid",
                    before.tag, after.tag
                ),
                "recapture both snapshots while the same game process is running",
            ));
        }
        _ => LaunchMatch::Unverified,
    };
    // Providers can differ in what they reach, which would look like changed memory. An older
    // file does not say what it was read through, so only two known providers can disagree.
    if let (Some(first), Some(second)) = (before.provider, after.provider)
        && first != second
    {
        return Err(TypedFailure::new(
            "SnapshotProviderMismatch",
            format!(
                "snapshot `{}` was read through {first} and `{}` through {second}",
                before.tag, after.tag
            ),
            "recapture both snapshots through the same provider",
        ));
    }
    // A running game loads and unloads modules, which `diff` allows for. Without proof of one
    // launch the difference may be another launch, and an empty list is one that could not
    // be read.
    let unlisted = before.modules.is_empty() != after.modules.is_empty();
    if before.modules != after.modules && (launch != LaunchMatch::Verified || unlisted) {
        let loaded = missing_from(after.modules, before.modules);
        let unloaded = missing_from(before.modules, after.modules);
        return Err(module_mismatch(
            [before.tag, after.tag],
            &loaded.iter().chain(&unloaded).collect::<Vec<_>>(),
            &format!(
                "recapture both snapshots with `makingrest-wb {}` while the game runs",
                before.command
            ),
        ));
    }
    Ok(launch)
}

fn module_mismatch([before, after]: [&str; 2], changed: &[&ModuleInfo], fix: &str) -> TypedFailure {
    let mut names: Vec<&str> = changed.iter().map(|m| m.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let more = names.len().saturating_sub(5);
    names.truncate(5);
    let mut list = names.join(", ");
    if more > 0 {
        list.push_str(&format!(" and {more} more"));
    }
    if list.is_empty() {
        list = "the order they are listed in".into();
    }
    TypedFailure::new(
        "SnapshotModuleMismatch",
        format!("snapshots `{before}` and `{after}` have different loaded modules: {list}"),
        fix,
    )
}

fn looks_like_pointer(old: &[u8], new: &[u8], off: usize, len: usize) -> bool {
    if off + 8 > len {
        return false;
    }
    let o = u64::from_le_bytes(old[off..off + 8].try_into().unwrap());
    let n = u64::from_le_bytes(new[off..off + 8].try_into().unwrap());
    let plausible = |v: u64| (0x1_0000..=0x0000_7fff_ffff_ffff).contains(&v) && v.is_multiple_of(8);
    o != n && (plausible(n) || plausible(o))
}

fn module_at(modules: &[ModuleInfo], addr: u64) -> Option<&ModuleInfo> {
    modules
        .iter()
        .filter(|m| addr >= m.base && addr < m.base.saturating_add(m.size))
        .max_by_key(|m| m.base)
}

/// Hex encoding for snapshot bytes (kept in one place so files stay readable).
mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&makingrest_wbcore::ids::hex(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        makingrest_wbcore::ids::unhex(&text).map_err(serde::de::Error::custom)
    }
}
