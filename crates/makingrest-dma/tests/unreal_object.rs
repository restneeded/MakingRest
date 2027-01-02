//! The same synthetic Unreal target has the same report through a process handle and a DMA mount.
#![cfg(windows)]

#[path = "../../makingrest-access/tests/support/unreal_memory.rs"]
mod unreal_memory;

use makingrest_access::roots::module_at;
use makingrest_access::{
    MemoryAccess, UnrealLayout, UnrealPage, inspect_unreal_object, unreal_refs,
};
use makingrest_dma::MemProcFsRoot;
use makingrest_dma::memprocfs::MemProcFsConfig;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use unreal_memory::*;

/// The statics of the target in this process.
static OWN: [AtomicU64; STATICS / 8] = [const { AtomicU64::new(0) }; STATICS / 8];

fn reports(root: &dyn MemoryAccess, memory: &UnrealMemory, game: &Game, layout: &Value) -> Value {
    let layout = UnrealLayout::parse(&layout.to_string()).unwrap();
    let page = UnrealPage::new(0, 64).unwrap();
    let reports = [game.world, game.level, game.hero, game.rival].map(|object| {
        json!({
            "object": inspect_unreal_object(root, &layout, object, page).unwrap(),
            "refs": unreal_refs(root, &layout, object, page).unwrap(),
        })
    });
    let mut reports = json!(reports);
    relative(&mut reports, memory);
    reports
}

#[test]
fn a_process_and_a_dma_mount_have_the_same_report() {
    // A flat object array, and one with chunks of three items. They share the statics.
    for items_per_chunk in [None, Some(3)] {
        check_parity(items_per_chunk);
    }
}

fn check_parity(items_per_chunk: Option<usize>) {
    let form = |layout: Value| match items_per_chunk {
        Some(items) => chunked(layout, items),
        None => layout,
    };
    // This process is the target of the process root.
    let mut heap = vec![0u64; HEAP / 8];
    let mut memory = UnrealMemory::new(OWN.as_ptr() as u64, heap.as_mut_ptr() as u64);
    let objects = game(&mut memory);
    memory.finish(objects.world);
    if let Some(items) = items_per_chunk {
        memory.chunk(items);
    }
    let words = |bytes: &[u8]| -> Vec<u64> {
        let words = bytes.chunks_exact(8);
        words
            .map(|word| u64::from_le_bytes(word.try_into().unwrap()))
            .collect()
    };
    heap.copy_from_slice(&words(&memory.heap));
    for (slot, word) in OWN.iter().zip(words(&memory.statics)) {
        slot.store(word, Ordering::SeqCst);
    }
    let root = makingrest_access::ProcessRoot::open(std::process::id()).unwrap();
    let modules = root.modules().unwrap();
    let module = module_at(&modules, memory.statics_at).unwrap();
    let layout = form(layout(&module.name, memory.statics_at - module.base));
    let process = reports(&root, &memory, &objects, &layout);
    std::hint::black_box(&heap);

    let dir = tempfile::tempdir().unwrap();
    let (mut memory, objects, layout) = mounted();
    if let Some(items) = items_per_chunk {
        memory.chunk(items);
    }
    let layout = form(layout);
    write_mount(dir.path(), &memory);
    let root = MemProcFsRoot::open(MemProcFsConfig {
        root: dir.path().to_path_buf(),
        pid: 1234,
        writable: false,
        side: "harness".into(),
        card: "fixture".into(),
    })
    .unwrap();
    let dma = reports(&root, &memory, &objects, &layout);

    assert_eq!(process, dma);
    assert_eq!(dma[2]["refs"]["complete"], true);
    assert_eq!(dma[2]["refs"]["incoming"]["total"], 3);
}
