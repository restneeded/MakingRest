//! A synthetic Unity IL2CPP target, shared with the workbench's command tests.
// Each test binary uses only a part of this.
#![allow(dead_code)]

/// Low, and with it all of UnityPlayer.dll, so that a flat DMA mount of it stays small.
pub const BASE: u64 = 0x228_6000;
pub const NATIVE: u64 = BASE + 0x200;
pub const HIERARCHY: u64 = BASE + 0x300;
pub const TRANSFORMS: u64 = BASE + 0x400;
pub const PARENTS: u64 = BASE + 0x800;
pub const POINTERS: u64 = BASE + 0x900;
pub const OBJECT: u64 = BASE + 0xa00;
pub const NAME: u64 = BASE + 0xb00;

/// Where UnityPlayer.dll has the pointer to its game object manager.
pub const GOM_RVA: u64 = 0x2277bb8;
pub const GOM_POINTER: u64 = BASE + 0x2000;
pub const GAME: u64 = BASE + 0x2800;
pub const BATTLE: u64 = BASE + 0x2a00;
pub const UPDATER: u64 = BASE + 0x2c00;
pub const DICTIONARY: u64 = BASE + 0x2e00;
pub const ENTRIES: u64 = BASE + 0x2f00;
pub const VIEW: u64 = BASE + 0x1000;
pub const UNREADABLE: u64 = 0x10;

/// The bytes from `BASE` on.
pub struct UnityMemory(pub Vec<u8>);

impl UnityMemory {
    pub fn new() -> Self {
        Self(vec![0; 0x4000])
    }

    /// The path from UnityEntry to a view dictionary with a null view, then `VIEW` as id 42.
    pub fn scene(&mut self) {
        let [gom, node, object, components, component, handle, entry] =
            [0, 1, 2, 3, 4, 5, 6].map(|index| BASE + 0x2100 + index * 0x80);
        let [class, model, entities, processor, manager] =
            [0, 1, 2, 3, 4].map(|index| BASE + 0x3000 + index * 0x100);
        for (address, value) in [
            (GOM_POINTER, gom),
            (gom + 0x18, node),
            (node + 0x10, object),
            (object + 0x20, components),
            (object + 0x50, object + 0x60),
            (components + 8, component),
            (component + 0x18, handle),
            (handle, entry),
            (entry + 0x28, GAME),
            (GAME, class),
            (class + 0x10, class + 0x20),
            (GAME + 0xd0, model),
            (model + 0x50, BATTLE),
            (BATTLE + 0xc0, entities),
            (GAME + 0x88, processor),
            (processor + 0x50, manager),
            (manager + 0x58, UPDATER),
            (UPDATER + 0x150, entities),
            (UPDATER + 0xe8, DICTIONARY),
            (DICTIONARY + 0x18, ENTRIES),
            // The managed array header is 0x20 bytes, and an entry is 0x18.
            (ENTRIES + 0x20 + 0x18 + 0x10, VIEW),
            (VIEW + 0x20, BASE + 0x1100),
            (BASE + 0x1100 + 0x20, BASE + 0x1200),
            (BASE + 0x1200 + 0x10, NATIVE),
        ] {
            self.pointer(address, value);
        }
        self.put(object + 0x30, &1u32.to_le_bytes());
        self.put(object + 0x60, b"UnityEntry\0");
        self.put(class + 0x20, b"ago\0");
        self.put(DICTIONARY + 0x20, &2i32.to_le_bytes());
        for (index, id) in [(0, 7i32), (1, 42)] {
            let entry = ENTRIES + 0x20 + index * 0x18;
            self.put(entry, &id.to_le_bytes());
            self.put(entry + 4, &(-1i32).to_le_bytes());
            self.put(entry + 8, &id.to_le_bytes());
        }
    }

    pub fn put(&mut self, address: u64, bytes: &[u8]) {
        let at = (address - BASE) as usize;
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    pub fn pointer(&mut self, address: u64, value: u64) {
        self.put(address, &value.to_le_bytes());
    }

    pub fn hierarchy(&mut self) {
        self.pointer(NATIVE + 0x28, HIERARCHY);
        self.put(NATIVE + 0x30, &0i32.to_le_bytes());
        self.put(HIERARCHY + 0x10, &2i32.to_le_bytes());
        self.pointer(HIERARCHY + 0x18, TRANSFORMS);
        self.pointer(HIERARCHY + 0x20, PARENTS);
        self.pointer(HIERARCHY + 0x30, POINTERS);
        self.put(PARENTS, &(-1i32).to_le_bytes());
        self.put(PARENTS + 4, &0i32.to_le_bytes());
        self.pointer(POINTERS, NATIVE);
        self.pointer(POINTERS + 8, NATIVE);
        self.pointer(NATIVE + 0x20, OBJECT);
        self.pointer(OBJECT + 0x50, NAME);
        self.put(NAME, b"M_head_1_jnt\0");
        let mut trs = [0u8; 48];
        for (offset, value) in [
            (0, 1.0f32),
            (4, 2.0),
            (8, 3.0),
            (24, 1.0),
            (28, 1.0),
            (32, 1.0),
            (36, 1.0),
        ] {
            trs[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        self.put(TRANSFORMS, &trs);
    }
}
