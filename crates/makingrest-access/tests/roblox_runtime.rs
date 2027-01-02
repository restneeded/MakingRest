//! Generation-safe Roblox Character and CurrentCamera reads from synthetic memory.

use makingrest_access::{
    MemoryAccess, ModuleInfo, Region, RobloxLayout, RootInfo, read_roblox_camera,
    read_roblox_character,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};

const BASE: u64 = 0x1_0000;
const GENERATION: u64 = BASE;
const PLAYER_SLOT: u64 = BASE + 8;
const CAMERA_SLOT: u64 = BASE + 0x10;
const PLAYER: u64 = BASE + 0x1000;
const CHARACTER: u64 = BASE + 0x2000;
const HUMANOID: u64 = BASE + 0x3000;
const ROOT_PART: u64 = BASE + 0x4000;
const DATA_MODEL: u64 = BASE + 0x5000;
const CAMERA: u64 = BASE + 0x6000;
const PARENT: u64 = 0x100;
const CLASS: u64 = 0x108;
const CFRAME: u64 = 0x200;

struct Memory {
    kind: &'static str,
    bytes: RefCell<Vec<u8>>,
    reads: Cell<usize>,
    tear_on_read: Cell<Option<usize>>,
}

impl Memory {
    fn new(kind: &'static str, rig: u32) -> Self {
        let mut bytes = vec![0; 0x1_0000];
        put(&mut bytes, GENERATION, &7u64.to_le_bytes());
        put(&mut bytes, PLAYER_SLOT, &PLAYER.to_le_bytes());
        put(&mut bytes, CAMERA_SLOT, &CAMERA.to_le_bytes());
        put(&mut bytes, PLAYER, &CHARACTER.to_le_bytes());
        put(&mut bytes, CHARACTER, &HUMANOID.to_le_bytes());
        put(&mut bytes, HUMANOID, &ROOT_PART.to_le_bytes());
        put(&mut bytes, CHARACTER + PARENT, &DATA_MODEL.to_le_bytes());
        put(&mut bytes, ROOT_PART + PARENT, &CHARACTER.to_le_bytes());
        put(&mut bytes, CHARACTER + CLASS, &rig.to_le_bytes());
        for n in 0..16 {
            let value = (n + 1) as f32;
            put(&mut bytes, ROOT_PART + CFRAME + n * 4, &value.to_le_bytes());
            put(&mut bytes, CAMERA + CFRAME + n * 4, &value.to_le_bytes());
        }
        Self {
            kind,
            bytes: RefCell::new(bytes),
            reads: Cell::new(0),
            tear_on_read: Cell::new(None),
        }
    }

    fn detach(&self) {
        put(
            &mut self.bytes.borrow_mut(),
            CHARACTER + PARENT,
            &0u64.to_le_bytes(),
        );
    }

    fn tear(&self) {
        self.reads.set(0);
        self.tear_on_read.set(Some(2));
    }
}

fn put(bytes: &mut [u8], address: u64, value: &[u8]) {
    let at = (address - BASE) as usize;
    bytes[at..at + value.len()].copy_from_slice(value);
}

impl MemoryAccess for Memory {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: self.kind.into(),
            pid: Some(1234),
            writable: false,
            detail: None,
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Ok(Vec::new())
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: "game.exe".into(),
            path: "game.exe".into(),
            base: BASE,
            size: 0x1_0000,
        }])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let read = self.reads.get() + 1;
        self.reads.set(read);
        if self.tear_on_read.get() == Some(read) {
            put(
                &mut self.bytes.borrow_mut(),
                GENERATION,
                &8u64.to_le_bytes(),
            );
        }
        let at = (address - BASE) as usize;
        Ok(self.bytes.borrow()[at..at + len].to_vec())
    }

    fn write(&self, _: u64, _: &[u8]) -> WbResult<()> {
        unreachable!("runtime inspection never writes")
    }
}

fn layout() -> RobloxLayout {
    let value = json!({
        "module": "game.exe",
        "data_model_rva": DATA_MODEL - BASE,
        "local_player_rva": PLAYER_SLOT - BASE,
        "current_camera_rva": CAMERA_SLOT - BASE,
        "generation_rva": 0,
        "character_offset": 0,
        "humanoid_offset": 0,
        "root_part_offset": 0,
        "parent_offset": PARENT,
        "class_offset": CLASS,
        "cframe_offset": CFRAME,
    });
    RobloxLayout::parse(&value.to_string()).unwrap()
}

#[test]
fn r6_and_r15_characters_and_the_current_camera_are_read_through_either_provider() {
    for kind in ["process", "dma"] {
        for (class, rig) in [(6, "R6"), (15, "R15")] {
            let memory = Memory::new(kind, class);
            let character = read_roblox_character(&memory, &layout()).unwrap();
            assert_eq!(character.address, CHARACTER);
            assert_eq!(character.root_part, ROOT_PART);
            assert_eq!(character.rig, rig);
            assert_eq!(character.generation, 7);
            assert_eq!(character.matrix[15], 16.0);

            let camera = read_roblox_camera(&memory, &layout()).unwrap();
            assert_eq!(camera.address, CAMERA);
            assert_eq!(camera.generation, 7);
            assert_eq!(camera.matrix[0], 1.0);
        }
    }
}

#[test]
fn detached_and_unsupported_characters_are_not_read_as_valid() {
    let memory = Memory::new("process", 15);
    memory.detach();
    let error = read_roblox_character(&memory, &layout()).unwrap_err();
    assert_eq!(error.code, "RobloxDetached");

    let memory = Memory::new("process", 7);
    let error = read_roblox_character(&memory, &layout()).unwrap_err();
    assert_eq!(error.code, "RobloxRigUnsupported");
}

#[test]
fn a_generation_change_during_a_character_or_camera_read_is_stale() {
    let memory = Memory::new("process", 15);
    memory.tear();
    let error = read_roblox_character(&memory, &layout()).unwrap_err();
    assert_eq!(error.code, "RobloxStaleGeneration");

    let memory = Memory::new("process", 15);
    memory.tear();
    let error = read_roblox_camera(&memory, &layout()).unwrap_err();
    assert_eq!(error.code, "RobloxStaleGeneration");
}

#[test]
fn a_minidump_or_bad_layout_is_refused_before_memory_is_read() {
    let memory = Memory::new("minidump", 15);
    assert_eq!(
        read_roblox_character(&memory, &layout()).unwrap_err().code,
        "RobloxMinidumpUnsupported"
    );
    assert_eq!(
        read_roblox_camera(&memory, &layout()).unwrap_err().code,
        "RobloxMinidumpUnsupported"
    );

    let mut bad: Value = serde_json::from_str(
        &json!({
            "module": "game.exe",
            "data_model_rva": DATA_MODEL - BASE,
            "local_player_rva": PLAYER_SLOT - BASE,
            "current_camera_rva": CAMERA_SLOT - BASE,
            "generation_rva": 0,
            "character_offset": 0,
            "humanoid_offset": 0,
            "root_part_offset": 0,
            "parent_offset": PARENT,
            "class_offset": CLASS,
            "cframe_offset": CFRAME,
        })
        .to_string(),
    )
    .unwrap();
    bad["module"] = json!("");
    let error = RobloxLayout::parse(&bad.to_string()).unwrap_err();
    assert_eq!(error.code, "RobloxLayoutInvalid");
    assert_eq!(memory.reads.get(), 0);
}

#[allow(dead_code)]
fn typed_failure(_: TypedFailure) {}
