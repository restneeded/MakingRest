//! Comparing bases over memory that is stable, changes, tears, or cannot be read.

use makingrest_access::compare::{
    Across, CompareRow, IndexSet, MAX_TAPE_BYTES, MAX_TAPE_LABEL_BYTES, tape_path,
};
use makingrest_access::{
    ComparePage, ComparePlan, Comparison, MemoryAccess, ModuleInfo, Region, RootInfo, Tape,
    TapeLabels, TargetIdentity, compare_bases, compare_tape, record_bases,
};
use makingrest_wbcore::{AddressRef, TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::time::Duration;

const A: u64 = 0x10_0000;
const B: u64 = 0x20_0000;
const C: u64 = 0x30_0000;

/// Memory by page. `after_read` runs after each range that is read, with how many were.
struct Memory {
    pages: RefCell<BTreeMap<u64, Vec<u8>>>,
    after_read: Box<dyn Fn(&Memory, usize) + Send>,
    reads: Cell<usize>,
    /// How many ranges each batch had.
    batches: RefCell<Vec<usize>>,
    max_read: usize,
    bridge_ends_after: usize,
}

impl Memory {
    fn new(pages: &[u64]) -> Self {
        Self {
            pages: RefCell::new(pages.iter().map(|page| (*page, vec![0; 0x1000])).collect()),
            after_read: Box::new(|_, _| {}),
            reads: Cell::new(0),
            batches: RefCell::default(),
            max_read: usize::MAX,
            bridge_ends_after: usize::MAX,
        }
    }

    fn put(&self, address: u64, value: u64) {
        let at = (address % 0x1000) as usize;
        let mut pages = self.pages.borrow_mut();
        let page = pages.get_mut(&(address - at as u64)).unwrap();
        page[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn compare(
        &self,
        bases: &[u64],
        len: u64,
        samples: usize,
        sleep: impl FnMut(Duration),
    ) -> Comparison {
        let plan = ComparePlan::new(bases.len(), len, 8, samples, 20).unwrap();
        let bases: Vec<_> = bases.iter().map(|base| Ok(*base)).collect();
        compare_bases(self, &bases, plan, sleep).unwrap()
    }
}

impl MemoryAccess for Memory {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: Some(7),
            writable: false,
            detail: None,
        }
    }
    fn regions(&self) -> WbResult<Vec<Region>> {
        unreachable!()
    }
    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        unreachable!()
    }
    fn write(&self, _: u64, _: &[u8]) -> WbResult<()> {
        panic!("a comparison wrote memory");
    }
    fn max_read(&self) -> usize {
        self.max_read
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        assert!(len <= self.max_read);
        let at = (address % 0x1000) as usize;
        assert!(at + len <= 0x1000, "a read crosses a page");
        if self.reads.get() >= self.bridge_ends_after {
            return Err(TypedFailure::new("BridgeClosed", "it ended", "start it"));
        }
        let page = self.pages.borrow().get(&(address - at as u64)).cloned();
        let bytes = page.ok_or_else(|| TypedFailure::read_failed(address, len, "unmapped"))?;
        self.reads.set(self.reads.get() + 1);
        (self.after_read)(self, self.reads.get());
        Ok(bytes[at..at + len].to_vec())
    }

    fn read_batch(&self, reads: &[(u64, usize)]) -> WbResult<Vec<Vec<u8>>> {
        self.batches.borrow_mut().push(reads.len());
        reads
            .iter()
            .map(|&(address, len)| self.read_exact(address, len))
            .collect()
    }
}

fn rows(comparison: &Comparison, len: u64) -> Vec<CompareRow> {
    let plan = ComparePlan::new(2, len, 8, 2, 0).unwrap();
    let (rows, next) = comparison.rows(ComparePage::new(&plan, 0, 64).unwrap());
    assert_eq!(next, None);
    rows
}

fn shown(comparison: &Comparison, len: u64) -> Value {
    json!(rows(comparison, len))
}

#[test]
fn stable_changed_and_pointer_values_are_told_apart_by_base() {
    let memory = Memory::new(&[A, B]);
    for base in [A, B] {
        memory.put(base, 7);
        memory.put(base + 8, base + 0x100);
        memory.put(base + 24, 5);
    }
    let mut waits = Vec::new();
    let result = memory.compare(&[A, B], 40, 3, |wait| {
        waits.push(wait);
        memory.put(B + 16, waits.len() as u64);
    });
    assert_eq!(waits, [Duration::from_millis(20); 2]);
    assert_eq!(
        shown(&result, 40),
        json!([
            {"offset": "0x0", "size": 8, "across": "same", "stable": "0-1"},
            {"offset": "0x8", "size": 8, "across": "different", "stable": "0-1", "pointer_like": "0-1"},
            // Both had 0 in the first sample.
            {"offset": "0x10", "size": 8, "across": "mixed", "stable": "0", "changed": "1"},
            {"offset": "0x18", "size": 16, "across": "same", "stable": "0-1"},
        ])
    );
    assert_eq!(
        json!(result.across),
        json!({"same": 3, "different": 1, "mixed": 1, "not_compared": 0})
    );
    assert_eq!(result.bases[0].summary.stable, 5);
    assert_eq!(result.bases[1].summary.changed, 1);
    assert_eq!(result.bases[1].summary.pointer_like, 1);
    assert!(result.timing.split_samples.is_empty());
    assert_eq!(*memory.batches.borrow(), [2, 2, 2]);
}

#[test]
fn an_unreadable_base_or_page_leaves_the_rest() {
    let memory = Memory::new(&[A, B]);
    let edge = B + 0xff0;
    let plan = ComparePlan::new(5, 32, 8, 2, 0).unwrap();
    let missing = TypedFailure::module_not_found("gone.dll");
    let bases = [
        Ok(A),
        Ok(C),
        Ok(edge),
        Err(missing.clone()),
        Ok(u64::MAX - 7),
    ];
    let result = compare_bases(&memory, &bases, plan, |_| {}).unwrap();
    assert_eq!(
        shown(&result, 32),
        json!([
            {"offset": "0x0", "size": 16, "across": "same", "stable": "0,2", "unreadable": "1,3-4"},
            {"offset": "0x10", "size": 16, "across": "not_compared", "stable": "0", "unreadable": "1-4"},
        ])
    );
    let [a, c, edge, gone, last] = &result.bases[..] else {
        panic!()
    };
    assert_eq!((a.read, &a.error), (true, &None));
    assert!(!c.read);
    assert_eq!(c.error.as_ref().unwrap().code, "ReadFailed");
    assert!(edge.read);
    assert_eq!(edge.error.as_ref().unwrap().code, "ReadFailed");
    assert_eq!(edge.summary.unreadable, 2);
    assert_eq!((gone.address, gone.error.as_ref()), (None, Some(&missing)));
    assert_eq!(last.error.as_ref().unwrap().code, "InvalidArgument");
    // What failed is left out of the next batch, so that is whole again.
    assert_eq!(*memory.batches.borrow(), [4, 2]);
    assert_eq!(result.timing.split_samples.to_string(), "0");
}

#[test]
fn memory_that_comes_and_goes_is_partly_unreadable() {
    let memory = Memory::new(&[A, B]);
    let mut sample = 0;
    let result = memory.compare(&[A, B], 8, 4, |_| {
        sample += 1;
        if sample == 1 {
            memory.pages.borrow_mut().remove(&B);
        } else if sample == 2 {
            memory.pages.borrow_mut().insert(B, vec![1; 0x1000]);
        }
    });
    assert_eq!(
        shown(&result, 8),
        json!([{"offset": "0x0", "size": 8, "across": "mixed", "stable": "0", "changed": "1", "partly_unreadable": "1"}])
    );
    let error = result.bases[1].error.as_ref().unwrap();
    assert!(error.message.starts_with("sample 1: "), "{error:?}");
    // In the second sample the batch failed, and in the third `B` was read outside it.
    assert_eq!(result.timing.split_samples.to_string(), "1-2");
}

#[test]
fn a_value_that_changes_within_a_sample_is_mixed_and_not_different() {
    let mut memory = Memory::new(&[A, B]);
    // A tick of a shared counter between the two reads of the second sample.
    memory.after_read = Box::new(|memory, reads| {
        if reads == 3 {
            memory.put(A, 1);
            memory.put(B, 1);
        }
    });
    let result = memory.compare(&[A, B], 8, 3, |_| {});
    let row = &rows(&result, 8)[0];
    assert_eq!(row.evidence.across, Across::Mixed);
    assert_eq!(row.evidence.changed.to_string(), "0-1");
    assert_eq!(result.across.mixed, 1);
}

#[test]
fn one_sample_says_nothing_about_time_and_one_base_nothing_about_others() {
    let memory = Memory::new(&[A, B]);
    let result = memory.compare(&[A, B], 8, 1, |_| panic!("waited"));
    assert_eq!(
        shown(&result, 8),
        json!([{"offset": "0x0", "size": 8, "across": "same"}])
    );
    let result = memory.compare(&[A], 8, 2, |_| {});
    assert_eq!(
        shown(&result, 8),
        json!([{"offset": "0x0", "size": 8, "across": "not_compared", "stable": "0"}])
    );
}

#[test]
fn pages_of_rows_join_up_and_reads_stay_within_the_root_limit() {
    let mut memory = Memory::new(&[A, B]);
    memory.max_read = 100;
    for at in (0..4096).step_by(16) {
        memory.put(B + at, 3);
    }
    let result = memory.compare(&[A, B], 4096, 2, |_| {});
    assert_eq!(*memory.batches.borrow(), [82, 82]);
    let plan = ComparePlan::new(2, 4096, 8, 2, 0).unwrap();
    let (mut from, mut end, mut pages) = (Some(0), 0, 0);
    while let Some(at) = from {
        let (rows, next) = result.rows(ComparePage::new(&plan, at, 64).unwrap());
        for row in &rows {
            assert_eq!(row.offset, format!("0x{end:x}"));
            end += row.size;
        }
        from = next;
        pages += 1;
    }
    assert_eq!((end, pages), (4096, 8));
}

#[test]
fn a_bridge_that_ends_stops_the_comparison() {
    let mut memory = Memory::new(&[A, B]);
    memory.bridge_ends_after = 3;
    let plan = ComparePlan::new(2, 8, 8, 3, 0).unwrap();
    let failure = compare_bases(&memory, &[Ok(A), Ok(B)], plan, |_| {}).unwrap_err();
    assert_eq!(failure.code, "BridgeClosed");
}

#[test]
fn plans_and_pages_keep_to_the_limits() {
    for (bases, len, width, samples, interval) in
        [(16, 4096, 8, 8, 5000), (1, 1, 1, 2, 0), (2, 6, 2, 1, 0)]
    {
        ComparePlan::new(bases, len, width, samples, interval).unwrap();
    }
    for (bases, len, width, samples, interval) in [
        (0, 8, 8, 2, 0),
        (17, 8, 8, 2, 0),
        (2, 0, 8, 2, 0),
        (2, 4104, 8, 2, 0),
        (2, 12, 8, 2, 0),
        (2, 12, 3, 2, 0),
        (2, 8, 0, 2, 0),
        (2, 8, 8, 0, 0),
        (2, 8, 8, 9, 0),
        (1, 8, 8, 1, 0),
        (2, 8, 8, 2, 5001),
        (2, u64::MAX, 1, 2, 0),
    ] {
        let failure = ComparePlan::new(bases, len, width, samples, interval).unwrap_err();
        assert_eq!(failure.code, "InvalidArgument");
    }
    let plan = ComparePlan::new(2, 64, 8, 3, 500).unwrap();
    assert_eq!(plan.waits(), Duration::from_secs(1));
    ComparePage::new(&plan, 56, 1).unwrap();
    for (from, limit) in [(64, 1), (4, 1), (0, 0), (0, 65)] {
        assert!(ComparePage::new(&plan, from, limit).is_err());
    }
    assert_eq!(IndexSet::default().to_string(), "");
}

fn target() -> TargetIdentity {
    TargetIdentity {
        pid: 7,
        process_start_time: Some(100),
        provider: Some("process".into()),
        binary_id: Some("ab".repeat(32)),
    }
}

fn requests(bases: &[WbResult<u64>]) -> Vec<AddressRef> {
    bases
        .iter()
        .map(|base| match base {
            Ok(address) => AddressRef::absolute(*address),
            Err(_) => AddressRef::module_rva("gone.dll", 0x10),
        })
        .collect()
}

fn record(
    memory: &Memory,
    bases: &[WbResult<u64>],
    plan: ComparePlan,
    sleep: impl FnMut(Duration),
) -> Tape {
    let labels = TapeLabels::default();
    record_bases(
        memory,
        target(),
        &requests(bases),
        bases,
        plan,
        labels,
        sleep,
    )
    .unwrap()
}

/// A comparison without the clock, which no two runs share.
fn untimed(mut comparison: Comparison) -> Comparison {
    comparison.timing.started_at = 0;
    comparison.timing.finished_at = 0;
    comparison.timing.longest_sample_us = 0;
    comparison
}

/// Runs the same memory once live and once to a tape, which is saved and loaded. Both have to
/// read alike and give the same comparison.
#[track_caller]
fn replays_like_live(
    memory: impl Fn() -> Memory,
    bases: &[WbResult<u64>],
    plan: ComparePlan,
    step: impl Fn(&Memory, usize),
) -> Comparison {
    let (live_memory, taped_memory) = (memory(), memory());
    let mut waits = 0;
    let live = compare_bases(&live_memory, bases, plan, |_| {
        waits += 1;
        step(&live_memory, waits);
    })
    .unwrap();
    let mut waits = 0;
    let tape = record(&taped_memory, bases, plan, |_| {
        waits += 1;
        step(&taped_memory, waits);
    });
    assert_eq!(
        *live_memory.batches.borrow(),
        *taped_memory.batches.borrow()
    );

    let dir = tempfile::tempdir().unwrap();
    let id = tape.save(dir.path()).unwrap();
    let loaded = Tape::load(dir.path(), &id).unwrap();
    assert_eq!(loaded, tape);
    let page = ComparePage::new(&plan, 0, 64).unwrap();
    let replayed = compare_tape(&loaded, page).unwrap();
    assert_eq!(replayed.timing.started_at, tape.samples[0].at);
    assert_eq!(replayed.timing.finished_at, tape.finished_at);
    assert_eq!(json!(replayed.rows(page)), json!(live.rows(page)));
    let replayed = untimed(replayed);
    assert_eq!(replayed, untimed(live));
    replayed
}

#[test]
fn a_tape_of_stable_changed_and_pointer_values_replays_like_live() {
    let memory = || {
        let memory = Memory::new(&[A, B]);
        for base in [A, B] {
            memory.put(base, 7);
            memory.put(base + 8, base + 0x100);
        }
        memory
    };
    let plan = ComparePlan::new(2, 32, 8, 3, 20).unwrap();
    let result = replays_like_live(memory, &[Ok(A), Ok(B)], plan, |memory, waits| {
        memory.put(B + 16, waits as u64);
    });
    assert_eq!(result.bases[1].summary.changed, 1);
    assert_eq!(result.bases[1].summary.pointer_like, 1);
    assert_eq!(result.bases[0].summary.stable, 4);
}

#[test]
fn a_tape_of_partly_unreadable_bases_replays_like_live() {
    let bases = [
        Ok(A),
        Ok(C),
        Ok(B + 0xff0),
        Err(TypedFailure::module_not_found("gone.dll")),
        Ok(u64::MAX - 7),
    ];
    let plan = ComparePlan::new(5, 32, 8, 3, 0).unwrap();
    let result = replays_like_live(
        || Memory::new(&[A, B]),
        &bases,
        plan,
        |memory, waits| {
            if waits == 1 {
                memory.pages.borrow_mut().remove(&A);
            } else {
                memory.pages.borrow_mut().insert(A, vec![1; 0x1000]);
            }
        },
    );
    assert_eq!(result.bases[0].summary.partly_unreadable, 4);
    assert!(result.bases[2].read && result.bases[2].error.is_some());
    assert_eq!(result.timing.split_samples.to_string(), "0-2");
}

#[test]
fn a_tape_of_a_root_that_reads_little_at_once_replays_like_live() {
    let memory = || {
        let mut memory = Memory::new(&[A, B]);
        memory.max_read = 100;
        memory.put(B + 400, 3);
        memory
    };
    let plan = ComparePlan::new(2, 4096, 8, 2, 0).unwrap();
    replays_like_live(memory, &[Ok(A), Ok(B)], plan, |_, _| {});
}

#[test]
fn labels_are_kept_and_change_nothing() {
    let memory = Memory::new(&[A, B]);
    let bases = [Ok(A), Ok(B)];
    let plan = ComparePlan::new(2, 8, 8, 2, 0).unwrap();
    let plain = record(&memory, &bases, plan, |_| {});
    let labels = TapeLabels {
        bases: vec![Some("before".into()), None],
        samples: vec![None, Some("moving".into())],
    };
    let mut labelled = plain.clone();
    labelled.labels = labels.clone();
    let dir = tempfile::tempdir().unwrap();
    let id = labelled.save(dir.path()).unwrap();
    assert_eq!(Tape::load(dir.path(), &id).unwrap().labels, labels);
    let page = ComparePage::new(&plan, 0, 1).unwrap();
    assert_eq!(compare_tape(&labelled, page), compare_tape(&plain, page));

    let reads = memory.reads.get();
    for bases_labels in [
        vec![None],
        vec![None, Some("x".repeat(MAX_TAPE_LABEL_BYTES + 1))],
    ] {
        let labels = TapeLabels {
            bases: bases_labels,
            samples: Vec::new(),
        };
        let failure = record_bases(
            &memory,
            target(),
            &requests(&bases),
            &bases,
            plan,
            labels,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(failure.code, "InvalidArgument");
    }
    assert_eq!(memory.reads.get(), reads, "refused labels read memory");
}

#[test]
fn a_malformed_tape_is_refused() {
    let memory = Memory::new(&[A, B]);
    let plan = ComparePlan::new(2, 16, 8, 2, 0).unwrap();
    let tape = record(&memory, &[Ok(A), Ok(B)], plan, |_| {});
    let good = json!(tape);
    let load = |value: &Value| Tape::from_json(value.to_string().as_bytes());
    assert_eq!(load(&good).unwrap(), tape);
    for (at, bad, code) in [
        ("/schema", json!(2), "TapeSchemaUnsupported"),
        ("/requests", json!([]), "TapeInvalid"),
        ("/resolved", json!([{"Ok": A}]), "TapeInvalid"),
        ("/samples", json!([good["samples"][0]]), "TapeInvalid"),
        ("/samples/1/reads", json!([{"bytes": "00"}]), "TapeInvalid"),
        ("/samples/1/reads/0", json!({"bytes": "00"}), "TapeInvalid"),
        ("/samples/1/reads/0", json!({"bytes": "zz"}), "TapeInvalid"),
        ("/labels", json!({"bases": ["one"]}), "TapeInvalid"),
        // The limits of a plan hold for one from a file.
        ("/plan/samples", json!(9), "TapeInvalid"),
        ("/plan/len", json!(1u64 << 40), "TapeInvalid"),
        ("/plan/width", json!(3), "TapeInvalid"),
        ("/plan/interval_ms", json!(5001), "TapeInvalid"),
    ] {
        let mut value = good.clone();
        *value.pointer_mut(at).unwrap() = bad;
        let failure = load(&value).unwrap_err();
        assert_eq!(failure.code, code, "{at}: {failure:?}");
    }
    assert_eq!(Tape::from_json(b"nope").unwrap_err().code, "TapeInvalid");

    // One that was made or changed in memory is checked as well.
    let mut short = tape.clone();
    short.samples.pop();
    let page = ComparePage::new(&plan, 0, 1).unwrap();
    assert_eq!(compare_tape(&short, page).unwrap_err().code, "TapeInvalid");
    let longer = ComparePlan::new(2, 64, 8, 2, 0).unwrap();
    let page = ComparePage::new(&longer, 56, 1).unwrap();
    assert_eq!(
        compare_tape(&tape, page).unwrap_err().code,
        "InvalidArgument"
    );
}

#[test]
fn a_tape_file_that_is_cut_short_changed_or_too_large_is_refused() {
    let memory = Memory::new(&[A]);
    let plan = ComparePlan::new(1, 16, 8, 2, 0).unwrap();
    let tape = record(&memory, &[Ok(A)], plan, |_| {});
    let dir = tempfile::tempdir().unwrap();
    let id = tape.save(dir.path()).unwrap();
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, [format!("{id}.json")], "a temporary file was left");

    let path = tape_path(dir.path(), &id).unwrap();
    let whole = std::fs::read(&path).unwrap();
    let code = |bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        Tape::load(dir.path(), &id).unwrap_err().code
    };
    assert_eq!(code(&whole[..whole.len() / 2]), "TapeInvalid");
    assert_eq!(code(&[&whole[..], b" "].concat()), "TapeInvalid");
    assert_eq!(
        code(&vec![b' '; MAX_TAPE_BYTES as usize + 1]),
        "TapeTooLarge"
    );
    let large = vec![b' '; MAX_TAPE_BYTES as usize + 1];
    assert_eq!(Tape::from_json(&large).unwrap_err().code, "TapeTooLarge");

    let missing = Tape::load(dir.path(), &"0".repeat(32)).unwrap_err();
    assert_eq!(missing.code, "TapeReadFailed");
    for id in ["", "../session", &"A".repeat(32)] {
        let failure = Tape::load(dir.path(), id).unwrap_err();
        assert_eq!(failure.code, "InvalidArgument", "{id}");
    }
}

#[test]
fn a_tape_of_another_target_is_told_apart() {
    let memory = Memory::new(&[A]);
    let plan = ComparePlan::new(1, 8, 8, 2, 0).unwrap();
    let tape = record(&memory, &[Ok(A)], plan, |_| {});
    tape.check_target(&target()).unwrap();
    // The bridge reads the same process, and what is not known is not held against the tape.
    tape.check_target(&TargetIdentity {
        provider: Some("configured_bridge".into()),
        process_start_time: None,
        binary_id: None,
        ..target()
    })
    .unwrap();
    for other in [
        TargetIdentity { pid: 8, ..target() },
        TargetIdentity {
            process_start_time: Some(101),
            ..target()
        },
        TargetIdentity {
            provider: Some("dma".into()),
            ..target()
        },
        TargetIdentity {
            binary_id: Some("cd".repeat(32)),
            ..target()
        },
    ] {
        let failure = tape.check_target(&other).unwrap_err();
        assert_eq!(failure.code, "TapeTargetMismatch", "{other:?}");
    }
}
