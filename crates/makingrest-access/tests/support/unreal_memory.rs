//! A synthetic Unreal target: statics in a module and a heap with objects, their classes and
//! properties. It can be built for any two addresses, so that several providers can read it.
#![allow(dead_code)]

use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};

pub const STATICS: usize = 0x80;
pub const HEAP: usize = 0x2_0000;

const CLASS: u64 = 0x10;
const OUTER: u64 = 0x18;
pub const NAME: u64 = 0x20;
const PROPERTIES: u64 = 0x60;
/// Where objects have the values of their properties.
pub const VALUES: u64 = 0x80;
const OBJECT_SIZE: usize = 0x120;
const STRIDE: u64 = 0x18;
const ITEM_OBJECT: u64 = 8;

pub struct UnrealMemory {
    pub statics_at: u64,
    pub heap_at: u64,
    pub statics: Vec<u8>,
    pub heap: Vec<u8>,
    next: u64,
    pub objects: Vec<u64>,
    meta: u64,
    /// Where the lengths of all inline names are.
    names: BTreeSet<u64>,
    pub kind: &'static str,
    /// Every request, with the number of its reads.
    pub requests: RefCell<Vec<usize>>,
    /// Nothing can be read from here to the end of the page.
    pub hole: Cell<Option<(u64, u64)>>,
    /// Written after so many requests.
    pub change: Cell<Option<(usize, u64, u64)>>,
    changed: Cell<Option<(u64, u64)>>,
    /// The most bytes of one request.
    pub most: usize,
}

/// Where the statics have the pointer to the chunks of a chunked object array, and their number.
pub const CHUNKS: u64 = 0x30;
pub const CHUNK_COUNT: u64 = 0x38;
/// Where the statics have the number of objects.
pub const COUNT: u64 = 0x28;
/// Where the statics have the name pool, with the pointer to its blocks and their number.
const POOL: u64 = 0x40;
pub const POOL_BLOCKS: u64 = 0x48;
pub const POOL_BLOCK_COUNT: u64 = 0x50;
pub const MAX_POOL_BLOCKS: i32 = 64;

/// The name pool of [`UnrealMemory::pool`].
pub struct Pool {
    /// Where the pointers to the blocks are.
    pub table: u64,
    pub blocks: Vec<u64>,
    pub per_block: usize,
}

impl Pool {
    /// Where the entry with a comparison index is.
    pub fn entry(&self, index: i32) -> u64 {
        let index = index as usize;
        self.blocks[index / self.per_block] + (index % self.per_block) as u64 * 2
    }
}

impl UnrealMemory {
    pub fn new(statics_at: u64, heap_at: u64) -> Self {
        let mut memory = Self {
            statics_at,
            heap_at,
            statics: vec![0; STATICS],
            heap: vec![0; HEAP],
            next: heap_at,
            objects: Vec::new(),
            meta: 0,
            names: BTreeSet::new(),
            kind: "process",
            requests: RefCell::default(),
            hole: Cell::default(),
            change: Cell::default(),
            changed: Cell::default(),
            most: usize::MAX,
        };
        // The class of classes is its own class.
        let meta = memory.object("Class", 0, 0);
        memory.pointer(meta + CLASS, meta);
        memory.meta = meta;
        memory
    }

    pub fn alloc(&mut self, size: usize) -> u64 {
        let at = self.next;
        self.next += size.next_multiple_of(16) as u64;
        assert!(self.next <= self.heap_at + HEAP as u64, "the heap is full");
        at
    }

    pub fn put(&mut self, at: u64, bytes: &[u8]) {
        let (base, part) = if at >= self.heap_at && at < self.heap_at + HEAP as u64 {
            (self.heap_at, &mut self.heap)
        } else {
            (self.statics_at, &mut self.statics)
        };
        let start = (at - base) as usize;
        part[start..start + bytes.len()].copy_from_slice(bytes);
    }

    pub fn pointer(&mut self, at: u64, value: u64) {
        self.put(at, &value.to_le_bytes());
    }

    pub fn int(&mut self, at: u64, value: i32) {
        self.put(at, &value.to_le_bytes());
    }

    pub fn text(&mut self, at: u64, text: &str) {
        self.names.insert(at);
        self.int(at, text.len() as i32);
        self.put(at + 4, text.as_bytes());
    }

    pub fn wide_text(&mut self, at: u64, text: &str) {
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        self.names.insert(at);
        self.int(at, -(bytes.len() as i32 / 2));
        self.put(at + 4, &bytes);
    }

    pub fn object(&mut self, name: &str, class: u64, outer: u64) -> u64 {
        let object = self.alloc(OBJECT_SIZE);
        self.pointer(object + CLASS, class);
        self.set_outer(object, outer);
        self.text(object + NAME, name);
        self.objects.push(object);
        object
    }

    pub fn set_outer(&mut self, object: u64, outer: u64) {
        self.pointer(object + OUTER, outer);
    }

    pub fn rename_wide(&mut self, object: u64, name: &str) {
        self.wide_text(object + NAME, name);
    }

    pub fn class(&mut self, name: &str, properties: &[u64]) -> u64 {
        let class = self.object(name, self.meta, 0);
        let mut slot = class + PROPERTIES;
        for &property in properties {
            self.pointer(slot, property);
            slot = property;
        }
        class
    }

    pub fn property(&mut self, name: &str, ty: &str, offset: u64) -> u64 {
        let property = self.alloc(0xc0);
        self.int(property + 0x20, offset as i32);
        self.text(property + 0x40, name);
        self.text(property + 0x80, ty);
        property
    }

    /// `parts` are the property of the elements, or those of the keys and values.
    pub fn container(
        &mut self,
        name: &str,
        ty: &str,
        offset: u64,
        stride: u32,
        parts: &[u64],
    ) -> u64 {
        let property = self.property(name, ty, offset);
        let kind = ["ArrayProperty", "MapProperty", "SetProperty"];
        let kind = kind.iter().position(|kind| *kind == ty).unwrap() + 1;
        self.int(property + 0x24, kind as i32);
        self.int(property + 0x28, stride as i32);
        for (part, slot) in parts.iter().zip([0x30, 0x38]) {
            self.pointer(property + slot, *part);
        }
        property
    }

    /// Gives the container value at `at` a block outside its object.
    pub fn block(&mut self, at: u64, count: usize, stride: usize) -> u64 {
        let data = self.alloc(count * stride);
        self.pointer(at, data);
        self.int(at + 8, count as i32);
        data
    }

    pub fn slots(&mut self, at: u64, used: u32) {
        let bits = self.alloc(4);
        self.pointer(at + 0x10, bits);
        self.int(bits, used as i32);
    }

    pub fn array_of(&mut self, at: u64, pointers: &[u64]) -> u64 {
        let data = self.block(at, pointers.len(), 8);
        for (index, pointer) in pointers.iter().enumerate() {
            self.pointer(data + index as u64 * 8, *pointer);
        }
        data
    }

    /// Writes the object array with all objects so far, and the pointer to the world.
    pub fn finish(&mut self, world: u64) {
        let objects = self.objects.clone();
        let items = self.alloc(objects.len() * STRIDE as usize);
        for (index, object) in objects.iter().enumerate() {
            self.pointer(items + index as u64 * STRIDE + ITEM_OBJECT, *object);
        }
        self.pointer(self.statics_at + 0x20, items);
        self.int(self.statics_at + 0x28, objects.len() as i32);
        self.pointer(self.statics_at + 0x60, world);
    }

    /// Replaces the flat object array of [`Self::finish`] with one in chunks, as production builds
    /// have it. The chunks are apart from each other and in no order, each has room for
    /// `items_per_chunk` items, and what is after the last object is garbage. Returns the address of
    /// the pointers to the chunks, and those of the chunks.
    pub fn chunk(&mut self, items_per_chunk: usize) -> (u64, Vec<u64>) {
        let objects = self.objects.clone();
        let size = items_per_chunk * STRIDE as usize;
        let count = objects.len().div_ceil(items_per_chunk);
        let mut chunks: Vec<_> = (0..count)
            .map(|_| {
                self.alloc(0x40);
                self.alloc(size)
            })
            .collect();
        chunks.reverse();
        let garbage = self.heap_at + HEAP as u64 - 0x100;
        for index in 0..count * items_per_chunk {
            let object = objects.get(index).copied().unwrap_or(garbage);
            let item = chunk_item(&chunks, items_per_chunk, index);
            self.pointer(item, object);
        }
        // One more chunk is allocated ahead, and its pointer is not valid.
        let table = self.alloc((count + 1) * 8);
        for (index, chunk) in chunks.iter().enumerate() {
            self.pointer(table + index as u64 * 8, *chunk);
        }
        self.pointer(table + count as u64 * 8, 1);
        self.pointer(self.statics_at + 0x20, 0);
        self.pointer(self.statics_at + CHUNKS, table);
        self.int(self.statics_at + CHUNK_COUNT, count as i32 + 1);
        (table, chunks)
    }

    /// The length or comparison index of a name.
    pub fn name_word(&self, at: u64) -> i32 {
        let at = (at - self.heap_at) as usize;
        i32::from_le_bytes(self.heap[at..at + 4].try_into().unwrap())
    }

    /// Moves all inline names into a pool with blocks of `per_block` entries, as production builds
    /// have it. Each length becomes the comparison index, and what was the text becomes garbage.
    /// Equal names share an entry, and the blocks are apart from each other and in no order.
    pub fn pool(&mut self, per_block: usize) -> Pool {
        let size = per_block * 2;
        let mut contents = vec![Vec::new()];
        let mut indexes = HashMap::new();
        for at in self.names.clone() {
            let length = self.name_word(at);
            let units = length.unsigned_abs() as usize;
            let bytes = if length < 0 { units * 2 } else { units };
            let start = (at + 4 - self.heap_at) as usize;
            // The bits of the hash are set too.
            let header = (units as u16) << 6 | 0b10101 << 1 | u16::from(length < 0);
            let mut entry = header.to_le_bytes().to_vec();
            entry.extend(&self.heap[start..start + bytes]);
            entry.resize(entry.len().next_multiple_of(2), 0);
            assert!(entry.len() <= size, "a name is larger than a block");
            let index = *indexes.entry(entry).or_insert_with_key(|entry| {
                if contents[contents.len() - 1].len() + entry.len() > size {
                    contents.push(Vec::new());
                }
                let block = contents.len() - 1;
                let index = block * per_block + contents[block].len() / 2;
                contents[block].extend(entry);
                index as i32
            });
            self.int(at, index);
            self.put(at + 4, &vec![0xff; bytes]);
        }
        let mut blocks: Vec<_> = contents
            .iter()
            .map(|_| {
                self.alloc(0x40);
                self.alloc(size)
            })
            .collect();
        blocks.reverse();
        // The pointer after those of the valid blocks is not valid.
        let table = self.alloc((blocks.len() + 1) * 8);
        for (index, (block, bytes)) in blocks.iter().zip(&contents).enumerate() {
            self.put(*block, bytes);
            self.pointer(table + index as u64 * 8, *block);
        }
        self.pointer(table + blocks.len() as u64 * 8, 1);
        self.pointer(self.statics_at + POOL_BLOCKS, table);
        self.int(self.statics_at + POOL_BLOCK_COUNT, blocks.len() as i32);
        Pool {
            table,
            blocks,
            per_block,
        }
    }

    fn part(&self, address: u64, len: usize) -> Option<Vec<u8>> {
        if let Some((start, end)) = self.hole.get()
            && address < end
            && start < address + len as u64
        {
            return None;
        }
        [(self.heap_at, &self.heap), (self.statics_at, &self.statics)]
            .into_iter()
            .find_map(|(base, bytes)| {
                let start = usize::try_from(address.checked_sub(base)?).ok()?;
                let mut bytes = bytes.get(start..start.checked_add(len)?)?.to_vec();
                if let Some((at, value)) = self.changed.get()
                    && at >= address
                    && at + 8 <= address + len as u64
                {
                    let at = (at - address) as usize;
                    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
                }
                Some(bytes)
            })
    }

    fn request(&self, reads: usize) {
        self.requests.borrow_mut().push(reads);
        if let Some((after, at, value)) = self.change.get()
            && self.requests.borrow().len() > after
        {
            self.changed.set(Some((at, value)));
        }
    }
}

impl MemoryAccess for UnrealMemory {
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
            path: "C:\\games\\game.exe".into(),
            base: self.statics_at - 0x100,
            size: 0x1000,
        }])
    }

    fn max_read(&self) -> usize {
        self.most
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        self.request(1);
        self.part(address, len)
            .ok_or_else(|| TypedFailure::read_failed(address, len, "not mapped"))
    }

    fn write(&self, _: u64, _: &[u8]) -> WbResult<()> {
        unreachable!("an inspection never writes")
    }

    fn read_batch(&self, reads: &[(u64, usize)]) -> WbResult<Vec<Vec<u8>>> {
        self.request(reads.len());
        let part = |&(address, len): &(u64, usize)| {
            self.part(address, len)
                .ok_or_else(|| TypedFailure::read_failed(address, len, "not mapped"))
        };
        reads.iter().map(part).collect()
    }
}

/// Where the item at `index` of a chunked object array has the pointer to its object.
pub fn chunk_item(chunks: &[u64], items_per_chunk: usize, index: usize) -> u64 {
    let (chunk, item) = (index / items_per_chunk, index % items_per_chunk);
    chunks[chunk] + item as u64 * STRIDE + ITEM_OBJECT
}

/// The same layout for the object array of [`UnrealMemory::chunk`].
pub fn chunked(mut layout: Value, items_per_chunk: usize) -> Value {
    let array = layout["object_array"].as_object_mut().unwrap();
    array.remove("items");
    // The array starts at 0x10 of the statics.
    array.insert("chunks".into(), json!(CHUNKS - 0x10));
    array.insert("chunk_count".into(), json!(CHUNK_COUNT - 0x10));
    array.insert("items_per_chunk".into(), json!(items_per_chunk));
    layout
}

/// The same layout for the names of [`UnrealMemory::pool`].
pub fn pooled(mut layout: Value, per_block: usize) -> Value {
    // The static root is at 0x60 of the statics.
    let statics = layout["static_roots"][0]["rva"].as_u64().unwrap() - 0x60;
    layout["name"]["encoding"] = json!("fname_pool_v1");
    layout["name"]["pool"] = json!({
        "rva": statics + POOL,
        "blocks": POOL_BLOCKS - POOL,
        "block_count": POOL_BLOCK_COUNT - POOL,
        "max_blocks": MAX_POOL_BLOCKS,
        "entries_per_block": per_block,
        "entry_stride": 2,
    });
    layout
}

/// The layout of this target, whose statics are at `rva` of `module`.
pub fn layout(module: &str, rva: u64) -> Value {
    json!({
        "schema": 1,
        "module": module,
        "object_array": {
            "rva": format!("0x{:x}", rva + 0x10),
            "items": "0x10",
            "count": "0x18",
            "stride": STRIDE,
            "item_object": ITEM_OBJECT,
            "max_objects": 4096,
        },
        "object": { "class": CLASS, "name": NAME, "outer": OUTER },
        "class": { "properties": PROPERTIES },
        "property": {
            "next": 0,
            "name": "0x40",
            "type": "0x80",
            "offset": "0x20",
            "container_kind": "0x24",
            "container_stride": "0x28",
            "inner": "0x30",
            "map_value": "0x38",
        },
        "container": { "data": 0, "count": 8, "allocation": "0x10" },
        "name": { "encoding": "inline_length_v1", "max_length": 64 },
        "static_roots": [{ "name": "GWorld", "rva": rva + 0x60 }],
    })
}

/// The objects of [`game`].
pub struct Game {
    pub world: u64,
    pub level: u64,
    pub hero: u64,
    pub rival: u64,
    pub actor_class: u64,
}

pub const HEALTH: u64 = VALUES;
pub const TARGET: u64 = VALUES + 0x28;
pub const SQUADS: u64 = VALUES + 0x30;
pub const FRIENDS: u64 = VALUES + 0x48;

/// A world with a level, whose array of actors has a null between two that target each other. The
/// hero has a map of arrays and a set, each with a free slot that still has an old pointer.
pub fn game(memory: &mut UnrealMemory) -> Game {
    let world_class = memory.class("World", &[]);
    let actor = memory.property("", "ObjectProperty", 0);
    let actors = memory.container("Actors", "ArrayProperty", VALUES, 8, &[actor]);
    let level_class = memory.class("Level", &[actors]);

    let key = memory.property("", "IntProperty", 0);
    let members = memory.container("", "ArrayProperty", 8, 8, &[actor]);
    let friend = memory.property("", "ObjectProperty", 0);
    let properties = [
        memory.property("Health", "IntProperty", HEALTH),
        memory.property("Speed", "FloatProperty", VALUES + 4),
        memory.property("Tag", "NameProperty", VALUES + 8),
        memory.property("Target", "ObjectProperty", TARGET),
        memory.container("Squads", "MapProperty", SQUADS, 0x18, &[key, members]),
        memory.container("Friends", "SetProperty", FRIENDS, 0x10, &[friend]),
    ];
    let actor_class = memory.class("Actor", &properties);

    let world = memory.object("Arena", world_class, 0);
    let level = memory.object("Main", level_class, world);
    let [hero, rival] = ["Hero", "Rival"].map(|name| memory.object(name, actor_class, level));
    memory.rename_wide(rival, "Rivalin ä");
    memory.array_of(level + VALUES, &[hero, 0, rival]);
    for (object, health, target) in [(hero, -5, rival), (rival, 80, hero)] {
        memory.int(object + HEALTH, health);
        memory.put(object + VALUES + 4, &1.5f32.to_le_bytes());
        memory.text(object + VALUES + 8, "player");
        memory.pointer(object + TARGET, target);
    }
    let squads = memory.block(hero + SQUADS, 3, 0x18);
    memory.slots(hero + SQUADS, 0b101);
    for (slot, key) in [(0, 7), (1, 8), (2, 9)] {
        memory.int(squads + slot * 0x18, key);
    }
    memory.array_of(squads + 8, &[rival, hero]);
    memory.array_of(squads + 0x18 + 8, &[world]);
    let friends = memory.block(hero + FRIENDS, 2, 0x10);
    memory.slots(hero + FRIENDS, 0b10);
    memory.pointer(friends, world);
    memory.pointer(friends + 0x10, rival);
    Game {
        world,
        level,
        hero,
        rival,
        actor_class,
    }
}

/// Makes the addresses of a report relative, so that those of two providers can be compared.
pub fn relative(value: &mut Value, memory: &UnrealMemory) {
    match value {
        Value::String(text) => {
            let Some(address) = text
                .strip_prefix("0x")
                .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            else {
                return;
            };
            for (name, base, size) in [
                ("heap", memory.heap_at, HEAP),
                ("statics", memory.statics_at, STATICS),
            ] {
                if (base..base + size as u64).contains(&address) {
                    *text = format!("{name}+0x{:x}", address - base);
                    return;
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| relative(item, memory)),
        Value::Object(fields) => fields.values_mut().for_each(|item| relative(item, memory)),
        _ => {}
    }
}

/// Writes the target as process 1234 of a flat MemProcFS mount.
pub fn write_mount(root: &std::path::Path, memory: &UnrealMemory) {
    let dir = root.join("pid").join("1234");
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = vec![0; memory.heap_at as usize + HEAP];
    for (at, part) in [
        (memory.statics_at, &memory.statics),
        (memory.heap_at, &memory.heap),
    ] {
        bytes[at as usize..at as usize + part.len()].copy_from_slice(part);
    }
    std::fs::write(dir.join("memory.pmem"), bytes).unwrap();
    std::fs::write(dir.join("maps.txt"), "0x10000 0x30000 rw private\n").unwrap();
    let module = format!(
        "game.exe 0x{:x} 0x1000 C:\\games\\game.exe\n",
        memory.statics_at - 0x100
    );
    std::fs::write(dir.join("modules.txt"), module).unwrap();
}

/// The target that [`write_mount`] can write, and its layout.
pub fn mounted() -> (UnrealMemory, Game, Value) {
    let mut memory = UnrealMemory::new(0x1_0100, 0x2_0000);
    let game = game(&mut memory);
    memory.finish(game.world);
    (memory, game, layout("game.exe", 0x100))
}
