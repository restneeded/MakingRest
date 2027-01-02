//! Reads the same range at several bases a few times and says at which offsets the bases agree,
//! and at which the values stay or change. It only reads, and keeps no values: to see one, read it.

use crate::roots::MemoryAccess;
use crate::unity::plausible_pointer;
use makingrest_wbcore::{TypedFailure, WbResult, now_ms};
use serde::{Serialize, Serializer};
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

/// What can be read is decided by page, so a range that crosses into another is split there.
const PAGE: u64 = 0x1000;

/// What to compare. It can only be made within the limits, so before a target is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePlan {
    bases: usize,
    len: usize,
    width: usize,
    samples: usize,
    interval: Duration,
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
        if from >= plan.len as u64 || !from.is_multiple_of(plan.width as u64) {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "the first offset 0x{from:x} is not a multiple of the width {} below the length 0x{:x}",
                    plan.width, plan.len
                ),
                "start from 0, or from the `next_from` of the page before",
            ));
        }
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

/// Compares the range of `plan` at `bases`, each an address or why there is none. `sleep` is
/// called between two samples with the interval.
///
/// Each sample is one [`MemoryAccess::read_batch`]. What fails is read on its own, and is missing
/// from the sample if it fails again. Only a bridge that stops working ends the comparison.
pub fn compare_bases(
    root: &dyn MemoryAccess,
    bases: &[WbResult<u64>],
    plan: ComparePlan,
    mut sleep: impl FnMut(Duration),
) -> WbResult<Comparison> {
    if bases.len() != plan.bases {
        return Err(TypedFailure::invalid_argument(
            format!("{} bases were planned, not {}", plan.bases, bases.len()),
            "plan the comparison with the number of its bases",
        ));
    }
    let mut compared = Vec::with_capacity(bases.len());
    let mut pieces = Vec::new();
    for (index, base) in bases.iter().enumerate() {
        let split = base
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|address| split(index, *address, plan.len, root.max_read()));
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

    let mut timing = CompareTiming {
        started_at: now_ms(),
        finished_at: 0,
        longest_sample_us: 0,
        split_samples: IndexSet::default(),
    };
    // By sample, then by base, then by byte.
    let mut samples: Vec<Vec<Vec<Option<u8>>>> = Vec::with_capacity(plan.samples);
    for sample in 0..plan.samples {
        if sample > 0 && !pieces.is_empty() {
            sleep(plan.interval);
        }
        let mut memory = vec![vec![None; plan.len]; bases.len()];
        let begun = Instant::now();
        let split = read_sample(root, &mut pieces, |piece, result| match result {
            Ok(bytes) => {
                compared[piece.base].read = true;
                for (to, byte) in memory[piece.base][piece.offset..].iter_mut().zip(bytes) {
                    *to = Some(byte);
                }
            }
            Err(mut error) => {
                error.message = format!("sample {sample}: {}", error.message);
                compared[piece.base].error.get_or_insert(error);
            }
        })?;
        let took = u64::try_from(begun.elapsed().as_micros()).unwrap_or(u64::MAX);
        timing.longest_sample_us = timing.longest_sample_us.max(took);
        if split {
            timing.split_samples.add(sample);
        }
        samples.push(memory);
    }
    timing.finished_at = now_ms();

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
    Ok(Comparison {
        bases: compared,
        across,
        timing,
        width: plan.width,
        evidence,
    })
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

/// Reads every piece once and returns whether some were not read in the batch.
fn read_sample(
    root: &dyn MemoryAccess,
    pieces: &mut [Piece],
    mut take: impl FnMut(&Piece, WbResult<Vec<u8>>),
) -> WbResult<bool> {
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
        take(piece, result);
    }
    Ok(split)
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
fn value(bytes: &[Option<u8>]) -> Option<u64> {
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
