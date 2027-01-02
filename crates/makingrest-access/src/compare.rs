//! Reads the same range at several bases a few times and says at which offsets the bases agree,
//! and at which the values stay or change. It only reads, and shows no values: to see one, read it.
//! A [`Tape`] keeps what was read, so the same comparison can be made again without the target.

use crate::roots::{MemoryAccess, RootInfo};
use crate::unity::plausible_pointer;
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{AddressRef, TypedFailure, WbResult, now_ms};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The most bases of one comparison.
pub const MAX_COMPARE_BASES: usize = 16;
/// The most bytes read at each base.
pub const MAX_COMPARE_LEN: usize = 4096;
/// The most samples of one comparison.
pub const MAX_COMPARE_SAMPLES: usize = 8;
/// The longest wait between two samples.
pub const MAX_COMPARE_INTERVAL_MS: u64 = 5_000;
/// The most rows of one page.
pub const MAX_COMPARE_ROWS: usize = 64;

/// Tape file schema.
pub const TAPE_SCHEMA: u32 = 1;
/// The largest tape file. The bytes of the largest plan take a quarter of it.
pub const MAX_TAPE_BYTES: u64 = 4 * 1024 * 1024;
/// The longest label of a base or sample.
pub const MAX_TAPE_LABEL_BYTES: usize = 256;

/// What can be read is decided by page, so a range that crosses into another is split there.
const PAGE: u64 = 0x1000;

/// What to compare. It can only be made within the limits, so before a target is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SavedPlan", into = "SavedPlan")]
pub struct ComparePlan {
    bases: usize,
    len: usize,
    width: usize,
    samples: usize,
    interval: Duration,
}

/// A plan as a tape has it. It is checked like any other when it is loaded.
#[derive(Serialize, Deserialize)]
struct SavedPlan {
    bases: usize,
    len: u64,
    width: usize,
    samples: usize,
    interval_ms: u64,
}

impl From<ComparePlan> for SavedPlan {
    fn from(plan: ComparePlan) -> Self {
        Self {
            bases: plan.bases,
            len: plan.len as u64,
            width: plan.width,
            samples: plan.samples,
            interval_ms: plan.interval.as_millis() as u64,
        }
    }
}

impl TryFrom<SavedPlan> for ComparePlan {
    type Error = TypedFailure;

    fn try_from(plan: SavedPlan) -> WbResult<Self> {
        Self::new(
            plan.bases,
            plan.len,
            plan.width,
            plan.samples,
            plan.interval_ms,
        )
    }
}

impl ComparePlan {
    pub fn new(
        bases: usize,
        len: u64,
        width: usize,
        samples: usize,
        interval_ms: u64,
    ) -> WbResult<Self> {
        let invalid = |message: String, fix: String| {
            Err::<Self, _>(TypedFailure::invalid_argument(message, fix))
        };
        if !(1..=MAX_COMPARE_BASES).contains(&bases) {
            return invalid(
                format!("{bases} bases are not between 1 and {MAX_COMPARE_BASES}"),
                format!("give 1 to {MAX_COMPARE_BASES} bases"),
            );
        }
        if ![1, 2, 4, 8].contains(&width) {
            return invalid(
                format!("a width of {width} bytes is not 1, 2, 4 or 8"),
                "give a width of 8 to find pointers, or that of the values".into(),
            );
        }
        if !(1..=MAX_COMPARE_LEN as u64).contains(&len) || !len.is_multiple_of(width as u64) {
            return invalid(
                format!(
                    "a length of {len} bytes is not a multiple of the width {width} between 1 and {MAX_COMPARE_LEN}"
                ),
                format!("give a length up to {MAX_COMPARE_LEN}, and compare the rest separately"),
            );
        }
        if !(1..=MAX_COMPARE_SAMPLES).contains(&samples) {
            return invalid(
                format!("{samples} samples are not between 1 and {MAX_COMPARE_SAMPLES}"),
                format!("give 1 to {MAX_COMPARE_SAMPLES} samples"),
            );
        }
        if bases == 1 && samples == 1 {
            return invalid(
                "one sample of one base has nothing to compare with".into(),
                "give another base, or more samples".into(),
            );
        }
        if interval_ms > MAX_COMPARE_INTERVAL_MS {
            return invalid(
                format!("an interval of {interval_ms} ms is more than {MAX_COMPARE_INTERVAL_MS}"),
                format!("give an interval of 0 to {MAX_COMPARE_INTERVAL_MS} ms"),
            );
        }
        Ok(Self {
            bases,
            len: len as usize,
            width,
            samples,
            interval: Duration::from_millis(interval_ms),
        })
    }

    pub fn samples(&self) -> usize {
        self.samples
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    /// How many bytes were read at each base.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// How long the comparison waits between its samples in all.
    pub fn waits(&self) -> Duration {
        self.interval * (self.samples - 1) as u32
    }
}

/// Which part of the rows to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePage {
    from: usize,
    limit: usize,
}

impl ComparePage {
    /// A page of up to `limit` rows from the offset `from`, which is that of a value in `plan`.
    pub fn new(plan: &ComparePlan, from: u64, limit: usize) -> WbResult<Self> {
        Self::check_from(plan, from)?;
        if !(1..=MAX_COMPARE_ROWS).contains(&limit) {
            return Err(TypedFailure::invalid_argument(
                format!("a limit of {limit} rows is not between 1 and {MAX_COMPARE_ROWS}"),
                format!("give a limit of 1 to {MAX_COMPARE_ROWS}"),
            ));
        }
        Ok(Self {
            from: from as usize,
            limit,
        })
    }

    fn check_from(plan: &ComparePlan, from: u64) -> WbResult<()> {
        if from >= plan.len as u64 || !from.is_multiple_of(plan.width as u64) {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "the first offset 0x{from:x} is not a multiple of the width {} below the length 0x{:x}",
                    plan.width, plan.len
                ),
                "start from 0, or from the `next_from` of the page before",
            ));
        }
        Ok(())
    }
}

/// Some of the bases or samples by their index, written like `0-3,5`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexSet(u16);

impl IndexSet {
    fn add(&mut self, index: usize) {
        self.0 |= 1 << index;
    }

    pub fn contains(&self, index: usize) -> bool {
        self.0 & (1 << index) != 0
    }

    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

impl std::fmt::Display for IndexSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut index = 0;
        let mut separator = "";
        while index < 16 {
            if !self.contains(index) {
                index += 1;
                continue;
            }
            let first = index;
            while index < 16 && self.contains(index) {
                index += 1;
            }
            write!(f, "{separator}{first}")?;
            if index - first > 1 {
                write!(f, "-{}", index - 1)?;
            }
            separator = ",";
        }
        Ok(())
    }
}

impl Serialize for IndexSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// How the values of the bases relate within each sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Across {
    /// They were the same in every sample that has two or more.
    Same,
    /// They differed in every such sample.
    Different,
    /// They were the same in some samples and differed in others, as when a shared value changes
    /// between the reads of one sample.
    Mixed,
    /// No sample has two.
    NotCompared,
}

/// What was seen at one offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Evidence {
    pub across: Across,
    /// The bases whose value was the same in all samples that have it, and at least two do.
    #[serde(skip_serializing_if = "IndexSet::is_empty")]
    pub stable: IndexSet,
    /// Those whose value differed between two samples.
    #[serde(skip_serializing_if = "IndexSet::is_empty")]
    pub changed: IndexSet,
    /// Those whose value could be the address of an object in every sample that has it.
    #[serde(skip_serializing_if = "IndexSet::is_empty")]
    pub pointer_like: IndexSet,
    /// Those that could not be read in any sample.
    #[serde(skip_serializing_if = "IndexSet::is_empty")]
    pub unreadable: IndexSet,
    /// Those that could be read in only some samples.
    #[serde(skip_serializing_if = "IndexSet::is_empty")]
    pub partly_unreadable: IndexSet,
}

/// Neighboring offsets with the same evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareRow {
    pub offset: String,
    /// How many bytes from there on.
    pub size: usize,
    #[serde(flatten)]
    pub evidence: Evidence,
}

/// At how many offsets a base had each evidence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BaseSummary {
    pub stable: usize,
    pub changed: usize,
    pub pointer_like: usize,
    pub unreadable: usize,
    pub partly_unreadable: usize,
}

/// One base in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparedBase {
    /// `None` if it could not be resolved.
    pub address: Option<u64>,
    /// Whether any of its bytes were read.
    pub read: bool,
    /// Why it could not be resolved, or the first read that failed. The rest is still compared.
    pub error: Option<TypedFailure>,
    pub summary: BaseSummary,
}

/// At how many offsets the bases related in each way.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AcrossSummary {
    pub same: usize,
    pub different: usize,
    pub mixed: usize,
    pub not_compared: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareTiming {
    pub started_at: u64,
    pub finished_at: u64,
    /// How long the reads of the slowest sample took, during which the target ran on.
    pub longest_sample_us: u64,
    /// The samples with values that were not read in the one batch of the sample.
    #[serde(skip_serializing_if = "IndexSet::is_empty")]
    pub split_samples: IndexSet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub bases: Vec<ComparedBase>,
    pub across: AcrossSummary,
    pub timing: CompareTiming,
    width: usize,
    evidence: Vec<Evidence>,
}

impl Comparison {
    /// The rows of `page`, and the offset that the next page starts from, if there is one.
    pub fn rows(&self, page: ComparePage) -> (Vec<CompareRow>, Option<u64>) {
        let mut rows = Vec::new();
        let mut at = page.from / self.width;
        while at < self.evidence.len() {
            if rows.len() == page.limit {
                return (rows, Some((at * self.width) as u64));
            }
            let evidence = self.evidence[at];
            let count = self.evidence[at..]
                .iter()
                .take_while(|next| **next == evidence)
                .count();
            rows.push(CompareRow {
                offset: format!("0x{:x}", at * self.width),
                size: count * self.width,
                evidence,
            });
            at += count;
        }
        (rows, None)
    }
}

/// A part of a base that is read at once.
struct Piece {
    base: usize,
    offset: usize,
    address: u64,
    len: usize,
    /// Whether the last read of it succeeded. It is then part of the next batch, which one
    /// that cannot be read would make fail.
    good: bool,
}

/// What the target of a tape was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetIdentity {
    pub pid: u32,
    /// Tells one launch from another that was given the same pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<u64>,
    /// `process`, `configured_bridge` or `dma`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_id: Option<String>,
}

/// What the caller calls the bases and samples, in their order. Nothing here depends on it. An
/// empty list labels none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapeLabels {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<Option<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<Option<String>>,
}

impl TapeLabels {
    /// Whether there is a short enough label, or none, for each base and sample of `plan`.
    pub fn check(&self, plan: &ComparePlan) -> WbResult<()> {
        for (what, labels, count) in [
            ("bases", &self.bases, plan.bases),
            ("samples", &self.samples, plan.samples),
        ] {
            if !labels.is_empty() && labels.len() != count {
                return Err(TypedFailure::invalid_argument(
                    format!("{} labels were given for {count} {what}", labels.len()),
                    "give a label or none for each, or no labels",
                ));
            }
            if let Some(label) = labels
                .iter()
                .flatten()
                .find(|label| label.len() > MAX_TAPE_LABEL_BYTES)
            {
                return Err(TypedFailure::invalid_argument(
                    format!("a label of the {what} has {} bytes", label.len()),
                    format!("give labels of up to {MAX_TAPE_LABEL_BYTES} bytes"),
                ));
            }
        }
        Ok(())
    }
}

/// What one sample read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedSample {
    /// When its reads began.
    pub at: u64,
    /// How long they took.
    pub took_us: u64,
    /// Whether some were not read in the one batch of the sample.
    pub split: bool,
    /// By base, then by the parts that its range is read in: one of each page, or less if the
    /// root reads less at once.
    #[serde(with = "saved_reads")]
    pub reads: Vec<Result<Vec<u8>, TypedFailure>>,
}

/// Everything that one comparison read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tape {
    pub schema: u32,
    pub target_identity: TargetIdentity,
    /// What the target was read through.
    pub root: RootInfo,
    /// The bases as they were asked for.
    pub requests: Vec<AddressRef>,
    /// Where each was, or why it could not be resolved.
    pub resolved: Vec<Result<u64, TypedFailure>>,
    #[serde(default)]
    pub labels: TapeLabels,
    pub plan: ComparePlan,
    /// The most bytes that the root read at once, which decides the parts of a range.
    pub max_read: u64,
    pub samples: Vec<TimedSample>,
    pub finished_at: u64,
}

/// Reads as a tape file has them, with the bytes in hex.
mod saved_reads {
    use makingrest_wbcore::ids::{hex, unhex};
    use makingrest_wbcore::{TypedFailure, WbResult};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum SavedRead {
        Bytes(String),
        Error(TypedFailure),
    }

    pub fn serialize<S: Serializer>(reads: &[WbResult<Vec<u8>>], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(reads.iter().map(|read| match read {
            Ok(bytes) => SavedRead::Bytes(hex(bytes)),
            Err(error) => SavedRead::Error(error.clone()),
        }))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<WbResult<Vec<u8>>>, D::Error> {
        Vec::<SavedRead>::deserialize(d)?
            .into_iter()
            .map(|read| match read {
                SavedRead::Bytes(text) => unhex(&text).map(Ok).map_err(D::Error::custom),
                SavedRead::Error(error) => Ok(Err(error)),
            })
            .collect()
    }
}

fn invalid_tape(why: impl std::fmt::Display) -> TypedFailure {
    TypedFailure::new(
        "TapeInvalid",
        format!("the tape is not valid: {why}"),
        "record it again with `makingrest-wb mem tape record`",
    )
}

fn oversized_tape(size: u64) -> TypedFailure {
    TypedFailure::new(
        "TapeTooLarge",
        format!("the tape has {size} bytes or more, over the limit of {MAX_TAPE_BYTES}"),
        "record fewer bases, samples or bytes",
    )
}

/// The ID of a tape is the start of the SHA-256 of its file.
fn tape_id(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes)[..16])
}

/// The file of the tape `id` in `dir`.
pub fn tape_path(dir: &Path, id: &str) -> WbResult<PathBuf> {
    if id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(TypedFailure::invalid_argument(
            format!("`{id}` is not the ID of a tape"),
            "give the 32 hex digits of `tape` that `makingrest-wb mem tape record` printed",
        ));
    }
    Ok(dir.join(format!("{id}.json")))
}

impl Tape {
    /// Whether the tape has just what its plan says, so that one cut short is not compared.
    fn check(&self) -> WbResult<()> {
        if self.schema != TAPE_SCHEMA {
            return Err(unsupported_tape(self.schema));
        }
        let plan = &self.plan;
        for (what, found, planned) in [
            ("requests", self.requests.len(), plan.bases),
            ("resolved bases", self.resolved.len(), plan.bases),
            ("samples", self.samples.len(), plan.samples),
        ] {
            if found != planned {
                return Err(invalid_tape(format_args!(
                    "it has {found} {what}, and {planned} were planned"
                )));
            }
        }
        self.labels
            .check(plan)
            .map_err(|e| invalid_tape(e.message))?;
        let (_, pieces) = lay_out(&self.resolved, plan, self.max_read());
        for (index, sample) in self.samples.iter().enumerate() {
            if sample.reads.len() != pieces.len() {
                return Err(invalid_tape(format_args!(
                    "sample {index} has {} reads, not {}",
                    sample.reads.len(),
                    pieces.len()
                )));
            }
            for (read, piece) in sample.reads.iter().zip(&pieces) {
                if let Ok(bytes) = read
                    && bytes.len() != piece.len
                {
                    return Err(invalid_tape(format_args!(
                        "sample {index} has {} bytes at 0x{:x}, not {}",
                        bytes.len(),
                        piece.address,
                        piece.len
                    )));
                }
            }
        }
        Ok(())
    }

    fn max_read(&self) -> usize {
        usize::try_from(self.max_read).unwrap_or(usize::MAX)
    }

    /// Refuses a tape of another process than `wanted`. What either does not know is not compared.
    pub fn check_target(&self, wanted: &TargetIdentity) -> WbResult<()> {
        fn differ<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
            matches!((a, b), (Some(a), Some(b)) if a != b)
        }
        let was = &self.target_identity;
        // Either local provider reads the processes of this machine, and DMA those of another.
        let dma = |target: &TargetIdentity| target.provider.as_ref().map(|name| name == "dma");
        let what = if was.pid != wanted.pid {
            format!("pid {}, not {}", was.pid, wanted.pid)
        } else if differ(was.process_start_time, wanted.process_start_time) {
            format!("an earlier or later process with the pid {}", was.pid)
        } else if differ(dma(was), dma(wanted)) {
            format!("pid {} on another machine", was.pid)
        } else if differ(was.binary_id.as_ref(), wanted.binary_id.as_ref()) {
            "another binary".into()
        } else {
            return Ok(());
        };
        Err(TypedFailure::new(
            "TapeTargetMismatch",
            format!("the tape was recorded from {what}"),
            "record a tape of this target, or compare the tape without asking for the same target",
        ))
    }

    /// The content of its file.
    fn to_json(&self) -> WbResult<Vec<u8>> {
        serde_json::to_vec(self).map_err(|e| {
            TypedFailure::new("TapeWriteFailed", e.to_string(), "report this as a bug")
        })
    }

    /// The ID that the tape has when it is saved.
    pub fn id(&self) -> WbResult<String> {
        Ok(tape_id(&self.to_json()?))
    }

    /// What was read, by sample, then by base, then by byte. Refuses a tape that is not whole.
    pub(crate) fn memory(&self) -> WbResult<Vec<Vec<Vec<Option<u8>>>>> {
        self.check()?;
        let (_, pieces) = lay_out(&self.resolved, &self.plan, self.max_read());
        let sample = |taken: &TimedSample| {
            let mut memory = vec![vec![None; self.plan.len]; self.plan.bases];
            for (piece, read) in pieces.iter().zip(&taken.reads) {
                for (to, byte) in memory[piece.base][piece.offset..]
                    .iter_mut()
                    .zip(read.iter().flatten())
                {
                    *to = Some(*byte);
                }
            }
            memory
        };
        Ok(self.samples.iter().map(sample).collect())
    }

    /// Saves the tape in `dir` and returns its ID. The file is there as a whole or not at all.
    pub fn save(&self, dir: &Path) -> WbResult<String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        self.check()?;
        let failed = |what: &str, path: &Path, error: std::io::Error| {
            TypedFailure::new(
                "TapeWriteFailed",
                format!("could not {what} {}: {error}", path.display()),
                "check that the folder is writable, and record again",
            )
        };
        let bytes = self.to_json()?;
        if bytes.len() as u64 > MAX_TAPE_BYTES {
            return Err(oversized_tape(bytes.len() as u64));
        }
        let id = tape_id(&bytes);
        let path = tape_path(dir, &id)?;
        std::fs::create_dir_all(dir).map_err(|e| failed("create", dir, e))?;
        let tmp = path.with_extension(format!(
            "json.tmp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let written = std::fs::write(&tmp, bytes)
            .map_err(|e| failed("write", &tmp, e))
            .and_then(|()| std::fs::rename(&tmp, &path).map_err(|e| failed("replace", &path, e)));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.map(|()| id)
    }

    /// Loads the tape `id` from `dir`, if it is still what was saved.
    pub fn load(dir: &Path, id: &str) -> WbResult<Self> {
        let path = tape_path(dir, id)?;
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|file| file.take(MAX_TAPE_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|e| {
                TypedFailure::new(
                    "TapeReadFailed",
                    format!("could not read the tape {}: {e}", path.display()),
                    "check the ID, or record with `makingrest-wb mem tape record`",
                )
            })?;
        if bytes.len() as u64 > MAX_TAPE_BYTES {
            return Err(oversized_tape(bytes.len() as u64));
        }
        if tape_id(&bytes) != id {
            return Err(invalid_tape("its file was cut short or changed"));
        }
        Self::from_json(&bytes)
    }

    /// Reads a tape from the content of its file.
    pub fn from_json(bytes: &[u8]) -> WbResult<Self> {
        #[derive(Deserialize)]
        struct Versioned {
            schema: u32,
        }
        if bytes.len() as u64 > MAX_TAPE_BYTES {
            return Err(oversized_tape(bytes.len() as u64));
        }
        // Another schema can have other fields, so it is looked at first.
        let Versioned { schema } = serde_json::from_slice(bytes).map_err(invalid_tape)?;
        if schema != TAPE_SCHEMA {
            return Err(unsupported_tape(schema));
        }
        let tape: Self = serde_json::from_slice(bytes).map_err(invalid_tape)?;
        tape.check()?;
        Ok(tape)
    }
}

fn unsupported_tape(schema: u32) -> TypedFailure {
    TypedFailure::new(
        "TapeSchemaUnsupported",
        format!("the tape has schema {schema}, not {TAPE_SCHEMA}"),
        "record it again with this version of `makingrest-wb`",
    )
}

/// Compares the range of `plan` at `bases`, each an address or why there is none. `sleep` is
/// called between two samples with the interval.
///
/// Each sample is one [`MemoryAccess::read_batch`]. What fails is read on its own, and is missing
/// from the sample if it fails again. Only a bridge that stops working ends the comparison.
pub fn compare_bases(
    root: &dyn MemoryAccess,
    bases: &[WbResult<u64>],
    plan: ComparePlan,
    sleep: impl FnMut(Duration),
) -> WbResult<Comparison> {
    let max_read = root.max_read();
    let (samples, finished_at) = take_samples(root, bases, &plan, max_read, sleep)?;
    Ok(compare_samples(
        bases,
        &plan,
        max_read,
        &samples,
        finished_at,
    ))
}

/// Reads what [`compare_bases`] does, and keeps it. `requests` are the bases as they were asked
/// for, and `bases` where they are.
pub fn record_bases(
    root: &dyn MemoryAccess,
    target_identity: TargetIdentity,
    requests: &[AddressRef],
    bases: &[WbResult<u64>],
    plan: ComparePlan,
    labels: TapeLabels,
    sleep: impl FnMut(Duration),
) -> WbResult<Tape> {
    check_count(&plan, requests.len())?;
    labels.check(&plan)?;
    let max_read = root.max_read();
    let (samples, finished_at) = take_samples(root, bases, &plan, max_read, sleep)?;
    Ok(Tape {
        schema: TAPE_SCHEMA,
        target_identity,
        root: root.info(),
        requests: requests.to_vec(),
        resolved: bases.to_vec(),
        labels,
        plan,
        max_read: max_read as u64,
        samples,
        finished_at,
    })
}

/// What [`compare_bases`] returned, or would have, when `tape` was recorded. Refuses a tape that
/// is not whole, and a `page` that is not one of its plan.
pub fn compare_tape(tape: &Tape, page: ComparePage) -> WbResult<Comparison> {
    tape.check()?;
    ComparePage::check_from(&tape.plan, page.from as u64)?;
    Ok(compare_samples(
        &tape.resolved,
        &tape.plan,
        tape.max_read(),
        &tape.samples,
        tape.finished_at,
    ))
}

fn check_count(plan: &ComparePlan, bases: usize) -> WbResult<()> {
    if bases == plan.bases {
        return Ok(());
    }
    Err(TypedFailure::invalid_argument(
        format!("{} bases were planned, not {bases}", plan.bases),
        "plan the comparison with the number of its bases",
    ))
}

/// The bases before anything is read, and the parts to read of those that have an address.
fn lay_out(
    bases: &[WbResult<u64>],
    plan: &ComparePlan,
    max_read: usize,
) -> (Vec<ComparedBase>, Vec<Piece>) {
    let mut compared = Vec::with_capacity(bases.len());
    let mut pieces = Vec::new();
    for (index, base) in bases.iter().enumerate() {
        let split = base
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|address| split(index, *address, plan.len, max_read));
        let error = match split {
            Ok(parts) => {
                pieces.extend(parts);
                None
            }
            Err(error) => Some(error),
        };
        compared.push(ComparedBase {
            address: base.as_ref().ok().copied(),
            read: false,
            error,
            summary: BaseSummary::default(),
        });
    }
    (compared, pieces)
}

/// Reads all samples, and returns them with when the last was done.
fn take_samples(
    root: &dyn MemoryAccess,
    bases: &[WbResult<u64>],
    plan: &ComparePlan,
    max_read: usize,
    mut sleep: impl FnMut(Duration),
) -> WbResult<(Vec<TimedSample>, u64)> {
    check_count(plan, bases.len())?;
    let (_, mut pieces) = lay_out(bases, plan, max_read);
    let mut samples = Vec::with_capacity(plan.samples);
    for sample in 0..plan.samples {
        if sample > 0 && !pieces.is_empty() {
            sleep(plan.interval);
        }
        let at = now_ms();
        let begun = Instant::now();
        let (reads, split) = read_sample(root, &mut pieces)?;
        samples.push(TimedSample {
            at,
            took_us: u64::try_from(begun.elapsed().as_micros()).unwrap_or(u64::MAX),
            split,
            reads,
        });
    }
    Ok((samples, now_ms()))
}

/// Compares what was read. Every sample has one read for each part of [`lay_out`].
fn compare_samples(
    bases: &[WbResult<u64>],
    plan: &ComparePlan,
    max_read: usize,
    taken: &[TimedSample],
    finished_at: u64,
) -> Comparison {
    let (mut compared, pieces) = lay_out(bases, plan, max_read);
    let mut timing = CompareTiming {
        started_at: taken.first().map_or(finished_at, |sample| sample.at),
        finished_at,
        longest_sample_us: 0,
        split_samples: IndexSet::default(),
    };
    // By sample, then by base, then by byte.
    let mut samples: Vec<Vec<Vec<Option<u8>>>> = Vec::with_capacity(taken.len());
    for (sample, taken) in taken.iter().enumerate() {
        let mut memory = vec![vec![None; plan.len]; bases.len()];
        for (piece, read) in pieces.iter().zip(&taken.reads) {
            match read {
                Ok(bytes) => {
                    compared[piece.base].read = true;
                    for (to, byte) in memory[piece.base][piece.offset..].iter_mut().zip(bytes) {
                        *to = Some(*byte);
                    }
                }
                Err(error) => {
                    compared[piece.base].error.get_or_insert_with(|| {
                        let mut error = error.clone();
                        error.message = format!("sample {sample}: {}", error.message);
                        error
                    });
                }
            }
        }
        timing.longest_sample_us = timing.longest_sample_us.max(taken.took_us);
        if taken.split {
            timing.split_samples.add(sample);
        }
        samples.push(memory);
    }

    let mut across = AcrossSummary::default();
    let evidence: Vec<Evidence> = (0..plan.len)
        .step_by(plan.width)
        .map(|offset| {
            let values: Vec<Vec<Option<u64>>> = samples
                .iter()
                .map(|memory| {
                    let bytes = memory.iter().map(|base| &base[offset..offset + plan.width]);
                    bytes.map(value).collect()
                })
                .collect();
            let evidence = judge(&values, bases.len(), plan.width == 8);
            *match evidence.across {
                Across::Same => &mut across.same,
                Across::Different => &mut across.different,
                Across::Mixed => &mut across.mixed,
                Across::NotCompared => &mut across.not_compared,
            } += 1;
            for (index, base) in compared.iter_mut().enumerate() {
                let summary = &mut base.summary;
                for (set, count) in [
                    (evidence.stable, &mut summary.stable),
                    (evidence.changed, &mut summary.changed),
                    (evidence.pointer_like, &mut summary.pointer_like),
                    (evidence.unreadable, &mut summary.unreadable),
                    (evidence.partly_unreadable, &mut summary.partly_unreadable),
                ] {
                    *count += usize::from(set.contains(index));
                }
            }
            evidence
        })
        .collect();
    Comparison {
        bases: compared,
        across,
        timing,
        width: plan.width,
        evidence,
    }
}

/// Splits a range at its pages, and into what one read can return.
fn split(base: usize, address: u64, len: usize, max_read: usize) -> WbResult<Vec<Piece>> {
    if address.checked_add(len as u64).is_none() {
        return Err(TypedFailure::invalid_argument(
            format!("{len} bytes at 0x{address:x} run past the end of the address space"),
            "check the base and the length",
        ));
    }
    let mut pieces = Vec::new();
    let mut offset = 0;
    while offset < len {
        let at = address + offset as u64;
        let in_page = (PAGE - at % PAGE) as usize;
        let size = in_page.min(len - offset).min(max_read.max(1));
        pieces.push(Piece {
            base,
            offset,
            address: at,
            len: size,
            good: true,
        });
        offset += size;
    }
    Ok(pieces)
}

/// Reads every piece once. Returns what each gave, and whether some were not read in the batch.
fn read_sample(
    root: &dyn MemoryAccess,
    pieces: &mut [Piece],
) -> WbResult<(Vec<WbResult<Vec<u8>>>, bool)> {
    let wanted: Vec<(u64, usize)> = pieces
        .iter()
        .filter(|piece| piece.good)
        .map(|piece| (piece.address, piece.len))
        .collect();
    let batch = if wanted.is_empty() {
        Ok(Vec::new())
    } else {
        root.read_batch(&wanted)
    };
    // A batch that is not what was asked for is as good as none.
    let batch = match batch {
        Ok(batch)
            if batch.len() == wanted.len()
                && batch
                    .iter()
                    .zip(&wanted)
                    .all(|(got, (_, len))| got.len() == *len) =>
        {
            Some(batch)
        }
        Ok(_) => None,
        Err(error) => {
            check_bridge(&error)?;
            None
        }
    };
    let mut batch = batch.map(Vec::into_iter);
    let mut split = false;
    let mut reads = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let from_batch = batch
            .as_mut()
            .filter(|_| piece.good)
            .and_then(Iterator::next);
        let result = match from_batch {
            Some(bytes) => Ok(bytes),
            None => {
                let result = root.read_exact(piece.address, piece.len);
                if let Err(error) = &result {
                    check_bridge(error)?;
                }
                split |= result.is_ok();
                result
            }
        };
        piece.good = result.is_ok();
        reads.push(result);
    }
    Ok((reads, split))
}

/// Passes on a failure of the bridge itself, after which no read can succeed.
fn check_bridge(error: &TypedFailure) -> WbResult<()> {
    if !error.code.starts_with("Bridge") {
        return Ok(());
    }
    Err(TypedFailure::new(
        error.code.clone(),
        format!(
            "the bridge stopped working during the comparison: {}",
            error.message
        ),
        "check the bridge with `makingrest-wb backend probe`, then compare again",
    ))
}

/// The little-endian value of `bytes`, if all of them were read.
pub(crate) fn value(bytes: &[Option<u8>]) -> Option<u64> {
    bytes
        .iter()
        .rev()
        .try_fold(0, |value: u64, byte| Some(value << 8 | u64::from((*byte)?)))
}

/// What `values`, by sample and then by base, show. Only whole pointers are looked for.
fn judge(values: &[Vec<Option<u64>>], bases: usize, pointers: bool) -> Evidence {
    let (mut agreed, mut differed) = (false, false);
    for sample in values {
        let mut known = sample.iter().flatten();
        let Some(first) = known.next() else { continue };
        let mut others = known.peekable();
        if others.peek().is_some() {
            if others.all(|other| other == first) {
                agreed = true;
            } else {
                differed = true;
            }
        }
    }
    let mut evidence = Evidence {
        across: match (agreed, differed) {
            (true, false) => Across::Same,
            (false, true) => Across::Different,
            (true, true) => Across::Mixed,
            (false, false) => Across::NotCompared,
        },
        stable: IndexSet::default(),
        changed: IndexSet::default(),
        pointer_like: IndexSet::default(),
        unreadable: IndexSet::default(),
        partly_unreadable: IndexSet::default(),
    };
    for base in 0..bases {
        let known: Vec<u64> = values.iter().filter_map(|sample| sample[base]).collect();
        let Some(first) = known.first() else {
            evidence.unreadable.add(base);
            continue;
        };
        if known.len() < values.len() {
            evidence.partly_unreadable.add(base);
        }
        if known.iter().any(|value| value != first) {
            evidence.changed.add(base);
        } else if known.len() > 1 {
            evidence.stable.add(base);
        }
        if pointers && known.iter().all(|value| plausible_pointer(*value)) {
            evidence.pointer_like.add(base);
        }
    }
    evidence
}
