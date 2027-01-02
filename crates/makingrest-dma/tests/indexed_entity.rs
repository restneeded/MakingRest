//! Entities are resolved the same way through a process handle and a fake DMA mount.
#![cfg(windows)]

use makingrest_access::roots::module_at;
use makingrest_access::{
    IndexedLayout, MemoryAccess, ModuleInfo, ProcessRoot, Region, RootInfo, resolve_indexed,
};
use makingrest_dma::MemProcFsRoot;
use makingrest_dma::memprocfs::MemProcFsConfig;
use makingrest_wbcore::WbResult;
use serde_json::{Value, json};
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

const STRIDE: usize = 0x20;
const COUNT: usize = 4;
const SERIAL: usize = 8;
const VALUE: usize = 0x10;
const WORDS: usize = STRIDE * COUNT / 4;
/// The entity of these tests. Its neighbors have other serials and values.
const INDEX: u32 = 2;
const LIVE: u32 = 7;
const BYTES: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

/// The array of the mounted target.
const MOUNT_BASE: u64 = 0x1_0000;
const MOUNT_RVA: u64 = 0x100;

/// The entity array of the target in this process, one for each test that changes it.
type Array = [AtomicU32; WORDS];
static VALID: Array = [const { AtomicU32::new(0) }; WORDS];
static STALE: Array = [const { AtomicU32::new(0) }; WORDS];
static TORN: Array = [const { AtomicU32::new(0) }; WORDS];
static UNREADABLE: Array = [const { AtomicU32::new(0) }; WORDS];

/// Writes a word of the target.
type Poke = Box<dyn Fn(usize, u32) + Send>;

struct Target {
    root: Box<dyn MemoryAccess>,
    poke: Poke,
    module: String,
    rva: u64,
    array: u64,
    _dir: Option<tempfile::TempDir>,
}

impl Target {
    fn fill(self) -> Self {
        for index in 0..COUNT {
            let entry = index * STRIDE;
            let own = index == INDEX as usize;
            (self.poke)(entry + SERIAL, if own { LIVE } else { 100 + index as u32 });
            for (part, word) in BYTES.chunks_exact(4).enumerate() {
                let word = u32::from_le_bytes(word.try_into().unwrap());
                (self.poke)(entry + VALUE + part * 4, if own { word } else { u32::MAX });
            }
        }
        self
    }

    fn layout(&self) -> Value {
        json!({
            "array_rva": format!("0x{:x}", self.rva),
            "module": self.module,
            "stride": STRIDE,
            "max_entities": COUNT,
            "serial_offset": SERIAL,
            "value_offset": "0x10",
            "value_len": BYTES.len(),
        })
    }

    fn set_serial(&self, serial: u32) {
        (self.poke)(INDEX as usize * STRIDE + SERIAL, serial);
    }
}

fn process(array: &'static Array) -> Target {
    let root = ProcessRoot::open(std::process::id()).unwrap();
    let at = array.as_ptr() as u64;
    let module = module_at(&root.modules().unwrap(), at).unwrap().clone();
    Target {
        root: Box::new(root),
        poke: Box::new(|at, word| array[at / 4].store(word, Ordering::SeqCst)),
        module: module.name,
        rva: at - module.base,
        array: at,
        _dir: None,
    }
    .fill()
}

fn dma() -> Target {
    let dir = tempfile::tempdir().unwrap();
    let pid = dir.path().join("pid").join("1234");
    std::fs::create_dir_all(&pid).unwrap();
    let array = MOUNT_BASE + MOUNT_RVA;
    let memory = pid.join("memory.pmem");
    std::fs::write(&memory, vec![0; array as usize + STRIDE * COUNT]).unwrap();
    std::fs::write(pid.join("maps.txt"), "0x10000 0x1000 rw private\n").unwrap();
    let module = format!("game.exe 0x{MOUNT_BASE:x} 0x1000 C:\\games\\game.exe\n");
    std::fs::write(pid.join("modules.txt"), module).unwrap();
    let root = MemProcFsRoot::open(MemProcFsConfig {
        root: dir.path().to_path_buf(),
        pid: 1234,
        writable: false,
        side: "harness".into(),
        card: "fixture".into(),
    })
    .unwrap();
    Target {
        root: Box::new(root),
        poke: Box::new(move |at, word| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&memory)
                .unwrap();
            file.seek(SeekFrom::Start(array + at as u64)).unwrap();
            file.write_all(&word.to_le_bytes()).unwrap();
        }),
        module: "game.exe".into(),
        rva: MOUNT_RVA,
        array,
        _dir: Some(dir),
    }
    .fill()
}

fn code(target: &Target, layout: &Value, index: u32, serial: u32) -> String {
    let layout = IndexedLayout::parse(&layout.to_string()).unwrap();
    resolve_indexed(target.root.as_ref(), &layout, index, serial)
        .unwrap_err()
        .code
}

#[test]
fn a_live_entity_has_its_address_and_bytes() {
    for target in [process(&VALID), dma()] {
        let layout = IndexedLayout::parse(&target.layout().to_string()).unwrap();
        let entity = resolve_indexed(target.root.as_ref(), &layout, INDEX, LIVE).unwrap();
        let address = target.array + u64::from(INDEX) * STRIDE as u64;
        assert_eq!(
            json!(entity),
            json!({
                "index": INDEX,
                "serial": LIVE,
                "address": format!("0x{address:x}"),
                "bytes": "0102030405060708",
            })
        );
    }
}

#[test]
fn a_freed_or_reused_index_is_stale() {
    for target in [process(&STALE), dma()] {
        let layout = target.layout();
        for now in [0, LIVE + 1] {
            target.set_serial(now);
            assert_eq!(code(&target, &layout, INDEX, LIVE), "StaleSerial");
        }
        let layout = IndexedLayout::parse(&layout.to_string()).unwrap();
        let root = target.root.as_ref();
        assert!(resolve_indexed(root, &layout, INDEX, LIVE + 1).is_ok());
    }
}

/// Replaces the entity right after its value was read.
struct Replaced {
    root: Box<dyn MemoryAccess>,
    poke: Poke,
    serial: u32,
    reads: AtomicUsize,
}

impl MemoryAccess for Replaced {
    fn info(&self) -> RootInfo {
        self.root.info()
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        self.root.regions()
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        self.root.modules()
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let bytes = self.root.read(address, len);
        // The serial is the first read and the value the second.
        if self.reads.fetch_add(1, Ordering::SeqCst) == 1 {
            (self.poke)(INDEX as usize * STRIDE + SERIAL, self.serial);
        }
        bytes
    }

    fn write(&self, _: u64, _: &[u8]) -> WbResult<()> {
        unreachable!("resolving never writes")
    }
}

#[test]
fn an_entity_replaced_while_it_is_read_is_torn() {
    for serial in [0, LIVE + 1] {
        for target in [process(&TORN), dma()] {
            let layout = IndexedLayout::parse(&target.layout().to_string()).unwrap();
            let Target {
                root, poke, _dir, ..
            } = target;
            let root = Replaced {
                root,
                poke,
                serial,
                reads: AtomicUsize::new(0),
            };
            let error = resolve_indexed(&root, &layout, INDEX, LIVE).unwrap_err();
            assert_eq!(error.code, "TornRead");
            assert_eq!(root.reads.load(Ordering::SeqCst), 3);
        }
    }
}

#[test]
fn an_unreadable_value_is_the_failure_of_its_provider() {
    for (target, expected) in [
        (process(&UNREADABLE), "ReadFailed"),
        (dma(), "DmaReadFailed"),
    ] {
        // The value is far outside of what the target has, but the serial is not.
        let mut layout = target.layout();
        layout["stride"] = json!("0x1000000000000");
        layout["value_offset"] = json!("0x800000000000");
        let first = 100;
        assert_eq!(code(&target, &layout, 0, first), expected);
        // The serial comes first.
        assert_eq!(code(&target, &layout, 0, first + 1), "StaleSerial");
    }
}
