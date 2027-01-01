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
/// The game object manager of the scene, and its one GameObject.
pub const GOM: u64 = BASE + 0x2100;
pub const ENTRY_OBJECT: u64 = BASE + 0x2200;
/// The IL2CPP class of the managed component of `ENTRY_OBJECT`.
pub const ENTRY_CLASS: u64 = BASE + 0x2500;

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
            (entry, ENTRY_CLASS),
            (ENTRY_CLASS + 0x10, ENTRY_CLASS + 0x21),
            (ENTRY_CLASS + 0x18, ENTRY_CLASS + 0x43),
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
        self.put(ENTRY_CLASS + 0x21, b"EntryBehaviour\0");
        self.put(ENTRY_CLASS + 0x43, b"Sample.Runtime\0");
        self.put(class + 0x20, b"ago\0");
        self.put(DICTIONARY + 0x20, &2i32.to_le_bytes());
        for (index, id) in [(0, 7i32), (1, 42)] {
            let entry = ENTRIES + 0x20 + index * 0x18;
            self.put(entry, &id.to_le_bytes());
            self.put(entry + 4, &(-1i32).to_le_bytes());
            self.put(entry + 8, &id.to_le_bytes());
        }
    }

    /// Puts a component whose managed object has no class before the one of `ENTRY_OBJECT`.
    pub fn classless_component(&mut self) {
        let [component, handle, managed] = [0x80, 0xc0, 0x100].map(|at| ENTRY_CLASS + at);
        let components = ENTRY_OBJECT + 0x80;
        let entry_component = components + 0x80;
        for (address, value) in [
            (components + 8, component),
            (components + 0x18, entry_component),
            (component + 0x18, handle),
            // Readable, as the message of a failed read is not the same for every provider.
            (component + 0x28, HIERARCHY),
            (handle, managed),
        ] {
            self.pointer(address, value);
        }
        self.put(ENTRY_OBJECT + 0x30, &2u32.to_le_bytes());
    }

    /// Gives the scene `count` views instead, each with its own Transform. View `n` has the id
    /// `1000 + n`, the name `unit_n`, and the translation `[n, 2, 3]`.
    pub fn crowd(&mut self, count: u64) {
        const SIZE: u64 = 0x200;
        let entries = BASE + self.0.len() as u64;
        let first = entries + (0x20 + count * 0x18).next_multiple_of(SIZE);
        self.0
            .resize((first + count * SIZE - BASE) as usize, Default::default());
        self.pointer(DICTIONARY + 0x18, entries);
        self.put(DICTIONARY + 0x20, &(count as i32).to_le_bytes());
        for index in 0..count {
            let view = first + index * SIZE;
            let [movement, transform, native, hierarchy, object, trs] =
                [0x30, 0x60, 0x80, 0xc0, 0x100, 0x180].map(|offset| view + offset);
            let (parents, pointers, name) = (trs + 0x30, trs + 0x38, trs + 0x40);
            let entry = entries + 0x20 + index * 0x18;
            let id = 1000 + index as i32;
            self.put(entry, &id.to_le_bytes());
            self.put(entry + 4, &(-1i32).to_le_bytes());
            self.put(entry + 8, &id.to_le_bytes());
            for (address, value) in [
                (entry + 0x10, view),
                (view + 0x20, movement),
                (movement + 0x20, transform),
                (transform + 0x10, native),
                (native + 0x20, object),
                (native + 0x28, hierarchy),
                (object + 0x50, name),
                (hierarchy + 0x18, trs),
                (hierarchy + 0x20, parents),
                (hierarchy + 0x30, pointers),
                (pointers, native),
            ] {
                self.pointer(address, value);
            }
            self.put(hierarchy + 0x10, &1i32.to_le_bytes());
            self.put(parents, &(-1i32).to_le_bytes());
            self.put(name, format!("unit_{index}\0").as_bytes());
            for (slot, value) in [index as f32, 2.0, 3.0].into_iter().enumerate() {
                self.put(trs + slot as u64 * 4, &value.to_le_bytes());
            }
        }
    }

    /// The address of `size` new zero bytes, aligned to 16, at the end of the memory.
    pub fn allocate(&mut self, size: usize) -> u64 {
        let at = self.0.len().next_multiple_of(16);
        self.0.resize(at + size.next_multiple_of(8), 0);
        BASE + at as u64
    }

    fn text(&mut self, text: &str) -> u64 {
        let at = self.allocate(text.len() + 1);
        self.put(at, text.as_bytes());
        at
    }

    /// An IL2CPP class without fields.
    pub fn class(&mut self, namespace: &str, name: &str, parent: u64) -> u64 {
        let class = self.allocate(0x140);
        let (name, namespace) = (self.text(name), self.text(namespace));
        self.pointer(class + 0x10, name);
        self.pointer(class + 0x18, namespace);
        self.pointer(class + 0x58, parent);
        class
    }

    /// Gives a class `size` zero bytes for its static fields, and returns their address.
    pub fn statics(&mut self, class: u64, size: usize) -> u64 {
        let storage = self.allocate(size);
        self.pointer(class + 0xb8, storage);
        storage
    }

    /// Gives a class an `instance_size`, `element_size` and `native_size`, where the first two are
    /// at these offsets.
    pub fn sizes(
        &mut self,
        class: u64,
        layout: (u64, u64),
        instance: u32,
        element: u32,
        native: i32,
    ) {
        self.put(class + layout.0, &instance.to_le_bytes());
        self.put(class + layout.1, &element.to_le_bytes());
        self.put(class + layout.1 + 4, &native.to_le_bytes());
    }

    /// The class of a `List<T>` of the core library, and its generic instance. `object` is the class
    /// of System.Object, and `element` the address of the type of the elements.
    pub fn list_class(&mut self, object: u64, element: u64) -> (u64, u64) {
        const INT: u32 = 0x08 << 16;
        const ARRAY: u32 = 0x1d << 16;
        let class = self.class("System.Collections.Generic", "List`1", object);
        self.image(class, "mscorlib.dll");
        let generic = self.allocate(0x20);
        self.pointer(generic + 0x18, class);
        self.pointer(class + 0x60, generic);
        self.fields(
            class,
            &[
                ("_defaultCapacity", 0, INT | 0x50, 0),
                ("_items", 0x10, ARRAY, element),
                ("_size", 0x18, INT, 0),
                ("_version", 0x1c, INT, 0),
                ("_syncRoot", 0x20, 0x1c << 16, 0),
                ("s_emptyArray", 0, ARRAY | 0x10, element),
            ],
        );
        (class, generic)
    }

    /// Makes a new image with this name that of a class.
    pub fn image(&mut self, class: u64, name: &str) {
        let (image, name) = (self.allocate(0x10), self.text(name));
        self.pointer(image, name);
        self.pointer(class, image);
    }

    /// A list of a class from `list_class`, and its array, which has these bytes for its elements.
    pub fn list(
        &mut self,
        class: u64,
        element: u64,
        size: i32,
        capacity: u64,
        bytes: &[u8],
    ) -> (u64, u64) {
        let array_class = self.class("", "Item[]", 0);
        self.own_type(array_class, 0x1d << 16, element);
        let array = self.allocate(0x20 + bytes.len());
        self.instance_at(array, array_class);
        self.pointer(array + 0x18, capacity);
        self.put(array + 0x20, bytes);
        let list = self.instance(class);
        self.pointer(list + 0x10, array);
        self.put(list + 0x18, &size.to_le_bytes());
        (list, array)
    }

    /// An object of this class.
    pub fn instance(&mut self, class: u64) -> u64 {
        let object = self.allocate(0x80);
        self.instance_at(object, class)
    }

    /// Makes what is at `object` an object of this class.
    pub fn instance_at(&mut self, object: u64, class: u64) -> u64 {
        self.pointer(object, class);
        object
    }

    /// An `Il2CppType` with these attribute, type code and flag bits.
    pub fn managed_type(&mut self, bits: u32, data: u64) -> u64 {
        let ty = self.allocate(0x10);
        self.pointer(ty, data);
        self.put(ty + 8, &bits.to_le_bytes());
        ty
    }

    /// Embeds the by-value and by-reference types of a class in it, as IL2CPP does, and its pointer
    /// to itself. Returns the address of the by-value type.
    pub fn own_type(&mut self, class: u64, bits: u32, data: u64) -> u64 {
        for (offset, flags) in [(0x20, 0), (0x30, 0x20 << 24)] {
            self.pointer(class + offset, data);
            self.put(class + offset + 8, &(bits | flags).to_le_bytes());
        }
        self.pointer(class + 0x78, class);
        class + 0x20
    }

    /// Makes `ty` the type of a field of this class.
    pub fn field_type(&mut self, class: u64, index: u64, ty: u64) {
        let field = self.field_array(class) + index * 0x28;
        self.pointer(field + 8, ty);
    }

    /// Gives a class these fields: name, offset, and the bits and data of the type.
    pub fn fields(&mut self, class: u64, fields: &[(&str, i32, u32, u64)]) {
        let array = self.allocate(fields.len() * 0x28);
        self.pointer(class + 0x80, array);
        self.put(class + 0x11a, &(fields.len() as u16).to_le_bytes());
        for (index, &(name, offset, bits, data)) in fields.iter().enumerate() {
            let field = array + index as u64 * 0x28;
            let (name, ty) = (self.text(name), self.managed_type(bits, data));
            self.pointer(field, name);
            self.pointer(field + 8, ty);
            self.pointer(field + 0x10, class);
            self.put(field + 0x18, &offset.to_le_bytes());
        }
    }

    pub fn field_array(&self, class: u64) -> u64 {
        let at = (class + 0x80 - BASE) as usize;
        u64::from_le_bytes(self.0[at..at + 8].try_into().unwrap())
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
