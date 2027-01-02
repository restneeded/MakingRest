//! Comparing bases over memory that is stable, changes, tears, or cannot be read.

use makingrest_access::compare::{Across, CompareRow, IndexSet};
use makingrest_access::{
    ComparePage, ComparePlan, Comparison, MemoryAccess, ModuleInfo, Region, RootInfo, compare_bases,
};
use makingrest_wbcore::{TypedFailure, WbResult};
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
        unreachable!()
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
